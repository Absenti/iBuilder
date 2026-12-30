import Combine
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
    /// A DLC was added since the game was built: it is not in it until the game is built again.
    var dlcToAdd = false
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
            && a.dlcToAdd == b.dlcToAdd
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

extension ShelfItem: ShelfLiveRow {
    var isBuildingRow: Bool { state == .building }
    var isDownloadingRow: Bool { state == .downloading }
    var downloadKey: String? { remote?.id }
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

    /// The line about a run iOS ended, as the landscape library put it in `notice`: a tap on it opens the log, as the portrait banner does.
    var lastRunNotice: String?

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
    /// « Ajouter un jeu »: what `AddGamePresenter` (RootView) shows
    @Published var adding: AddGame?
    /// « Jouer » on a game whose shaders were never prepared: the question (`PrepareAsk` in RootView), answered by `answerPrepareAsk`
    @Published var prepareAsk: GameEntry?
    /// the games the player chose to play anyway during this session: not asked again until the app restarts
    private var playAnyway = Set<String>()
    /// the same for a game whose old engine can crash on iOS 26 (`renewOldEngine`)
    private var oldEngineAnyway = Set<String>()
    /// the same for a game a DLC or another program of which lost its file (`askMissingExtra`)
    private var missingExtraAnyway = Set<String>()
    /// Export en IPA (docs/EXPORT-LIVECONTAINER.md): the built game whose export sheet is open
    @Published var exporting: GameEntry?
    /// a Réglages sub-page to open ("sources", "cles"), asked from another tab
    @Published var settingsPage: String?
    /// the name of the game whose slot is being swapped in before it plays (« Préparation du jeu… »), nil otherwise
    @Published var preparing: String?
    /// The app's one runner (RootView): « Jouer » re-assembles an old engine with it first (`FrameworkCheck.launchStep`)
    weak var chain: ChainRunner?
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
        var dlcToAddByGameId: Set<String> = []
        /// the build left paused in Documents when this was read, and what had happened then (`Shelf.pauseKey`)
        var paused: BuildSlotsLogic.DiskPause?
        var pauseKey = ""

