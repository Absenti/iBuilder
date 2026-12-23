import SwiftUI
import UIKit

/// What a game is, on screen.  Same six states as the reference app's library
/// (`LibraryActions.For`): only in a source, downloading, building, paused, on the phone but not built,
/// built.
enum ShelfState: Hashable {
    case cloudOnly, downloading, building, paused, notBuilt, built

    var word: String {
        switch self {
        case .cloudOnly: String(localized: "dans le cloud")
        case .downloading: String(localized: "téléchargement")
        case .building: String(localized: "build en cours")
        case .paused: String(localized: "build en pause")
        case .notBuilt: String(localized: "sur l'\(DeviceCompat.deviceWord), pas construit")
        case .built: String(localized: "prêt à jouer")
        }
    }
}

struct ShelfItem: Identifiable, Hashable {
    /// stable across refreshes: the title id when known, else the file, else the remote
    let id: String
    var name: String
    var titleId: String?
    var kind: String
    var size: Int64
    var icon: Data?
    var state: ShelfState
    var whereText: String?
    var progress: Double = 0
    var progressText: String?
    var version: String?
    var downloadState: DownloadState?
    var importEntry: ImportEntry?
    var external: ExternalGame?
    var game: GameEntry?
    var remote: RemoteFile?
    var extras: String?
    var updateAvailable = false
    /// Built by another engine than this app's (`FrameworkCheck`): shown as « à reconstruire », with this reason.
    var staleReason: String?
    /// Why a built game is not rebuilt after an app update (same engine id), for the game sheet.
    var engineNote: String?
    /// Built by an earlier engine, and played with it (« Lancer avec le moteur d'origine »): the note, for the pill and the game sheet.
    var previousEngineNote: String?
    /// …and its library is of another shader chain than this app's: « Réassembler le moteur » would give it a host that refuses its library, so only a rebuild is offered.
    var previousEngineOtherChain = false
    var isCompanion = false

    /// Whether building this game needs `prod.keys`: not for a `.nup` (pack_nup.py's own container) nor an unpacked dump folder (`dump=`, read as plain files).
    var needsProdKeys: Bool { kind != "NUP" && kind != "DUMP" }

    var fileName: String? {
        if let e = importEntry { return URL(fileURLWithPath: e.id).lastPathComponent }
        if let r = remote { return r.name }
        return nil
    }

    var favoriteKey: String {
        (game?.id ?? titleId ?? id).uppercased()
    }

    static func == (a: ShelfItem, b: ShelfItem) -> Bool {
        a.id == b.id
            && a.state == b.state
            && a.progress == b.progress
            && a.name == b.name
            && a.downloadState == b.downloadState
            && a.icon == b.icon
            && a.extras == b.extras
            && a.updateAvailable == b.updateAvailable
            && a.staleReason == b.staleReason
            && a.previousEngineNote == b.previousEngineNote
            && a.previousEngineOtherChain == b.previousEngineOtherChain
            && a.size == b.size
            && a.version == b.version
            && a.isCompanion == b.isCompanion
            && a.game == b.game
    }
    func hash(into h: inout Hasher) { h.combine(id) }
}

// `ContentKind` (base game, update or DLC of a title id or of a file's metas) is in Engine/PackageMetaLogic.swift, in the Swift gate.

@MainActor
final class Shelf: ObservableObject {
    /// the game on screen in the player
    @Published var playing: GameEntry?
    /// the game sheet
    @Published var sheet: ShelfItem?
    /// asks the tab bar to switch (`tab-build`)
    @Published var requestedTab: String?
    private var noticeTask: Task<Void, Never>?
    @Published var notice: String? {
        didSet {
            if notice == nil {
                noticeTask?.cancel()
                noticeTask = nil
            }
        }
    }

    /// What `notice` says about a game of the build queue, while it is that line that shows.
    private var queueNotice: (text: String, file: String, autostart: Bool)?

    /// « … démarre après le build en cours » goes away once it is no longer true: the game started, failed or left the queue, or the queue stopped or went on.
    func refreshQueueNotice(_ queue: BuildQueue) {
        guard let said = queueNotice else { return }
        let queued = queue.items.contains { $0.state == .queued && ChainRunner.sameContainer($0.name, said.file) }
        guard !BuildQueueEndLogic.noticeHolds(stillQueued: queued, autostartThen: said.autostart, autostartNow: queue.autostart) else { return }
        if notice == said.text { notice = nil }
        queueNotice = nil
    }

