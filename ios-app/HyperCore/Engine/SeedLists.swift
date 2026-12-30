import Foundation

/// When the seed lists are asked for (docs/UPSTREAM-PROFILES.md, « The seed lists the app downloads »): before a build, at the start of a game that has none, for a preparation of
/// shaders and an export, and all of them from Réglages.  Nothing waits for long and nothing fails without them: a build orders its shaders as it finds them, a first start compiles
/// what it draws.
@MainActor
final class SeedLists: ObservableObject {
    static let shared = SeedLists()
    typealias L = SeedListsLogic

    /// « Tout télécharger »: under way, and how far
    @Published private(set) var allRunning = false
    @Published private(set) var allDone: Int64 = 0
    @Published private(set) var allWanted: Int64 = 0
    /// Why the last « Tout télécharger » stopped before its end
    @Published private(set) var allFailure: L.Failure?
    /// What Réglages shows: the lists here, of how many, and the room they take
    @Published private(set) var status = Status()
    struct Status: Equatable { var here = 0, total = 0; var bytes: Int64 = 0, allBytes: Int64 = 0 }

    private var allTask: Task<Void, Never>?
    /// a list being fetched, by title ID: a build and a preparation of the same game share the request
    private var pending: [String: Pending] = [:]
    private var lastFailure: Date?

    /// An exported game carries its own list, and an app that carries its lists (no index) downloads none.
    nonisolated static let store: SeedListStore? = {
        guard !ExportedGame.isPlayer,
              let text = try? String(contentsOf: Bundle.main.bundleURL.appendingPathComponent("dm/games/\(L.index)"), encoding: .utf8),
              var index = L.Index.parse(text)
        else { return nil }
        var testHost: String?
        #if targetEnvironment(simulator)
        // `-seedListsURL http://127.0.0.1:8000/x.bin`: a local server in GitHub's place, for a developer's tests
        let args = ProcessInfo.processInfo.arguments
        if let i = args.firstIndex(of: "-seedListsURL"), i + 1 < args.count, let url = URL(string: args[i + 1]) {
            index = L.Index(url: url, size: index.size, entries: index.entries, withoutOwn: index.withoutOwn)
            testHost = url.host
        }
        #endif
        return SeedListStore(documents: Engine.documents, index: index, testHost: testHost)
    }()

    nonisolated static var folderURL: URL { Engine.documents.appendingPathComponent(L.folder, isDirectory: true) }

    /// What a request said once it ended; read from any thread.
    final class Pending: @unchecked Sendable {
        private let lock = NSLock()
        private var ended = false
        private var failure: L.Failure?
        func end(_ f: L.Failure?) { lock.lock(); ended = true; failure = f; lock.unlock() }
        var result: (ended: Bool, failure: L.Failure?) { lock.lock(); defer { lock.unlock() }; return (ended, failure) }
    }

    /// Asks for what `titleID` needs and does not have.  nil: nothing to ask (a game with no list, a list that is here, a server that just failed).
    private func ask(_ titleID: String) async -> Pending? {
        let id = titleID.uppercased()
        if let p = pending[id] { return p }
        guard let store = Self.store, !store.index.needed(by: id).isEmpty else { return nil }
        let missing = await Task.detached(priority: .userInitiated) { store.missing(store.index.needed(by: id)) }.value
        if let p = pending[id] { return p }   // asked meanwhile
        guard !missing.isEmpty, L.mayRetry(after: lastFailure, now: Date()) else { return nil }
        let p = Pending()
        pending[id] = p
        Task.detached(priority: .userInitiated) {
            let why = await store.download(missing)
            p.end(why)
            await MainActor.run {
                self.pending[id] = nil
                self.lastFailure = why == nil ? nil : Date()
                self.reload()
            }
        }
        return p
    }

    /// Before a build: the list is asked for, and waited for a little (`L.buildWait`): most are a few KB.  A slower one arrives while the build reads the game's files, before the
    /// shaders are translated.  `stopped`: Pause or Annuler, which end the wait.
    func beforeBuild(_ titleID: String, stopped: @escaping @Sendable () -> Bool, log: @escaping (String) -> Void) async {
        guard let p = await ask(titleID) else { return }
        await wait(p, upTo: L.buildWait, stopped: stopped)
        log(Self.said(p.result, going: "le build continue"))
    }