        static func == (lhs: DiskSnapshot, rhs: DiskSnapshot) -> Bool {
            lhs.sourceByGameId == rhs.sourceByGameId
                && lhs.dlcFileNamesByTid == rhs.dlcFileNamesByTid
                && lhs.dlcListExistsByTid == rhs.dlcListExistsByTid
                && lhs.fw.state == rhs.fw.state
                && lhs.fw.staleReason == rhs.fw.staleReason
                && lhs.prevEngineByGameId == rhs.prevEngineByGameId
                && lhs.updateAvailableByGameId == rhs.updateAvailableByGameId
                && lhs.dlcToAddByGameId == rhs.dlcToAddByGameId
                && lhs.paused == rhs.paused
                && lhs.pauseKey == rhs.pauseKey
        }
    }

    /// What makes a new list.  The fraction of a build and the figures of a download are not here: they are written on the rows kept (`ShelfLiveLogic`).
    private struct ItemsCacheKey: Equatable {
        var library: Int
        var remotes: Int
        var downloads: Set<String>
        var pausedDownloads: Set<String>
        var chainCurrent: String?
        var chainRunning: Bool
        var chainBuilding: Bool
        var chainLastRunGameID: String?
        var chainPaused: String?
        var hidden: Set<String>
        var prefsVersion: Int
        var diskGen: Int
        var remoteCoversRevision: Int
        var pause: String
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
    /// What can change which build is paused on disk: a run that starts or ends, a discard or a delete, the note of a killed build.  A pause read before is not shown.
    private var pauseKey = ""
    private var pauseStamp = 0
    private var runningSeen = false
    private var resumeNoteWatch: AnyCancellable?
    private var lastDiskInputs: (key: String, games: [GameEntry], imports: [ImportEntry], externals: [ExternalGame])?
    nonisolated(unsafe) private var lifecycleObservers: [NSObjectProtocol] = []
    private var cachedItemsKey: ItemsCacheKey?
    private var cachedItems: [ShelfItem] = []

    init() {
        CertProfileCheck.watch()
        let nc = NotificationCenter.default
        lifecycleObservers.append(nc.addObserver(forName: PartialBuild.discarded, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.pauseChanged() }
        })
        // a killed build's note read or dismissed changes which card says « En pause »
        resumeNoteWatch = ResumeBuild.shared.$note.removeDuplicates().dropFirst().receive(on: DispatchQueue.main).sink { [weak self] _ in
            MainActor.assumeIsolated { self?.objectWillChange.send() }
        }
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

    /// Files of a paused build went: the disk is read again before a card says « En pause ».
    private func pauseChanged() {
        pauseStamp &+= 1
        objectWillChange.send()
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

    static func externalUpdate(for tid: String?, library: LibraryStore) -> ExternalGame? { externalUpdate(for: tid, library: library.externals) }

    private static func externalUpdate(for tid: String?, library externals: [ExternalGame]) -> ExternalGame? {
        guard let want = tid?.uppercased(), !want.isEmpty else { return nil }
        let matches = externals.filter {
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

    static func externalAddOns(for tid: String?, in externals: [ExternalGame]) -> [ExternalGame] {
        guard let want = tid?.uppercased(), !want.isEmpty else { return [] }
        return externals.filter {
            switch ContentKind.of(titleId: Self.tid(of: $0)) {
            case .update(let of), .dlc(let of): return of == want
            case .base: return false
            }
        }
    }

    /// Of files opened in place, those that cannot be found now (their disk is unplugged): `ChainRunner.start` leaves them out of the build.
    private static func missingExternals(_ files: [ExternalGame]) -> [ExternalGame] {
        files.filter {
            var stale = false
            return (try? URL(resolvingBookmarkData: $0.bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale)) == nil
        }
    }

    static func missing(_ files: [ExternalGame]) -> [String] { missingExternals(files).map(\.name) }

    private static func missingExternalAddOns(of tid: String?, update: URL?, library: LibraryStore) -> [ExternalGame] {
        missingExternals((update == nil ? [externalUpdate(for: tid, library: library)].compactMap { $0 } : []) + externalDLCs(for: tid, library: library))
    }

    /// Previously used update / DLC recorded in `update.used` and `dlc.used` that this build would no longer include.
    /// Does not warn when the base container itself already provides the update version (e.g. a SuperXCI).
    private static func missingUsedAddOns(
        of tid: String?,
        update: URL?,
        library: LibraryStore,
        container: URL? = nil,
        baseVersion: UInt32? = nil
    ) -> [String] {
        guard let tid = tid?.uppercased(), !tid.isEmpty else { return [] }
        let gameDir = Engine.gameDir(tid)
        let usedUpdate = (try? String(contentsOf: UpdateSelectionLogic.BuiltUpdateStamp.stampURL(gameDir: gameDir), encoding: .utf8))
            .flatMap(UpdateSelectionLogic.BuiltUpdateStamp.parse)
        let usedDLCs = ((try? String(contentsOf: UpdateSelectionLogic.BuiltDLCStamp.url(gameDir: gameDir), encoding: .utf8)) ?? "")
            .split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        guard usedUpdate != nil || !usedDLCs.isEmpty else { return [] }
        let hasSeparateUpdate = update != nil || (externalUpdate(for: tid, library: library).map { isThere($0.bookmark) } ?? false)
        let baseName = container?.lastPathComponent ?? sourceName(of: tid)
        let resolvedBaseVersion: UInt32? = {
            if let baseVersion { return baseVersion }
            guard usedUpdate != nil, !hasSeparateUpdate, let container,
                  UpdateSelectionLogic.BuiltUpdateStamp.takesSeparateUpdate(source: container.lastPathComponent),
                  Engine.loadDirectKeys(reason: "vérification"),
                  let metas = Engine.readContentMetas(path: container.path) else { return nil }
            return metas.filter { $0.kind == .patch && $0.applicationHex.uppercased() == tid }.map(\.version).max()
        }()
        let reachableExtDLCs = externalDLCs(for: tid, library: library).filter { isThere($0.bookmark) }
        let availableDLCs = DLCStore.files(tid).map(\.lastPathComponent)
            + reachableExtDLCs.flatMap { [$0.containerName, $0.name] }
        return BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: usedUpdate?.file,
            usedUpdateVersion: usedUpdate?.version ?? 0,
            hasSeparateUpdate: hasSeparateUpdate,
            baseContainerName: baseName,
            baseContainerVersion: resolvedBaseVersion,
            usedDLCNames: usedDLCs,
            availableDLCNames: availableDLCs,
            removedDLCNames: DLCStore.removedNames(tid)
        )
    }

    private static func dedupedNames(_ first: [String], _ second: [String]) -> [String] {
        var out: [String] = []
        var seen = Set<String>()
        for name in first + second {
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { continue }
            if seen.insert(trimmed.lowercased()).inserted { out.append(trimmed) }
        }
        return out
    }

    /// The same for the update and the DLCs a build of `tid` takes; `update`: the imported one, which wins.
    /// Also reports updates/DLCs recorded in `update.used`/`dlc.used` that would be dropped on rebuild unless already embedded in `container`.
    static func missingAddOns(
        of tid: String?,
        update: URL?,
        library: LibraryStore,
        container: URL? = nil,
        baseVersion: UInt32? = nil
    ) -> [String] {
        let ext = missingExternalAddOns(of: tid, update: update, library: library).map(\.name)
        let used = missingUsedAddOns(of: tid, update: update, library: library, container: container, baseVersion: baseVersion)
        return dedupedNames(ext, used)
    }

    /// Asked before the build a tap starts: half an hour later the game was there without its update, and nothing had said so.
    static func guardAddOns(
        of tid: String?,
        update: URL?,
        library: LibraryStore,
        container: URL? = nil,
        baseVersion: UInt32? = nil,
        proceed: @escaping () -> Void
    ) {
        let lostExt = missingExternalAddOns(of: tid, update: update, library: library)
        let lostUsed = missingUsedAddOns(of: tid, update: update, library: library, container: container, baseVersion: baseVersion)
        let names = dedupedNames(lostExt.map(\.name), lostUsed)
        guard !names.isEmpty else { proceed(); return }
        var actions: [TopPresenter.Action] = [
            .init(title: String(localized: "Construire sans"), run: proceed),
        ]
        if !lostExt.isEmpty {
            let removeTitle = lostExt.count == 1 ? String(localized: "Le retirer et construire") : String(localized: "Les retirer et construire")
            actions.append(.init(title: removeTitle, kind: .destructive) {
                library.removeExternals(lostExt)
                proceed()
            })
        }
        actions.append(.init(title: String(localized: "Annuler"), kind: .cancel))
        TopPresenter.alertBehindDismissal(
            title: String(localized: "Il manque un fichier"),
            message: String(localized: "Mise à jour ou DLC introuvable : \(names.formatted(.list(type: .and))). Rebranche le disque où il se trouve, ou construis le jeu sans."),
            actions: actions, id: "missing-add-on-alert", otherwise: proceed)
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
        // the updates opened in place: what a build takes when no update was imported (`startNow`), so what the built game is compared with too
        let externalUpdates = Dictionary(games.compactMap { g in
            guard g.built, let ext = Self.externalUpdate(for: g.id, library: externals) else { return nil }
            // no date: the file is behind a bookmark, and its name, size and version tell it from the one that was built
            return (g.id, (UpdateSelectionLogic.Candidate(path: ext.id, name: ext.containerName, metaVersion: nil, size: ext.size, modifiedAt: nil), ext.bookmark))
        } as [(String, (candidate: UpdateSelectionLogic.Candidate, bookmark: Data))], uniquingKeysWith: { a, _ in a })
        // the DLCs opened in place count with the stored ones for « DLC à ajouter »
        let externalDLCs = Dictionary(games.compactMap { g in
            guard g.built else { return nil }
            let mine = externals.filter { if case .dlc(let of) = ContentKind.of(titleId: Self.tid(of: $0)) { return of == g.id.uppercased() }; return false }
            return mine.isEmpty ? nil : (g.id, mine.map { ($0.containerName, $0.bookmark) })
        } as [(String, [(name: String, bookmark: Data)])], uniquingKeysWith: { a, _ in a })
        let building = buildSeen
        let running = runningSeen, pauseSeen = pauseKey
        Task.detached(priority: .utility) { [weak self] in
            var snap = DiskSnapshot()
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
            snap.pauseKey = pauseSeen
            // the files of a run under way look like a pause, and those of a discard are going
            if !running, !PartialBuild.isDiscarding, let tid = BuildSlots.pausedOwner() {
                snap.paused = BuildSlotsLogic.DiskPause(titleId: tid, configGame: BuildSlots.configGame())
            }
            for (gid, built, _, _) in gameSpecs where built {
                // a DLC opened in place whose file is gone is left out by a rebuild: it is none to add
                let openedDLCs = (externalDLCs[gid] ?? []).filter { Self.isThere($0.bookmark) }.map(\.name)
                if let note = try? String(contentsOf: UpdateSelectionLogic.BuiltDLCStamp.url(gameDir: Engine.gameDir(gid)), encoding: .utf8),
                   UpdateSelectionLogic.BuiltDLCStamp.hasNew(note, offered: (snap.dlcFileNamesByTid[gid.uppercased()] ?? []) + openedDLCs) {
                    snap.dlcToAddByGameId.insert(gid)
                }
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
                } else if let ext = externalUpdates[gid], UpdateSelectionLogic.BuiltUpdateStamp.needsRebuild(gameDir: Engine.gameDir(gid), currentUpdate: ext.candidate),
                          Self.isThere(ext.bookmark) {
                    snap.updateAvailableByGameId.insert(gid)
                }
            }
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

    /// The file behind a bookmark can still be read: a rebuild leaves out an update whose file is gone, so it is no « Mise à jour » to take.
    nonisolated private static func isThere(_ bookmark: Data) -> Bool {
        var stale = false
        guard let url = try? URL(resolvingBookmarkData: bookmark, options: [.withoutUI, .withoutMounting], relativeTo: nil, bookmarkDataIsStale: &stale) else { return false }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        return (try? url.checkResourceIsReachable()) ?? false
    }

    /// The game `item` is now: a game page opened before a build, a download or a deletion still holds the entry of that time, and an action on it missed what the game has become (a delete
    /// left the build and the saves behind).  The same entry, else the one of the same file; never another file of the same game (`item` itself when neither is left).
    func current(_ item: ShelfItem, in items: [ShelfItem]? = nil) -> ShelfItem {
        let all = items ?? cachedItems
        if let same = all.first(where: { $0.id == item.id }) { return same }
        if let e = item.importEntry, let now = all.first(where: { $0.importEntry?.id == e.id }) { return now }
        if let x = item.external, let now = all.first(where: { $0.external?.id == x.id }) { return now }
        if let r = item.remote {
            if let now = all.first(where: { $0.remote?.id == r.id }) { return now }
            // its download is finished: the file is one of the app's
            if let now = all.first(where: { $0.importEntry != nil && $0.fileName?.caseInsensitiveCompare(r.name) == .orderedSame }) { return now }
        }
        return item
    }

    func items(library: LibraryStore, sources: SourceStore, chain: ChainRunner, queue: BuildQueue) -> [ShelfItem] {
        let hidden = UIPrefs.hidden
        let dKey = "\(library.listsStamp)#\(chain.buildRunning)#\(prefsVersion)#\(chain.running)#\(chain.runEndCount)#\(pauseStamp)#\(ResumeBuild.shared.note?.game ?? "")"
        buildSeen = chain.buildRunning
        runningSeen = chain.running
        let killedNote = ResumeBuild.shared.note
        pauseKey = "\(chain.running)#\(chain.runEndCount)#\(pauseStamp)#\(killedNote?.game ?? "")"
        if diskSnapshot == nil || diskKey != dKey || Date().timeIntervalSince(diskRefreshedAt) > diskPollInterval {
            scheduleDiskRefresh(key: dKey, games: library.games, imports: library.imports, externals: library.externals)
        }
        let cacheKey = ItemsCacheKey(
            library: library.listsStamp,
            remotes: sources.filesStamp,
            downloads: Set(sources.downloads.keys),
            pausedDownloads: Set(sources.pausedDownloads.keys),
            chainCurrent: chain.currentContainer,
            chainRunning: chain.running,
            chainBuilding: chain.buildRunning,
            chainLastRunGameID: chain.lastRunGameID,
            chainPaused: chain.pausedContainer,
            hidden: hidden,
            prefsVersion: prefsVersion,
            diskGen: diskGen,
            remoteCoversRevision: RemoteCovers.shared.revision,
            pause: pauseKey
        )
        if cachedItemsKey == cacheKey {
            // kept as returned: `current` and `start` read `cachedItems`
            ShelfLiveLogic.overlay(&cachedItems, buildFraction: chain.stageFraction, downloads: sources.downloads, fraction: \.fraction, line: Self.downloadLine)
            return cachedItems
        }
        let disk = diskSnapshot ?? DiskSnapshot()
        var out: [ShelfItem] = []
        var usedImports = Set<String>()
        var usedExternals = Set<String>()   // opened in place, and the file of a built game: no card of their own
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
            return baseImports.first { Self.tid(of: $0) == nil && g.isNamed($0.name) }
        }
        func fileOf(_ e: ImportEntry) -> String { fileByImportId[e.id] ?? URL(fileURLWithPath: e.id).lastPathComponent }
        /// a built game opened in place (no import): its bookmark, by title id, then by name (only when title id is unknown). Without it the built game had no container: « Build » after an
        /// engine update did nothing, « Reconstruire » was greyed out (the bookmark's own row is left out, its title id being a built game's)
        func externalFor(_ g: GameEntry) -> ExternalGame? {
            // the file it was built from (its source.txt) first: a .nup says the title of one of its programs, and the player may have built another
            if let src = sourceByGameId[g.id], let e = baseExternals.first(where: {
                ChainRunner.sameContainer($0.containerName, src)
                    && ($0.kind == "NUP" || Self.tid(of: $0) == nil || Self.tid(of: $0)?.caseInsensitiveCompare(g.id) == .orderedSame)
            }) { return e }
            if let e = baseExternals.first(where: { Self.tid(of: $0)?.caseInsensitiveCompare(g.id) == .orderedSame }) { return e }
            return baseExternals.first {
                Self.tid(of: $0) == nil
                    && (g.isNamed(Self.clean($0.name)) || g.isNamed($0.name))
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
                g.isNamed(Self.clean($0.display)) || g.isNamed(Self.clean($0.name))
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
        func applyBuildState(_ item: inout ShelfItem, container: String, titleId: String?) {
            guard matchesRunningBuild(container: container, titleId: titleId) else { return }
            if chain.buildRunning {
                item.state = .building
                item.progress = chain.stageFraction
            } else if let cur = chain.currentContainer, ChainRunner.sameContainer(chain.pausedContainer, cur) {
                item.state = .paused
            }
        }
        // built games
        let fw = disk.fw
        // the covers the player chose for games that are not built: their own line (the file opened in place, the source's) shows it
        var chosenCovers: [String: Data] = [:]
        for g in library.games {
            let entry = importFor(g)
            if let entry { usedImports.insert(entry.id) }
            let inPlace = entry == nil ? externalFor(g) : nil
            if let inPlace { usedExternals.insert(inPlace.id) }
            let onSource = entry == nil && inPlace == nil ? remoteFor(g) : nil
            // a cover, a DLC or a mod added to a game that is only on a source made it a card of its own, called by its id and with nothing to build
            if g.companionsOnly, entry == nil, inPlace == nil, !matchesRunningBuild(container: nil, titleId: g.id) {
                chosenCovers[g.id.uppercased()] = g.icon
                continue
            }
            // a built game with no name.txt is called by its id: the file it was built from has the real name
            let fileName = entry.map { Self.clean($0.name) } ?? inPlace.map { Self.clean($0.name) } ?? onSource.map { Self.clean($0.display) }
            let shownName = g.name.caseInsensitiveCompare(g.id) == .orderedSame ? fileName ?? g.name : g.name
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
            if let entry { applyBuildState(&item, container: fileOf(entry), titleId: g.id) }
            if let ext = inPlace {
                item.external = ext
                if item.kind.isEmpty { item.kind = ext.kind }
                if item.size == 0 { item.size = ext.size }
                applyBuildState(&item, container: ext.containerName, titleId: g.id)
            }
            if entry == nil, item.external == nil, matchesRunningBuild(container: nil, titleId: g.id), chain.buildRunning {
                item.state = .building
                item.progress = chain.stageFraction
            }
            if let rem = onSource {
                item.remote = rem
                if item.kind.isEmpty { item.kind = (rem.name as NSString).pathExtension.uppercased() }
                if item.size == 0 { item.size = rem.size }
                if let st = sources.downloads[rem.id] {
                    item.downloadState = st
                }
            }
            if (entry != nil || item.external != nil), g.built, disk.updateAvailableByGameId.contains(g.id) { item.updateAvailable = true }
            if (entry != nil || item.external != nil), g.built, disk.dlcToAddByGameId.contains(g.id) { item.dlcToAdd = true }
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
            applyBuildState(&item, container: fileOf(e), titleId: tid)
            out.append(item)
        }
        let localFiles = Set(library.imports.map { fileOf($0).lowercased() })
        let existingTids = Set(out.compactMap { $0.titleId?.uppercased() })
        for ext in baseExternals where !usedExternals.contains(ext.id) {
            let extTid = Self.tid(of: ext)
            if let tid = extTid?.uppercased(), !tid.isEmpty, existingTids.contains(tid) { continue }
            let extFile = ext.containerName.lowercased()
            if localFiles.contains(extFile) { continue }
            let key = "x:" + ext.id
            let resolvedIcon = RemoteCovers.shared.icon(forFileName: ext.containerName, titleId: extTid, remotes: sources.files)
            var item = ShelfItem(id: key, name: Self.clean(ext.name), titleId: extTid, kind: ext.kind, size: ext.size, icon: resolvedIcon,
                                 state: .notBuilt, version: GameTitleFormatter.extractVersion(ext.name),
                                 external: ext, extras: extras(extTid))
            applyBuildState(&item, container: ext.containerName, titleId: extTid)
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
        // every update / DLC of a source by the base game it belongs to, built once (walking every file for each one
        // was quadratic, at every render of the Library)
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
                                 size: r.size, icon: rTid.flatMap { chosenCovers[$0] } ?? RemoteCovers.shared.icon(for: r), state: state == nil ? .cloudOnly : .downloading,
                                 whereText: sources.whereText(r),
                                 version: RemoteBaseShelfLogic.versionLabel(forFileName: r.name, multipleForTitle: multipleVersionsOnSource),
                                 downloadState: state, remote: r, extras: companionExtras, isCompanion: isCompanion)
            if let st = state {
                item.progress = st.fraction
                item.progressText = Self.downloadLine(st)
            }
            out.append(item)
        }
        // A build paused before the app was closed is only on disk (`chain.pausedContainer` is empty then): its card is « En pause » again, with « Reprendre » and
        // « Écarter », while nothing runs.  A killed build's note has its own banner for that.
        if !chain.running, disk.pauseKey == pauseKey, let pause = disk.paused {
            func file(_ i: ShelfItem) -> String? { i.importEntry.map(fileOf) ?? i.external?.containerName }
            let noted = killedNote.map { note in
                var titles = Set(out.filter { ChainRunner.sameContainer(file($0), note.game) }.compactMap(\.titleId))
                if let t = FolderScan.titleId(in: note.game) { titles.insert(t) }
                return BuildSlotsLogic.killedOwnsPause(noted: note.game, stage: note.stage, noteTitles: titles, configGame: pause.configGame, owner: pause.titleId)
            } ?? false
            let open = out.indices.filter { out[$0].state != .building && out[$0].state != .downloading }
            let cards = open.map { BuildSlotsLogic.Card(titleId: out[$0].titleId, file: file(out[$0]),
                                                        local: out[$0].importEntry != nil || out[$0].external != nil || out[$0].game != nil) }
            if !noted, let i = BuildSlotsLogic.pausedCard(pause, cards: cards) {
                out[open[i]].state = .paused
                if out[open[i]].titleId == nil { out[open[i]].titleId = pause.titleId }
            }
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
        // every build and resume a tap starts comes here (the queue's button has `BuildQueue.start`).  Another game's build that is paused comes first: « Annuler » there, and nothing else is asked
        let asked = item.importEntry != nil ? item.fileName : item.external?.containerName
        PausedBuildAsk.guardStart(of: asked, title: item.titleId, name: item.name, chain: chain, pausedName: { q in
            // two can be « En pause » at once, one on the disk and one of this session: the one asked about
            cachedItems.first { q.fromDisk ? $0.titleId?.uppercased() == q.paused : ChainRunner.sameContainer($0.fileName ?? $0.external?.containerName, q.paused) }?.name
        }) {
            let tid = item.game?.id ?? item.titleId
            let containerURL = item.importEntry.map { URL(fileURLWithPath: $0.id) }
            Self.guardAddOns(of: tid, update: item.importEntry.map { Self.updateFile(for: $0, library: library) } ?? Self.updateFile(forTitleId: tid, library: library), library: library, container: containerURL) {
                // « Contrôle de chaleur »: on a hot phone the alert asks first (Démarrer quand même / Attendre); before it, a .p12 that is not the app's (System/CertProfileCheck.swift)
                CertProfileCheck.guardBuild(item.name) {
                    HeatGate.shared.gate(item.name, titleId: tid, file: asked) { [weak self] in self?.startNow(item, library: library, chain: chain, queue: queue) }
                }
            }
        }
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
        // its file was taken off the device and is still on a source: it comes back first, the paused build waits for it
        if item.importEntry == nil, item.external == nil, let remote = item.remote {
            SourceStore.shared.download(remote)
            notice = String(localized: "Le fichier du jeu n'est plus sur cet appareil : télécharge-le d'abord, le build reprendra ensuite où il en était.")
            return
        }
        // the queue's item goes back to « En cours » in startNow, once the heat alert (if any) said go: cancelled, it stays « En pause »
        start(item, library: library, chain: chain, queue: queue)
    }

    private var startingPlay = false
    private var prepareAskProgramIndex: Int?

    func play(_ item: ShelfItem, programIndex: Int? = nil) {
        // a second tap while a launch starts is no other « Jouer »: the test that launch may be stays armed
        let testWithdrawn = !startingPlay && FlagDoctor.shared.playAsked()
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
        // signed under JIT and opened without it: the boot would say the game is not there (FrameworkCheck.needsJIT)
        if !ExportedGame.isPlayer && FrameworkCheck.needsJIT(titleID: g.id) {
            notice = FrameworkCheck.needsJITReason(hasIdentity: gameapp_identity_status(nil) == 1)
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
                    self.goPlay(g, plan: plan, programIndex: programIndex)
                } else {
                    self.startingPlay = false
                    self.prepareAskProgramIndex = programIndex
                    self.prepareAsk = g
                }
            }
        }
        guard !ExportedGame.isPlayer else { go(); return }
        let ready = { [weak self] in
            guard let self else { return }
            self.renewOldEngine(g, cancelled: { [weak self] in self?.startingPlay = false; givenUp() }, then: go)
        }
        // The game must be the one Documents boots: when its files are in their slot, they are swapped in first (off the main thread, with a visible state).
        Task { [weak self] in
            let (needs, gone, changed, extra) = await Task.detached(priority: .userInitiated) {
                (BuildSlots.needsActivation(g.id),
                 GameSourceFiles.missing(for: g.id).first,
                 GameSourceFiles.changed(for: g.id),
                 GameSourceFiles.missingExtras(for: g.id).first)
            }.value
            if let gone {
                RunJournal.app("jeu \(g.name) : pas lancé, le fichier qu'il lit n'est plus là (\(gone))")
                self?.startingPlay = false
                self?.notice = GameSourceFiles.missingText(name: g.name, file: gone)
                givenUp()
                return
            }
            if let changed {
                RunJournal.app("jeu \(g.name) : pas lancé, le fichier qu'il lit a changé depuis le build (\(changed))")
                self?.startingPlay = false
                self?.notice = GameSourceFiles.changedText(file: changed)
                givenUp()
                return
            }
            let start = { [weak self] in
                guard let self else { return }
                self.askMissingExtra(g, file: extra, cancelled: { [weak self] in self?.startingPlay = false; givenUp() }, then: ready)
            }
            guard needs else { start(); return }
            self?.preparing = g.name
            let outcome = await BuildSlots.ensureActive(titleID: g.id)
            self?.preparing = nil
            if case .failed(let why) = outcome {
                self?.startingPlay = false
                self?.notice = why
                givenUp()
                return
            }
            start()
        }
    }

    /// The engine in this game is from before the compressed libraries and its library is compressed: an earlier engine put back in Réglages, then assembled into the game.  The boot finds that out
    /// once the engine is loaded, and refuses with the code of a game that is not there.
    private static func engineLacksLibrary(_ g: GameEntry) -> Bool {
        let pack = Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: g.flags)).appendingPathComponent(g.id.uppercased())
        let text = try? String(contentsOf: pack.appendingPathComponent("pack.txt"), encoding: .utf8)
        guard OldFrameworkLogic.isPacked(text, size: { name in
            (try? FileManager.default.attributesOfItem(atPath: pack.appendingPathComponent(name).path)[.size] as? NSNumber)?.int64Value
        }) else { return false }
        return OldFrameworkLogic.exports(OldFrameworkLogic.packReader, fileAt: Engine.documents.appendingPathComponent("DmGameProbe.framework/DmGameProbe")) == false
    }

    /// A DLC, or another program of a collection, whose file is gone: the game can start without it, so the player is asked once a session, and decides.
    private func askMissingExtra(_ g: GameEntry, file: String?, cancelled: @escaping () -> Void, then go: @escaping () -> Void) {
        guard let file, !missingExtraAnyway.contains(g.id) else { go(); return }
        RunJournal.app("jeu \(g.name) : un fichier lu par un DLC ou un autre programme n'est plus là (\(file)), question avant de jouer")
        TopPresenter.alertBehindDismissal(
            title: GameSourceFiles.missingExtraTitle,
            message: GameSourceFiles.missingExtraText(name: g.name, file: file),
            actions: [
                .init(title: String(localized: "Jouer quand même")) { [weak self] in self?.missingExtraAnyway.insert(g.id); go() },
                .init(title: String(localized: "Annuler"), kind: .cancel) { cancelled() },
            ], id: "missing-extra-alert", otherwise: go)
    }

    /// A game built before the fix for iOS 26 (`OldFrameworkLogic`), once it is the one in Documents: its engine is assembled again with this app's, then it starts.  Where that cannot be done, or
    /// did not work (the framework is then as it was), the player is told once a session, and decides.
    private func renewOldEngine(_ g: GameEntry, cancelled: @escaping () -> Void, then go: @escaping () -> Void) {
        let ask = { [weak self] in
            guard let self, !self.oldEngineAnyway.contains(g.id) else { go(); return }
            RunJournal.app("jeu \(g.name) : construit avant la correction pour iOS 26 et pas réassemblé, question avant de jouer")
            TopPresenter.alertBehindDismissal(
                title: String(localized: "Ce jeu peut planter au lancement"),
                message: String(localized: "Il a été construit avant une correction pour iOS 26. Reconstruis-le pour l'avoir."),
                actions: [
                    .init(title: String(localized: "Jouer quand même")) { [weak self] in self?.oldEngineAnyway.insert(g.id); go() },
                    .init(title: String(localized: "Annuler"), kind: .cancel) { cancelled() },
                ], id: "old-engine-alert", otherwise: go)   // nothing to present on: never block a game on an alert that cannot show
        }
        guard !Self.engineLacksLibrary(g) else {
            RunJournal.app("jeu \(g.name) : ses shaders sont compressés et son moteur, plus ancien, ne sait pas les lire : pas lancé, à reconstruire")
            notice = EngineRebuildBannerLogic.refusedText
            cancelled()
            return
        }
        switch FrameworkCheck.launchStep(titleID: g.id, flags: g.flags) {
        case .play: go()
        case .reassemble:
            guard let chain, !chain.running else { go(); return }
            // put together by this app's engine already, and still without the fix (no free page for it in this game): once more would change nothing
            guard FrameworkCheck.current().state != .fresh else { ask(); return }
            RunJournal.app("jeu \(g.name) : construit avant la correction pour iOS 26, son moteur est réassemblé avant le lancement")
            preparing = g.name
            chain.reassembleHost(for: g.id) { [weak self] rc in
                self?.preparing = nil
                if rc == 0, FrameworkCheck.launchStep(titleID: g.id, flags: g.flags) == .play { go() } else { ask() }
            }
        case .atRisk: ask()
        }
    }

    /// The play itself, once the shaders question is settled.
    private func goPlay(_ g: GameEntry, skipRefill: Bool = false, plan: ShaderPrep.Plan? = nil, programIndex: Int? = nil) {
        startingPlay = true
        let givenUp = { FlagDoctor.shared.withdrawUnstarted() }
        Task { @MainActor in
            // « Vérification des shaders du démarrage… »: the libraries the engine's boot head needs are compiled again first (seconds when Metal's cache still holds them, a visible bar when it
            // does not: not a black screen). Only for a game with a preparation; « Passer » ends it (Engine/BootRefill.swift)
            if !skipRefill && !self.playAnyway.contains(g.id) {
                await BootRefill.shared.run(game: g, plan: plan)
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
                // a game whose memory goes in files, with too little room really free, asks before it plays (System/DiskRoom.swift); no other tap starts meanwhile
                self.startingPlay = true
                DiskRoom.guardPlay(g, cancelled: { self.startingPlay = false; givenUp() }) {
                    self.startingPlay = false
                    HeatGate.shared.gate(g.name, titleId: g.id, cancelled: givenUp) { [weak self] in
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
    func delete(_ item: ShelfItem, keepSaves: Bool, removeSnapshots: Bool = false, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
        let item = current(item)
        if let why = deleteBlocker(item, chain: chain) { notice = why; return }
        if let path = item.importEntry?.id, GamesFolder.shared.isPreparing(path: path) {
            guard !cancellingBeforeDelete.contains(path) else { return }
            cancellingBeforeDelete.insert(path)
            Task {
                await GamesFolder.shared.cancelPreparingAndWait(forPath: path)
                cancellingBeforeDelete.remove(path)
                if let why = deleteBlocker(item, chain: chain) { notice = why; return }
                delete(item, keepSaves: keepSaves, removeSnapshots: removeSnapshots, library: library, chain: chain, queue: queue)
            }
            return
        }
        guard let g = item.game, keepSaves else {
            deleteNow(item, removeSnapshots: removeSnapshots, library: library, chain: chain, queue: queue)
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
            deleteNow(item, removeSnapshots: removeSnapshots, library: library, chain: chain, queue: queue)
        }
    }

    /// The games whose save is being copied before their deletion.
    private var copyingBeforeDelete: Set<String> = []
    /// Source files whose background normalization is being cancelled before deletion.
    private var cancellingBeforeDelete: Set<String> = []

    private func deleteNow(_ item: ShelfItem, removeSnapshots: Bool, library: LibraryStore, chain: ChainRunner, queue: BuildQueue) {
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
            if remove(Engine.gameDir(g.id), String(localized: "jeu")) { removed.append(String(localized: "jeu")) }
            // its search of the flag doctor ends with it: left open, no other game was ever offered one
            FlagDoctor.shared.gameDeleted(g.id)
            Task.detached(priority: .userInitiated) { BuildSlots.remove(g.id) }
            RunJournal.app("jeu supprimé de la bibliothèque : \(g.id.uppercased()) (dossier games/, emplacement et préparation des shaders en file)")
        }
        if let e = item.importEntry, remove(URL(fileURLWithPath: e.id), String(localized: "fichier")) { removed.append(String(localized: "fichier")) }
        if let ext = item.external { library.removeExternal(ext) }
        // its place in the build queue goes with its file: left « En pause », it kept the same file, added again later, out of the queue
        let file = item.importEntry.map { URL(fileURLWithPath: $0.id).lastPathComponent } ?? item.external?.containerName
        if let file {
            queue.remove(file)
            HeatGate.shared.forget(file: file)
        }
        // If this game owned a paused/partial build in Documents, clean it up so `BuildSlots.blocker()` does not block all other games.
        let tid = (item.game?.id ?? item.titleId)?.uppercased()
        let otherFile = tid.map { tid in
            library.imports.contains { $0.id != item.importEntry?.id && Self.tid(of: $0)?.uppercased() == tid }
                || library.externals.contains { $0.id != item.external?.id && Self.tid(of: $0)?.uppercased() == tid }
        } ?? false
        if let tid, item.game != nil || !otherFile {
            HeatGate.shared.forget(titleId: tid)
        }
        if removeSnapshots, let tid, !otherFile, (item.game != nil || !fm.fileExists(atPath: Engine.gameDir(tid).path)) {
            let saveTid = item.game?.id ?? tid
            var gone = false
            for slot in 1...AccountUsersLogic.maxUsers {
                let snaps = Saves.snapshotsDir(for: saveTid, user: slot)
                // in place: small, and the launch's trash sweep does not look in `Saves/`
                guard fm.fileExists(atPath: snaps.path) else { continue }
                do { try fm.removeItem(at: snaps); gone = true } catch {
                    failed.append("\(String(localized: "copies de sauvegarde")) (\(error.localizedDescription))")
                }
            }
            if gone { removed.append(String(localized: "copies de sauvegarde")) }
        }
        if let tid, !otherFile {
            library.removeExternals(Self.externalAddOns(for: tid, in: library.externals))
        }
        // two files of one game: the build in Documents may be the other one's
        let ofOther = item.game == nil && otherFile && !ChainRunner.sameContainer(BuildSlots.configGame(), file)
        if item.state == .paused || (tid != nil && !ofOther && (BuildSlots.pausedOwner() == tid || (!finishedHere && BuildSlots.owner() == tid && !BuildSlots.activeIsWhole()))) {
            let p = PartialBuild.plan(for: item)
            for f in p.folders {
                // not counted in the message, as before (no name): only what the player asked for is
                if let t = Storage.moveToTrash(f) { trash.append((t, "")) } else { try? fm.removeItem(at: f) }
            }
            for f in p.files + ResumeBuild.continueURLs { try? fm.removeItem(at: f) }
            if item.state == .paused { chain.forgetPause() }
            pauseChanged()
        }
        // a killed build's note for this game goes with it, paused or not: left behind, it refuses every slot change with no banner to dismiss it (C-2.6)
        if let file = item.fileName ?? item.external.map({ $0.containerName }),
           let noted = ResumeBuild.shared.note?.game, ChainRunner.sameContainer(noted, file) {
            ResumeBuild.shared.dismiss()
        }
        // its shaders, once the paused build above is judged (its work folder is what says it was paused).  `shadercache/` stays: it is shared, and what
        // makes a later build of the game quick
        if let tid {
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
    func removeDownload(_ item: ShelfItem, library: LibraryStore, sources: SourceStore, chain: ChainRunner, confirmed: Bool = false) {
        guard let e = item.importEntry else { return }
        if let why = deleteBlocker(item, chain: chain) { notice = why; return }
        let name = URL(fileURLWithPath: e.id).lastPathComponent
        guard sources.files.contains(where: { $0.name.caseInsensitiveCompare(name) == .orderedSame }) else {
            notice = String(localized: "Rien n'est retiré : ce fichier ne vient d'aucune source.")
            return
        }
        // a game built from it still reads it while it runs: the player decides, knowing it
        let readers = GameSourceFiles.readers(of: URL(fileURLWithPath: e.id))
        guard confirmed || readers.isEmpty else {
            TopPresenter.alert(
                title: String(localized: "Retirer ce fichier ?"), message: GameSourceFiles.warning(readers: readers),
                actions: [
                    .init(title: String(localized: "Retirer quand même"), kind: .destructive) { [weak self] in
                        self?.removeDownload(item, library: library, sources: sources, chain: chain, confirmed: true)
                    },
                    .init(title: String(localized: "Annuler"), kind: .cancel),
                ], id: "remove-download-alert", otherwise: { [weak self] in self?.notice = GameSourceFiles.warning(readers: readers) })
            return
        }
        do {
            try FileManager.default.removeItem(atPath: e.id)
        } catch where FileManager.default.fileExists(atPath: e.id) {
            library.refresh()
            notice = String(localized: "« \(item.name) » n'a pas pu être retiré : \(error.localizedDescription)")
            return
        } catch {}
        // the note of a build iOS ended names this file: left behind, it refuses every change of game.  Not when its build left files paused in Documents: without
        // the note they would refuse them with no button left, and the banner's « Écarter » takes both
        if let note = ResumeBuild.shared.note, ChainRunner.sameContainer(note.game, name), ResumeBuild.pauseOwned(by: note, library: library) == nil {
            ResumeBuild.shared.dismiss()
        }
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