    /// Shows a short-lived confirmation notice that clears itself automatically.
    func flashNotice(_ message: String, duration: TimeInterval = 3.5) {
        noticeTask?.cancel()
        notice = message
        let delayNs = UInt64(max(0.1, duration) * 1_000_000_000)
        noticeTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: delayNs)
            guard !Task.isCancelled, let self, self.notice == message else { return }
            self.notice = nil
        }
    }
    @Published var confirmDelete: ShelfItem?
    @Published var pickingCover: ShelfItem?
    @Published var pickingUpdate: ShelfItem?
    @Published var pickingDLC: ShelfItem?
    @Published var heatAsk: ShelfItem?
    /// « Jouer » on a game whose shaders were never prepared: the question (`PrepareAsk` in RootView), answered by `answerPrepareAsk`
    @Published var prepareAsk: GameEntry?
    /// the games the player chose to play anyway during this session: not asked again until the app restarts
    private var playAnyway = Set<String>()
    /// Export en IPA (docs/EXPORT-LIVECONTAINER.md): the built game whose export sheet is open
    @Published var exporting: GameEntry?
    /// a Réglages sub-page to open ("sources", "cles"), asked from another tab
    @Published var settingsPage: String?
    /// the name of the game whose slot is being swapped in before it plays (« Préparation du jeu… »), nil otherwise
    @Published var preparing: String?
    /// bumped whenever UI preferences affecting sorting/badges (e.g. favorites) change
    @Published var prefsVersion: Int = 0
    /// bumped when the background disk snapshot for `items(...)` finishes refreshing
    @Published private var diskGen: Int = 0

    private struct PrevEngineEntry: Equatable {
        var bootable: Bool
        var chain: String
        var reason: String
    }

    private struct DiskSnapshot: Equatable {
        var sourceByGameId: [String: String] = [:]
        var dlcFileNamesByTid: [String: [String]] = [:]
        var dlcListExistsByTid: Set<String> = []
        var fw: FrameworkCheck.Facts = FrameworkCheck.Facts(state: .none)
        var prevEngineByGameId: [String: PrevEngineEntry] = [:]
        var updateAvailableByGameId: Set<String> = []

        static func == (lhs: DiskSnapshot, rhs: DiskSnapshot) -> Bool {
            lhs.sourceByGameId == rhs.sourceByGameId
                && lhs.dlcFileNamesByTid == rhs.dlcFileNamesByTid
                && lhs.dlcListExistsByTid == rhs.dlcListExistsByTid
                && lhs.fw.state == rhs.fw.state
                && lhs.fw.staleReason == rhs.fw.staleReason
                && lhs.prevEngineByGameId == rhs.prevEngineByGameId
                && lhs.updateAvailableByGameId == rhs.updateAvailableByGameId
        }
    }

    private struct ItemsCacheKey: Equatable {
        var games: [String]
        var imports: [String]
        var externals: [String]
        var remotes: [String]
        var downloads: [String]
        var pausedDownloads: [String]
        var chainCurrent: String?
        var chainRunning: Bool
        var chainBuilding: Bool
        var chainLastRunGameID: String?
        var chainFractionMilli: Int
        var chainPaused: String?
        var hidden: Set<String>
        var prefsVersion: Int
        var diskGen: Int
        var remoteCoversRevision: Int
    }

    private static let minDiskPollSeconds: TimeInterval = 10
    private static let maxDiskPollSeconds: TimeInterval = 60

    private var diskSnapshot: DiskSnapshot?
    private var diskKey = ""
    private var diskRefreshedAt: Date = .distantPast
    private var diskRefreshInFlight = false
    private var diskPollTask: Task<Void, Never>?
    private var diskPollInterval: TimeInterval = Shelf.minDiskPollSeconds
    /// a build was running at the last `items(...)`: the framework in Documents is being made, its stamp says nothing of the game listed as active
    private var buildSeen = false
    private var lastDiskInputs: (key: String, games: [GameEntry], imports: [ImportEntry], externals: [ExternalGame])?
    nonisolated(unsafe) private var lifecycleObservers: [NSObjectProtocol] = []
    private var cachedItemsKey: ItemsCacheKey?
    private var cachedItems: [ShelfItem] = []

    init() {
        let nc = NotificationCenter.default
        lifecycleObservers.append(nc.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.diskPollTask?.cancel()
                self?.diskPollTask = nil
            }
        })
        lifecycleObservers.append(nc.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.diskPollInterval = Self.minDiskPollSeconds
                if self.playing == nil, let inputs = self.lastDiskInputs {
                    self.scheduleDiskRefresh(key: inputs.key, games: inputs.games, imports: inputs.imports, externals: inputs.externals)
                }
            }
        })
    }

    deinit {
        lifecycleObservers.forEach { NotificationCenter.default.removeObserver($0) }
    }
    /// Dynamic ambient glow hue matching the currently focused game in Library Cover Flow. Kept in `FocusGlow`, NOT published here: it changes
    /// for every cover slid past the centre, and a change of the shelf re-renders every view observing it (the whole Library recomputed its items).
    var focusedGlow: Color {
        get { FocusGlow.shared.color }
        set { if FocusGlow.shared.color != newValue { FocusGlow.shared.color = newValue } }
    }
    /// Requests a specific sub-tab inside `BuildView` ("builds" or "transfers")
    @Published var requestedBuildTab: String?

    func toggleFavorite(_ item: ShelfItem) {
        let fav = UIPrefs.toggleFavorite(item.favoriteKey)
        prefsVersion &+= 1
        flashNotice(fav ? String(localized: "Épinglé aux favoris.") : String(localized: "Retiré des favoris."))
    }

    // MARK: The list

    /// « Name [0100ABCDEF012000][v0] » -> « Name »
    static func clean(_ n: String) -> String {
        GameTitleFormatter.cleanTitle(n)
    }

    /// The library's three groups, in every sort: the games ready to play, then the ones to build (in the folder, being built or paused), then the ones still to download.
    static func availabilityTier(_ s: ShelfState) -> Int {
        switch s {
        case .built: return 0
        case .building, .paused, .notBuilt: return 1
        case .downloading, .cloudOnly: return 2
        }
    }

    static func sort(_ items: [ShelfItem], by mode: LibrarySort) -> [ShelfItem] {
        let favs = UIPrefs.favorites
        let lastPlayed: [String: Double] = (mode == .recent) ? UIPrefs.lastPlayedSnapshot() : [:]
        return items.sorted { a, b in
            // playable first, then to build, then to download (asked for on 2026-12-07); favourites, then the chosen sort, order each group
            let ga = availabilityTier(a.state), gb = availabilityTier(b.state)
            if ga != gb { return ga < gb }
            let fa = favs.contains(a.favoriteKey.trimmingCharacters(in: .whitespacesAndNewlines).uppercased())
            let fb = favs.contains(b.favoriteKey.trimmingCharacters(in: .whitespacesAndNewlines).uppercased())
            if fa != fb { return fa }
            switch mode {
            case .recent:
                let ka = (a.game?.id ?? a.titleId)?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() ?? ""
                let kb = (b.game?.id ?? b.titleId)?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() ?? ""
                let ta = ka.isEmpty ? 0 : (lastPlayed[ka] ?? 0)
                let tb = kb.isEmpty ? 0 : (lastPlayed[kb] ?? 0)
                if ta != tb { return ta > tb }
                return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
            case .name:
                return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
            case .size:
                if a.size != b.size { return a.size > b.size }
                return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
            case .ready:
                func rank(_ s: ShelfState) -> Int {
                    switch s {
                    case .built: return 0
                    case .building: return 1
                    case .paused: return 2
                    case .notBuilt: return 3
                    case .downloading: return 4
                    case .cloudOnly: return 5
                    }
                }
                let ra = rank(a.state), rb = rank(b.state)
                if ra != rb { return ra < rb }
                return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
            }
        }
    }

    static func tid(of entry: ImportEntry) -> String? {
        entry.titleId ?? FolderScan.titleId(in: URL(fileURLWithPath: entry.id).lastPathComponent)
    }

    /// Every title id an import answers to: the one in the file's head (`.nup` NPDM) and the `[ID]` in its file name, upper-cased.
    /// The head's id can differ from the folder's (the build names the folder), so both are tried.
    static func tids(of entry: ImportEntry) -> Set<String> {
        var out = Set<String>()
        if let t = entry.titleId { out.insert(t.uppercased()) }
        if let t = FolderScan.titleId(in: URL(fileURLWithPath: entry.id).lastPathComponent) { out.insert(t.uppercased()) }
        return out
    }

    /// `games/<ID>/source.txt`: the file name the build was made from (written by the build), cached by modification date.
    private static var sourceCache: [String: (Date, String?)] = [:]
    static func sourceName(of gameID: String) -> String? {
        let url = Engine.gameDir(gameID).appendingPathComponent("source.txt")
        let mod = (try? FileManager.default.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date
        guard let mod else { sourceCache[gameID] = nil; return nil }
        if let c = sourceCache[gameID], c.0 == mod { return c.1 }
        let text = (try? String(contentsOf: url, encoding: .utf8))?
            .split(whereSeparator: \.isNewline).first.map { $0.trimmingCharacters(in: .whitespaces) }
        let v = (text?.isEmpty ?? true) ? nil : text
        sourceCache[gameID] = (mod, v)
        return v
    }

    /// How strongly an import belongs to a built game: 2 = its file is the game's `source.txt`, 1 = same title id (either one), 0 = no relation by those two.
    static func tie(_ e: ImportEntry, to g: GameEntry) -> Int {
        let file = URL(fileURLWithPath: e.id).lastPathComponent
        if let src = sourceName(of: g.id), src.caseInsensitiveCompare(file) == .orderedSame { return 2 }
        return tids(of: e).contains(g.id.uppercased()) ? 1 : 0
    }

    /// Base game, update or DLC: what the file's content metas say when they were read (`ImportEntry.meta`), else its title id's numbering.
    static func contentKind(of entry: ImportEntry) -> ContentKind {
        ContentKind.of(meta: entry.meta, titleId: tid(of: entry))
    }

    /// The update file of this game that is on the phone (its meta is a patch of the base, else a `.nsp` whose id is the base's `| 0x800`).
    static func updateFile(for entry: ImportEntry, library: LibraryStore) -> URL? {
        updateFile(forTitleId: tid(of: entry), excludingImportId: entry.id, library: library)
    }

    /// The newest imported update file in `Documents` for `titleId` (used for both imported and in-place external games).
    static func updateFile(forTitleId titleId: String?, excludingImportId: String? = nil, library: LibraryStore) -> URL? {
        guard let base = titleId?.uppercased(), !base.isEmpty else { return nil }
        let matches = library.imports.filter { other in
            if let excl = excludingImportId, other.id == excl { return false }
            switch other.meta?.kind {
            case .application, .patch, .addOn:
                if case .update(let of) = contentKind(of: other) { return of == base }
                return false
            case .other, nil:
                break
            }
            return tids(of: other).contains { tid in
                if case .update(let of) = ContentKind.of(titleId: tid) { return of == base }
                return false
            }
        }
        return newestUpdate(matches).map { URL(fileURLWithPath: $0.id) }
    }

    /// The candidate a build would take for this import: its patch meta's version, else the file name's tag, then date and size.
    static func updateCandidate(_ e: ImportEntry) -> UpdateSelectionLogic.Candidate {
        let url = URL(fileURLWithPath: e.id)
        let vals = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
        let ver: UInt32? = e.meta?.kind == .patch ? e.meta?.version : nil
        return UpdateSelectionLogic.Candidate(path: e.id, name: url.lastPathComponent, metaVersion: ver,
                                              size: vals?.fileSize.map(Int64.init) ?? e.size, modifiedAt: vals?.contentModificationDate)
    }

    /// The newest of several update files of one game (not the largest: a later update can be smaller).
    static func newestUpdate(_ entries: [ImportEntry]) -> ImportEntry? {
        guard entries.count > 1 else { return entries.first }
        let byPath = Dictionary(entries.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        return UpdateSelectionLogic.selectNewest(entries.map(updateCandidate)).flatMap { byPath[$0.path] }
    }

    static func tid(of ext: ExternalGame) -> String? {
        ext.titleId ?? FolderScan.titleId(in: ext.name)
    }

    static func externalUpdate(for tid: String?, library: LibraryStore) -> ExternalGame? {
        guard let want = tid?.uppercased(), !want.isEmpty else { return nil }
        let matches = library.externals.filter {
            guard case .update(let of) = ContentKind.of(titleId: Self.tid(of: $0)) else { return false }
            return of == want
        }
        guard matches.count > 1 else { return matches.first }
        let candidates = matches.map {
            UpdateSelectionLogic.Candidate(path: $0.id, name: $0.name, metaVersion: nil, size: $0.size, modifiedAt: $0.added)
        }
        let pick = UpdateSelectionLogic.selectNewest(candidates)?.path
        return matches.first { $0.id == pick } ?? matches.first
    }

    static func externalDLCs(for tid: String?, library: LibraryStore) -> [ExternalGame] {
        guard let want = tid?.uppercased(), !want.isEmpty else { return [] }
        return library.externals.filter {
            guard case .dlc(let of) = ContentKind.of(titleId: Self.tid(of: $0)) else { return false }
            return of == want
        }
    }

    /// Why the built game `g` would be refused by the boot, or nil: the verdict of its slot, or, for the game in Documents, its framework against this app and, when it is
    /// stale, against its own engine (`FrameworkCheck.previousEngine`, the boot's rule).  The rule `items` applies to every game, for one game (the game sheet).
    static func bootRefusal(of g: GameEntry) -> String? {
        guard g.built else { return nil }
        if g.inSlot { return g.slotStaleReason }
        let fw = FrameworkCheck.current()
        guard fw.state == .stale else { return nil }
        return FrameworkCheck.previousEngine(stampAt: FrameworkCheck.stampURL, titleID: g.id, flags: g.flags).bootable ? nil : fw.staleReason
    }

    /// Refreshes all disk-backed metadata used by `items(...)` (`source.txt`, `dlc.list`, `FrameworkCheck`, `update.used`)
    /// off the main thread so SwiftUI `body` renders never perform filesystem I/O.
    private func scheduleDiskRefresh(key: String, games: [GameEntry], imports: [ImportEntry], externals: [ExternalGame]) {
        if key != diskKey {
            diskPollInterval = Self.minDiskPollSeconds
        }
        lastDiskInputs = (key, games, imports, externals)
        guard !diskRefreshInFlight else { return }
        diskRefreshInFlight = true
        let gameSpecs = games.map { ($0.id, $0.built, $0.inSlot, $0.flags) }
        let importSpecs = imports.map { ($0.id, $0.titleId, $0.meta, $0.size) }
        let externalTids = externals.compactMap { Self.tid(of: $0)?.uppercased() }
        let building = buildSeen
        Task.detached(priority: .utility) { [weak self] in
            var snap = DiskSnapshot()
            let fm = FileManager.default
            for (gid, _, _, _) in gameSpecs {
                let url = Engine.gameDir(gid).appendingPathComponent("source.txt")
                if let text = try? String(contentsOf: url, encoding: .utf8),
                   let first = text.split(whereSeparator: \.isNewline).first {
                    let trimmed = first.trimmingCharacters(in: .whitespaces)
                    if !trimmed.isEmpty { snap.sourceByGameId[gid] = trimmed }
                }
            }
            let dlcListing = DLCStore.listing()
            var tidsToCheck = Set(gameSpecs.map { $0.0.uppercased() })
            for tid in externalTids where !tid.isEmpty { tidsToCheck.insert(tid) }
            var updatesByBase: [String: [ImportEntry]] = [:]
            for (iid, titleId, meta, size) in importSpecs {
                let fname = URL(fileURLWithPath: iid).lastPathComponent
                let tid = (titleId ?? FolderScan.titleId(in: fname))?.uppercased()
                if let tid, !tid.isEmpty { tidsToCheck.insert(tid) }
                let kind = ContentKind.of(meta: meta, titleId: tid)
                if case .update(let of) = kind {
                    updatesByBase[of, default: []].append(ImportEntry(id: iid, name: fname, size: size, kind: "", titleId: titleId, meta: meta))
                }
            }
            for tid in tidsToCheck {
                if DLCStore.listExists(tid) { snap.dlcListExistsByTid.insert(tid) }
                let stored = DLCStore.files(tid, listing: dlcListing)
                if !stored.isEmpty {
                    snap.dlcFileNamesByTid[tid] = stored.map(\.lastPathComponent)
                }
            }
            let fw = building ? FrameworkCheck.Facts(state: .none) : FrameworkCheck.current()
            snap.fw = fw
            if fw.state == .stale {
                for (gid, built, inSlot, flags) in gameSpecs where built && !inSlot {
                    let prev = FrameworkCheck.previousEngine(stampAt: FrameworkCheck.stampURL, titleID: gid, flags: flags)
                    snap.prevEngineByGameId[gid] = PrevEngineEntry(bootable: prev.bootable, chain: prev.chain, reason: prev.reason)
                }
            }
            for (gid, built, _, _) in gameSpecs where built {
                // a dump / .nup build carries its own versions (R10-17): an update file beside it is not « Mise à jour disponible »
                guard UpdateSelectionLogic.BuiltUpdateStamp.takesSeparateUpdate(source: snap.sourceByGameId[gid]) else { continue }
                if let upds = updatesByBase[gid.uppercased()], !upds.isEmpty {
                    let candidates = upds.map { e -> UpdateSelectionLogic.Candidate in
                        let u = URL(fileURLWithPath: e.id)
                        let vals = try? u.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
                        let ver: UInt32? = e.meta?.kind == .patch ? e.meta?.version : nil
                        return UpdateSelectionLogic.Candidate(
                            path: e.id, name: u.lastPathComponent, metaVersion: ver,
                            size: vals?.fileSize.map(Int64.init) ?? e.size, modifiedAt: vals?.contentModificationDate
                        )
                    }
                    if let best = UpdateSelectionLogic.selectNewest(candidates),
                       UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: Engine.gameDir(gid), currentUpdate: best) {
                        snap.updateAvailableByGameId.insert(gid)
                    }
                }
            }
            _ = fm
            await MainActor.run {
                guard let self else { return }
                self.diskRefreshInFlight = false
                let changed = self.diskSnapshot != snap
                self.diskSnapshot = snap
                self.diskKey = key
                self.diskRefreshedAt = Date()
                if changed {
                    self.diskGen &+= 1
                    self.diskPollInterval = Self.minDiskPollSeconds
                } else {
                    self.diskPollInterval = min(Self.maxDiskPollSeconds, self.diskPollInterval * 2)
                }
                if let pending = self.lastDiskInputs, pending.key != key {
                    self.scheduleDiskRefresh(key: pending.key, games: pending.games, imports: pending.imports, externals: pending.externals)
                } else {
                    self.scheduleNextDiskPoll()
                }
            }
        }
    }

    private func scheduleNextDiskPoll() {
        diskPollTask?.cancel()
        diskPollTask = nil
        guard playing == nil, UIApplication.shared.applicationState != .background else { return }
        let waitNs = UInt64(diskPollInterval * 1_000_000_000)
        diskPollTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: waitNs)
            guard !Task.isCancelled, let self else { return }
            guard self.playing == nil, UIApplication.shared.applicationState != .background,
                  let inputs = self.lastDiskInputs else { return }
            self.scheduleDiskRefresh(key: inputs.key, games: inputs.games, imports: inputs.imports, externals: inputs.externals)
        }
    }

    func items(library: LibraryStore, sources: SourceStore, chain: ChainRunner, queue: BuildQueue) -> [ShelfItem] {
        let hidden = UIPrefs.hidden
        let gamesKey = library.games.map { "\($0.id)|\($0.built)|\($0.name)|\($0.flags)|\($0.inSlot)|\($0.slotStaleReason ?? "")|\($0.icon?.count ?? 0)" }
        let importsKey = library.imports.map { "\($0.id)|\($0.size)|\($0.titleId ?? "")|\($0.icon?.count ?? 0)" }
        let externalsKey = library.externals.map { "\($0.id)|\($0.size)|\($0.titleId ?? "")" }
        let dKey = "\(gamesKey.joined(separator: ";"))#\(importsKey.joined(separator: ";"))#\(externalsKey.joined(separator: ";"))#\(chain.buildRunning)#\(prefsVersion)"
        buildSeen = chain.buildRunning
        if diskSnapshot == nil || diskKey != dKey || Date().timeIntervalSince(diskRefreshedAt) > diskPollInterval {
            scheduleDiskRefresh(key: dKey, games: library.games, imports: library.imports, externals: library.externals)
        }
        let cacheKey = ItemsCacheKey(
            games: gamesKey,
            imports: importsKey,
            externals: externalsKey,
            remotes: sources.files.map { "\($0.id)|\($0.size)|\($0.titleId ?? "")" },
            downloads: sources.downloads.map { "\($0.key)|\($0.value.done)|\($0.value.total)|\(Int($0.value.rate))" }.sorted(),
            pausedDownloads: sources.pausedDownloads.map { "\($0.key)|\($0.value.done)|\($0.value.total)" }.sorted(),
            chainCurrent: chain.currentContainer,
            chainRunning: chain.running,
            chainBuilding: chain.buildRunning,
            chainLastRunGameID: chain.lastRunGameID,
            chainFractionMilli: Int((chain.stageFraction * 1000).rounded()),
            chainPaused: chain.pausedContainer,
            hidden: hidden,
            prefsVersion: prefsVersion,
            diskGen: diskGen,
            remoteCoversRevision: RemoteCovers.shared.revision
        )
        if cachedItemsKey == cacheKey {
            return cachedItems
        }
        let disk = diskSnapshot ?? DiskSnapshot()
        var out: [ShelfItem] = []
        var usedImports = Set<String>()
        var updates: [String: [ImportEntry]] = [:]   // base id -> update files
        var dlcs: [String: Int] = [:]
        var baseImports: [ImportEntry] = []
        // Use the background-refreshed `source.txt` map so `body` never performs filesystem I/O.
        let sourceByGameId = disk.sourceByGameId
        var tidsByImportId: [String: Set<String>] = [:]
        var kindByImportId: [String: ContentKind] = [:]
        var fileByImportId: [String: String] = [:]
        tidsByImportId.reserveCapacity(library.imports.count)
        kindByImportId.reserveCapacity(library.imports.count)
        fileByImportId.reserveCapacity(library.imports.count)
        for e in library.imports {
            let fname = URL(fileURLWithPath: e.id).lastPathComponent
            fileByImportId[e.id] = fname
            let nameTid = FolderScan.titleId(in: fname)?.uppercased()
            var set = Set<String>()
            if let t = e.titleId { set.insert(t.uppercased()) }
            if let t = nameTid { set.insert(t) }
            tidsByImportId[e.id] = set
            let isContainerBase = (e.kind == "NUP" || e.kind == "DUMP")
            kindByImportId[e.id] = isContainerBase ? .base : ContentKind.of(meta: e.meta, titleId: e.titleId ?? nameTid)
        }
        func fastTie(_ e: ImportEntry, to g: GameEntry) -> Int {
            let file = fileByImportId[e.id] ?? URL(fileURLWithPath: e.id).lastPathComponent
            if let src = sourceByGameId[g.id], src.caseInsensitiveCompare(file) == .orderedSame { return 2 }
            return (tidsByImportId[e.id]?.contains(g.id.uppercased()) ?? false) ? 1 : 0
        }
        for e in library.imports {
            // a file that is a built game's own source (by source.txt or by id) is that game, whatever kind its head's id reads as; an update / DLC whose
            // name carries the game's id is not (`PackageMetaLogic.isBuiltGameFile`)
            let kind = kindByImportId[e.id] ?? .base
            if library.games.contains(where: {
                PackageMetaLogic.isBuiltGameFile(tie: fastTie(e, to: $0), metaKind: e.meta?.kind, kind: kind, headTitleId: e.titleId, gameId: $0.id)
            }) { baseImports.append(e); continue }
            switch kind {
            case .update(let of): updates[of, default: []].append(e); usedImports.insert(e.id)
            case .dlc(let of): dlcs[of, default: 0] += 1; usedImports.insert(e.id)
            case .base: baseImports.append(e)
            }
        }
        var externalUpdates: [String: [ExternalGame]] = [:]
        var externalDLCs: [String: [ExternalGame]] = [:]
        var baseExternals: [ExternalGame] = []
        for ext in library.externals {
            let extKind: ContentKind = (ext.kind == "NUP" || ext.kind == "DUMP") ? .base : ContentKind.of(titleId: Self.tid(of: ext))
            switch extKind {
            case .update(let of): externalUpdates[of, default: []].append(ext)
            case .dlc(let of): externalDLCs[of, default: []].append(ext)
            case .base: baseExternals.append(ext)
            }
        }
        func extras(_ id: String?) -> String? {
            guard let id = id?.uppercased(), !id.isEmpty else { return nil }
            var parts: [String] = []
            if updates[id] != nil || externalUpdates[id] != nil { parts.append(String(localized: "mise à jour")) }
            let storedDLCNames = disk.dlcFileNamesByTid[id] ?? []
            let extDLCPaths = externalDLCs[id]?.map(\.name) ?? []
            let dlcCount = Set(storedDLCNames + extDLCPaths).count
            let totalDLC = (dlcCount > 0 || disk.dlcListExistsByTid.contains(id)) ? dlcCount : (dlcs[id] ?? 0)
            if totalDLC > 0 { parts.append("\(totalDLC) DLC") }
            return parts.isEmpty ? nil : parts.joined(separator: " · ")
        }
        /// the import of a built game: its source.txt first, then the same title id, then the same name (only when title id is unknown)
        func importFor(_ g: GameEntry) -> ImportEntry? {
            for want in [2, 1] {
                if let e = baseImports.first(where: { fastTie($0, to: g) == want }) { return e }
            }
            return baseImports.first { Self.tid(of: $0) == nil && $0.name.caseInsensitiveCompare(g.name) == .orderedSame }
        }
        func fileOf(_ e: ImportEntry) -> String { fileByImportId[e.id] ?? URL(fileURLWithPath: e.id).lastPathComponent }
        /// a built game opened in place (no import): its bookmark, by title id, then by name (only when title id is unknown). Without it the built game had no container: « Build » after an
        /// engine update did nothing, « Reconstruire » was greyed out (the bookmark's own row is left out, its title id being a built game's)
        func externalFor(_ g: GameEntry) -> ExternalGame? {
            if let e = baseExternals.first(where: { Self.tid(of: $0)?.caseInsensitiveCompare(g.id) == .orderedSame }) { return e }
            return baseExternals.first {
                Self.tid(of: $0) == nil
                    && (Self.clean($0.name).caseInsensitiveCompare(g.name) == .orderedSame || $0.name.caseInsensitiveCompare(g.name) == .orderedSame)
            }
        }
        /// a built game whose local file was removed, when a base copy still sits on a NAS source:
        /// attached to the built item so the game sheet can offer « Télécharger depuis la NAS » instead of only a greyed « Reconstruire »
        var baseRemotesByTid: [String: [RemoteFile]] = [:]
        var untitledBaseRemotes: [RemoteFile] = []
        for r in sources.files {
            let rTid = (r.titleId ?? FolderScan.titleId(in: r.name))?.uppercased()
            if case .base = ContentKind.of(titleId: rTid) {
                if let rTid {
                    baseRemotesByTid[rTid, default: []].append(r)
                } else {
                    untitledBaseRemotes.append(r)
                }
            }
        }
        func remoteFor(_ g: GameEntry) -> RemoteFile? {
            let gid = g.id.uppercased()
            if let list = baseRemotesByTid[gid], !list.isEmpty {
                let candidates = list.map { RemoteBaseShelfLogic.RemoteBase(id: $0.id, name: $0.name, titleId: gid, isDownloading: false) }
                if let picked = RemoteBaseShelfLogic.preferredFallback(candidates: candidates, builtSourceName: sourceByGameId[g.id]),
                   let match = list.first(where: { $0.id == picked }) {
                    return match
                }
                return list.first
            }
            // by name only for a file whose title ID is unknown: one with another ID is another game (another region's release), not this one
            return untitledBaseRemotes.first {
                Self.clean($0.display).caseInsensitiveCompare(g.name) == .orderedSame
                    || Self.clean($0.name).caseInsensitiveCompare(g.name) == .orderedSame
            }
        }

        func matchesRunningBuild(container: String?, titleId: String?) -> Bool {
            if let container, let cur = chain.currentContainer, ChainRunner.sameContainer(cur, container) {
                return true
            }
            if chain.buildRunning, let runTid = chain.lastRunGameID, !runTid.isEmpty,
               let tid = titleId?.uppercased(), !tid.isEmpty, runTid == tid {
                return true
            }
            return false
        }
        // built games
        let fw = disk.fw
        for g in library.games {
            let entry = importFor(g)
            if let entry { usedImports.insert(entry.id) }
            // a built game with no name.txt is called by its id: the file it was built from has the real name
            let shownName = (entry != nil && g.name.caseInsensitiveCompare(g.id) == .orderedSame) ? Self.clean(entry!.name) : g.name
            // the same name goes with the game itself: the player, the sheet and the export title it from `GameEntry.name`
            var g = g
            g.name = shownName
            // an app update that changed the engine makes the framework on disk stale: the boot refuses it, so the shelf
            // offers the build instead of « Jouer »; one that did not change it keeps the game playable, no rebuild
            // the active game answers to the framework in Documents; a game kept in its slot, to the stamp of its slot
            // « Lancer avec le moteur d'origine »: a game built by an earlier engine that can boot with it stays « Jouer » (the boot applies the same rule)
            var previousNote = g.inSlot ? g.slotPreviousEngineNote : nil
            var previousOtherChain = g.inSlot && g.slotPreviousEngineOtherChain
            // While a build is running, `chain start` deletes Documents/gameapp.framework before LibraryStore refreshes `inSlot`:
            // do not judge a previously active game stale from the in-flight Documents stamp.
            var activeStale = !chain.buildRunning && fw.state == .stale
            var activeRefusal: String?
            if g.built, !g.inSlot, activeStale, let prev = disk.prevEngineByGameId[g.id] {
                if prev.bootable {
                    activeStale = false
                    previousNote = fw.previousEngineNote
                    previousOtherChain = !prev.chain.isEmpty && prev.chain != FrameworkCheck.appShaderChain
                } else {
                    activeRefusal = BuiltStateLogic.line(id: g.id, verdict: "à reconstruire",
                                                         reason: "le framework de Documents est d'un autre moteur (\(fw.staleReason)) et son moteur d'origine refuse : \(prev.reason)")
                }
            }
            // the active game's verdict, once per change (a slot's is written by `LibraryStore.scanGamesOffMain`)
            if LibraryStore.builtStateMemo.changed("active:" + g.id, activeRefusal), let activeRefusal { RunJournal.app(activeRefusal) }
            let stale = g.built && (g.inSlot ? g.slotStaleReason != nil : activeStale)
            let rawSourceName = entry.map { URL(fileURLWithPath: $0.id).lastPathComponent } ?? g.name
            let resolvedIcon = g.icon ?? entry.flatMap { RemoteCovers.shared.icon(forFileName: fileOf($0), titleId: g.id, remotes: sources.files) }
            var item = ShelfItem(id: "g:" + g.id, name: shownName, titleId: g.id, kind: entry?.kind ?? "", size: entry?.size ?? 0,
                                 icon: resolvedIcon, state: g.built && !stale ? .built : .notBuilt,
                                 version: GameTitleFormatter.extractVersion(rawSourceName),
                                 importEntry: entry, game: g, extras: extras(g.id))
            item.staleReason = stale ? (g.inSlot ? g.slotStaleReason : fw.staleReason) : nil
            item.engineNote = g.built && !g.inSlot && fw.state == .fresh ? fw.freshNote : nil
            item.previousEngineNote = g.built && !stale ? previousNote : nil
            item.previousEngineOtherChain = item.previousEngineNote != nil && previousOtherChain
            if let entry, matchesRunningBuild(container: fileOf(entry), titleId: g.id) {
                if chain.buildRunning { item.state = .building; item.progress = chain.stageFraction }
                else if let cur = chain.currentContainer, ChainRunner.sameContainer(chain.pausedContainer, cur) { item.state = .paused }
            }
            if entry == nil, let ext = externalFor(g) {
                item.external = ext
                if item.kind.isEmpty { item.kind = ext.kind }
                if item.size == 0 { item.size = ext.size }
                let extFile = ext.containerName
                if matchesRunningBuild(container: extFile, titleId: g.id) {
                    if chain.buildRunning { item.state = .building; item.progress = chain.stageFraction }
                    else if ChainRunner.sameContainer(chain.pausedContainer, extFile) { item.state = .paused }
                }
            }
            if entry == nil, item.external == nil, matchesRunningBuild(container: nil, titleId: g.id), chain.buildRunning {
                item.state = .building
                item.progress = chain.stageFraction
            }
            if entry == nil, item.external == nil, let rem = remoteFor(g) {
                item.remote = rem
                if item.kind.isEmpty { item.kind = (rem.name as NSString).pathExtension.uppercased() }
                if item.size == 0 { item.size = rem.size }
                if let st = sources.downloads[rem.id] {
                    item.downloadState = st
                }
            }
            if (entry != nil || item.external != nil), g.built, disk.updateAvailableByGameId.contains(g.id) { item.updateAvailable = true }
            _ = entry
            out.append(item)
        }
        // files not built yet
        for e in baseImports where !usedImports.contains(e.id) {
            let tid = Self.tid(of: e)
            let resolvedIcon = e.icon ?? RemoteCovers.shared.icon(forFileName: fileOf(e), titleId: tid, remotes: sources.files)
            var item = ShelfItem(id: "f:" + e.id, name: Self.clean(e.name), titleId: tid, kind: e.kind, size: e.size, icon: resolvedIcon,
                                 state: .notBuilt,
                                 // the name's « v1.2.0 », else what the file's meta says it is (« Jeu de base », « Mise à jour v3 », « DLC »)
                                 version: GameTitleFormatter.extractVersion(fileOf(e)) ?? e.meta.flatMap(PackageMetaLogic.label),
                                 importEntry: e, extras: extras(tid))
            if matchesRunningBuild(container: fileOf(e), titleId: tid) {
                if chain.buildRunning { item.state = .building; item.progress = chain.stageFraction }
                else if let cur = chain.currentContainer, ChainRunner.sameContainer(chain.pausedContainer, cur) { item.state = .paused }
            }
            out.append(item)
        }
        let localFiles = Set(library.imports.map { fileOf($0).lowercased() })
        let existingTids = Set(out.compactMap { $0.titleId?.uppercased() })
        for ext in baseExternals {
            let extTid = Self.tid(of: ext)
            if let tid = extTid?.uppercased(), !tid.isEmpty, existingTids.contains(tid) { continue }
            let extFile = ext.containerName.lowercased()
            if localFiles.contains(extFile) { continue }
            let key = "x:" + ext.id
            let resolvedIcon = RemoteCovers.shared.icon(forFileName: ext.containerName, titleId: extTid, remotes: sources.files)
            var item = ShelfItem(id: key, name: Self.clean(ext.name), titleId: extTid, kind: ext.kind, size: ext.size, icon: resolvedIcon,
                                 state: .notBuilt, version: GameTitleFormatter.extractVersion(ext.name),
                                 external: ext, extras: extras(extTid))
            let extContainer = ext.containerName
            let cur = chain.currentContainer
            if matchesRunningBuild(container: extContainer, titleId: extTid) {
                if chain.buildRunning { item.state = .building; item.progress = chain.stageFraction }
                else if ChainRunner.sameContainer(chain.pausedContainer, cur) { item.state = .paused }
            }
            out.append(item)
        }
        // only in a source
        let localNames = Set(library.imports.map { fileOf($0).lowercased() })
        let localGames: [RemoteBaseShelfLogic.LocalGame] = out.compactMap { item in
            guard let tid = item.titleId?.uppercased(), !tid.isEmpty else { return nil }
            let src = item.importEntry.map(fileOf)
                ?? item.game.flatMap { sourceByGameId[$0.id] }
                ?? item.external.map { $0.containerName }
            return RemoteBaseShelfLogic.LocalGame(titleId: tid, sourceName: src, version: item.version)
        }
        var remoteBases: [RemoteBaseShelfLogic.RemoteBase] = []
        var distinctRemoteNamesByTid: [String: Set<String>] = [:]
        for r in sources.files {
            let rTid = (r.titleId ?? FolderScan.titleId(in: r.name))?.uppercased()
            if case .base = ContentKind.of(titleId: rTid) {
                remoteBases.append(.init(id: r.id, name: r.name, titleId: rTid, isDownloading: sources.downloads[r.id] != nil))
                if let rTid, !rTid.isEmpty {
                    distinctRemoteNamesByTid[rTid, default: []].insert(r.name.lowercased())
                }
            }
        }
        let visibleRemoteBaseIds = RemoteBaseShelfLogic.visibleRemoteBaseIds(
            remotes: remoteBases,
            localNames: localNames,
            localGames: localGames
        )
        // every update / DLC of a source by the base game it belongs to, built once (`FolderScan.companionFiles` per file walked every file
        // for each one: quadratic, at every render of the Library)
        var companionsByBase: [String: [RemoteFile]] = [:]
        for f in sources.files {
            switch ContentKind.of(titleId: f.titleId ?? FolderScan.titleId(in: f.name)) {
            case .update(let of), .dlc(let of): companionsByBase[f.sourceId + "|" + of, default: []].append(f)
            case .base: break
            }
        }
        for r in sources.files {
            let state = sources.downloads[r.id]
            let rTid = (r.titleId ?? FolderScan.titleId(in: r.name))?.uppercased()
            let rKind = ContentKind.of(titleId: rTid)
            let isCompanion: Bool
            if case .base = rKind { isCompanion = false } else { isCompanion = true }
            if state == nil {
                if isCompanion { continue }   // an update / DLC is fetched with its game
                if !visibleRemoteBaseIds.contains(r.id) { continue }
            }
            let companionExtras: String? = isCompanion ? nil : {
                // the same files as `FolderScan.companionFiles(for: r, in: sources.files)`, from the index
                let comps = rTid.map { companionsByBase[r.sourceId + "|" + $0] ?? [] }?.filter { $0.id != r.id } ?? []
                guard !comps.isEmpty else { return nil }
                var hasUpd = false
                var dlcCount = 0
                for c in comps {
                    switch ContentKind.of(titleId: c.titleId ?? FolderScan.titleId(in: c.name)) {
                    case .update: hasUpd = true
                    case .dlc: dlcCount += 1
                    case .base: break
                    }
                }
                var parts: [String] = []
                if hasUpd { parts.append(String(localized: "mise à jour")) }
                if dlcCount > 0 { parts.append("\(dlcCount) DLC") }
                return parts.isEmpty ? nil : parts.joined(separator: " · ")
            }()
            let multipleVersionsOnSource = rTid.map { (distinctRemoteNamesByTid[$0]?.count ?? 0) > 1 } ?? false
            var item = ShelfItem(id: "r:" + r.id, name: Self.clean(r.display), titleId: rTid, kind: (r.name as NSString).pathExtension.uppercased(),
                                 size: r.size, icon: RemoteCovers.shared.icon(for: r), state: state == nil ? .cloudOnly : .downloading,
                                 whereText: sources.whereText(r),
                                 version: RemoteBaseShelfLogic.versionLabel(forFileName: r.name, multipleForTitle: multipleVersionsOnSource),
                                 downloadState: state, remote: r, extras: companionExtras, isCompanion: isCompanion)
            if let st = state {
                item.progress = st.fraction
                item.progressText = Self.downloadLine(st)
            }
            out.append(item)
        }
        let final = out
            .filter { !hidden.contains($0.titleId ?? $0.name) || $0.state == .building }
            .sorted {
                let cmp = $0.name.localizedCaseInsensitiveCompare($1.name)
                if cmp != .orderedSame { return cmp == .orderedAscending }
                let va = $0.version ?? ""
                let vb = $1.version ?? ""
                if va != vb { return va.localizedStandardCompare(vb) == .orderedDescending }
                return $0.id < $1.id
            }
        cachedItemsKey = cacheKey
        cachedItems = final
        return final
    }

    static func downloadLine(_ st: DownloadState) -> String {
        var parts = [DownloadMetricsFormatter.formatTransferred(done: st.done, total: st.total)]
        if st.rate > 0 { parts.append(DownloadMetricsFormatter.formatSpeed(st.rate)) }
        let eta = DownloadMetricsFormatter.formatETA(st.etaSeconds)
        if eta != "—" { parts.append(eta) }
        return parts.joined(separator: " · ")
    }

    // MARK: Actions

    func build(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        if let why = DeviceCompat.blockReason { notice = why; return }   // App/DeviceCompat.swift
        guard chain.running else { start(item, library: library, chain: chain, queue: queue); return }
        enqueue(item, library: library, chain: chain, queue: queue)
    }

    private func start(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        // « Contrôle de chaleur »: on a hot phone the alert asks first (Démarrer quand même / Attendre)
        HeatGate.shared.gate(item.name) { [weak self] in self?.startNow(item, library: library, chain: chain, queue: queue) }
    }

    private func startNow(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        // `playing`: a game that waited for the same cool-down is opening, `chain.running` is not true yet
        if chain.running || playing != nil {
            enqueue(item, library: library, chain: chain, queue: queue)
            return
        }
        if let why = ChainRunner.startBlocker { notice = why; return }
        let file = item.fileName ?? item.external.map({ $0.containerName })
        let tid = item.game?.id ?? item.titleId
        let nupKey: String = {
            if let tid, !tid.isEmpty { return tid }
            return item.importEntry?.id ?? item.external?.id ?? ""
        }()
        let nupProg = item.kind == "NUP" ? Engine.NupSelectionStore.program(for: nupKey) : nil
        let nupVer = item.kind == "NUP" ? Engine.NupSelectionStore.version(for: nupKey) : nil
        let started: Bool
        if let e = item.importEntry {
            let upd = Self.updateFile(for: e, library: library)
            let extUpd = upd == nil ? Self.externalUpdate(for: tid, library: library) : nil
            let extDLCs = Self.externalDLCs(for: tid, library: library)
            started = chain.start(game: item.game, container: URL(fileURLWithPath: e.id), update: upd, titleId: tid, externalUpdate: extUpd, externalDLCs: extDLCs, nupProgram: nupProg, nupVersion: nupVer)
        } else if let ext = item.external {
            let upd = Self.updateFile(forTitleId: tid, library: library)
            let extUpd = upd == nil ? Self.externalUpdate(for: tid, library: library) : nil
            let extDLCs = Self.externalDLCs(for: tid, library: library)
            started = chain.start(game: item.game, container: nil, update: upd, external: ext, titleId: tid, externalUpdate: extUpd, externalDLCs: extDLCs, nupProgram: nupProg, nupVersion: nupVer)
            if !started {
                if let file { queue.mark(file, .failed, note: String(localized: "le fichier du jeu n'est plus dans iBuilderNX")) }
                notice = String(localized: "Le fichier externe « \(item.name) » est introuvable : réimporte-le ou sélectionne-le à nouveau.")
                return
            }
        } else {
            // nothing to build from: no heat watch left running for a run that never started, and the person is told why
            notice = EngineRebuildBannerLogic.sourceMissing(hasSource: false)
            return
        }
        guard started else { return }
        notice = nil
        queue.notice = nil
        if item.importEntry != nil || item.external != nil, let file {
            queue.resumeIfPaused(file)   // a paused queue item (Reprendre): running again only now that it started
        }
        queue.startHeat()
    }

    func enqueue(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        if let why = DeviceCompat.blockReason { notice = why; return }
        guard let file = item.fileName ?? item.external.map({ $0.containerName }) else {
            notice = EngineRebuildBannerLogic.sourceMissing(hasSource: false)
            return
        }
        var line = queue.add(name: file, display: item.name, rebuild: item.state == .built,
                             buildingNow: chain.buildRunning && ChainRunner.sameContainer(chain.currentContainer, file),
                             anyBuildRunning: chain.buildRunning)
        // a rebuild of a game whose engine is this version's is the player's call: say that nothing forces it
        if item.state == .built, item.engineNote != nil, let tid = item.titleId, !Mods.rebuildNeeded(titleId: tid) {
            line += " " + String(localized: "Rien ne l'y oblige : son moteur est celui de cette version.")
        }
        notice = line
        queueNotice = (line, file, queue.autostart)
    }

    func resume(_ item: ShelfItem, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        if let why = DeviceCompat.blockReason { notice = why; return }
        guard !chain.running else { return }
        // the queue's item goes back to « En cours » in startNow, once the heat alert (if any) said go: cancelled, it stays « En pause »
        start(item, library: library, chain: chain, queue: queue)
    }

    private var startingPlay = false
    private var prepareAskProgramIndex: Int?

    func play(_ item: ShelfItem, programIndex: Int? = nil) {
        let testWithdrawn = FlagDoctor.shared.playAsked()
        // a test of the flag doctor whose launch goes nowhere (refused here, or given up below) gives the player's settings back at once
        let givenUp = { FlagDoctor.shared.withdrawUnstarted() }
        defer { if !startingPlay { givenUp() } }
        if let why = DeviceCompat.blockReason { notice = why; return }
        if BootRefill.shared.isBusy {
            notice = String(localized: "La vérification des shaders du démarrage se termine encore : réessaie dans un instant.")
            return
        }
        if IPAExport.isExporting {
            notice = String(localized: "Un export IPA est en cours : attends sa fin avant de lancer un jeu.")
            return
        }
        guard var entry = item.game, entry.built, item.state == .built, preparing == nil, !startingPlay else { return }
        if testWithdrawn { entry.flags = Engine.flags(titleId: entry.id) }   // the tapped card still has the test's
        let g = entry
        // signed ad hoc for export only (no .p12 at build time): the boot would refuse it, so say what to do instead (FrameworkCheck.exportOnly)
        if !ExportedGame.isPlayer && FrameworkCheck.exportOnly(titleID: g.id) {
            var len = 0
            let hasIdentity = gameapp_identity_status(&len) == 1
            notice = FrameworkCheck.exportOnlyReason(hasIdentity: hasIdentity)
            return
        }
        if !ExportedGame.isPlayer {
            let docs = Engine.documents, owner = BuildSlots.owner()
            // no program picked: the boot reads the one a relaunch left waiting (refused by the anti-loop guard, or older than its ten minutes)
            if programIndex == nil { ProgramSwitch.clearIfNotOwned(by: g.id, documentsDir: docs) }
            let why = programIndex.map { ProgramSwitch.startBlocker(titleID: g.id, index: $0, collectionName: g.name, documentsDir: docs, activeOwner: owner) }
                ?? ProgramSwitch.takePendingBlocker(titleID: g.id, collectionName: g.name, documentsDir: docs, activeOwner: owner)
            if let why { notice = why; return }
        }
        startingPlay = true
        let go = { [weak self] in
            guard let self else { return }
            // « Préparer les shaders » never finished for this game: the first launch would compile them while playing
            guard !ExportedGame.isPlayer, !self.playAnyway.contains(g.id) else {
                self.goPlay(g, skipRefill: true, programIndex: programIndex)
                return
            }
            Task { @MainActor in
                let plan = await ShaderPrep.shared.planNow(g.id)
                if !ShaderPrep.shared.shouldPromptBeforePlay(plan) {
                    self.goPlay(g, programIndex: programIndex)
                } else {
                    self.startingPlay = false
                    self.prepareAskProgramIndex = programIndex
                    self.prepareAsk = g
                }
            }
        }
        guard !ExportedGame.isPlayer else { go(); return }
        // The game must be the one Documents boots: when its files are in their slot, they are swapped in first (off the main thread, with a visible state).
        Task { [weak self] in
            let needs = await Task.detached(priority: .userInitiated) { BuildSlots.needsActivation(g.id) }.value
            guard needs else { go(); return }
            self?.preparing = g.name
            let outcome = await BuildSlots.ensureActive(titleID: g.id)
            self?.preparing = nil
            if case .failed(let why) = outcome {
                self?.startingPlay = false
                self?.notice = why
                givenUp()
                return
            }
            go()
        }
    }

    /// The play itself, once the shaders question is settled.
    private func goPlay(_ g: GameEntry, skipRefill: Bool = false, programIndex: Int? = nil) {
        startingPlay = true
        let givenUp = { FlagDoctor.shared.withdrawUnstarted() }
        Task { @MainActor in
            // « Vérification des shaders du démarrage… »: the libraries the engine's boot head needs are compiled again first (seconds when Metal's cache still holds them, a visible bar when it
            // does not: not a black screen). Only for a game with a preparation; « Passer » ends it (Engine/BootRefill.swift)
            if !skipRefill && !self.playAnyway.contains(g.id) {
                await BootRefill.shared.run(game: g)
            }
            self.startingPlay = false
            guard !ShaderPrep.shared.busyElsewhere else {
                givenUp()
                RunJournal.app("play refused: a build or a game is already running (\(g.name))")
                self.notice = String(localized: "« \(g.name) » ne démarre pas : un build ou un jeu est déjà en cours.")
                return
            }
            // « Ce jeu ne dessinera rien »: a game whose build found no shader asks once before it plays (System/DrawNothing.swift)
            DrawNothing.guardPlay(g, cancelled: givenUp) {
                HeatGate.shared.gate(g.name, cancelled: givenUp) { [weak self] in
                    guard let self else { return }
                    guard !ShaderPrep.shared.busyElsewhere else {
                        givenUp()
                        RunJournal.app("play refused after heat gate: a build or a game is already running (\(g.name))")
                        self.notice = String(localized: "« \(g.name) » ne démarre pas : un build ou un jeu est déjà en cours.")
                        return
                    }
                    if IPAExport.isExporting {
                        givenUp()
                        RunJournal.app("play refused after heat gate: an IPA export is running (\(g.name))")
                        self.notice = String(localized: "Un export IPA est en cours : attends sa fin avant de lancer un jeu.")
                        return
                    }
                    if !ExportedGame.isPlayer && BuildSlots.needsActivation(g.id) {
                        givenUp()
                        RunJournal.app("play refused after heat gate: active game changed during cooldown (\(g.name))")
                        self.notice = String(localized: "« \(g.name) » n'est plus le jeu actif : relance-le pour le préparer.")
                        return
                    }
                    if let idx = programIndex {
                        ProgramSwitch.writeRequest(index: idx, documentsDir: Engine.documents)
                    } else {
                        ProgramSwitch.clearIfNotOwned(by: g.id, documentsDir: Engine.documents)
                    }
                    UIPrefs.recordPlayed(g.id)
                    self.playing = g
                }
            }
        }
    }

    /// The question went without an answer: nothing starts, and a test of the flag doctor gives the player's settings back.
    func dropPrepareAsk(_ id: String) {
        guard prepareAsk?.id == id else { return }   // answered
        prepareAsk = nil
        prepareAskProgramIndex = nil
        FlagDoctor.shared.withdrawUnstarted()
    }

    /// The answer to « Les shaders de ce jeu ne sont pas préparés »: `prepareFirst` queues the preparation, otherwise the game starts (and is not asked again this session).
    func answerPrepareAsk(prepareFirst: Bool) {
        guard let g = prepareAsk else { return }
        let idx = prepareAskProgramIndex
        prepareAsk = nil
        prepareAskProgramIndex = nil
        if prepareFirst {
            FlagDoctor.shared.withdrawUnstarted()
            ShaderPrep.shared.enqueue(g.id, name: g.name, scope: nil)
            notice = String(localized: "Préparation des shaders de « \(g.name) » mise en file : suis-la dans la fiche du jeu.")
        } else {
            playAnyway.insert(g.id)
            goPlay(g, skipRefill: true, programIndex: idx)
        }
    }

    func hide(_ item: ShelfItem) {
        var h = UIPrefs.hidden
        h.insert(item.titleId ?? item.name)
        UIPrefs.hidden = h
        objectWillChange.send()
    }

    func showHidden() { UIPrefs.hidden = []; objectWillChange.send() }

    /// Why `item` may not be deleted (or its download removed) now, or nil: a build or a game runs (a hot re-assembly, a queue started while the
    /// confirmation was up: they read the game's file and folder), or a shader preparation of this game writes into `games/<id>/` (it would
    /// recreate the folder with only its `prepare.tsv`: a ghost game).  Asked again by `delete` / `removeDownload` themselves, at confirmation.
    func deleteBlocker(_ item: ShelfItem, chain: ChainRunner) -> String? {
        // an export reads the game's folder, its file and its build in Documents, and swaps that build in while its sheet is up (`IPAExport.preparing`)
        if IPAExport.isExporting || exporting != nil {
            return String(localized: "Un export IPA est en cours : rien n'est supprimé, réessaie quand il est fini.")
        }
        let id = item.game?.id ?? item.titleId
        guard playing != nil || chain.running || RunJournal.running || id.map({ ShaderPrep.shared.isCurrent($0) }) == true else { return nil }
        return String(localized: "Un build, un jeu ou une préparation de shaders est en cours : rien n'est supprimé, réessaie quand c'est fini.")
    }

    /// Deletes the game: its folder under games/, the file it was built from.  With `keepSaves` a snapshot
    /// of the save is made first, in `Documents/Saves/` (outside the game's folder); when the game has a save and that
    /// snapshot could not be made (no space, no rights), nothing is deleted: the save lives in the folder that would go.
    /// `removeSnapshots`: the save copies in `Documents/Saves/` go too (« Supprimer avec les sauvegardes »).
    /// The folders are renamed to their trash here, so the game is gone at once for everything that reads them, and the trash (100 000 files for a big
    /// game) is deleted off the main thread.
    func delete(_ item: ShelfItem, keepSaves: Bool, removeSnapshots: Bool = false, library: LibraryStore, chain: ChainRunner) {
        if let why = deleteBlocker(item, chain: chain) { notice = why; return }
        guard let g = item.game, keepSaves else {
            deleteNow(item, removeSnapshots: removeSnapshots, library: library, chain: chain)
            return
        }
        guard !copyingBeforeDelete.contains(g.id) else { return }   // asked twice while its save is copied
        copyingBeforeDelete.insert(g.id)
        let job = LongJob("save-before-delete")
        // every account's save (`save`, `save_user2..8`) goes with `games/<ID>/`: each one is copied, not only the selected account's. The console's own
        // save (`save_device`: Mario Kart 8 Deluxe) is copied with account 1's: a game that has only that one has a save too. Off the main thread.
        Task {
            let kept = await Task.detached(priority: .userInitiated) { () -> Bool in
                for slot in 1...AccountUsersLogic.maxUsers where Saves.hasLiveSaveData(g.id, user: slot) {
                    if Saves.snapshot(titleID: g.id, user: slot, origin: .manuelle, label: "avant la suppression") == nil { return false }
                }
                return true
            }.value
            copyingBeforeDelete.remove(g.id)
            job.end()
            guard kept else {
                notice = String(localized: "« \(item.name) » n'est pas supprimé : sa sauvegarde n'a pas pu être copiée (place ou droits). Libère de la place puis réessaie.")
                return
            }
            // asked again: a build or a game may have started during the copy
            if let why = deleteBlocker(item, chain: chain) { notice = why; return }
            deleteNow(item, removeSnapshots: removeSnapshots, library: library, chain: chain)
        }
    }

    /// The games whose save is being copied before their deletion.
    private var copyingBeforeDelete: Set<String> = []

    private func deleteNow(_ item: ShelfItem, removeSnapshots: Bool, library: LibraryStore, chain: ChainRunner) {
        let fm = FileManager.default
        var removed: [String] = []
        // what could not be removed, said instead of a plain success (a file already gone is not a failure)
        var failed: [String] = []
        var trash: [(url: URL, what: String)] = []
        // its finished build in Documents goes with its slot, not as a partial build below
        let finishedHere = item.game.map { BuildSlots.ownsFinishedBuild($0.id) } ?? false
        func remove(_ url: URL, _ what: String) -> Bool {
            if let t = Storage.moveToTrash(url) { trash.append((t, what)); return true }
            // nothing there, or no rename possible: deleted (or refused) in place, as before
            do { try fm.removeItem(at: url); return true } catch {
                if !fm.fileExists(atPath: url.path) { return true }
                failed.append("\(what) (\(error.localizedDescription))")
                return false
            }
        }
        if let g = item.game {
            // its shader preparation leaves the queue first: run later, it made `games/<ID>/` again for its `prepare.tsv`, and the library showed that folder
            // as a game to build, named by its id (Ocarina of Time, 2026-12-07: « Prêts à construire : 0400486024DEC000 », « Préparation des shaders · 1 jeu en attente »)
            ShaderPrep.shared.dequeue(g.id)
            if removeSnapshots {
                var gone = false
                for slot in 1...AccountUsersLogic.maxUsers {
                    let snaps = Saves.snapshotsDir(for: g.id, user: slot)
                    // in place: small, and the launch's trash sweep does not look in `Saves/`
                    guard fm.fileExists(atPath: snaps.path) else { continue }
                    do { try fm.removeItem(at: snaps); gone = true } catch {
                        failed.append("\(String(localized: "copies de sauvegarde")) (\(error.localizedDescription))")
                    }
                }
                if gone { removed.append(String(localized: "copies de sauvegarde")) }
            }
            if remove(Engine.gameDir(g.id), String(localized: "jeu")) { removed.append(String(localized: "jeu")) }
            Task.detached(priority: .userInitiated) { BuildSlots.remove(g.id) }
            RunJournal.app("jeu supprimé de la bibliothèque : \(g.id.uppercased()) (dossier games/, emplacement et préparation des shaders en file)")
        }
        if let e = item.importEntry, remove(URL(fileURLWithPath: e.id), String(localized: "fichier")) { removed.append(String(localized: "fichier")) }
        if let ext = item.external { library.removeExternal(ext) }
        // If this game owned a paused/partial build in Documents, clean it up so `BuildSlots.blocker()` does not block all other games.
        let tid = (item.game?.id ?? item.titleId)?.uppercased()
        if item.state == .paused || (tid != nil && (BuildSlots.pausedOwner() == tid || (!finishedHere && BuildSlots.owner() == tid && !BuildSlots.activeIsWhole()))) {
            let p = PartialBuild.plan(for: item)
            for f in p.folders {
                // not counted in the message, as before (no name): only what the player asked for is
                if let t = Storage.moveToTrash(f) { trash.append((t, "")) } else { try? fm.removeItem(at: f) }
            }
            for f in p.files { try? fm.removeItem(at: f) }
            try? fm.removeItem(at: Engine.documents.appendingPathComponent("gameapp.continue"))
            if item.state == .paused { chain.forgetPause() }
        }
        // a killed build's note for this game goes with it, paused or not: left behind, it refuses every slot change with no banner to dismiss it (C-2.6)
        if let file = item.fileName ?? item.external.map({ $0.containerName }),
           let noted = ResumeBuild.shared.note?.game, ChainRunner.sameContainer(noted, file) {
            ResumeBuild.shared.dismiss()
        }
        // its shaders, once the paused build above is judged (its work folder is what says it was paused).  `shadercache/` stays: it is shared, and what
        // makes a later build of the game quick
        if let tid {
            let otherFile = library.imports.contains { $0.id != item.importEntry?.id && Self.tid(of: $0)?.uppercased() == tid }
                || library.externals.contains { $0.id != item.external?.id && Self.tid(of: $0)?.uppercased() == tid }
            let folderLeft = fm.fileExists(atPath: Engine.gameDir(item.game?.id ?? tid).path)
            if StorageLeftoverLogic.dropsShaders(wasBuilt: item.game != nil, gameFolderExists: folderLeft, otherFileOfGame: otherFile) {
                let r = Storage.dropShaders(of: tid) { library.refresh() }
                var gone = r.moved > 0
                for u in r.left where remove(u, String(localized: "shaders")) { gone = true }
                if gone {
                    removed.append(String(localized: "shaders"))
                    RunJournal.app("shaders du jeu supprimés : \(tid) (\(r.moved) dossier(s) ; le cache de shaders commun reste)")
                }
            }
        }
        if failed.isEmpty {
            notice = String(localized: "« \(item.name) » supprimé (\(removed.joined(separator: ", "))).")
            // its update and DLC files are files the player added on their own: they stay, and no card shows them any more
            if let tid, !library.imports.contains(where: { $0.id != item.importEntry?.id && ContentKind.of(meta: $0.meta, titleId: Self.tid(of: $0)?.uppercased()) == .base && Self.tid(of: $0)?.uppercased() == tid }) {
                let left = library.imports.reduce(Int64(0)) { sum, e in
                    switch ContentKind.of(meta: e.meta, titleId: Self.tid(of: e)?.uppercased()) {
                    case .update(let of) where of.uppercased() == tid, .dlc(let of) where of.uppercased() == tid: return sum + e.size
                    default: return sum
                    }
                }
                if left > 0 { notice = (notice ?? "") + " " + String(localized: "Sa mise à jour ou ses DLC restent dans Fichiers › iBuilderNX › games (\(byteText(left))).") }
            }
        } else {
            notice = String(localized: "« \(item.name) » n'est pas entièrement supprimé. Impossible de supprimer : \(failed.joined(separator: " ; ")).")
        }
        library.refresh()
        emptyTrash(trash, of: item.name, library: library)
    }

    /// Deletes what `delete` renamed, off the main thread, `ShaderPrep.clearing` up meanwhile (as `Storage.removeOffMain`).  What could not be deleted is said
    /// (`what`, empty: not said); it goes with the next launch's sweep (`Storage.purgeTrashAtLaunch`).
    private func emptyTrash(_ trash: [(url: URL, what: String)], of name: String, library: LibraryStore) {
        guard !trash.isEmpty else { return }
        ShaderPrep.shared.setClearing(true)
        Task {
            let failed = await Task.detached(priority: .userInitiated) { () -> [String] in
                trash.compactMap { t in
                    do { try FileManager.default.removeItem(at: t.url); return nil } catch {
                        guard !t.what.isEmpty, FileManager.default.fileExists(atPath: t.url.path) else { return nil }
                        return "\(t.what) (\(error.localizedDescription))"
                    }
                }
            }.value
            ShaderPrep.shared.setClearing(false)
            if !failed.isEmpty {
                notice = String(localized: "« \(name) » n'est pas entièrement supprimé. Impossible de supprimer : \(failed.joined(separator: " ; ")).")
            }
            library.refresh()   // the space it freed
        }
    }

    /// « Retirer le téléchargement (reste dans le cloud) »
    func removeDownload(_ item: ShelfItem, library: LibraryStore, sources: SourceStore, chain: ChainRunner) {
        guard let e = item.importEntry else { return }
        if let why = deleteBlocker(item, chain: chain) { notice = why; return }
        let name = URL(fileURLWithPath: e.id).lastPathComponent
        guard sources.files.contains(where: { $0.name.caseInsensitiveCompare(name) == .orderedSame }) else {
            notice = String(localized: "Rien n'est retiré : ce fichier ne vient d'aucune source.")
            return
        }
        do {
            try FileManager.default.removeItem(atPath: e.id)
        } catch where FileManager.default.fileExists(atPath: e.id) {
            library.refresh()
            notice = String(localized: "« \(item.name) » n'a pas pu être retiré : \(error.localizedDescription)")
            return
        } catch {}
        // the note of a build iOS ended names this file: left behind, it refuses every change of game
        if let noted = ResumeBuild.shared.note?.game, ChainRunner.sameContainer(noted, name) { ResumeBuild.shared.dismiss() }
        library.refresh()
        notice = String(localized: "« \(item.name) » retiré de l'\(DeviceCompat.deviceWord) ; il reste dans sa source.")
    }
}

/// The ambient glow of the focused cover (`Shelf.focusedGlow`): its own object, so only the glow behind the Library redraws when it changes.
@MainActor
final class FocusGlow: ObservableObject {
    static let shared = FocusGlow()
    @Published var color: Color = Theme.accent
}

/// The radial glow behind the Library, coloured like the focused cover.
struct FocusGlowBackground: View {
    @ObservedObject private var glow = FocusGlow.shared

    var body: some View {
        RadialGradient(
            colors: [glow.color.opacity(0.38), glow.color.opacity(0.11), .clear],
            center: UnitPoint(x: 0.5, y: 0.30),
            startRadius: 0,
            endRadius: 600
        )
        .ignoresSafeArea()
        .allowsHitTesting(false)
        .animation(.easeInOut(duration: 0.55), value: glow.color)
    }
}
