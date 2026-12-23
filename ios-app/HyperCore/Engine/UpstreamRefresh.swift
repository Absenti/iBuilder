import Foundation
import Network

/// Newer start-time tables for the games the app bundles, and the list of compatible games (docs/UPSTREAM-PROFILES.md
/// "Newer tables for a bundled game").
///
/// The comparison, the freshness rule (a pass at most once a day per game, one request for the commit before any listing),
/// the checks and the files are the Rust core's (`ibuilder_upstream_refresh`, `ibuilder_profile::refresh`); the one HTTPS GET
/// it asks for is `upstreamFetch` (UpstreamProfiles.swift).  This file owns WHEN a pass may run, which the core cannot know:
///
///   * only with « Profils en ligne » on (the same switch: it is the one place the player agreed that GitHub sees title IDs);
///   * never while a build or a game runs (`busy`);
///   * the automatic pass never on a cellular / personal-hotspot ("expensive") or Low Data ("constrained") connection, nor
///     while the connection is not yet known; the player's own « Mettre à jour maintenant » is a request and goes through;
///   * the automatic pass can be switched off on its own.
@MainActor
final class UpstreamRefresh: ObservableObject {
    static let shared = UpstreamRefresh()
    static let autoKey = "upstreamRefreshAuto"
    private static let lastAttemptKey = "upstreamRefreshLastAttempt"

    struct Status: Equatable {
        var lastChecked: Date?
        var lastChanged: Date?
        /// the commit the newest refreshed table came from; else the commit the last index was read at
        var commit = ""
        var indexCommit = ""
        var indexGames = 0
        var refreshedGames = 0
        var refreshedIds: Set<String> = []
        /// the engine's shader chain at the index's commit
        var chain = ""

        var chainDiffers: Bool { !chain.isEmpty && !UpstreamRefresh.ownChain.isEmpty && chain.lowercased() != UpstreamRefresh.ownChain.lowercased() }
    }

    struct PassResult {
        var updated = 0
        var failed = 0
        var deferred = 0
        var rateLimited = false
        var error: String?
        var commit = ""
        var chainMatches: Bool?
        var log: [String] = []
    }

    @Published private(set) var status = Status()
    @Published private(set) var running = false
    @Published private(set) var message = ""
    @Published private(set) var messageIsError = false

    private init() { reload() }

