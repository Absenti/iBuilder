import Foundation
import Combine
import CryptoKit
import ImageIO

// MARK: - Covers before the download

/// The cover of a game that is only on a source (« Dans le cloud »), read from the head of its file, never the whole file (`ibuilder_sftp_covers`,
/// `ibuilder_lan_covers`, `ibuilder_local_covers`: crates/ibuilder-ffi remote_cover.rs):
///
/// * a `.nup`: no key (the icon is in the package's meta block);
/// * a `.nsp` / `.xci` / `.nsz`: only the control NCA, decrypted with `Documents/prod.keys` (a few hundred KB); no `prod.keys`, no cover, said once in the log.
///
/// At most 4 MiB are read per game; past that, or when the package has no icon, or on any failure, the shelf keeps its generated cover.  Covers are cached in
/// `Documents/.covers/<key>.jpg` and what each read said in `Documents/.covers/outcomes.tsv` (source, remote path, size, outcome, why), so a game is not read again
/// until its size changes (a failure is tried again once per launch; « needs keys » once `prod.keys` is there).  One session per source for the whole pass, off the main thread,
/// after the listing.  Nothing here runs before the user added a source.
///
/// The same read says which title each file is (`fileTitleId`): an update whose name carries no id is not listed as a second copy of its game.
@MainActor
final class RemoteCovers: ObservableObject {
    static let shared = RemoteCovers()
    nonisolated static let budget: Int64 = 4 << 20
    nonisolated static let exts: Set<String> = ["nsp", "xci", "nsz", "xcz", "nup"]

    @Published private(set) var revision: Int = 0
    private(set) var running = false
    /// The cancel flag and the source of the read in flight (`cancelRunning`).
    private var runningCancel: CancelFlag?
    private var runningSourceId: String?
    private var scanningLocal = false
    private var again = Set<String>()
    private var triedThisLaunch = Set<String>()
    private var triedLocal = Set<String>()
    private var pendingLocalImports: [ImportEntry]?
    /// The covers already read, by key: bounded (a NAS of hundreds of games kept every JPEG for the life of the process, and a game runs in this
    /// same process); an evicted one is read back from `.covers/`.
    /// The cover files' bytes, bounded: covers are shrunk to the size `CoverView` draws (`loadDisk`), so 64 MB holds every cover of a large
    /// library (8 MB held three or four NAS covers of 1 to 3 MB, and each render read the others from disk on the main thread).
    private var memory = BoundedDataCache(costLimit: 64 << 20, countLimit: 600)
    private var missingCache = Set<String>()
    private var archCache: [String: (size: Int64, arch: String, build: String)] = [:]
    private var idCache: [String: (size: Int64, id: String)] = [:]
    private var archLoaded = false

    nonisolated static var dir: URL { Engine.documents.appendingPathComponent(".covers", isDirectory: true) }
    nonisolated private static var outcomesURL: URL { dir.appendingPathComponent("outcomes.tsv") }

    /// A name that is safe as a file name and stable for one remote file.
    nonisolated static func key(_ r: RemoteFile) -> String {
        // the id is the text hashed: the shelf asks every row of a source at every rebuild
        let id = r.id as NSString
        if let k = keys.object(forKey: id) { return k as String }
        let h = SHA256.hash(data: Data((id as String).utf8))
        let k = h.prefix(12).map { String(format: "%02x", $0) }.joined()
        keys.setObject(k as NSString, forKey: id)
        return k
    }

    /// `key` by file id.  `NSCache`: safe from the reading task too, and it compares the ids byte for byte, as the hash does.
    nonisolated(unsafe) private static let keys: NSCache<NSString, NSString> = {
        let c = NSCache<NSString, NSString>()
        c.countLimit = 20_000
        return c
    }()

    /// The list `coverIndex` was made from.
    private var indexed: [RemoteFile] = []
    private var coverIndex = RemoteCoverIndex([])