    /// Asked for behind whatever runs; `done` once it is here (not when it failed).  « Jouer » never waits: the list serves this start when it comes before the engine opens, else the next.
    func inBackground(_ titleID: String, going: String, done: (@MainActor () -> Void)? = nil) {
        Task {
            guard let p = await ask(titleID) else { return }
            await wait(p, upTo: 180, stopped: { false })
            RunJournal.app("\(titleID.uppercased()) : \(Self.said(p.result, going: going))")
            if p.result.ended, p.result.failure == nil { done?() }
        }
    }

    /// Before an export whose library has no list: the exported game downloads nothing, so it is waited for a little.
    func beforeExport(_ titleID: String, pack: URL, stopped: @escaping @Sendable () -> Bool) async {
        guard await Task.detached(priority: .userInitiated, operation: { Self.lacksList(pack) }).value, let p = await ask(titleID) else { return }
        await wait(p, upTo: L.buildWait, stopped: stopped)
        RunJournal.app("export \(titleID.uppercased()) : \(Self.said(p.result, going: "l'export continue"))")
    }

    /// A built game whose pack has no list a start can use, when the app knows one: the case of a game built offline (or with an app that knew none).
    func atLaunch(_ titleID: String, flags: UInt32) {
        guard let store = Self.store, !store.index.needed(by: titleID).isEmpty else { return }
        let pack = Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: flags)).appendingPathComponent(titleID.uppercased())
        Task {
            guard await Task.detached(priority: .userInitiated, operation: { Self.lacksList(pack) }).value else { return }
            inBackground(titleID, going: "le jeu démarre")
        }
    }

    nonisolated static func lacksList(_ pack: URL) -> Bool {
        let fm = FileManager.default
        guard fm.fileExists(atPath: pack.appendingPathComponent("shader_map.tsv").path), !fm.fileExists(atPath: pack.appendingPathComponent(L.file).path) else { return false }
        guard let plain = try? String(contentsOf: pack.appendingPathComponent("pso_manifest.tsv"), encoding: .utf8) else { return true }
        return !L.hasStartRows(plain)
    }

    private func wait(_ p: Pending, upTo seconds: TimeInterval, stopped: @escaping @Sendable () -> Bool) async {
        let end = Date().addingTimeInterval(seconds)
        while !p.result.ended, Date() < end, !stopped() { try? await Task.sleep(nanoseconds: 100_000_000) }
    }

    nonisolated private static func said(_ r: (ended: Bool, failure: L.Failure?), going: String) -> String {
        guard r.ended else { return "liste de départ : elle arrive encore, \(going) sans l'attendre" }
        guard let why = r.failure else { return "liste de départ : téléchargée et vérifiée" }
        return "liste de départ : \(why.log) ; \(going) sans elle, nouvel essai plus tard"
    }

    // MARK: Réglages

    func downloadAll() {
        guard let store = Self.store, !allRunning else { return }
        allRunning = true
        allFailure = nil
        allDone = 0
        allWanted = 0
        let job = LongJob("seed-lists")   // 68 MB can outlast the screen's own lock, after which iOS suspends the app and the request fails as « no network »
        allTask = Task {
            let missing = await Task.detached(priority: .userInitiated) { store.missing(Array(store.index.entries.values), content: false) }.value
            let wanted = L.spans(missing).reduce(Int64(0)) { $0 + $1.size }
            allWanted = wanted
            let free = Engine.freeBytes
            // each list is a file of its own: 4 KB blocks add a little to what is received
            if free >= 0, free < wanted + 64 << 20 {
                allFailure = .noRoom
            } else if !missing.isEmpty {
                let gate = ProgressGate()
                allFailure = await store.download(missing) { n in
                    guard gate.pass(n) else { return }
                    Task { @MainActor in self.allDone = max(self.allDone, n) }
                }
            }
            if let why = allFailure, why != .stopped { RunJournal.app("listes de départ, tout télécharger : \(why.log)") }
            allRunning = false
            allTask = nil
            job.end()
            reload()
        }
    }

    func stopAll() { allTask?.cancel() }

    /// The interface hears of the progress a few times a MB, not at every packet.
    private final class ProgressGate: @unchecked Sendable {
        private let lock = NSLock()
        private var last: Int64 = 0
        func pass(_ n: Int64) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            guard n - last >= 256 << 10 || n < last else { return false }
            last = n
            return true
        }
    }

    /// Reads what is here, off the main thread.
    func reload() {
        guard let store = Self.store else { return }
        Task {
            status = await Task.detached(priority: .utility) {
                let all = Array(store.index.entries.values)
                let here = all.filter { store.has($0, content: false) }
                return Status(here: here.count, total: all.count, bytes: Storage.size(of: Self.folderURL), allBytes: store.index.allBytes)
            }.value
        }
    }
}
