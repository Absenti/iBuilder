import Foundation
import SwiftUI

struct GameEntry: Identifiable, Hashable {
    let id: String          // the title id: Documents/games/<id>/
    var name: String
    var icon: Data?
    var built: Bool
    var flags: UInt32
    /// Built, but kept in its slot (`BuildSlots`) while another game's files are in Documents: playing it swaps its slot in first.
    var inSlot = false
    /// The slot's own stamp says an app update asks for a rebuild (the reason, for the shelf).
    var slotStaleReason: String?
    /// The slot's framework was built by an earlier engine and boots with it (`FrameworkCheck.previousEngine`): the note, for the shelf and the game sheet.
    var slotPreviousEngineNote: String?
    /// …and its library is of another shader chain than this app's: « Réassembler le moteur » cannot move it, only a rebuild.
    var slotPreviousEngineOtherChain = false
    /// Its titles in the other languages (`name.auto`): a file known by its name only is often called by the English one.
    var otherNames: [String] = []

    func isNamed(_ s: String) -> Bool { ([name] + otherNames).contains { $0.caseInsensitiveCompare(s) == .orderedSame } }

    var flagsCount: Int { flags.nonzeroBitCount }
}

struct ImportEntry: Identifiable, Hashable {
    let id: String          // absolute path
    var name: String
    var size: Int64
    var kind: String        // NSP, XCI, NSZ, NUP, DUMP (an unpacked dump folder)
    /// a `.nup`'s head id, else the own id of the file's main content meta (`meta`), else the id its headers say (`Engine.fileTitleId`: no keys, or keys older
    /// than the game); nil when none was read (the file name's `[ID]` is `Shelf.tid`'s fallback)
    var titleId: String?
    var icon: Data?
    /// what a `.nsp` / `.xci` / `.nsz` says it is, from its content metas (`PackageMetaLogic.primary`); nil without keys or when none could be read
    var meta: PackageMeta?
}

@MainActor
final class LibraryStore: ObservableObject {
    @Published private(set) var games: [GameEntry] = []
    @Published private(set) var hasLoaded = false
    @Published private(set) var imports: [ImportEntry] = []
    @Published private(set) var freeBytes: Int64 = 0
    @Published private(set) var lastNotes: [String] = []
    @Published private(set) var externals: [ExternalGame] = []
    @Published var busy = false

    private let fm = FileManager.default
    private var refreshGeneration: UInt64 = 0

    private struct NupHeadCacheKey: Hashable {
        let path: String
        let size: Int64
        let mtime: TimeInterval
    }
    private nonisolated static let nupHeadLock = NSLock()
    private nonisolated(unsafe) static var nupHeadCache: [NupHeadCacheKey: Engine.NupHead] = [:]
    /// The last reason written for each game folder (`BuiltStateLogic`): a refresh writes a line only when it changed.
    nonisolated static let builtStateMemo = BuiltStateLogic.Memo()

    /// The content metas of a `.nsp`/`.xci`, by file (path, size, mtime) and by `prod.keys` (size, mtime): other keys may read what these could not.
    private struct MetaCacheKey: Hashable {
        let file: NupHeadCacheKey
        let keys: NupHeadCacheKey
    }
    private nonisolated static let metaLock = NSLock()
    /// `.some(nil)`: read and nothing found (not a readable container, or no meta these keys open), not asked again for the same file and keys
    private nonisolated(unsafe) static var metaCache: [MetaCacheKey: PackageMeta?] = [:]
    private struct FileIdCacheKey: Hashable {
        let file: NupHeadCacheKey
        let keys: NupHeadCacheKey?
    }
    /// The ids of the files whose metas could not be read, as `metaCache`.
    private nonisolated(unsafe) static var fileIdCache: [FileIdCacheKey: String?] = [:]