    /// Uppercased 16-hex-digit title ID when `titleId` is valid, else nil.
    nonisolated static func normalizedTitleId(_ titleId: String?) -> String? {
        guard let raw = titleId?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased(),
              raw.count == 16,
              raw.utf8.allSatisfy({ ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) }) else {
            return nil
        }
        return raw
    }

    /// Stable cover cache key for a local game archive (persisted across download -> build).
    /// Includes the known title ID so replacing a file with another game of the same name never reuses
    /// the old cover; falls back to the lowercased filename alone when no valid title ID is known.
    nonisolated static func localKey(forFileName name: String, titleId: String? = nil) -> String {
        let lower = name.lowercased()
        let seed = normalizedTitleId(titleId).map { "\(lower)|\($0)" } ?? lower
        let h = SHA256.hash(data: Data(seed.utf8))
        return "local-" + h.prefix(12).map { String(format: "%02x", $0) }.joined()
    }

    /// The cover read before the download, when there is one (the shelf shows it greyed, under the cloud badge).
    func icon(for r: RemoteFile) -> Data? {
        let k = Self.key(r)
        if let m = memory[k] { return m }
        if missingCache.contains(k) { return nil }
        guard let d = loadDisk(k) else {
            missingCache.insert(k)
            return nil
        }
        memory[k] = d
        return d
    }

    /// A cover file larger than this is re-encoded at the size `CoverView` decodes (`CoverImageCache.maxPixels`) the first time it is read.
    nonisolated static let shrinkAbove = 400 << 10

    /// The keys whose shrink runs (`loadDisk`): a render while it runs does not start a second one.
    private var shrinking = Set<String>()

    /// The cover file of a key, else nil. One larger than `shrinkAbove` (a NAS cover can be 3 MB) is shrunk once and written back, so the
    /// memory cache holds many and no render reads megabytes again.  The re-encode runs off the main thread (this is read while SwiftUI
    /// renders): the full file is shown meanwhile, and the small one takes its place in memory when it is ready.  The small file is written
    /// back whenever the shrink succeeds and the file did not change meanwhile, even when the memory entry was evicted (the next read is the
    /// small one); the memory entry is swapped only when it still holds these bytes.
    private func loadDisk(_ k: String) -> Data? {
        let url = Self.dir.appendingPathComponent(k + ".jpg")
        guard let d = try? Data(contentsOf: url), !d.isEmpty else { return nil }
        guard d.count > Self.shrinkAbove, !shrinking.contains(k) else { return d }
        shrinking.insert(k)
        let stamp = Self.fileStamp(url)
        Task.detached(priority: .utility) { [weak self] in
            let small = Self.shrunk(d)
            // not over a cover persisted meanwhile (`persistCover`, a new read of the source)
            if let small, stamp != nil, Self.fileStamp(url) == stamp { try? small.write(to: url, options: .atomic) }
            await MainActor.run {
                guard let self else { return }
                self.shrinking.remove(k)
                // only the bytes this read put there (a cover persisted meanwhile, or evicted, stays as it is)
                guard let small, self.memory[k] == d else { return }
                self.memory[k] = small
                self.revision &+= 1
            }
        }
        return d
    }

    /// The size and modification date of a file, to tell whether it changed.
    nonisolated private static func fileStamp(_ url: URL) -> [Int64]? {
        guard let a = try? FileManager.default.attributesOfItem(atPath: url.path),
              let size = (a[.size] as? NSNumber)?.int64Value, let date = a[.modificationDate] as? Date else { return nil }
        return [size, Int64((date.timeIntervalSince1970 * 1_000_000).rounded())]
    }

    /// The picture re-encoded as a JPEG whose longest side is `CoverImageCache.maxPixels`; nil when it cannot be read or would not be smaller.
    nonisolated static func shrunk(_ data: Data) -> Data? {
        guard let src = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: CoverImageCache.maxPixels,
        ]
        guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else { return nil }
        let out = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(out, "public.jpeg" as CFString, 1, nil) else { return nil }
        CGImageDestinationAddImage(dest, cg, [kCGImageDestinationLossyCompressionQuality: 0.85] as CFDictionary)
        guard CGImageDestinationFinalize(dest), out.length > 0, out.length < data.count else { return nil }
        return out as Data
    }

    /// Persists cover artwork for a downloaded or locally imported archive file.
    func persistCover(_ data: Data, forFileName name: String, titleId: String? = nil, notify: Bool = true) {
        guard !data.isEmpty, !name.isEmpty else { return }
        let effectiveTid = Self.normalizedTitleId(titleId) ?? FolderScan.titleId(in: name)
        let k = Self.localKey(forFileName: name, titleId: effectiveTid)
        memory[k] = data
        missingCache.remove(k)
        let outURL = Self.dir.appendingPathComponent(k + ".jpg")
        let shouldShrink = data.count > Self.shrinkAbove
        Task.detached(priority: .utility) {
            let finalData = shouldShrink ? (Self.shrunk(data) ?? data) : data
            try? FileManager.default.createDirectory(at: Self.dir, withIntermediateDirectories: true)
            try? finalData.write(to: outURL, options: .atomic)
            if shouldShrink, finalData.count < data.count {
                await MainActor.run {
                    if RemoteCovers.shared.memory[k] == data {
                        RemoteCovers.shared.memory[k] = finalData
                    }
                }
            }
        }
        if notify {
            revision &+= 1
        }
    }

    /// Resolves cover art for a local unbuilt/downloaded file or external archive, falling back to matching remote source covers.
    func icon(forFileName name: String, titleId: String?, remotes: [RemoteFile]) -> Data? {
        let effectiveTid = Self.normalizedTitleId(titleId) ?? FolderScan.titleId(in: name)
        let k = Self.localKey(forFileName: name, titleId: effectiveTid)
        if let m = memory[k] { return m }
        if !missingCache.contains(k) {
            if let d = loadDisk(k) {
                memory[k] = d
                return d
            }
            if effectiveTid != nil {
                let legacy = Self.localKey(forFileName: name, titleId: nil)
                if legacy != k {
                    if let migrated = LocalCoverMigrationLogic.migrateLegacyCover(in: Self.dir, from: legacy, to: k),
                       let d = loadDisk(migrated.deletingPathExtension().lastPathComponent) {
                        memory[k] = d
                        memory[legacy] = nil
                        missingCache.remove(k)
                        return d
                    }
                }
            }
            missingCache.insert(k)
        }
        // the same list is seen at once (`==` compares its storage first)
        if indexed != remotes { coverIndex = RemoteCoverIndex(remotes.map { ($0.name, self.fileTitleId(for: $0) ?? $0.titleId) }) }
        indexed = remotes
        for i in coverIndex.matches(name: name, titleId: effectiveTid) {
            if let remoteIcon = icon(for: remotes[i]) {
                persistCover(remoteIcon, forFileName: name, titleId: effectiveTid, notify: false)
                return remoteIcon
            }
        }
        return nil
    }

    /// Extracts cover art for locally imported `.nsp`/`.xci`/`.nsz` files that have no cached cover yet.
    func scanLocalImports(_ imports: [ImportEntry]) {
        guard Engine.keysPresent else { return }
        if scanningLocal {
            pendingLocalImports = imports
            return
        }
        let fm = FileManager.default
        var todo: [(fileName: String, path: String, size: Int64, ext: String, cacheKey: String, triedKey: String)] = []
        for e in imports where e.icon == nil {
            let url = URL(fileURLWithPath: e.id)
            let fileName = url.lastPathComponent
            let ext = url.pathExtension.lowercased()
            guard ["nsp", "xci", "nsz", "xcz"].contains(ext) else { continue }
            let tid = Self.normalizedTitleId(e.titleId) ?? e.meta?.titleIdHex ?? FolderScan.titleId(in: fileName)
            if case .base = ContentKind.of(meta: e.meta, titleId: tid) {} else { continue }
            let k = Self.localKey(forFileName: fileName, titleId: tid)
            let tk = "\(k)|\(e.size)"
            if memory[k] != nil || fm.fileExists(atPath: Self.dir.appendingPathComponent(k + ".jpg").path) { continue }
            if tid != nil {
                let legacy = Self.localKey(forFileName: fileName, titleId: nil)
                if LocalCoverMigrationLogic.migrateLegacyCover(in: Self.dir, from: legacy, to: k) != nil { continue }
            }
            if triedLocal.contains(tk) { continue }
            if fileName.contains("\t") || fileName.contains("\n") || e.id.contains("\t") || e.id.contains("\n") { continue }
            todo.append((fileName, e.id, e.size, ext, k, tk))
        }
        guard !todo.isEmpty else { return }
        scanningLocal = true
        for item in todo { triedLocal.insert(item.triedKey) }
        let keysPath = Engine.keysURL.path
        let outDir = Self.dir.path
        let itemsSpec = todo.map { "\($0.cacheKey)\t\($0.path)\t\($0.size)\t\($0.ext)\n" }.joined()
        let todoKeys = todo.map(\.cacheKey)
        Task.detached(priority: .utility) {
            try? FileManager.default.createDirectory(at: Self.dir, withIntermediateDirectories: true)
            var buf = [CChar](repeating: 0, count: 64 * 1024)
            let rc = itemsSpec.withCString { it in
                keysPath.withCString { kp in
                    outDir.withCString { out in
                        ibuilder_local_covers(it, kp, out, Self.budget, nil, &buf, Int32(buf.count))
                    }
                }
            }
            let outText = rc >= 0 ? String(cString: buf) : ""
            // the report did not fit (a few hundred games): the covers are on disk all the same, so the ones written count as read
            let overflowKeys = Int(rc) >= buf.count
                ? todoKeys.filter { FileManager.default.fileExists(atPath: Self.dir.appendingPathComponent($0 + ".jpg").path) } : []
            await MainActor.run {
                self.scanningLocal = false
                var iconKeys: [String] = overflowKeys
                for line in outText.split(separator: "\n") {
                    let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
                    if f.count >= 2, f[1] == "icon" {
                        iconKeys.append(f[0])
                    }
                }
                if !iconKeys.isEmpty {
                    for k in iconKeys {
                        self.memory[k] = nil
                        self.missingCache.remove(k)
                    }
                    self.revision &+= 1
                    NotificationCenter.default.post(name: SourceStore.landed, object: nil)
                }
                if let pending = self.pendingLocalImports {
                    self.pendingLocalImports = nil
                    self.scanLocalImports(pending)
                }
            }
        }
    }

    // MARK: outcomes

    /// `probed` is false for a row written before the arch column existed (4 columns): its game was never probed for the CPU architecture,
    /// so a base game with such a row is read once more (see `scan`) instead of downloading a 32-bit game without the confirmation.
    /// `idAsked` is false for a row written before the file was asked its title id (6 columns): one whose name does not settle it is read once more.
    /// `ticketV2` is false for rows written before the C2-G-1.8 / C2-C-1.18 ticket-offset and rights-id fixes:
    /// legacy `"none"` rows (and `.nsp` rows without arch/fileId) are re-probed once when `prod.keys` is present.
    private struct Outcome { var status: String; var size: Int64; var why: String; var arch: String = ""; var probed = true; var build = ""; var fileId = ""; var idAsked = true; var ticketV2 = true }

    nonisolated private static func loadOutcomes() -> [String: Outcome] {
        guard let text = try? String(contentsOf: outcomesURL, encoding: .utf8) else { return [:] }
        var out: [String: Outcome] = [:]
        for line in text.split(separator: "\n") where !line.hasPrefix("#") {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            if f.count >= 4, let size = Int64(f[2]) {
                out[f[0]] = Outcome(status: f[1], size: size, why: f[3], arch: f.count > 4 ? f[4] : "", probed: f.count > 4, build: f.count > 5 ? f[5] : "",
                                    fileId: f.count > 6 ? f[6] : "", idAsked: f.count > 6, ticketV2: f.count > 7 && f[7] == "1")
            }
        }
        return out
    }

    nonisolated private static func saveOutcomes(_ o: [String: Outcome]) {
        var text = "# covers read before the download: key, outcome, size, why, arch, main build id (32-bit games), title id read in the file, ticket_v2\n"
        for (k, v) in o.sorted(by: { $0.key < $1.key }) {
            let cleanWhy = v.why.replacingOccurrences(of: "\t", with: " ").replacingOccurrences(of: "\n", with: " ")
            // a legacy row keeps its 4 (or 6 / 7) columns so it is still known as never probed (or never asked its id / pre-ticketV2) after another pass rewrites the list
            text += "\(k)\t\(v.status)\t\(v.size)\t\(cleanWhy)"
            if v.probed { text += "\t\(v.arch)\t\(v.build)" }
            if v.probed, v.idAsked { text += "\t\(v.fileId)" }
            if v.probed, v.idAsked, v.ticketV2 { text += "\t1" }
            text += "\n"
        }
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try? text.write(to: outcomesURL, atomically: true, encoding: .utf8)
    }

    /// Fills `archCache` and `idCache` from the outcomes of earlier launches, once.
    private func loadCaches() {
        guard !archLoaded else { return }
        archLoaded = true
        for (ok, ov) in Self.loadOutcomes() {
            if !ov.arch.isEmpty { archCache[ok] = (ov.size, ov.arch, ov.build) }
            if !ov.fileId.isEmpty { idCache[ok] = (ov.size, ov.fileId) }
        }
    }

    /// The title id read in the remote file itself (`ibuilder_file_title_id`), if known for its current size.
    func fileTitleId(for r: RemoteFile) -> String? {
        loadCaches()
        guard let entry = idCache[Self.key(r)], entry.size == r.size else { return nil }
        return entry.id
    }

    /// Cached CPU architecture (`"arm32"` / `"arm64"`) read from the remote file's `main.npdm`, if known for its current size.
    func remoteArch(for r: RemoteFile) -> String? {
        loadCaches()
        guard let entry = archCache[Self.key(r)], entry.size == r.size, !entry.arch.isEmpty else { return nil }
        return entry.arch
    }

    /// Cached build id of the remote 32-bit game's `main` NSO (read with its architecture), if known for its current size.
    func remoteMainBuild(for r: RemoteFile) -> String? {
        _ = remoteArch(for: r)   // loads the cache
        guard let entry = archCache[Self.key(r)], entry.size == r.size, !entry.build.isEmpty else { return nil }
        return entry.build
    }

    /// Whether the `game.tsv` the build's preflight will read for `titleId` declares `arch\t32`: the pipeline's `game_table_dir` order (tsv.rs),
    /// derived, bundle, profiles cache, the first table found being the only one read (a derived table without `arch 32` hides the bundle's).
    nonisolated static func hasArm32Profile(titleId: String) -> Bool { arm32ProfileText(titleId: titleId) != nil }

    /// The text of the `game.tsv` the build will read for `titleId` when it declares `arch\t32`, else nil.
    nonisolated static func arm32ProfileText(titleId: String) -> String? {
        let id = titleId.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard id.count == 16 else { return nil }
        // C2-G-1.24: installed OTA profile packs take precedence ahead of profile-derived, bundle, and profiles-cache.
        let candidates = [
            Engine.documents.appendingPathComponent("profile-packs/\(id)/game.tsv"),
            Engine.documents.appendingPathComponent("profile-derived/\(id)/game.tsv"),
            Bundle.main.bundleURL.appendingPathComponent("dm/games/\(id)/game.tsv"),
            Engine.documents.appendingPathComponent("profiles-cache/\(id)/game.tsv"),
        ]
        // a derived table the app guessed is no known profile: the build makes it again, and its `arch 32` only says the program is 32-bit
        guard let text = candidates.lazy.compactMap({ try? String(contentsOf: $0, encoding: .utf8) })
            .first(where: { !$0.hasPrefix(provisionalTableHead) }) else { return nil }
        for line in text.split(separator: "\n") {
            let clean = line.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            let cols = clean.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: "\t").map { $0.trimmingCharacters(in: .whitespaces) }
            if cols.count >= 2, cols[0] == "arch", cols[1] == "32" { return text }
        }
        return nil
    }

    /// First line of a `game.tsv` the app guessed itself (ibuilder_profile::derive).
    nonisolated static let provisionalTableHead = "# Provisional game profile"

    /// Whether the game was last built as a 32-bit program with a guessed profile: « Jeu 32 bits : expérimental ».
    nonisolated static func isExperimentalArm32(titleId: String) -> Bool {
        let id = titleId.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard id.count == 16, let text = try? String(contentsOf: Engine.documents.appendingPathComponent("profile-derived/\(id)/game.tsv"), encoding: .utf8),
              text.hasPrefix(provisionalTableHead) else { return false }
        return text.split(separator: "\n").contains { line in
            let clean = line.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            let cols = clean.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: "\t").map { $0.trimmingCharacters(in: .whitespaces) }
            return cols.count >= 2 && cols[0] == "arch" && cols[1] == "32"
        }
    }

    /// The table the app knows `titleId` by, for « Mise à jour recommandée »: the bundle's, else the profiles cache's. Not the derived one: it is
    /// written from the build at hand and knows no other version.
    nonisolated static func knownGameTable(titleId: String) -> String? {
        let id = titleId.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard id.count == 16 else { return nil }
        // C2-G-1.24: installed OTA profile packs take precedence ahead of bundle and profiles-cache.
        return [
            Engine.documents.appendingPathComponent("profile-packs/\(id)/game.tsv"),
            Bundle.main.bundleURL.appendingPathComponent("dm/games/\(id)/game.tsv"),
            Engine.documents.appendingPathComponent("profiles-cache/\(id)/game.tsv"),
        ].lazy.compactMap { try? String(contentsOf: $0, encoding: .utf8) }.first
    }

    /// Evaluates whether downloading `r` should ask confirmation because the base game is 32-bit ARM without an `arch 32` profile.
    func arm32DownloadDecision(
        for r: RemoteFile,
        selectedUpdates: [RemoteFile],
        hasLocalOrActiveUpdate: Bool,
        hasUpdateOnOtherSource: Bool
    ) -> CompanionChoiceLogic.Arm32Decision {
        let tid = (r.titleId ?? FolderScan.titleId(in: r.name))?.uppercased()
        let profile = tid.flatMap { Self.arm32ProfileText(titleId: $0) }
        let updateArches = selectedUpdates.map { remoteArch(for: $0) }
        return CompanionChoiceLogic.arm32Decision(
            fileTitleId: tid,
            fileArch: remoteArch(for: r),
            hasArm32Profile: profile != nil,
            selectedUpdateArches: updateArches,
            hasLocalOrActiveUpdate: hasLocalOrActiveUpdate,
            hasUpdateOnOtherSource: hasUpdateOnOtherSource,
            profileSupportsBuild: profile.flatMap { CompanionChoiceLogic.profileSupportsMainBuild(gameTsv: $0, mainBuild: remoteMainBuild(for: r)) }
        )
    }

    /// Localized explanation shown in the confirmation alert before downloading a 32-bit base game without a known 64-bit update.
    nonisolated static func arm32WarningMessage(for reason: CompanionChoiceLogic.Arm32Decision.Reason) -> String {
        switch reason {
        case .selectedUpdatesAlsoArm32:
            return String(localized: "Ce jeu et la mise à jour choisie sont en 32 bits, sans profil connu. Le build sera tenté en mode expérimental : le jeu peut ne pas démarrer ou s'arrêter en cours de partie. Préfère une mise à jour 64 bits si elle existe.")
        case .updateOnOtherSource:
            return String(localized: "Ce jeu est en 32 bits, sans profil connu. Le build sera tenté en mode expérimental : le jeu peut ne pas démarrer ou s'arrêter en cours de partie. Une mise à jour est disponible sur une autre source : il vaut mieux l'ajouter.")
        case .baseOnlyNoUpdate:
            return String(localized: "Ce jeu est en 32 bits, sans profil connu. Le build sera tenté en mode expérimental : le jeu peut ne pas démarrer ou s'arrêter en cours de partie. Si le jeu a une mise à jour, ajoute-la depuis Fichiers ou le NAS.")
        case .unsupportedBuild:
            return String(localized: "Mise à jour recommandée : cette version du jeu (32 bits) n'est pas celle que son profil connaît. Elle peut se lancer, mais avec des bugs. Ajoute la mise à jour du jeu si tu l'as (avec ce téléchargement, ou ensuite depuis Fichiers ou le NAS).")
        }
    }

    // MARK: the pass

    /// Reads the covers of the games of this source that are not on the iPhone and have none yet.  Called when a listing ends.
    func scan(sourceId: String) {
        guard !running else { again.insert(sourceId); return }
        guard let src = SourceStore.shared.source(sourceId), src.error == nil else { return }
        let fm = FileManager.default
        let outcomes = Self.loadOutcomes()
        let haveKeys = Engine.keysPresent
        let localNames = Set(SourceStore.localNames().map { $0.lowercased() })
        var todo: [(RemoteFile, String)] = []
        var keysNote = false
        for r in SourceStore.shared.files(of: sourceId) {
            let ext = Self.extOf(r, src)
            guard Self.exts.contains(ext), !r.placeholder, !localNames.contains(r.name.lowercased()) else { continue }
            let k = Self.key(r)
            // read before the arch probe existed: a base game (or an unknown title) is read once more for its CPU architecture
            // read before the app asked the file its title: one whose name leaves a doubt is read once more too (once per launch when it fails)
            // C2-C-1.18 / C2-G-1.8: rows written before the ticket-offset / rights-id fix with "none" (or .nsp missing arch/fileId) are re-probed once when prod.keys is present
            let old = outcomes[k].flatMap { $0.size == r.size ? $0 : nil }
            let legacyTicketRetry = old.map { !$0.ticketV2 && ($0.status == "none" || (ext == "nsp" && ($0.arch.isEmpty || $0.fileId.isEmpty))) } == true
            let reprobe = ext != "nup" && (old.map { !$0.probed } == true && Self.mayBeBaseGame(r)
                || old.map { !$0.idAsked } == true && haveKeys && Self.nameLeavesDoubt(r) && !triedThisLaunch.contains(k)
                || legacyTicketRetry && haveKeys && !triedThisLaunch.contains(k))
            if !reprobe, fm.fileExists(atPath: Self.dir.appendingPathComponent(k + ".jpg").path), outcomes[k]?.size == r.size { continue }
            if !reprobe, let o = outcomes[k], o.size == r.size {
                switch o.status {
                case "none", "budget": continue
                case "keys" where !haveKeys: continue
                case "failed" where triedThisLaunch.contains(k): continue
                default: break
                }
            }
            if ext != "nup", !haveKeys { keysNote = true; continue }
            todo.append((r, ext))
        }
        if keysNote { RunJournal.app("couvertures : prod.keys absent, la couverture d'un .nsp / .xci / .nsz se lit avec (celles des .nup n'en ont pas besoin)") }
        guard !todo.isEmpty else { return }
        running = true
        let cancel = CancelFlag()
        runningCancel = cancel
        runningSourceId = sourceId
        for (r, _) in todo { triedThisLaunch.insert(Self.key(r)) }
        let keysPath = haveKeys ? Engine.keysURL.path : ""
        let secret = src.kind == .sftp ? SFTPSecrets.get(source: sourceId, field: "secret") : nil
        let passphrase = src.kind == .sftp ? SFTPSecrets.get(source: sourceId, field: "passphrase") : nil
        Task.detached(priority: .utility) {
            let result = Self.read(src, todo: todo, keysPath: keysPath, secret: secret, passphrase: passphrase, cancel: cancel)
            await MainActor.run { self.finish(src, todo: todo, result: result) }
        }
    }

    /// Whether `r` is a base game or has no readable title ID: updates and DLCs never raise the 32-bit confirmation.
    nonisolated static func mayBeBaseGame(_ r: RemoteFile) -> Bool {
        guard let tid = (r.titleId ?? FolderScan.titleId(in: r.name)), !tid.isEmpty else { return true }
        if case .base = ContentKind.of(titleId: tid.uppercased()) { return true }
        return false
    }

    /// Whether only the file can tell which title `r` is (`CompanionChoiceLogic.nameLeavesDoubt`), by its name and the one a LAN server serves it under.
    nonisolated static func nameLeavesDoubt(_ r: RemoteFile) -> Bool {
        [r.name, r.payload ?? r.name].contains { CompanionChoiceLogic.nameLeavesDoubt($0, titleId: r.payload == nil ? FolderScan.titleId(in: r.name) : r.titleId) }
    }

    nonisolated private static func extOf(_ r: RemoteFile, _ src: GameSource) -> String {
        let name = src.kind == .lan ? (r.payload ?? r.name) : r.name
        return (name as NSString).pathExtension.lowercased()
    }

    private struct Line { var key: String; var status: String; var bytes: Int64; var requests: Int; var title: String; var message: String; var arch: String; var build: String; var fileId: String }

    /// The batch, in one session.  Returns the result lines, or a failure for the session itself.
    nonisolated private static func read(_ src: GameSource, todo: [(RemoteFile, String)], keysPath: String, secret: String?, passphrase: String?,
                                         cancel: CancelFlag) -> Result<[Line], SourceError> {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        var scoped = false
        var root: URL?
        var items = ""
        for (r, ext) in todo {
            let k = key(r)
            // a path with a tab or a newline cannot travel in the tab-separated list, and changing it would ask for another file: the item is skipped
            if r.remote.contains(where: { $0 == "\t" || $0 == "\n" || $0 == "\r" }) { continue }
            switch src.kind {
            case .sftp: items += "\(k)\t\(r.remote)\t\(r.size)\t\(ext)\n"
            case .lan: items += "\(k)\t\(r.remote)\t\(r.size)\t\(ext)\n"
            case .folder: break
            }
        }
        if src.kind == .folder {
            guard let bookmark = src.bookmark else { return .failure(SourceError(text: "signet perdu")) }
            var stale = false
            guard let url = try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else { return .failure(SourceError(text: "signet introuvable")) }
            scoped = url.startAccessingSecurityScopedResource()
            root = url
            for (r, ext) in todo where !r.remote.contains(where: { $0 == "\t" || $0 == "\n" || $0 == "\r" }) { items += "\(key(r))\t\(url.appendingPathComponent(r.remote).path)\t\(r.size)\t\(ext)\n" }
        }
        defer { if scoped { root?.stopAccessingSecurityScopedResource() } }
        // sized for the batch (a line is ~60 bytes, more with a failure message): a result too long for the buffer runs the WHOLE batch again (every
        // cover read twice over the network), so the larger second try stays only for unusually long messages
        var cap = max(64 * 1024, todo.count * 512)
        for _ in 0..<2 {
            var buf = [CChar](repeating: 0, count: cap)
            var rc: Int32 = -1
            switch src.kind {
            case .sftp:
                guard let cfg = src.sftp, let secret else { return .failure(SourceError(text: "le mot de passe ou la clé n'est plus dans le Trousseau")) }
                // every covers call gets the same cancel flag (a source removed, a refresh cancelled): the games read before it keep their covers
                rc = cancel.bridgingToCore(partPath: nil, total: 0, progress: nil) { flag in
                    SFTPArgs.with(cfg, secret: secret, passphrase: passphrase) { h, u, kind, s, pass, pin in
                        items.withCString { it in keysPath.withCString { kp in dir.path.withCString { out in
                            ibuilder_sftp_covers(h, Int32(cfg.port), u, kind, s, pass, pin, it, kp, out, budget, flag, &buf, Int32(cap))
                        } } }
                    }
                }
            case .lan:
                rc = cancel.bridgingToCore(partPath: nil, total: 0, progress: nil) { flag in
                    src.location.withCString { a in items.withCString { it in keysPath.withCString { kp in dir.path.withCString { out in
                        ibuilder_lan_covers(a, it, kp, out, budget, flag, &buf, Int32(cap))
                    } } } }
                }
            case .folder:
                rc = cancel.bridgingToCore(partPath: nil, total: 0, progress: nil) { flag in
                    items.withCString { it in keysPath.withCString { kp in dir.path.withCString { out in
                        ibuilder_local_covers(it, kp, out, budget, flag, &buf, Int32(cap))
                    } } }
                }
            }
            // cancelled: no second, larger try, and a cancel that ended in an error code (during the connect) is not a failure of these games
            // (no line = not read: tried again at the next scan, not marked « failed » for the rest of the launch)
            if cancel.isSet, rc < 0 || Int(rc) >= cap { return .success([]) }
            if rc < 0 { return .failure(SourceError(text: Engine.lastError())) }
            if Int(rc) >= cap { cap = Int(rc) + 1; continue }
            var lines: [Line] = []
            for l in String(cString: buf).split(separator: "\n") {
                let f = l.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
                guard f.count >= 6 else { continue }
                let arch = f.count >= 7 ? f[6] : ""
                let build = f.count >= 8 ? f[7] : ""
                let fileId = f.count >= 9 ? f[8] : ""
                lines.append(Line(key: f[0], status: f[1], bytes: Int64(f[2]) ?? 0, requests: Int(f[3]) ?? 0, title: f[4], message: f[5], arch: arch, build: build,
                                  fileId: fileId))
            }
            return .success(lines)
        }
        return .failure(SourceError(text: "résultat trop long"))
    }

    /// Stops the covers read in flight (all sources, or only `sourceId`'s): the covers already read are kept, the others are tried at the next scan.
    func cancelRunning(sourceId: String? = nil) {
        guard running, sourceId == nil || sourceId == runningSourceId else { return }
        runningCancel?.set()
        if let sourceId { again.remove(sourceId) } else { again.removeAll() }
    }

    private func finish(_ src: GameSource, todo: [(RemoteFile, String)], result: Result<[Line], SourceError>) {
        running = false
        runningCancel = nil
        runningSourceId = nil
        var outcomes = Self.loadOutcomes()
        var landed = 0
        var newIds = false
        switch result {
        case .failure(let e):
            RunJournal.app("couvertures (\(src.name)) : lecture impossible : \(e.text) (réessayé au prochain lancement)")
            for (r, _) in todo {
                // a file read before and only asked its id again keeps what it said, and is asked at the next launch
                if let old = outcomes[Self.key(r)], old.size == r.size, old.status != "failed" { continue }
                outcomes[Self.key(r)] = Outcome(status: "failed", size: r.size, why: e.text, idAsked: false, ticketV2: false)
            }
        case .success(let lines):
            let byKey = Dictionary(lines.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
            for (r, _) in todo {
                let k = Self.key(r)
                guard let l = byKey[k] else { continue }   // cancelled before this game
                let prev = outcomes[k].flatMap { $0.size == r.size ? $0 : nil }
                // C2-K.1: a re-probe that fails or hits budget must never overwrite a prior valid cover/outcome.
                if (l.status == "failed" || l.status == "budget"), let prev, prev.status == "icon" || prev.status == "none" {
                    let fileId = l.fileId.isEmpty ? prev.fileId : l.fileId
                    let arch = l.arch.isEmpty ? prev.arch : l.arch
                    let build = l.build.isEmpty ? prev.build : l.build
                    outcomes[k] = Outcome(status: prev.status, size: prev.size, why: prev.why, arch: arch,
                                          probed: prev.probed || !arch.isEmpty, build: build, fileId: fileId,
                                          idAsked: prev.idAsked || !fileId.isEmpty, ticketV2: prev.ticketV2)
                } else {
                    // a read cut short says nothing against the id/arch read before
                    let fileId = l.fileId.isEmpty ? (prev?.fileId ?? "") : l.fileId
                    let arch = l.arch.isEmpty ? (prev?.arch ?? "") : l.arch
                    let build = l.build.isEmpty ? (prev?.build ?? "") : l.build
                    outcomes[k] = Outcome(status: l.status, size: r.size, why: l.message, arch: arch, build: build,
                                          fileId: fileId, idAsked: l.status != "failed" || !fileId.isEmpty,
                                          ticketV2: l.status != "failed")
                }
                if !l.arch.isEmpty { archCache[k] = (r.size, l.arch, l.build) }
                if !l.fileId.isEmpty, idCache[k]?.id != l.fileId || idCache[k]?.size != r.size {
                    idCache[k] = (r.size, l.fileId)
                    newIds = true
                    if l.fileId != r.titleId?.uppercased() { RunJournal.app("identifiant lu dans le fichier : \(r.name) → \(l.fileId)") }
                }
                memory[k] = nil
                missingCache.remove(k)
                let cost = "lu en \(l.requests) requête\(l.requests > 1 ? "s" : ""), \(fileByteText(l.bytes))"
                switch l.status {
                case "icon": landed += 1; RunJournal.app("couverture : \(r.display) (\(whereText(src))) : lue avant le téléchargement, \(cost)\(l.arch.isEmpty ? "" : ", \(l.arch)")")
                case "none": RunJournal.app("couverture : \(r.display) (\(whereText(src))) : aucune : \(l.message)\(l.arch.isEmpty ? "" : " (\(l.arch))")")
                case "keys": RunJournal.app("couverture : \(r.display) (\(whereText(src))) : prod.keys requis")
                case "budget": RunJournal.app("couverture : \(r.display) (\(whereText(src))) : plus de \(fileByteText(Self.budget)) à lire, couverture générée")
                default: RunJournal.app("couverture : \(r.display) (\(whereText(src))) : lecture impossible : \(l.message) (réessayé au prochain lancement)")
                }
            }
        }
        Self.saveOutcomes(outcomes)
        if newIds {
            indexed = []
            SourceStore.shared.noteFileIds()
        }
        if landed > 0 {
            revision &+= 1
            NotificationCenter.default.post(name: SourceStore.landed, object: nil)
        }
        let next = again
        again.removeAll()
        for id in next { scan(sourceId: id) }
    }

    /// Re-scans local imports and configured sources after `prod.keys` is added or updated.
    func handleProdKeysChanged(imports: [ImportEntry]) {
        triedLocal.removeAll()
        triedThisLaunch.removeAll()
        missingCache.removeAll()
        scanLocalImports(imports)
        for src in SourceStore.shared.sources where src.error == nil {
            scan(sourceId: src.id)
        }
    }

    private func whereText(_ src: GameSource) -> String {
        switch src.kind {
        case .lan: "Sur le réseau local"
        case .sftp: "Sur la NAS"
        case .folder: src.location
        }
    }
}

/// A string-keyed cache of small blobs with a byte budget (`NSCache`: evicts on its own under memory pressure). `cache[k] = nil` removes.
final class BoundedDataCache {
    private let cache = NSCache<NSString, NSData>()

    init(costLimit: Int, countLimit: Int) {
        cache.totalCostLimit = costLimit
        cache.countLimit = countLimit
    }

    subscript(key: String) -> Data? {
        get { cache.object(forKey: key as NSString) as Data? }
        set {
            if let newValue { cache.setObject(newValue as NSData, forKey: key as NSString, cost: newValue.count) }
            else { cache.removeObject(forKey: key as NSString) }
        }
    }

    func removeAll() { cache.removeAllObjects() }
}