    /// The automatic pass: on unless the player turned it off.
    static var autoEnabled: Bool {
        get { UserDefaults.standard.object(forKey: autoKey) as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: autoKey) }
    }

    /// This app's host's shader chain (`HyperBuild.plist`, from scripts/rust-shader-chain.txt's build).
    nonisolated static var ownChain: String {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let d = NSDictionary(contentsOf: url) as? [String: String] else { return "" }
        return d["shader_chain"] ?? ""
    }

    // MARK: - What the last passes left

    func reload() {
        Task.detached(priority: .utility) {
            let s = Self.readStatus()
            await MainActor.run { self.status = s }
        }
    }

    nonisolated static func readStatus() -> Status {
        let raw = Engine.text { buf, cap in Engine.documents.path.withCString { ibuilder_upstream_status($0, buf, cap) } }
        guard let j = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any] else { return Status() }
        var s = Status()
        func date(_ k: String) -> Date? {
            let v = (j[k] as? NSNumber)?.doubleValue ?? 0
            return v > 0 ? Date(timeIntervalSince1970: v) : nil
        }
        s.lastChecked = date("last_checked_unix")
        s.lastChanged = date("last_changed_unix")
        if let i = j["index"] as? [String: Any] {
            s.indexCommit = i["commit"] as? String ?? ""
            s.indexGames = (i["games"] as? NSNumber)?.intValue ?? 0
            s.chain = i["chain"] as? String ?? ""
        }
        let changed = j["last_changed_commit"] as? String ?? ""
        s.commit = changed.isEmpty ? s.indexCommit : changed
        let refreshedEntries = ((j["refreshed"] as? [[String: Any]]) ?? []).filter { !(($0["files"] as? [Any]) ?? []).isEmpty }
        s.refreshedGames = refreshedEntries.count
        s.refreshedIds = Set(refreshedEntries.compactMap { ($0["id"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() }.filter { !$0.isEmpty })
        return s
    }

    // MARK: - Which games a pass looks at

    /// The games of the Library (built, imported, in place), and the ones with a shader pack on the phone: the games a start can happen for.
    static func ids(library: LibraryStore) -> [String] {
        var ids = Set(library.games.map(\.id))
        ids.formUnion(library.imports.compactMap(\.titleId))
        ids.formUnion(library.externals.compactMap(\.titleId))
        let shaders = Engine.documents.appendingPathComponent("shaders", isDirectory: true)
        if let entries = try? FileManager.default.contentsOfDirectory(atPath: shaders.path) {
            ids.formUnion(entries)
            for entry in entries {
                // Shader packs live under Documents/shaders/<cacheDir>/<TitleID> (e.g. classic_v1/<TID>).
                let sub = shaders.appendingPathComponent(entry, isDirectory: true)
                if let nested = try? FileManager.default.contentsOfDirectory(atPath: sub.path) {
                    ids.formUnion(nested)
                }
            }
        }
        return ids.filter { $0.count == 16 && $0.allSatisfy { $0.isHexDigit } }.map { $0.uppercased() }.sorted()
    }

    // MARK: - Running a pass

    /// The player's « Mettre à jour maintenant »: asks even if a day has not passed (the core still asks the commit first: nothing new, nothing more).
    func refreshNow(ids: [String], busy: Bool) {
        start(ids: ids, force: true, indexOnly: false, titles: 0, busy: busy, automatic: false)
    }

    /// Once the app is idle (a delay after launch, and on coming back to the foreground): a pass if the switches allow it and the connection is not costly.
    func autoIfDue(ids: [String], busy: Bool) {
        guard UpstreamProfiles.enabled, Self.autoEnabled, !running, !busy else { return }
        // the core keeps its own day per game; this only keeps a launch loop from reading the folders more than once an hour
        let last = UserDefaults.standard.double(forKey: Self.lastAttemptKey)
        guard Date().timeIntervalSince1970 - last > 3600 else { return }
        guard !NetworkGate.shared.costly else { return }
        UserDefaults.standard.set(Date().timeIntervalSince1970, forKey: Self.lastAttemptKey)
        start(ids: ids, force: false, indexOnly: false, titles: 0, busy: busy, automatic: true)
    }

    /// The list of compatible games: the upstream index, and the titles of the games the bundle lacks.
    func refreshList(busy: Bool, completion: @escaping () -> Void) {
        start(ids: [], force: true, indexOnly: true, titles: 60, busy: busy, automatic: false, completion: completion)
    }

    private func start(ids: [String], force: Bool, indexOnly: Bool, titles: Int, busy: Bool, automatic: Bool, completion: (() -> Void)? = nil) {
        guard UpstreamProfiles.enabled else { completion?(); return }
        guard !running else { completion?(); return }
        if busy {
            if !automatic { say(String(localized: "Un build ou un jeu tourne : réessaie quand il sera fini."), error: false) }
            completion?()
            return
        }
        running = true
        if !automatic { message = ""; messageIsError = false }
        Task.detached(priority: .utility) {
            let r = Self.pass(ids: ids, force: force, indexOnly: indexOnly, titles: titles)
            await MainActor.run {
                self.running = false
                for l in r.log { RunJournal.app(l) }
                if r.error == nil { self.status = Self.readStatus() }
                if !automatic || r.updated > 0 || r.error != nil { self.report(r, indexOnly: indexOnly) }
                completion?()
            }
        }
    }

    nonisolated static func pass(ids: [String], force: Bool, indexOnly: Bool, titles: Int) -> PassResult {
        let flags: UInt32 = (force ? 1 : 0) | (indexOnly ? 2 : 0)
        let joined = ids.joined(separator: "\n")
        // ONE call into a buffer big enough: a pass asks the network and is not repeatable, so `Engine.text` (a first call to size the buffer, then a second one)
        // would run it twice and could cut the second answer.  What does not fit is dropped whole by the core (the log, then the games), never cut.
        var out = [CChar](repeating: 0, count: 256 << 10)
        let n = out.withUnsafeMutableBufferPointer { buf in
            Engine.documents.path.withCString { d in
                Bundle.main.bundlePath.withCString { b in
                    joined.withCString { i in
                        ownChain.withCString { c in
                            ibuilder_upstream_refresh(d, b, i, c, flags, 0, Int32(titles), upstreamFetch, nil, buf.baseAddress!, Int32(buf.count))
                        }
                    }
                }
            }
        }
        let raw = n >= 0 ? String(cString: out) : ""
        var r = PassResult()
        guard let j = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any] else {
            let e = Engine.lastError()
            r.error = e.isEmpty ? String(localized: "Réponse illisible du noyau.") : e
            return r
        }
        r.error = j["error"] as? String
        r.rateLimited = j["rate_limited"] as? Bool ?? false
        r.commit = j["commit"] as? String ?? ""
        r.chainMatches = j["chain_matches"] as? Bool
        r.log = (j["log"] as? [String] ?? []).map { "refresh: " + $0 }
        for g in (j["games"] as? [[String: Any]]) ?? [] {
            switch g["status"] as? String {
            case "updated": r.updated += 1
            case "failed": r.failed += 1
            case "deferred": r.deferred += 1
            default: break
            }
        }
        if r.deferred > 0 {
            r.log.append("refresh: \(r.deferred) game(s) deferred to the next pass")
        }
        if let e = r.error { r.log.append("refresh: \(e)") }
        return r
    }

    nonisolated static func summaryMessage(for r: PassResult, indexOnly: Bool) -> (text: String, isError: Bool) {
        let short = String(r.commit.prefix(12))
        if r.rateLimited {
            return (String(localized: "GitHub limite les requêtes sans compte (60 par heure) : réessaie plus tard."), true)
        } else if let e = r.error {
            return (String(localized: "Mise à jour impossible : \(e)"), true)
        } else if indexOnly {
            return (String(localized: "Liste mise à jour (commit \(short))."), false)
        } else if r.updated > 0 && r.deferred > 0 {
            let text: String
            if r.updated == 1 {
                text = r.deferred == 1
                    ? String(localized: "1 jeu a des tables plus récentes (commit \(short)), et 1 autre reste à vérifier : touche de nouveau pour continuer.")
                    : String(localized: "1 jeu a des tables plus récentes (commit \(short)), et \(r.deferred) autres restent à vérifier : touche de nouveau pour continuer.")
            } else {
                text = r.deferred == 1
                    ? String(localized: "\(r.updated) jeux ont des tables plus récentes (commit \(short)), et 1 autre reste à vérifier : touche de nouveau pour continuer.")
                    : String(localized: "\(r.updated) jeux ont des tables plus récentes (commit \(short)), et \(r.deferred) autres restent à vérifier : touche de nouveau pour continuer.")
            }
            return (text, false)
        } else if r.updated == 1 {
            return (String(localized: "1 jeu a des tables plus récentes (commit \(short)) : elles servent au prochain lancement."), false)
        } else if r.updated > 1 {
            return (String(localized: "\(r.updated) jeux ont des tables plus récentes (commit \(short)) : elles servent au prochain lancement."), false)
        } else if r.failed > 0 && r.deferred > 0 {
            let text: String
            if r.failed == 1 {
                text = r.deferred == 1
                    ? String(localized: "1 jeu n'a pas pu être vérifié et 1 autre reste à vérifier ; le log dit pourquoi.")
                    : String(localized: "1 jeu n'a pas pu être vérifié et \(r.deferred) autres restent à vérifier ; le log dit pourquoi.")
            } else {
                text = r.deferred == 1
                    ? String(localized: "\(r.failed) jeux n'ont pas pu être vérifiés et 1 autre reste à vérifier ; le log dit pourquoi.")
                    : String(localized: "\(r.failed) jeux n'ont pas pu être vérifiés et \(r.deferred) autres restent à vérifier ; le log dit pourquoi.")
            }
            return (text, true)
        } else if r.failed > 0 {
            return (r.failed == 1 ? String(localized: "1 jeu n'a pas pu être vérifié ; le log dit pourquoi.")
                                  : String(localized: "\(r.failed) jeux n'ont pas pu être vérifiés ; le log dit pourquoi."), true)
        } else if r.deferred > 0 {
            let text = r.deferred == 1
                ? String(localized: "Premiers jeux à jour (commit \(short)), mais 1 jeu reste à vérifier : touche de nouveau pour continuer.")
                : String(localized: "Premiers jeux à jour (commit \(short)), mais \(r.deferred) jeux restent à vérifier : touche de nouveau pour continuer.")
            return (text, false)
        } else {
            return (String(localized: "Tout est à jour (commit \(short))."), false)
        }
    }

    private func report(_ r: PassResult, indexOnly: Bool) {
        let summary = Self.summaryMessage(for: r, indexOnly: indexOnly)
        say(summary.text, error: summary.isError)
    }

    private func say(_ text: String, error: Bool) {
        message = text
        messageIsError = error
    }
}

/// Whether the connection costs the player something: cellular or a personal hotspot (`isExpensive`), Low Data Mode (`isConstrained`),
/// or not known yet.  The automatic refresh asks only when this is false.
final class NetworkGate: @unchecked Sendable {
    static let shared = NetworkGate()
    private let monitor = NWPathMonitor()
    private let lock = NSLock()
    private var path: NWPath?

    private init() {
        monitor.pathUpdateHandler = { [weak self] p in
            guard let self else { return }
            self.lock.lock(); self.path = p; self.lock.unlock()
        }
        monitor.start(queue: DispatchQueue(label: "ibuilder.network-gate", qos: .utility))
    }

    var costly: Bool {
        lock.lock(); defer { lock.unlock() }
        guard let p = path else { return true }
        return p.status != .satisfied || p.isExpensive || p.isConstrained
    }
}