    init() {
        // a slot appeared, changed or went: which games are playable is read again
        NotificationCenter.default.addObserver(forName: BuildSlots.changed, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.refresh() }
        }
    }

    private var didPruneExternalDuplicates = false
    var keysPresent: Bool { Engine.keysPresent }
    var documentsPath: String { Engine.documents.path }

    func refresh() {
        refreshGeneration &+= 1
        let gen = refreshGeneration
        let shouldPrune = !didPruneExternalDuplicates
        didPruneExternalDuplicates = true
        Task.detached(priority: .userInitiated) { [weak self] in
            if shouldPrune { ExternalLibrary.pruneDuplicatesInDocuments() }
            let free = Engine.freeBytes
            let scannedGames = Self.scanGamesOffMain()
            let scannedImports = Self.scanImportsOffMain()
            let scannedExternals = ExternalLibrary.all()
            let localNames = ExportedGame.isPlayer ? nil : SourceStore.readLocalGameNames()
            await MainActor.run {
                guard let self, self.refreshGeneration == gen else { return }
                self.freeBytes = free
                self.games = scannedGames
                self.imports = scannedImports
                self.externals = scannedExternals
                self.hasLoaded = true
                if let localNames { SourceStore.shared.noteLocalGames(localNames) }
            }
            // the games opened in place: which title each is, asked to its file once.  After the lists are shown, since a file on a share can be slow to answer
            let ids = ExternalLibrary.readTitleIds()
            guard !ids.isEmpty else { return }
            await MainActor.run {
                ExternalLibrary.setTitleIds(ids)
                self?.externals = ExternalLibrary.all()
            }
        }
    }

    // MARK: - Scanning (real files, no database)

    nonisolated static func scanGamesOffMain() -> [GameEntry] {
        let fm = FileManager.default
        let isPlayer = ExportedGame.isPlayer
        let builtFramework = isPlayer
            ? ExportedGame.frameworkURL.deletingLastPathComponent()
            : Engine.documents.appendingPathComponent("DmGameProbe.framework")
        let builtId = isPlayer ? nil : IPAExport.exportableGameId()
        guard let dirs = try? fm.contentsOfDirectory(
            at: Engine.gamesDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])
        else { return [] }

        return dirs.filter { isDirectory($0) }.compactMap { dir in
            let id = dir.lastPathComponent
            // A built game is `<TitleID>/` (16 hex digits).  A folder that carries a name.txt or a
            // game.tsv is a game whatever its id length — the slot games an IPA embeds keep the id
            // they were built under, and a hand-copied folder has to stay visible.
            let hasIdentity = fm.fileExists(atPath: dir.appendingPathComponent("name.txt").path)
                || fm.fileExists(atPath: dir.appendingPathComponent("game.tsv").path)
            guard id.count >= 8 || hasIdentity else { return nil }
            // an unpacked dump dropped in games/ is an import (`dumpEntry`, kind DUMP), not a built game: no ghost entry beside it
            guard !isDumpImport(dir, gamesDir: Engine.gamesDir) else { return nil }
            let iconURL = dir.appendingPathComponent("icon.jpg")
            let nameURL = dir.appendingPathComponent("name.txt")
            // once per launch, which is when the app's language can change; a build writes the name of its own game
            if !isPlayer, let nacp = controlNacp(id: id) { titlesRead.once(id) { Engine.refreshGameName(dir: dir, nacp: nacp.url, own: nacp.own) } }
            let name = GameTitleFormatter.validCachedTitle(try? String(contentsOf: nameURL, encoding: .utf8)) ?? fallbackName(id: id, dir: dir) ?? id.uppercased()
            let matchesBuiltId = builtId.map { id.caseInsensitiveCompare($0) == .orderedSame } ?? true
            let hasGameTsv = fm.fileExists(atPath: dir.appendingPathComponent("game.tsv").path)
            // Built = the game whose finished build is in Documents (`BuildSlots.isActive`: profile.tsv names it, the end-of-build
            // stamp and every file the boot reads are there), or a game whose slot is whole.  NOT `games/<ID>/game.tsv`: no build
            // writes it (a game's table is the bundle's `dm/games/<ID>/`, `profile-derived/` or `profiles-cache/`), so requiring it
            // left every game built in the app on « Build ».  It still counts for a game an IPA carried prebuilt (`SlotGames`
            // copies its game.tsv beside the framework), and an exported player has its framework in its bundle.
            let legacyPrebuilt = hasGameTsv && fm.fileExists(atPath: builtFramework.path) && matchesBuiltId
            let activeBuilt = isPlayer
                ? fm.fileExists(atPath: builtFramework.path)
                : BuildSlots.isActive(id) || legacyPrebuilt
            let slotBuilt = !isPlayer && !activeBuilt && BuildSlots.hasSlot(id)
            var slotStale: String?
            var slotPrevious: String?
            var slotOtherChain = false
            // why this folder is shown « à construire » (or not at all), once per change in the chain log: the reason was not visible (Ocarina of Time, 2026-12-07)
            var why: String?
            if slotBuilt {
                let stamp = BuildSlots.slotDir(id).appendingPathComponent("gameapp.framework")
                let facts = FrameworkCheck.facts(stampAt: stamp, frameworkPresent: true)
                if facts.state == .stale {
                    // built by an earlier engine: still playable with it when the boot's rule allows it (« Lancer avec le moteur d'origine »)
                    let prev = FrameworkCheck.previousEngine(stampAt: stamp, titleID: id, flags: Engine.flags(titleId: id))
                    if prev.bootable {
                        slotPrevious = facts.previousEngineNote
                        slotOtherChain = !prev.chain.isEmpty && prev.chain != FrameworkCheck.appShaderChain
                    } else {
                        slotStale = facts.staleReason
                        why = BuiltStateLogic.line(id: id, verdict: "à reconstruire", reason: "emplacement d'un autre moteur (\(facts.staleReason)) et son moteur d'origine refuse : \(prev.reason)")
                    }
                }
            } else if !isPlayer && !activeBuilt {
                let entries = (try? fm.contentsOfDirectory(atPath: dir.path)) ?? []
                let reason = BuiltStateLogic.notBuiltReason(id: id, owner: BuildSlots.owner(), activeWhole: BuildSlots.activeIsWhole(),
                                                            slot: BuildSlots.slotState(id), entries: entries)
                // only shader preparation state or runtime capture/cache sidecars (e.g. a sibling program's vk_capture folder). Not a game to build.
                if BuiltStateLogic.isPreparationLeftover(entries) {
                    if Self.builtStateMemo.changed(id, "leftover " + reason) {
                        RunJournal.app(BuiltStateLogic.line(id: id, verdict: "pas affiché", reason: "seulement des captures ou des caches, pas un jeu ; " + reason))
                    }
                    return nil
                }
                why = BuiltStateLogic.line(id: id, verdict: "à construire", reason: reason)
            }
            if Self.builtStateMemo.changed(id, why), let why { RunJournal.app(why) }
            return GameEntry(
                id: id,
                name: name.isEmpty ? id.uppercased() : name,
                icon: fm.contents(atPath: dir.appendingPathComponent("cover.jpg").path) ?? fm.contents(atPath: iconURL.path),
                built: activeBuilt || slotBuilt,
                flags: Engine.flags(titleId: id),
                inSlot: slotBuilt,
                slotStaleReason: slotStale,
                slotPreviousEngineNote: slotPrevious,
                slotPreviousEngineOtherChain: slotOtherChain,
                otherNames: GameTitleFormatter.otherTitles(auto: try? String(contentsOf: dir.appendingPathComponent("name.auto"), encoding: .utf8)))
        }
        .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    /// The games whose title was looked at in this launch. The look is made under the lock: several scans run together at launch and only the last one is shown, which must read the names after it.
    private final class Once: @unchecked Sendable {
        private let lock = NSLock()
        private var seen: Set<String> = []
        func once(_ id: String, _ look: () -> Void) { lock.withLock { if seen.insert(id).inserted { look() } } }
    }
    private nonisolated static let titlesRead = Once()

    /// The `control.nacp` kept with the game's build: its slot's (`own`: surely this game's), or the one in Documents while the game is the active one. Not when Documents only names the game:
    /// the one there is another's from the first stage of that one's build, until it ends.
    nonisolated static func controlNacp(id: String) -> (url: URL, own: Bool)? {
        func file(_ dir: URL) -> URL? {
            let url = dir.appendingPathComponent("extract/control.nacp")
            return FileManager.default.fileExists(atPath: url.path) ? url : nil
        }
        if let url = file(BuildSlots.slotDir(id)) { return (url, true) }
        guard BuildSlots.isActive(id), let url = file(Engine.documents) else { return nil }
        return (url, false)
    }

    /// A game folder with no name.txt (lost, or a folder older than it) is still called by its name, not its id: the `name` row of the profile.tsv that built it
    /// (its slot's, or the one in Documents when it is the active game), else the file it was built from (`source.txt`, without its « [id] » « [v…] » tags and extension).
    nonisolated static func fallbackName(id: String, dir: URL) -> String? {
        func profileName(_ url: URL) -> String? {
            guard let text = try? String(contentsOf: url, encoding: .utf8) else { return nil }
            let rows = text.split(whereSeparator: \.isNewline)
            guard rows.contains(where: { $0.hasPrefix("title_id\t") && $0.dropFirst(9).trimmingCharacters(in: .whitespaces).caseInsensitiveCompare(id) == .orderedSame })
            else { return nil }
            return rows.lazy.compactMap { r -> String? in
                guard r.hasPrefix("name\t") else { return nil }
                let v = r.dropFirst(5).split(separator: "\t").first.map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
                return v.isEmpty || v.hasPrefix("#") || GameTitleFormatter.isCorruptTitle(v) ? nil : v
            }.first
        }
        if let n = profileName(BuildSlots.slotDir(id).appendingPathComponent("profile.tsv")) { return n }
        if let n = profileName(Engine.documents.appendingPathComponent("profile.tsv")) { return n }
        guard let src = (try? String(contentsOf: dir.appendingPathComponent("source.txt"), encoding: .utf8))?
            .trimmingCharacters(in: .whitespacesAndNewlines), !src.isEmpty else { return nil }
        let base = (src as NSString).deletingPathExtension
            .replacingOccurrences(of: #"\s*\[[^\]]*\]"#, with: "", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return base.isEmpty ? nil : base
    }

    /// Both places a dump can arrive in: `Documents/imports/` (the picker) and `Documents/` itself
    /// (the Files app, or "Ouvrir avec"). The second path is what works on an install whose file
    /// picker refuses the type (measured on a distribution-signed build).
    nonisolated static func scanImportsOffMain() -> [ImportEntry] {
        let fm = FileManager.default
        // C2-G-1.27a: move `.xcz` dropped at Documents/ or Documents/imports/ into Documents/games/ so GamesFolder converts it.
        GamesFolder.adoptRootXcz(into: Engine.gamesRootDir, fm: fm)
        var files: [URL] = []
        for dir in [Engine.importsDir, Engine.gamesRootDir, Engine.documents] {
            if let found = try? fm.contentsOfDirectory(
                at: dir, includingPropertiesForKeys: [.fileSizeKey, .contentModificationDateKey], options: [.skipsHiddenFiles]) {
                files.append(contentsOf: found)
            }
        }
        // the keys the metas are read with: loaded at most once per scan, and only when a file is not in the cache
        let keysStamp = Self.keysStamp()
        var keysReady: Bool?
        let keysLoaded: () -> Bool = {
            if keysReady == nil { keysReady = Engine.loadDirectKeys(reason: "bibliothèque") }
            return keysReady!
        }
        return files.compactMap { url in
            // an unpacked dump folder dropped here (Files app, or moved out of Inbox): a game like a file
            if isDirectory(url) { return dumpEntry(url) }
            let vals = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
            let size = vals?.fileSize.map(Int64.init) ?? 0
            let mtime = vals?.contentModificationDate?.timeIntervalSince1970 ?? 0
            let kind = url.pathExtension.uppercased()
            guard ["NSP", "XCI", "NSZ", "NUP"].contains(kind) else { return nil }
            // A .nup's cover is read from the head of the file and cached by (path, size, mtime).
            let head = kind == "NUP" ? cachedNupHead(path: url.path, size: size, mtime: mtime) : nil
            // A .nsp/.xci's kind, own id and version from its content metas (headers and the small meta NCA only), cached by (path, size, mtime, prod.keys).
            let file = NupHeadCacheKey(path: url.path, size: size, mtime: mtime)
            let meta = kind == "NUP" ? nil : keysStamp.flatMap { cachedMeta(file: file, keys: $0, keysLoaded: keysLoaded) }
            // no meta could be read: the file's headers still say which title it is, so an update with no id in its name is not a second game
            let fileId = kind == "NUP" || meta != nil ? nil : cachedFileId(file: file, keys: keysStamp)
            return ImportEntry(
                id: url.path,
                name: url.deletingPathExtension().lastPathComponent,
                size: size,
                kind: kind,
                titleId: head.flatMap { $0.titleId == 0 ? nil : String(format: "%016llX", $0.titleId) } ?? meta?.titleIdHex ?? fileId,
                icon: head?.icon,
                meta: meta)
        }
        .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    nonisolated private static func cachedNupHead(path: String, size: Int64, mtime: TimeInterval) -> Engine.NupHead? {
        let key = NupHeadCacheKey(path: path, size: size, mtime: mtime)
        nupHeadLock.lock()
        if let hit = nupHeadCache[key] {
            nupHeadLock.unlock()
            return hit
        }
        nupHeadLock.unlock()
        guard let head = Engine.readNupHead(path: path) else { return nil }
        nupHeadLock.lock()
        if nupHeadCache.count > 128 { nupHeadCache.removeAll(keepingCapacity: true) }
        nupHeadCache[key] = head
        nupHeadLock.unlock()
        return head
    }

    /// `prod.keys`' (size, mtime), nil when there is none: no meta is read without it.
    nonisolated private static func keysStamp() -> NupHeadCacheKey? {
        guard let a = try? FileManager.default.attributesOfItem(atPath: Engine.keysURL.path) else { return nil }
        let size = (a[.size] as? NSNumber)?.int64Value ?? 0
        let mtime = (a[.modificationDate] as? Date)?.timeIntervalSince1970 ?? 0
        return NupHeadCacheKey(path: Engine.keysURL.path, size: size, mtime: mtime)
    }

    nonisolated private static func cachedMeta(file: NupHeadCacheKey, keys: NupHeadCacheKey, keysLoaded: () -> Bool) -> PackageMeta? {
        let key = MetaCacheKey(file: file, keys: keys)
        metaLock.lock()
        if let hit = metaCache[key] {
            metaLock.unlock()
            return hit
        }
        metaLock.unlock()
        // keys that would not load are not a verdict on the file: nothing is cached, it is read again at the next refresh
        guard keysLoaded() else { return nil }
        let meta = Engine.readContentMetas(path: file.path).flatMap(PackageMetaLogic.primary)
        metaLock.lock()
        if metaCache.count > 256 { metaCache.removeAll(keepingCapacity: true) }
        metaCache[key] = .some(meta)
        metaLock.unlock()
        return meta
    }

    nonisolated private static func cachedFileId(file: NupHeadCacheKey, keys: NupHeadCacheKey?) -> String? {
        let key = FileIdCacheKey(file: file, keys: keys)
        metaLock.lock()
        if let hit = fileIdCache[key] {
            metaLock.unlock()
            return hit
        }
        metaLock.unlock()
        let id = Engine.fileTitleId(path: file.path)
        metaLock.lock()
        if fileIdCache.count > 256 { fileIdCache.removeAll(keepingCapacity: true) }
        fileIdCache[key] = .some(id)
        metaLock.unlock()
        return id
    }

    private struct DumpCacheKey: Hashable {
        let path: String
        /// `dumpStamp`: the modification dates of the folders whose content changes the title id or the size
        let stamp: String
    }

    /// The mtimes of a dump's root and of the folders a dump is made of (`base/`, `updates/` and each `updates/<v>/`, `dlc/` and each
    /// `dlc/<n>/`, `game_switch1/2/`, `exefs/`, `romfs/`): an update or a DLC added or removed inside changes one of them, not the
    /// root's.  Nil when the root's date cannot be read: nothing is cached then (no key of `0`).
    nonisolated static func dumpStamp(_ url: URL) -> String? {
        func mtime(_ u: URL) -> TimeInterval? {
            (try? u.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate?.timeIntervalSince1970
        }
        guard let root = mtime(url) else { return nil }
        var parts = ["\(root)"]
        let fm = FileManager.default
        for sub in ["base", "updates", "dlc", "game_switch1", "game_switch2", "exefs", "romfs"] {
            let d = url.appendingPathComponent(sub, isDirectory: true)
            guard let m = mtime(d) else { continue }
            parts.append("\(sub)=\(m)")
            guard sub == "updates" || sub == "dlc" else { continue }
            let kids = ((try? fm.contentsOfDirectory(at: d, includingPropertiesForKeys: [.contentModificationDateKey], options: [.skipsHiddenFiles])) ?? [])
                .sorted { $0.lastPathComponent < $1.lastPathComponent }
            for k in kids { parts.append("\(sub)/\(k.lastPathComponent)=\(mtime(k) ?? 0)") }
        }
        return parts.joined(separator: "|")
    }
    private nonisolated static let dumpLock = NSLock()
    private nonisolated(unsafe) static var dumpCache: [DumpCacheKey: (titleId: String?, size: Int64)] = [:]

    /// A dump folder's library entry (kind `DUMP`), or nil when the folder is not a dump. Its title id
    /// (`ibuilder_dump_inspect`) and size are read once per (path, mtime): a scan never walks it again.
    /// A folder the library lists as a DUMP import: a dump layout (`DumpFolderLogic.isDumpFolder`) that, in `games/`, carries no
    /// built game's identity (`name.txt` / `game.tsv`).  `scanGamesOffMain` skips exactly these, `Storage.detailedBreakdown` counts
    /// them as games and not as builds.
    nonisolated static func isDumpImport(_ url: URL, gamesDir: URL) -> Bool {
        if url.deletingLastPathComponent().standardizedFileURL.path == gamesDir.standardizedFileURL.path {
            let fm = FileManager.default
            if fm.fileExists(atPath: url.appendingPathComponent("name.txt").path)
                || fm.fileExists(atPath: url.appendingPathComponent("game.tsv").path) { return false }
        }
        return DumpFolderLogic.isDumpFolder(url)
    }

    nonisolated private static func dumpEntry(_ url: URL) -> ImportEntry? {
        guard isDumpImport(url, gamesDir: Engine.gamesDir) else { return nil }
        let key = dumpStamp(url).map { DumpCacheKey(path: url.path, stamp: $0) }
        dumpLock.lock()
        var hit = key.flatMap { dumpCache[$0] }
        dumpLock.unlock()
        if hit == nil {
            let tid = Engine.inspectDump(path: url.path)?.titleId ?? FolderScan.titleId(in: url.lastPathComponent)
            let read = (titleId: tid.flatMap { $0.isEmpty ? nil : $0.uppercased() }, size: Storage.size(of: url))
            if let key {
                dumpLock.lock()
                if dumpCache.count > 64 { dumpCache.removeAll(keepingCapacity: true) }
                dumpCache[key] = read
                dumpLock.unlock()
            }
            hit = read
        }
        return ImportEntry(
            id: url.path,
            name: url.lastPathComponent,
            size: hit?.size ?? 0,
            kind: "DUMP",
            titleId: hit?.titleId,
            icon: nil,
            meta: nil)
    }

    nonisolated private static func isDirectory(_ url: URL) -> Bool {
        (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
    }

    // MARK: - Per-game flags

    func setFlag(game: GameEntry, toggle: Engine.Toggle, on: Bool) {
        var word = game.flags
        if on { word |= toggle.bit } else { word &= ~toggle.bit }
        guard Engine.setFlags(titleId: game.id, word: word) == 0 else {
            note("hyperflags.tsv : \(Engine.lastError())")
            return
        }
        if let i = games.firstIndex(where: { $0.id == game.id }) { games[i].flags = word }
    }

    /// Reads one game's flag word again (`Engine.flags`) after something wrote it behind this store (the Médecin automatique's test boots go
    /// through `Engine.setFlags`, the same writer as `setFlag`): « Jouer » boots with `GameEntry.flags`.
    func reloadFlags(of id: String) {
        guard let i = games.firstIndex(where: { $0.id.caseInsensitiveCompare(id) == .orderedSame }) else { return }
        let word = Engine.flags(titleId: games[i].id)
        if games[i].flags != word { games[i].flags = word }
    }

    func removeExternal(_ game: ExternalGame) {
        ExternalLibrary.remove(game)
        refresh()
    }

    /// Registers a file chosen in the picker: open-in-place when the picker really gave it in place,
    /// a copy otherwise — the router decides and says which.
    func registerPicked(_ url: URL) {
        let stdPath = url.resolvingSymlinksInPath().standardizedFileURL.path
        let docsPrefix = Engine.documents.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        let inbox = stdPath.contains("/Documents/Inbox/")
        let lowerName = url.lastPathComponent.lowercased()
        let isShaderPack = lowerName.hasSuffix(".shaders.tar") || ShaderPackNames.isUnfinishedPackName(url.lastPathComponent)
        if isShaderPack && (!stdPath.hasPrefix(docsPrefix) || inbox || stdPath.contains("/Documents/tmp/import/")) {
            IncomingFileRouter.shared.handle(url: url, openInPlace: false)
            refresh()
            return
        }
        if stdPath.hasPrefix(docsPrefix) && !inbox {
            // Already an adopted local copy inside Documents (e.g. Documents/games/<file>); do not also bookmark as external.
            refresh()
            return
        }
        IncomingFileRouter.shared.handle(url: url, openInPlace: !inbox)
        refresh()
    }

    func delete(_ entry: ImportEntry) {
        try? fm.removeItem(at: URL(fileURLWithPath: entry.id))
        refresh()
    }

    func note(_ text: String) {
        lastNotes.insert(text, at: 0)
        lastNotes = Array(lastNotes.prefix(20))
    }
}
