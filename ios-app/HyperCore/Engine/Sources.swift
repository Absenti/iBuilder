import Foundation
import UIKit
import Darwin

// MARK: - Model

/// A game file that lives on a source and may not be on this iPhone yet.
struct RemoteFile: Identifiable, Codable, Hashable {
    var id: String { sourceId + "|" + remote }
    var sourceId: String
    /// the name it gets on this iPhone (with its extension)
    var name: String
    var display: String
    var size: Int64
    /// folder source: the path inside the folder; LAN source: the title id
    var remote: String
    var titleId: String?
    /// LAN: the name the server serves it under (the `.part` is named after it)
    var payload: String?
    /// an iCloud placeholder: listed under its real name, not on the device
    var placeholder = false
}

/// Where games can come from, besides the Files app and « Ouvrir avec »:
/// * `folder`: a folder chosen in the Files app: iCloud Drive, Google Drive, OneDrive, Dropbox, and every
///   network share the Files app can connect to (SMB: a NAS, a PC, a Mac; WebDAV through a provider).
///   The app keeps a bookmark, lists the folder (one level down) and copies a game on request.
/// * `lan`: a HyperForge LAN server (`hc-forge-lan`), reached at the one address the user typed.
/// * `sftp`: a NAS over SFTP (`ibuilder-sftp`): one server, its key pinned, the password or key in the Keychain.
struct GameSource: Identifiable, Codable, Hashable {
    enum Kind: String, Codable { case folder, lan, sftp }
    var id: String
    var kind: Kind
    var name: String
    /// folder: where it is (« iCloud Drive », « Sur ce iPhone »...); lan: `host:port`
    var location: String
    var bookmark: Data?
    var refreshed: Date?
    var count = 0
    var error: String?
    /// Per-source warning from the last listing (e.g. duplicate filenames hidden across subfolders, C2-C-2.23).
    var notice: String?
    /// sftp only
    var sftp: SFTPConfig?
}

struct DownloadState: Equatable {
    var done: Int64 = 0
    var total: Int64 = 0
    var rate: Double = 0
    var etaSeconds: Double? = nil
    var phase = String(localized: "Préparation")
    /// what is being transferred, as the player knows it (the game's displayed name): the title of the system's progress (`BackgroundTransfer`)
    var name: String? = nil
    var fraction: Double { total > 0 ? min(1, Double(done) / Double(total)) : 0 }
}

final class CancelFlag {
    private let lock = NSLock()
    private var flag = false
    private var waiting: NSFileCoordinator?
    var isSet: Bool { lock.lock(); defer { lock.unlock() }; return flag }
    func set() { lock.lock(); flag = true; let c = waiting; lock.unlock(); c?.cancel() }

    /// A coordinated read: the provider first brings an iCloud / network file down whole, a wait that only `set` ends.
    func coordinatedRead<T>(_ url: URL, _ read: (URL) throws -> T) throws -> T {
        let coordinator = NSFileCoordinator()
        lock.lock(); waiting = coordinator; lock.unlock()
        defer { lock.lock(); waiting = nil; lock.unlock() }
        var result: Result<T, Error>?
        var error: NSError?
        if !isSet { coordinator.coordinate(readingItemAt: url, options: [], error: &error) { u in result = Result { try read(u) } } }
        if let result { return try result.get() }
        throw isSet ? SourceError(text: SourceError.cancelledText) : (error as Error?) ?? SourceError(text: String(localized: "lecture refusée"))
    }

    /// Runs a blocking core call that takes an `int *cancel` (SFTP, LAN): a watcher thread copies this flag into the C flag and reports the
    /// growing size of `partPath` twice a second.  The C flag outlives the call (the watcher is joined before it is freed).  One helper for
    /// every such call, so they all cancel and report alike.
    func bridgingToCore(partPath: String?, total: Int64, progress: ((Int64, Int64) -> Void)?,
                        _ body: (UnsafeMutablePointer<Int32>) -> Int32) -> Int32 {
        let stop = CancelFlag()
        let watcherGroup = DispatchGroup()
        let cFlag = UnsafeMutablePointer<Int32>.allocate(capacity: 1)
        cFlag.initialize(to: 0)
        defer {
            stop.set()
            watcherGroup.wait()
            cFlag.deallocate()
        }
        watcherGroup.enter()
        let watcher = Thread { [self] in
            defer { watcherGroup.leave() }
            while !stop.isSet {
                if self.isSet { hc_atomic_store_i32(cFlag, 1) }
                if let progress { progress(partPath.map(SourceStore.liveFileSize(atPath:)) ?? 0, total) }
                for _ in 0..<5 {
                    if stop.isSet { break }
                    Thread.sleep(forTimeInterval: 0.05)
                }
            }
        }
        watcher.start()
        if isSet { hc_atomic_store_i32(cFlag, 1) }
        return body(cFlag)
    }
}

struct SourceError: LocalizedError {
    let text: String
    /// The text of a cancelled transfer.  It is a sentinel the code compares (`isCancelled`), so it stays this
    /// literal; `errorDescription` is where it is translated for the screen.
    static let cancelledText = "annulé"
    var isCancelled: Bool { text == Self.cancelledText }
    var errorDescription: String? { isCancelled ? String(localized: "annulé") : text }
}

// MARK: - Placing a file: clone, else copy

/// What the reference app's `GameImport.Place` does: write to `<dest>.part`, then rename; an APFS clone
/// first (milliseconds, no space), else a copy with progress; the old file is untouched until the new
/// one is whole; free space is checked before a copy, never before a clone.
enum GameImport {
    static let margin: Int64 = 256 << 20
    static let kinds: Set<String> = ["nsp", "xci", "nsz", "xcz", "ncz", "nup"]   // .xcz / .ncz in games/ are turned .nsz there (GamesFolder)

    static func isGameFile(_ name: String) -> Bool {
        kinds.contains((name as NSString).pathExtension.lowercased())
    }

    /// What `place` returned, said for the screen (`place` itself keeps its French words: the self-test writes them to its trace).
    static func howText(_ how: String) -> String {
        switch how {
        case "cloné": String(localized: "cloné")
        case "copié": String(localized: "copié")
        case "déjà là": String(localized: "déjà là")
        default: how
        }
    }

    /// Returns "cloné" or "copié".  `src` is readable (security scope held by the caller).
    static func place(src: URL, dest: URL, expected: Int64, cancel: CancelFlag,
                      progress: @escaping (Int64, Int64) -> Void) throws -> String {
        if src.resolvingSymlinksInPath().standardizedFileURL.path == dest.resolvingSymlinksInPath().standardizedFileURL.path { return "déjà là" }
        let fm = FileManager.default
        try? fm.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
        let part = dest.appendingPathExtension("\(UUID().uuidString.prefix(8)).part")
        try? fm.removeItem(at: part)

        var how = "cloné"
        if clonefile(src.path, part.path, 0) != 0 {
            how = "copié"
            let size = (try? src.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? expected
            let free = Engine.freeBytes
            if free >= 0, free < size + margin {
                throw SourceError(text: String(localized: "Pas assez de place pour copier \(dest.lastPathComponent) : \(byteText(size)) à copier, \(byteText(free)) libres."))
            }
            try copy(src: src, part: part, size: size, cancel: cancel, progress: progress)
        } else {
            let n = (try? part.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? 0
            progress(n, n)
        }
        if cancel.isSet { try? fm.removeItem(at: part); throw SourceError(text: SourceError.cancelledText) }
        // the old file goes only now, atomically so a failed replace never loses the existing file
        do {
            if fm.fileExists(atPath: dest.path) {
                _ = try fm.replaceItemAt(dest, withItemAt: part)
            } else {
                try fm.moveItem(at: part, to: dest)
            }
        } catch {
            try? fm.removeItem(at: part)
            throw error
        }
        return how
    }

    private static func copy(src: URL, part: URL, size: Int64, cancel: CancelFlag,
                             progress: @escaping (Int64, Int64) -> Void) throws {
        let rfd = open(src.path, O_RDONLY)
        guard rfd >= 0 else { throw SourceError(text: String(localized: "lecture impossible : \(src.lastPathComponent) (errno \(errno))")) }
        defer { close(rfd) }
        let wfd = open(part.path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard wfd >= 0 else { throw SourceError(text: String(localized: "écriture impossible : \(part.lastPathComponent) (errno \(errno))")) }
        var wClosed = false
        defer { if !wClosed { close(wfd) } }
        let cap = 4 << 20
        let buf = UnsafeMutableRawPointer.allocate(byteCount: cap, alignment: 16384)
        defer { buf.deallocate() }
        var done: Int64 = 0
        var last = Date.distantPast
        while true {
            if cancel.isSet { close(wfd); wClosed = true; try? FileManager.default.removeItem(at: part); throw SourceError(text: SourceError.cancelledText) }
            let n = read(rfd, buf, cap)
            if n < 0 {
                let err = errno
                if err == EINTR { continue }
                close(wfd); wClosed = true; try? FileManager.default.removeItem(at: part)
                throw SourceError(text: String(localized: "lecture interrompue (errno \(err))"))
            }
            if n == 0 { break }
            var off = 0
            while off < n {
                let w = write(wfd, buf + off, n - off)
                if w < 0 {
                    let err = errno
                    if err == EINTR { continue }
                    close(wfd); wClosed = true; try? FileManager.default.removeItem(at: part)
                    throw SourceError(text: String(localized: "écriture interrompue (errno \(err)) : disque plein ?"))
                }
                off += w
            }
            done += Int64(n)
            if Date().timeIntervalSince(last) > 0.3 { last = Date(); progress(done, size) }
        }
        progress(done, size)
        if size > 0, done < size { close(wfd); wClosed = true; try? FileManager.default.removeItem(at: part); throw SourceError(text: String(localized: "copie incomplète (\(done) sur \(size) octets)")) }
    }
}

// MARK: - Listing a folder

enum FolderScan {
    static let skipNames: Set<String> = ["@eaDir", "#recycle", "#snapshot", "@Recycle", "@Recently-Snapshot", "@__thumb", ".@__thumb", "Exports", "SaveBackups"]
    static let maxSubfolders = 400
    static let maxDepth = 2

    /// Reads the logical size recorded inside a `.name.icloud` plist without triggering an iCloud download.
    static func icloudPlaceholderSize(at url: URL) -> Int64 {
        guard let dict = NSDictionary(contentsOf: url),
              let num = dict["NSURLFileSizeKey"] as? NSNumber else { return 0 }
        return max(0, num.int64Value)
    }

    /// Evicted iCloud Drive files (`SF_DATALESS`) keep their real name without `.icloud` suffix; opening them downloads the whole file.
    static func isDataless(path: String) -> Bool {
        var st = stat()
        return stat(path, &st) == 0 && (st.st_flags & UInt32(SF_DATALESS)) != 0
    }

    /// The folder's own game files and those of its subfolders down to `maxDepth` levels (at most
    /// `maxSubfolders` subfolders in all, by name, the first level first; folder links not entered).
    /// Directory entries only: no file is opened, no iCloud file is downloaded.  A name is listed once,
    /// the top level first.
    ///
    /// `failed`: the root, or a subfolder this app may read, could not be listed (a server gone meanwhile): the list is not whole.
    static func scan(_ root: URL, sourceId: String) -> (files: [RemoteFile], note: String?, failed: Bool) {
        let fm = FileManager.default
        var out: [RemoteFile] = []
        var seen = Set<String>()
        var skippedDuplicates = 0
        var failed = false
        let keys: [URLResourceKey] = [.isDirectoryKey, .fileSizeKey, .isSymbolicLinkKey]

        func entries(_ dir: URL) -> [URL] {
            do {
                return try fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: keys, options: [])
            } catch {
                // a subfolder this account may never read is left out, as before; so is one removed meanwhile, if the source itself is still there
                let code = (error as? CocoaError)?.code
                let gone = code == .fileReadNoSuchFile && fm.fileExists(atPath: root.path)
                if dir == root || (code != .fileReadNoPermission && !gone) { failed = true }
                return []
            }
        }
        func take(_ url: URL, rel: String) {
            var name = url.lastPathComponent
            var placeholder = false
            var isDotICloud = false
            if name.hasPrefix("."), name.hasSuffix(".icloud") {
                name = String(name.dropFirst().dropLast(7))
                placeholder = true
                isDotICloud = true
            } else if name.hasPrefix(".") { return }
            guard GameImport.isGameFile(name), !name.hasSuffix(".part") else { return }
            let v = try? url.resourceValues(forKeys: Set(keys))
            if v?.isSymbolicLink == true { return }
            if !placeholder && isDataless(path: url.path) {
                placeholder = true
            }
            let key = name.lowercased()
            guard seen.insert(key).inserted else { skippedDuplicates += 1; return }
            let size: Int64
            if isDotICloud {
                size = icloudPlaceholderSize(at: url)
            } else {
                let resourceSize = Int64(v?.fileSize ?? 0)
                if resourceSize > 0 {
                    size = resourceSize
                } else {
                    var st = stat()
                    size = stat(url.path, &st) == 0 ? max(0, Int64(st.st_size)) : 0
                }
            }
            let relName = (rel as NSString).deletingLastPathComponent
            let remote = relName.isEmpty ? name : relName + "/" + name
            out.append(RemoteFile(sourceId: sourceId, name: name, display: (name as NSString).deletingPathExtension,
                                  size: size, remote: remote, titleId: titleId(in: name), placeholder: placeholder))
        }

        var subfolders: [URL] = []
        for url in entries(root).sorted(by: { $0.lastPathComponent < $1.lastPathComponent }) {
            let v = try? url.resourceValues(forKeys: Set(keys))
            if v?.isDirectory == true {
                let n = url.lastPathComponent
                if v?.isSymbolicLink != true, !n.hasPrefix("."), !skipNames.contains(n) { subfolders.append(url) }
            } else {
                take(url, rel: url.lastPathComponent)
            }
        }
        var note: String?
        // one level at a time, each sorted by name, until maxDepth or the folder budget runs out
        var level: [(url: URL, rel: String)] = subfolders.map { ($0, $0.lastPathComponent) }
        var budget = maxSubfolders
        var cut = false
        for depth in 1...maxDepth {
            level.sort { $0.rel < $1.rel }
            if level.count > budget { cut = true; level = Array(level.prefix(budget)) }
            budget -= level.count
            var next: [(url: URL, rel: String)] = []
            for sub in level {
                for url in entries(sub.url).sorted(by: { $0.lastPathComponent < $1.lastPathComponent }) {
                    let v = try? url.resourceValues(forKeys: Set(keys))
                    let n = url.lastPathComponent
                    if v?.isDirectory == true {
                        if depth < maxDepth, v?.isSymbolicLink != true, !n.hasPrefix("."), !skipNames.contains(n) {
                            next.append((url, sub.rel + "/" + n))
                        }
                        continue
                    }
                    take(url, rel: sub.rel + "/" + n)
                }
            }
            level = next
        }
        if cut {
            note = String(localized: "Seuls les \(maxSubfolders) premiers sous-dossiers (par nom) ont été lus : choisis un dossier plus étroit.")
        }
        if skippedDuplicates > 0 {
            let extra = skippedDuplicates == 1
                ? String(localized: "1 fichier ignoré : même nom qu'un autre (Documents ne garde qu'un fichier par nom).")
                : String(localized: "\(skippedDuplicates) fichiers ignorés : même nom qu'un autre (Documents ne garde qu'un fichier par nom).")
            note = note.map { $0 + " " + extra } ?? extra
        }
        return (out, note, failed)
    }

    /// `[0100ABCDEF012000]`, `(0100ABCDEF012000)`, or bare `0100...`/`0400...` in a file name.
    static func titleId(in name: String) -> String? {
        GameTitleFormatter.titleId(in: name)
    }
}

// MARK: - The store

/// The sources the user added, the cached list of what they hold (shown at once on the next launch, before
/// any listing), and the downloads in progress.  Nothing here contacts anything until the user adds a
/// source or presses a button: a folder source only reads the folder the Files app gave a bookmark for,
/// a LAN source only talks to the address that was typed.
@MainActor
final class SourceStore: ObservableObject {
    static let shared = SourceStore()
    static let landed = Notification.Name("ibuildernx.source.landed")
    /// when each download's progress was last published (not observed: the throttle of the report closure)
    var progressPublishedAt: [String: TimeInterval] = [:]

    struct QueuedCompanion: Identifiable, Equatable, Codable {
        let baseId: String
        let file: RemoteFile
        var id: String { file.id }
    }

    /// A download paused by the player: its `.part` file stays on disk and its queued companions stay intact until resumed or cancelled.
    struct PausedDownload: Identifiable, Equatable, Codable {
        let file: RemoteFile
        let baseId: String
        var done: Int64
        var total: Int64
        var id: String { file.id }
        var fraction: Double { total > 0 ? min(1, Double(done) / Double(total)) : 0 }
    }

    /// « Mises à jour et DLC »: the updates / DLCs of a game that the sources hold and that are not on this device (`CompanionChoiceLogic.offerable`).
    struct CompanionChoice: Identifiable, Equatable {
        /// the base game being downloaded with them (« Jeu seul » offered); nil: added to a game already here (« Depuis le NAS »)
        let base: RemoteFile?
        /// the base game's title id
        let titleId: String
        /// the game's name, as the sheet titles it
        let title: String
        let companions: [RemoteFile]
        let entries: [CompanionChoiceLogic.Entry]
        var id: String { base.map { "b:" + $0.id } ?? "t:" + titleId }
    }

    @Published private(set) var sources: [GameSource] = []
    /// Moves when `files` changes: what the shelf compares at each call, instead of the list itself.
    private(set) var filesStamp = 0
    @Published private(set) var files: [RemoteFile] = [] { didSet { if files != oldValue { filesStamp &+= 1 } } }
    @Published private(set) var downloads: [String: DownloadState] = [:]
    /// Saved with the sources: a pause survives a relaunch of the app (its `.part` is resumed, not offered again as « Télécharger »).
    @Published private(set) var pausedDownloads: [String: PausedDownload] = [:] {
        didSet { if pausedDownloads != oldValue { save() } }
    }
    @Published private(set) var pausingIds: Set<String> = []
    /// Downloads explicitly cancelled by the player (never set on Pause, backgrounding, or network errors) so `.part` is removed once the worker stops.
    private var cancelledByUser: Set<String> = []
    /// Saved as the pauses are: a paused game's updates / DLCs still wait behind it after a relaunch.
    @Published private(set) var queuedCompanions: [QueuedCompanion] = [] {
        didSet { if queuedCompanions != oldValue { save() } }
    }
    /// A base game asked for while its source holds updates / DLCs not on this device yet, or « Depuis le NAS » for a game already here:
    /// « Mises à jour et DLC » (`CompanionChoiceSheet`, presented once at the root by `CompanionChoicePresenter`) asks which are downloaded.
    @Published var companionChoice: CompanionChoice?
    /// True while `GameSheet` is presented modally on iPhone, so `CompanionChoicePresenter` (and the update / cover pickers asked from that sheet)
    /// waits for `onDismiss` instead of colliding with UIKit's dismissal.
    @Published var deferCompanionChoice = false
    /// True from the appearance of « Mises à jour et DLC » until its `onDismiss`: the 32-bit confirmation its « Télécharger » / « Jeu seul » raises
    /// waits for the sheet to be gone, else the alert is lost in the dismissal and the pending download is stuck without a prompt.
    @Published var companionSheetUp = false
    /// The update / DLC whose download failed and the ones chosen with it that were waiting behind it: the failure alert's « Réessayer ».
    @Published private(set) var retryCompanions: [RemoteFile]?
    @Published private(set) var refreshing = false {
        didSet { if oldValue, !refreshing { runPendingRefresh() } }
    }
    struct Arm32Confirmation: Identifiable {
        let id = UUID()
        let file: RemoteFile
        let companions: [RemoteFile]?
        let message: String
    }

    @Published var lastFailure: String?
    @Published var lastFailedFile: RemoteFile?
    @Published var showFailureAlert = false
    /// Confirmation prompt before transferring a 32-bit ARM base game without an `arch 32` profile or a known 64-bit update.
    @Published var pendingArm32Confirmation: Arm32Confirmation?

    private var cancels: [String: CancelFlag] = [:]
    /// The player stopped the folder import himself: nothing to tell him about it.
    private var importCancelledByPlayer = false
    private var speedTrackers: [String: DownloadSpeedTracker] = [:]
    private var activeBaseIds: [String: String] = [:]
    /// The cancel flag of the listing in flight (`cancelRefresh`).
    private var refreshCancel: CancelFlag?
    /// Sources asked to be listed while another listing ran (a folder added meanwhile): listed once it ends, instead of being skipped with 0 games.
    private var pendingRefresh: [String] = []

    /// Live byte size of a growing `.part` file via POSIX `stat` (unlike `URL.resourceValues`, never cached across ticks).
    nonisolated static func liveFileSize(atPath path: String) -> Int64 {
        var st = stat()
        return stat(path, &st) == 0 ? Int64(st.st_size) : 0
    }

    /// The background task, the screen kept on and the system progress of the transfers are `BackgroundTransfer`'s, for downloads and uploads alike.
    private func updateDownloadKeepAlive() {
        BackgroundTransfer.shared.sync(downloads: downloads, uploads: UploadStore.shared.jobs)
    }

    /// The system transfer task was stopped with the app out of sight: a download that keeps a `.part` (NAS, LAN) is paused, with « Reprendre » and
    /// the updates / DLCs queued behind it; a copy that cannot be resumed (a folder, an import) is cancelled with its own.
    /// A queued update / DLC whose game is not itself paused waits as a paused download too, else it would start by itself out of sight.
    func cancelAllTransfers() {
        for file in files where downloads[file.id] != nil { pause(file) }
        for (id, flag) in cancels where !pausingIds.contains(id) { flag.set() }
        let held = Set(pausedDownloads.keys).union(pausingIds)
        let lost = Set(cancels.keys).subtracting(pausingIds)
        for comp in queuedCompanions where !held.contains(comp.baseId) && !lost.contains(comp.baseId) {
            pausedDownloads[comp.file.id] = PausedDownload(file: comp.file, baseId: comp.baseId, done: 0, total: comp.file.size)
        }
        queuedCompanions.removeAll { !held.contains($0.baseId) }
    }

    private static var storeURL: URL {
        let dir = (try? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true))
            ?? Engine.documents
        return dir.appendingPathComponent("ibuildernx.sources.json")
    }

    private struct Persisted: Codable { var sources: [GameSource]; var files: [RemoteFile]; var paused: [PausedDownload]?; var queued: [QueuedCompanion]? }

    /// The store was there but could not be read at launch: it is copied aside before the first save replaces it.
    private var storeUnread = false

    init() {
        storeUnread = FileManager.default.fileExists(atPath: Self.storeURL.path)
        if let data = try? Data(contentsOf: Self.storeURL), let p = try? JSONDecoder().decode(Persisted.self, from: data) {
            storeUnread = false
            sources = p.sources
            files = p.files
            resolveTitleIds()
            (pausedDownloads, queuedCompanions) = restored(paused: p.paused ?? [], queued: p.queued ?? [])
        }
    }

    /// The pauses and the queue of the last run (`CompanionDownloadScheduler.atLaunch`); nothing starts here.
    private func restored(paused: [PausedDownload], queued: [QueuedCompanion]) -> ([String: PausedDownload], [QueuedCompanion]) {
        func partPath(_ file: RemoteFile) -> String? {
            guard let src = source(file.sourceId), let path = partFilePath(for: file, src: src), FileManager.default.fileExists(atPath: path) else { return nil }
            return path
        }
        func received(_ file: RemoteFile) -> Int64 { partPath(file).map { max(0, min(file.size, Self.liveFileSize(atPath: $0))) } ?? 0 }
        func saved(_ file: RemoteFile, baseId: String, done: Int64) -> CompanionDownloadScheduler.SavedEntry {
            .init(id: file.id, baseId: baseId, done: done, hasSource: source(file.sourceId) != nil, hasPart: partPath(file) != nil,
                  onDevice: Self.localFileDirs.contains { FileManager.default.fileExists(atPath: $0.appendingPathComponent(file.name).path) })
        }
        let plan = CompanionDownloadScheduler.atLaunch(paused: paused.map { saved($0.file, baseId: $0.baseId, done: $0.done) },
                                                       queued: queued.map { saved($0.file, baseId: $0.baseId, done: 0) })
        var held: [String: PausedDownload] = [:]
        for var d in paused where plan.paused.contains(d.id) {
            d.done = received(d.file)
            held[d.id] = d
        }
        for c in queued where plan.parked.contains(c.id) {
            held[c.id] = PausedDownload(file: c.file, baseId: c.baseId, done: received(c.file), total: c.file.size)
        }
        return (held, queued.filter { plan.waiting.contains($0.id) })
    }

    /// The names `resolveTitleIds` last read on this device (`noteLocalGames` brings newer ones); nil before the first read.
    private var localGameNames: Set<String>?

    /// The game files of this device and the games built here.  A built game goes by the file it was built from (`source.txt`): a NAS file it came
    /// from is that game, not an update of it; with no such note, by its folder's id.  Blocking, small reads.
    nonisolated static func readLocalGameNames() -> Set<String> {
        let fm = FileManager.default
        var names = Set<String>()
        for dir in localFileDirs {
            for name in (try? fm.contentsOfDirectory(atPath: dir.path)) ?? [] {
                let source = (name as NSString).pathExtension.isEmpty
                    ? try? String(contentsOf: dir.appendingPathComponent(name).appendingPathComponent("source.txt"), encoding: .utf8) : nil
                names.insert(CompanionChoiceLogic.localGameName(entry: name, sourceNote: source))
            }
        }
        return names
    }

    /// The Library was read again (`LibraryStore.refresh`): a game imported since the NAS was listed makes the update beside it one at once.
    func noteLocalGames(_ names: Set<String>) {
        guard names != localGameNames else { return }
        localGameNames = names
        resolveTitleIds()
    }

    /// Gives each listed file the id it goes by (`CompanionChoiceLogic.resolvedTitleIds`): an update named with its game's id is an update everywhere
    /// (Library, « Mises à jour et DLC », « Depuis le NAS »).  The id read in the file wins over its name (and over the one a LAN server gives, else
    /// kept); without it, read again from the names each time the lists change.
    private func resolveTitleIds() {
        let named = files.map { f in (name: f.name, titleId: f.payload == nil ? FolderScan.titleId(in: f.name) : f.titleId) }
        let local = localGameNames ?? Self.readLocalGameNames()
        localGameNames = local
        let read = files.map { RemoteCovers.shared.fileTitleId(for: $0) }
        let ids = CompanionChoiceLogic.resolvedTitleIds(named, fileIds: read, localNames: local)
        var next = files
        for (i, id) in ids.enumerated() where next[i].payload == nil || read[i] != nil { next[i].titleId = id }
        if next != files { files = next }
    }

    /// `RemoteCovers` read the ids of listed files.
    func noteFileIds() {
        resolveTitleIds()
        save()
    }

    private func save() {
        if storeUnread {
            guard StoreGuard.keepAside(Self.storeURL) else { return }
            storeUnread = false
        }
        // one under way is kept as a pause: an app killed meanwhile forgot the game, and showed the updates that waited behind it alone
        let running = files.filter(canPause).map { PausedDownload(file: $0, baseId: activeBaseIds[$0.id] ?? $0.id, done: 0, total: $0.size) }
        if let data = try? JSONEncoder().encode(Persisted(sources: sources, files: files, paused: pausedDownloads.values + running, queued: queuedCompanions)) {
            try? data.write(to: Self.storeURL, options: .atomic)
        }
    }

    func source(_ id: String) -> GameSource? { sources.first { $0.id == id } }
    func files(of id: String) -> [RemoteFile] { files.filter { $0.sourceId == id } }

    /// « Se trouve : » for a game row (« Dans iCloud Drive », « Sur le réseau local »).
    func whereText(_ file: RemoteFile) -> String {
        guard let s = source(file.sourceId) else { return String(localized: "dans le cloud") }
        switch s.kind {
        case .lan: return String(localized: "Sur le réseau local")
        case .sftp: return String(localized: "Sur la NAS (SFTP)")
        case .folder: return s.location
        }
    }

    // MARK: Add / remove

    /// A folder picked in the Files app (security scope held by the picker for this call).
    func addFolder(_ url: URL) {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard let bookmark = try? url.bookmarkData(options: [], includingResourceValuesForKeys: nil, relativeTo: nil) else {
            lastFailedFile = nil
            lastFailure = String(localized: "Dossier refusé : iOS n'a pas donné de signet pour « \(url.lastPathComponent) ».")
            showFailureAlert = true
            return
        }
        // the same folder again: a new bookmark of it rarely has the same bytes, so its resolved path is compared too
        let path = url.standardizedFileURL.path
        let already = sources.first { s in
            guard s.kind == .folder, let b = s.bookmark else { return false }
            if b == bookmark { return true }
            var stale = false
            return (try? URL(resolvingBookmarkData: b, options: [], relativeTo: nil, bookmarkDataIsStale: &stale))?.standardizedFileURL.path == path
        }
        if let already {
            lastFailedFile = nil
            lastFailure = String(localized: "Ce dossier est déjà dans tes sources (« \(already.name) »).")
            showFailureAlert = true
            return
        }
        let id = "folder" + String(Int(Date().timeIntervalSince1970))
        sources.append(GameSource(id: id, kind: .folder, name: url.lastPathComponent,
                                  location: Self.providerName(of: url), bookmark: bookmark))
        save()
        refresh(id)
    }

    func addLAN(host: String, name: String) {
        let h = host.trimmingCharacters(in: .whitespaces)
        guard h.contains(":"), h.count > 3 else {
            lastFailedFile = nil
            lastFailure = String(localized: "Adresse invalide : écris hôte:port (par exemple 192.168.1.20:55971).")
            showFailureAlert = true
            return
        }
        let id = "lan" + String(Int(Date().timeIntervalSince1970))
        sources.append(GameSource(id: id, kind: .lan, name: name.isEmpty ? h : name, location: h))
        save()
        refresh(id)
    }

    /// A NAS over SFTP.  The secret (password, or private key text) and its passphrase go to the Keychain, never to the sources file.
    @discardableResult
    /// `listNow` false: no listing of its games (the exported app keeps a NAS only to send its saves to).
    private func alertPassphraseKeychainFailure(_ status: OSStatus) {
        lastFailedFile = nil
        lastFailure = String(localized: "Impossible d'enregistrer la phrase secrète de la clé SSH dans le Trousseau : elle sera redemandée au prochain lancement.")
        showFailureAlert = true
        RunJournal.app("NAS : Trousseau refusé pour la phrase secrète (code \(status))")
    }

    func addSFTP(_ cfg: SFTPConfig, secret: String, passphrase: String, name: String, listNow: Bool = true) -> String {
        let id = "sftp" + String(Int(Date().timeIntervalSince1970))
        let stored = SFTPSecrets.set(secret, source: id, field: "secret")
        let passStored = SFTPSecrets.set(passphrase, source: id, field: "passphrase")
        if stored != errSecSuccess {
            lastFailedFile = nil
            lastFailure = String(localized: "Le Trousseau a refusé le mot de passe ou la clé (code \(stored)) : il reste en mémoire jusqu'à la fermeture de l'app, et n'est écrit nulle part ; saisis-le à nouveau au prochain lancement.")
            showFailureAlert = true
            RunJournal.app("NAS : Trousseau refusé (code \(stored))")
        }
        if passStored != errSecSuccess {
            if stored == errSecSuccess { alertPassphraseKeychainFailure(passStored) }
            else { RunJournal.app("NAS : Trousseau refusé pour la phrase secrète (code \(passStored))") }
        }
        sources.append(GameSource(id: id, kind: .sftp, name: name.isEmpty ? cfg.host : name, location: cfg.label, sftp: cfg))
        save()
        if listNow { refresh(id) }
        return id
    }

    /// Edits a NAS: an empty `secret` keeps the one in the Keychain (a passphrase typed alone still replaces the stored key's); an empty `name`
    /// shows the host, as `addSFTP` does.
    func updateSFTP(_ id: String, _ cfg: SFTPConfig, secret: String, passphrase: String, name: String, listNow: Bool = true) {
        guard let i = sources.firstIndex(where: { $0.id == id }) else { return }
        if secret.isEmpty, cfg.auth == "key", !passphrase.isEmpty {
            let passStored = SFTPSecrets.set(passphrase, source: id, field: "passphrase")
            if passStored != errSecSuccess { alertPassphraseKeychainFailure(passStored) }
        }
        if !secret.isEmpty {
            let stored = SFTPSecrets.set(secret, source: id, field: "secret")
            let passStored = SFTPSecrets.set(passphrase, source: id, field: "passphrase")
            if stored != errSecSuccess {
                lastFailedFile = nil
                lastFailure = String(localized: "Le Trousseau a refusé le mot de passe ou la clé (code \(stored)) : il reste en mémoire jusqu'à la fermeture de l'app, et n'est écrit nulle part ; saisis-le à nouveau au prochain lancement.")
                showFailureAlert = true
                RunJournal.app("NAS : Trousseau refusé (code \(stored))")
            }
            if passStored != errSecSuccess {
                if stored == errSecSuccess { alertPassphraseKeychainFailure(passStored) }
                else { RunJournal.app("NAS : Trousseau refusé pour la phrase secrète (code \(passStored))") }
            }
        }
        sources[i].name = name.isEmpty ? cfg.host : name
        sources[i].sftp = cfg
        sources[i].location = cfg.label
        sources[i].error = nil
        sources[i].notice = nil
        save()
        if listNow { refresh(id) }
    }

    /// « Oublier la clé du serveur » : the pin goes; nothing is sent to that server until the user trusts a key again.
    func forgetHostKey(_ id: String) {
        guard let i = sources.firstIndex(where: { $0.id == id }), sources[i].sftp != nil else { return }
        sources[i].sftp?.hostKey = ""
        sources[i].sftp?.hostKeyAlgorithm = ""
        sources[i].error = String(localized: "clé du serveur oubliée : vérifie le serveur de nouveau")
        sources[i].notice = nil
        files.removeAll { $0.sourceId == id }
        resolveTitleIds()
        save()
    }

    func remove(_ id: String) {
        let prefix = id + "|"
        for fileId in downloads.keys where fileId.hasPrefix(prefix) {
            cancels[fileId]?.set()
        }
        RemoteCovers.shared.cancelRunning(sourceId: id)
        let uploadSuffix = "|" + id
        for jobId in UploadStore.shared.jobs.keys where jobId.hasSuffix(uploadSuffix) {
            UploadStore.shared.cancel(jobId: jobId)
        }
        // before the lists are emptied: they say which files were this source's
        removeLANParts(of: id)
        queuedCompanions.removeAll { $0.file.sourceId == id }
        pausedDownloads = pausedDownloads.filter { $0.value.file.sourceId != id }
        pausingIds = pausingIds.filter { !$0.hasPrefix(prefix) }
        if let c = companionChoice, c.base?.sourceId == id || c.companions.contains(where: { $0.sourceId == id }) { companionChoice = nil }
        if pendingArm32Confirmation?.file.sourceId == id { pendingArm32Confirmation = nil }
        retryCompanions?.removeAll { $0.sourceId == id }
        pendingRefresh.removeAll { $0 == id }
        if source(id)?.kind == .sftp { SFTPSecrets.delete(source: id) }
        // Remove any abandoned resumable `.part` downloads for this source so gigabytes are not left orphaned.
        let sftpTmp = Engine.documents.appendingPathComponent("tmp/sftp/\(id)", isDirectory: true)
        try? FileManager.default.removeItem(at: sftpTmp)
        sources.removeAll { $0.id == id }
        files.removeAll { $0.sourceId == id }
        resolveTitleIds()
        save()
        updateDownloadKeepAlive()
    }

    /// What « Retirer » says, with what it erases (`remove`).
    func removalMessage(_ src: GameSource) -> String {
        let bytes = unfinishedBytes(of: src.id)
        let uploadSuffix = "|" + src.id
        return SourceRemovalLogic.message(name: src.name, sftp: src.kind == .sftp, lost: bytes > 0 ? byteText(bytes) : nil,
                                          sending: UploadStore.shared.jobs.keys.contains { $0.hasSuffix(uploadSuffix) })
    }

    /// The bytes already received of this source's unfinished downloads, which `remove` erases: the `.part` files of a NAS or a computer, and the
    /// copies under way from a folder.
    private func unfinishedBytes(of id: String) -> Int64 {
        guard let src = source(id) else { return 0 }
        switch src.kind {
        case .folder:
            return files.filter { $0.sourceId == id }.reduce(0) { $0 + (downloads[$1.id]?.done ?? 0) }
        case .sftp:
            let dir = Engine.documents.appendingPathComponent("tmp/sftp/\(id)", isDirectory: true).path
            let names = (try? FileManager.default.contentsOfDirectory(atPath: dir)) ?? []
            return names.reduce(0) { $0 + Self.liveFileSize(atPath: dir + "/" + $1) }
        case .lan:
            return lanParts(of: id).reduce(0) { $0 + Self.liveFileSize(atPath: $1) }
        }
    }

    /// The `.part` files of a computer of the local network are kept by title, not by source (`tmp/lan/<title id>/`): those of this source's files and
    /// pauses go with it, but not one another source is downloading, or holds paused or queued.
    private func removeLANParts(of id: String) {
        for path in lanParts(of: id) { try? FileManager.default.removeItem(atPath: path) }
    }

    private func lanParts(of id: String) -> Set<String> {
        guard let src = source(id), src.kind == .lan else { return [] }
        let held = pausedDownloads.values.map(\.file) + queuedCompanions.map(\.file) + files.filter { downloads[$0.id] != nil }
        let mine = (files + held).filter { $0.sourceId == id }.compactMap { partFilePath(for: $0, src: src) }
        let others = held.filter { $0.sourceId != id }.compactMap { file in source(file.sourceId).flatMap { partFilePath(for: file, src: $0) } }
        return Set(mine).subtracting(others)
    }

    // MARK: Listing

    /// Stops the listing in flight (a LAN server that accepts but never answers would hold it for a minute) and the covers read after it.
    /// What was listed before stays; the source being listed keeps its previous list and state.
    func cancelRefresh() {
        pendingRefresh.removeAll()
        refreshCancel?.set()
        RemoteCovers.shared.cancelRunning()
    }

    func refreshAll() {
        guard !refreshing else { return }
        let list = sources
        guard !list.isEmpty else { return }
        refreshing = true
        let cancel = CancelFlag()
        refreshCancel = cancel
        Task {
            defer { refreshing = false; if refreshCancel === cancel { refreshCancel = nil } }
            for src in list {
                if cancel.isSet { break }
                let (found, failure, note) = await Task.detached(priority: .utility) {
                    switch src.kind {
                    case .folder: return Self.listFolder(src)
                    case .lan: return Self.listLAN(src, cancel: cancel)
                    case .sftp: return Self.listSFTP(src, cancel: cancel)
                    }
                }.value
                if cancel.isSet || failure == SourceError.cancelledText { break }   // nothing of the cancelled listing is applied
                // a source removed while the loop was listing another one: nothing of it comes back
                guard let i = self.sources.firstIndex(where: { $0.id == src.id }) else { continue }
                if failure == nil {
                    self.files.removeAll { $0.sourceId == src.id }
                    self.files.append(contentsOf: found)
                    self.resolveTitleIds()
                    self.sources[i].refreshed = Date()
                    self.sources[i].count = found.count
                }
                self.sources[i].error = failure
                self.sources[i].notice = failure == nil ? note : nil
                self.putFailingSourcesLast()
                self.save()
                // the covers of the games that are only here, as `refresh(id)` does
                if failure == nil { RemoteCovers.shared.scan(sourceId: src.id) }
            }
        }
    }

    func refresh(_ id: String) {
        guard let src = source(id) else { return }
        guard !refreshing else {
            if !pendingRefresh.contains(id) { pendingRefresh.append(id) }
            return
        }
        refreshing = true
        let cancel = CancelFlag()
        refreshCancel = cancel
        Task.detached(priority: .utility) {
            var found: [RemoteFile] = []
            var failure: String?
            var note: String?
            switch src.kind {
            case .folder:
                (found, failure, note) = Self.listFolder(src)
            case .lan:
                (found, failure, note) = Self.listLAN(src, cancel: cancel)
            case .sftp:
                (found, failure, note) = Self.listSFTP(src, cancel: cancel)
            }
            let cancelled = cancel.isSet || failure == SourceError.cancelledText
            await MainActor.run {
                if self.refreshCancel === cancel { self.refreshCancel = nil }
                if cancelled {
                    self.refreshing = false
                    return
                }
                if let i = self.sources.firstIndex(where: { $0.id == id }) {
                    if failure == nil {
                        self.files.removeAll { $0.sourceId == id }
                        self.files.append(contentsOf: found)
                        self.resolveTitleIds()
                        self.sources[i].refreshed = Date()
                        self.sources[i].count = found.count
                    }
                    self.sources[i].error = failure
                    self.sources[i].notice = failure == nil ? note : nil
                    self.putFailingSourcesLast()
                }
                self.refreshing = false
                self.save()
                // the covers of the games that are only here, read from the head of their files (never the whole file)
                if failure == nil { RemoteCovers.shared.scan(sourceId: id) }
            }
        }
    }

    private func putFailingSourcesLast() {
        files = RemoteBaseShelfLogic.failingLast(files, failing: Set(sources.filter { $0.error != nil }.map(\.id)), sourceId: \.sourceId)
    }

    /// The next source waiting for `refresh` (called when a listing ends; on the next turn, so the ending listing has finished its own updates).
    private func runPendingRefresh() {
        guard !pendingRefresh.isEmpty else { return }
        Task { @MainActor in
            // a source removed since it was queued is skipped, so it never holds back the ones behind it
            while !self.refreshing, !self.pendingRefresh.isEmpty {
                let next = self.pendingRefresh.removeFirst()
                if self.source(next) != nil { self.refresh(next); return }
            }
        }
    }

    nonisolated private static func listFolder(_ src: GameSource) -> ([RemoteFile], String?, String?) {
        guard let bookmark = src.bookmark else { return ([], String(localized: "son signet est perdu : retire ce dossier et ajoute-le à nouveau"), nil) }
        var stale = false
        guard let url = try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else {
            return ([], String(localized: "dossier inaccessible : rebranche le disque ou vérifie le partage, sinon retire ce dossier et ajoute-le à nouveau"), nil)
        }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard FileManager.default.isReadableFile(atPath: url.path) else {
            return ([], String(localized: "dossier illisible (le serveur ou le service est-il joignable ?)"), nil)
        }
        let r = FolderScan.scan(url, sourceId: src.id)
        // half a listing never replaces the saved one
        if r.failed { return ([], String(localized: "dossier illisible (le serveur ou le service est-il joignable ?)"), nil) }
        return (r.files, nil, r.note)
    }

    /// `cancel` stops the connect, the HELLO and the listing (`ibuilder_lan_list_cancellable`); a cancelled listing fails with `SourceError.cancelledText`.
    nonisolated private static func listLAN(_ src: GameSource, cancel: CancelFlag) -> ([RemoteFile], String?, String?) {
        var cap = 64 * 1024
        var text = ""
        for _ in 0..<2 {
            var buf = [CChar](repeating: 0, count: cap)
            let n = cancel.bridgingToCore(partPath: nil, total: 0, progress: nil) { flag in
                ibuilder_lan_list_cancellable(src.location, flag, &buf, Int32(cap))
            }
            if n == SFTP.cancelled { return ([], SourceError.cancelledText, nil) }
            if n < 0 { return ([], Engine.lastError(), nil) }
            if Int(n) >= cap { cap = Int(n) + 1; continue }
            text = String(cString: buf)
            break
        }
        var out: [RemoteFile] = []
        var ignored = 0
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 5, let size = Int64(f[4]) else { continue }
            let remoteID = f[0].trimmingCharacters(in: .whitespacesAndNewlines)
            guard !remoteID.isEmpty, !remoteID.contains("/"), !remoteID.contains("\\"),
                  !remoteID.contains(".."), remoteID != "." else { ignored += 1; continue }
            let payloadName = (f[3] as NSString).lastPathComponent
            guard !payloadName.isEmpty, payloadName != ".", payloadName != ".." else { ignored += 1; continue }
            let ext = (payloadName as NSString).pathExtension.lowercased()
            guard GameImport.kinds.contains(ext) else { ignored += 1; continue }
            let safeRaw = f[1]
                .replacingOccurrences(of: "/", with: "-")
                .replacingOccurrences(of: "\\", with: "-")
                .replacingOccurrences(of: "..", with: "-")
            let safe = safeRaw.hasPrefix(".") ? "_" + safeRaw.dropFirst() : safeRaw
            out.append(RemoteFile(sourceId: src.id, name: "\(safe) [\(remoteID.uppercased())].\(ext)", display: f[1], size: size,
                                  remote: remoteID, titleId: remoteID.uppercased(), payload: payloadName))
        }
        let note: String? = ignored == 0 ? nil
            : ignored == 1 ? String(localized: "1 jeu du serveur ignoré : sa charge utile n'est pas un .nsp, .xci, .nsz ou .nup.")
            : String(localized: "\(ignored) jeux du serveur ignorés : leur charge utile n'est pas un .nsp, .xci, .nsz ou .nup.")
        return (out, nil, note)
    }

    /// `cancel`: as for `listLAN`.
    nonisolated private static func listSFTP(_ src: GameSource, cancel: CancelFlag) -> ([RemoteFile], String?, String?) {
        guard let cfg = src.sftp else { return ([], String(localized: "réglages de la NAS perdus : retire cette source et ajoute-la à nouveau"), nil) }
        guard !cfg.hostKey.isEmpty else { return ([], String(localized: "la clé du serveur n'est pas enregistrée : ouvre la source et vérifie le serveur"), nil) }
        guard let secret = SFTPSecrets.get(source: src.id, field: "secret") else {
            return ([], String(localized: "le mot de passe ou la clé n'est plus dans le Trousseau : ouvre la source et saisis-le à nouveau"), nil)
        }
        switch SFTP.list(cfg, secret: secret, passphrase: SFTPSecrets.get(source: src.id, field: "passphrase"), cancel: cancel) {
        case .failure(let e): return ([], e.isCancelled ? SourceError.cancelledText : e.localizedDescription, nil)
        case .success(let l):
            var out: [RemoteFile] = []
            var ignored = 0
            var skippedDuplicates = 0
            var seen = Set<String>()
            for f in l.files {
                let name = (f.rel as NSString).lastPathComponent
                guard GameImport.isGameFile(name), !name.hasSuffix(".part") else { ignored += 1; continue }
                guard seen.insert(name.lowercased()).inserted else { skippedDuplicates += 1; continue }
                out.append(RemoteFile(sourceId: src.id, name: name, display: (name as NSString).deletingPathExtension, size: f.size,
                                      remote: f.path, titleId: FolderScan.titleId(in: name)))
            }
            var note = l.note
            if skippedDuplicates > 0 {
                let extra = skippedDuplicates == 1
                    ? String(localized: "1 fichier ignoré : même nom qu'un autre (Documents ne garde qu'un fichier par nom).")
                    : String(localized: "\(skippedDuplicates) fichiers ignorés : même nom qu'un autre (Documents ne garde qu'un fichier par nom).")
                note = note.map { $0 + " " + extra } ?? extra
            }
            return (out, nil, note)
        }
    }

    nonisolated static func providerName(of url: URL) -> String {
        let p = url.path
        if p.contains("com~apple~CloudDocs") || p.contains("iCloud") { return "iCloud Drive" }
        if p.contains("GoogleDrive") || p.lowercased().contains("google") { return "Google Drive" }
        if p.contains("OneDrive") { return "OneDrive" }
        if p.lowercased().contains("dropbox") { return "Dropbox" }
        if p.contains("File Provider Storage") || p.contains("FileProvider") { return String(localized: "Fichiers") }
        return String(localized: "Sur cet appareil")
    }

    // MARK: Download

    func isDownloading(_ file: RemoteFile) -> Bool { downloads[file.id] != nil }
    func isPaused(_ file: RemoteFile) -> Bool { pausedDownloads[file.id] != nil }
    func isPausing(_ file: RemoteFile) -> Bool { pausingIds.contains(file.id) }
    func canPause(_ file: RemoteFile) -> Bool {
        guard downloads[file.id] != nil, let src = source(file.sourceId) else { return false }
        return partFilePath(for: file, src: src) != nil
    }

    /// Pauses an active download without deleting its `.part` file or clearing queued updates / DLCs.
    func pause(_ file: RemoteFile) {
        guard canPause(file), var st = downloads[file.id], !pausingIds.contains(file.id) else { return }
        pausingIds.insert(file.id)
        cancelledByUser.remove(file.id)
        st.phase = String(localized: "Mise en pause…")
        downloads[file.id] = st
        RunJournal.app("download pause requested: \(file.name)")
        cancels[file.id]?.set()
    }

    /// Resumes a paused download from its `.part` file (SFTP / LAN) and drains any queued companions waiting on it.
    func resume(_ file: RemoteFile) {
        guard let paused = pausedDownloads.removeValue(forKey: file.id) else { return }
        RunJournal.app("download resumed: \(file.name)")
        let parentId = paused.baseId == paused.file.id ? nil : paused.baseId
        if !startDownload(paused.file, companions: nil, parentBaseId: parentId) {
            pausedDownloads[file.id] = paused
            return
        }
        drainNextCompanion()
    }

    func cancel(_ file: RemoteFile) {
        if let paused = pausedDownloads.removeValue(forKey: file.id) {
            removePartFile(for: paused.file, src: source(paused.file.sourceId))
            if CompanionDownloadScheduler.shouldDropQueuedCompanionsOnCancel(isBase: Self.isBase(paused.file)) {
                queuedCompanions.removeAll { $0.baseId == paused.baseId || $0.file.id == paused.file.id }
                for (_, comp) in pausedDownloads where comp.baseId == paused.baseId {
                    removePartFile(for: comp.file, src: source(comp.file.sourceId))
                }
                pausedDownloads = pausedDownloads.filter { $0.value.baseId != paused.baseId }
                cancelRunningCompanions(ofBase: paused.baseId, except: file.id)
            }
            RunJournal.app("paused download cancelled: \(file.name)")
            drainNextCompanion()
            updateDownloadKeepAlive()
            return
        }
        pausingIds.remove(file.id)
        cancelledByUser.insert(file.id)
        cancels[file.id]?.set()
        let baseId = activeBaseIds[file.id] ?? file.id
        if CompanionDownloadScheduler.shouldDropQueuedCompanionsOnCancel(isBase: Self.isBase(file)) {
            queuedCompanions.removeAll { $0.baseId == baseId || $0.file.id == file.id }
            for (_, comp) in pausedDownloads where comp.baseId == baseId {
                removePartFile(for: comp.file, src: source(comp.file.sourceId))
            }
            pausedDownloads = pausedDownloads.filter { $0.value.baseId != baseId }
            // its updates / DLCs already running beside it (up to 3 in parallel) stop too: they would land without their game
            cancelRunningCompanions(ofBase: baseId, except: file.id)
        } else {
            queuedCompanions.removeAll { $0.file.id == file.id }
        }
    }

    /// Sets the cancel flag of every running download queued behind `baseId` (its companions), but `except`'s.
    private func cancelRunningCompanions(ofBase baseId: String, except: String) {
        for (id, base) in activeBaseIds where base == baseId && id != except {
            pausingIds.remove(id)
            cancelledByUser.insert(id)
            cancels[id]?.set()
        }
    }

    private func removePartFile(for file: RemoteFile, src: GameSource?) {
        guard let src, let path = partFilePath(for: file, src: src) else { return }
        try? FileManager.default.removeItem(atPath: path)
    }

    /// The bytes the downloads under way and the paused ones still have to write (`id` left out): the free space a new one may count on is
    /// what remains after them, else up to 4 parallel downloads each pass the check alone and fill the disk together.
    private func bytesStillComing(excluding id: String) -> Int64 {
        let running = downloads.reduce(Int64(0)) { sum, kv in
            kv.key == "import|folder" || kv.key == id ? sum : sum + max(0, kv.value.total - kv.value.done)
        }
        let paused = pausedDownloads.values.reduce(Int64(0)) { sum, p in
            p.id == id ? sum : sum + max(0, p.total - p.done)
        }
        return running + paused
    }

    func cancelQueued(_ comp: QueuedCompanion) {
        queuedCompanions.removeAll { $0.id == comp.id }
        updateDownloadKeepAlive()
    }

    private func partFilePath(for file: RemoteFile, src: GameSource) -> String? {
        if src.kind == .sftp {
            return Engine.documents.appendingPathComponent("tmp/sftp/\(src.id)/\(file.name).part").path
        }
        if src.kind == .lan, let payload = file.payload, !payload.isEmpty {
            return Engine.documents.appendingPathComponent("tmp/lan/\(file.remote)/\(payload).part").path
        }
        return nil
    }

    private func remainingBytes(for file: RemoteFile, src: GameSource) -> Int64 {
        if let partPath = partFilePath(for: file, src: src) {
            let existing = Self.liveFileSize(atPath: partPath)
            return max(0, file.size - existing)
        }
        return file.size
    }

    private func drainNextCompanion() {
        let pausedBaseIds = Set(pausedDownloads.keys).union(pausingIds)
        while true {
            let activeCount = downloads.keys.filter { $0 != "import|folder" }.count
            let entries = queuedCompanions.map { CompanionDownloadScheduler.QueueEntry(id: $0.id, baseId: $0.baseId) }
            let nextIndices = CompanionDownloadScheduler.nextIndicesToStart(
                queue: entries,
                activeCount: activeCount,
                pausedBaseIds: pausedBaseIds
            )
            guard let idx = nextIndices.first else { return }
            let entry = queuedCompanions.remove(at: idx)
            // one already here, or that cannot start (its source gone, no room), is out of the queue: the next ones still get their turn, else
            // they wait « En attente » for good when nothing else runs to drain again
            if stillMissing(entry.file) { _ = startDownload(entry.file, companions: nil, parentBaseId: entry.baseId) }
        }
    }

    /// A base game whose source holds updates / DLCs not on this device yet does not start: the player chooses them first in « Mises à jour
    /// et DLC » (`companionChoice`, presented at the root whichever view asked).  Anything else starts at once, as before: a base game with
    /// nothing to choose, an update or a DLC asked for by itself.
    func download(_ file: RemoteFile, includeCompanions: Bool = true) {
        if pausedDownloads[file.id] != nil {
            resume(file)
            return
        }
        guard includeCompanions else {
            if let confirm = arm32Confirmation(for: file, companions: nil, selectedUpdates: []) {
                pendingArm32Confirmation = confirm
                return
            }
            _ = startDownload(file, companions: nil, parentBaseId: nil)
            return
        }
        guard downloads[file.id] == nil, source(file.sourceId) != nil else { return }
        if let choice = pendingChoice(for: file) {
            RunJournal.app("download waits for the choice of updates / DLCs: \(file.name) (\(choice.companions.count) offered)")
            companionChoice = choice
        } else {
            if let confirm = arm32Confirmation(for: file, companions: [], selectedUpdates: []) {
                pendingArm32Confirmation = confirm
                return
            }
            _ = startDownload(file, companions: [], parentBaseId: nil)
        }
    }

    /// The base game and the updates / DLCs the player checked in « Mises à jour et DLC » (« Jeu seul »: none); the others stay on the source,
    /// still offered by « Ajouter mise à jour ou DLC… › Depuis le NAS ».
    func download(_ file: RemoteFile, companions chosen: [RemoteFile]) {
        if companionChoice?.base?.id == file.id { companionChoice = nil }
        let selectedUpdates = chosen.filter { f in
            let tid = (f.titleId ?? FolderScan.titleId(in: f.name)) ?? ""
            if case .update = ContentKind.of(titleId: tid) { return true }
            return false
        }
        if let confirm = arm32Confirmation(for: file, companions: chosen, selectedUpdates: selectedUpdates) {
            pendingArm32Confirmation = confirm
            return
        }
        startChosenDownload(file, companions: chosen)
    }

    /// Proceeds with a 32-bit ARM download after the user confirmed « Télécharger quand même ».
    func confirmPendingArm32Download() {
        guard let confirm = pendingArm32Confirmation else { return }
        pendingArm32Confirmation = nil
        RunJournal.app("32-bit ARM download confirmed by user: \(confirm.file.name)")
        if let chosen = confirm.companions {
            startChosenDownload(confirm.file, companions: chosen)
        } else {
            _ = startDownload(confirm.file, companions: nil, parentBaseId: nil)
        }
    }

    /// Cancels a pending 32-bit ARM confirmation without transferring anything.
    func cancelPendingArm32Download() {
        if let confirm = pendingArm32Confirmation {
            RunJournal.app("32-bit ARM download cancelled by user before transfer: \(confirm.file.name)")
        }
        pendingArm32Confirmation = nil
    }

    private func startChosenDownload(_ file: RemoteFile, companions chosen: [RemoteFile]) {
        let skipped = pendingChoice(for: file)?.companions.filter { c in !chosen.contains(where: { $0.id == c.id }) } ?? []
        RunJournal.app("companions chosen for \(file.name): \(chosen.isEmpty ? "none" : chosen.map(\.name).joined(separator: ", "))"
            + (skipped.isEmpty ? "" : "; left on the source: \(skipped.map(\.name).joined(separator: ", "))"))
        _ = startDownload(file, companions: chosen, parentBaseId: nil)
    }

    /// Returns a confirmation prompt when `file` is a 32-bit ARM base game without an `arch 32` profile and without a known 64-bit update
    /// (selected, local on the iPhone, downloading, or queued). Never blocks unconditionally.
    private func arm32Confirmation(for file: RemoteFile, companions: [RemoteFile]?, selectedUpdates: [RemoteFile]) -> Arm32Confirmation? {
        let baseTid = (file.titleId ?? FolderScan.titleId(in: file.name))?.uppercased()
        let activeIds = Set(downloads.keys).union(pausedDownloads.keys)
        var activeTitleIds: [String?] = files.filter { activeIds.contains($0.id) }.map { $0.titleId ?? FolderScan.titleId(in: $0.name) }
        activeTitleIds.append(contentsOf: queuedCompanions.map { $0.file.titleId ?? FolderScan.titleId(in: $0.file.name) })
        let hasLocalOrActive = CompanionChoiceLogic.hasLocalOrActiveUpdate(baseTitleId: baseTid, localNames: Self.localNames(), activeTitleIds: activeTitleIds)
        let hasOtherSourceUpdate: Bool = {
            guard let baseTid, !baseTid.isEmpty, case .base = ContentKind.of(titleId: baseTid) else { return false }
            return files.contains { f in
                guard f.sourceId != file.sourceId else { return false }
                let tid = (f.titleId ?? FolderScan.titleId(in: f.name))?.uppercased()
                if case .update(let of) = ContentKind.of(titleId: tid), of == baseTid { return true }
                return false
            }
        }()
        let decision = RemoteCovers.shared.arm32DownloadDecision(
            for: file,
            selectedUpdates: selectedUpdates,
            hasLocalOrActiveUpdate: hasLocalOrActive,
            hasUpdateOnOtherSource: hasOtherSourceUpdate
        )
        guard case .confirm(let reason) = decision else { return nil }
        RunJournal.app("32-bit ARM download asks confirmation (\(reason)): \(file.name)")
        return Arm32Confirmation(
            file: file,
            companions: companions,
            message: String(localized: "\(file.display) : \(RemoteCovers.arm32WarningMessage(for: reason))")
        )
    }

    /// « Depuis le NAS » (a game already here) and « Réessayer »: the checked updates / DLCs, one after the other, the free space counted for all.
    func downloadCompanions(_ chosen: [RemoteFile], titleId: String) {
        if companionChoice?.base == nil, companionChoice?.titleId == titleId { companionChoice = nil }
        let missing = chosen.filter(stillMissing)
        RunJournal.app("updates / DLCs chosen for \(titleId): \(missing.isEmpty ? "none" : missing.map(\.name).joined(separator: ", "))")
        guard let first = missing.first else { return }
        _ = startDownload(first, companions: Array(missing.dropFirst()), parentBaseId: nil)
    }

    /// « Annuler » in « Mises à jour et DLC »: nothing is downloaded.
    func cancelCompanionChoice() {
        if let c = companionChoice {
            RunJournal.app(c.base.map { "download not started (choice of updates / DLCs cancelled): \($0.name)" }
                ?? "updates / DLCs not added (choice cancelled): \(c.titleId)")
        }
        companionChoice = nil
    }

    /// The failure alert's « Réessayer »: the update / DLC that failed, then the ones that were waiting behind it.
    func retryFailedCompanions() {
        guard let list = retryCompanions, let first = list.first else { return }
        retryCompanions = nil
        showFailureAlert = false
        let tid = (first.titleId ?? FolderScan.titleId(in: first.name)) ?? ""
        let base: String
        switch ContentKind.of(titleId: tid) {
        case .update(let of), .dlc(let of): base = of
        case .base: base = tid
        }
        downloadCompanions(list, titleId: base)
    }

    /// Dismisses the failure banner/alert and drops any pending companion retry queue.
    func clearFailure() {
        lastFailure = nil
        lastFailedFile = nil
        retryCompanions = nil
        showFailureAlert = false
    }

    /// « Mises à jour et DLC » for a game already here (« Depuis le NAS »): what every source holds for `titleId` and this device does not;
    /// nil when there is nothing.  Also the hint of the game sheet.
    func companionChoice(forTitleId titleId: String, title: String) -> CompanionChoice? {
        choice(base: nil, titleId: titleId, title: title, sourceId: nil)
    }

    /// Opens « Mises à jour et DLC » for a game already here; false when no source holds anything for it.
    @discardableResult
    func offerCompanions(forTitleId titleId: String, title: String) -> Bool {
        guard let c = companionChoice(forTitleId: titleId, title: title) else { return false }
        companionChoice = c
        return true
    }

    /// The updates / DLCs of base game `file` on its source that are not in games/, downloading or queued; nil when none (or not a base game).
    private func pendingChoice(for file: RemoteFile) -> CompanionChoice? {
        guard let tid = (file.titleId ?? FolderScan.titleId(in: file.name))?.uppercased(), case .base = ContentKind.of(titleId: tid) else { return nil }
        return choice(base: file, titleId: tid, title: file.display, sourceId: file.sourceId)
    }

    /// Every folder a game file can already be in (the ones the library scans, `ChainRunner`'s list): an update / DLC imported by the picker (imports/) or
    /// through Files (Documents/) used to be offered, and downloaded, again.
    nonisolated static var localFileDirs: [URL] { [Engine.gamesDir, Engine.importsDir, Engine.documents] }

    /// The names a source's file is « already here » under.
    nonisolated static func localNames() -> Set<String> {
        CompanionChoiceLogic.withOriginalNames(localFileDirs.flatMap { (try? FileManager.default.contentsOfDirectory(atPath: $0.path)) ?? [] })
    }

    private func choice(base: RemoteFile?, titleId: String, title: String, sourceId: String?) -> CompanionChoice? {
        let busy = Set(downloads.keys).union(pausedDownloads.keys).union(queuedCompanions.map(\.file.id))
        let candidates = files.map { f in
            CompanionChoiceLogic.Candidate(id: f.id, sourceId: f.sourceId, name: f.name, display: f.display, titleId: f.titleId, size: f.size)
        }
        let entries = CompanionChoiceLogic.offerable(baseTitleId: titleId, candidates: candidates, localNames: Self.localNames(), busyIds: busy, sourceId: sourceId)
        let byId = Dictionary(files.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        let companions = entries.compactMap { byId[$0.id] }
        guard !companions.isEmpty else { return nil }
        return CompanionChoice(base: base, titleId: titleId.uppercased(), title: title, companions: companions, entries: entries)
    }

    private static func isBase(_ file: RemoteFile) -> Bool {
        if case .base = ContentKind.of(titleId: file.titleId ?? FolderScan.titleId(in: file.name)) { return true }
        return false
    }

    /// Not in games/, not downloading, not paused, not queued: a chosen update / DLC that still has to be fetched (the choice may have waited).
    private func stillMissing(_ f: RemoteFile) -> Bool {
        !Self.localNames().contains(f.name)
            && downloads[f.id] == nil
            && pausedDownloads[f.id] == nil
            && !queuedCompanions.contains(where: { $0.file.id == f.id })
    }

    nonisolated private static func lowSpaceMessage(needed: Int64, rawFree: Int64, reserved: Int64) -> String {
        if reserved > 0 {
            return String(localized: "Pas assez de place : \(byteText(needed)) nécessaires, \(byteText(rawFree)) libres (dont \(byteText(reserved)) réservés par des téléchargements en cours ou en pause).")
        }
        return String(localized: "Pas assez de place : \(byteText(needed)) à télécharger, \(byteText(rawFree)) libres. Libère de la place d'abord.")
    }

    /// `companions`: nil for a file fetched by itself (a queued companion); otherwise the updates / DLCs chosen with this file, queued after it
    /// (only the ones still missing) and counted, with it, in the free space it needs.  Nothing is queued that the player did not choose.
    @discardableResult
    private func startDownload(_ file: RemoteFile, companions chosen: [RemoteFile]?, parentBaseId: String?) -> Bool {
        guard downloads[file.id] == nil, let src = source(file.sourceId) else { return false }
        let rawFree = Engine.freeBytes
        let reserved = bytesStillComing(excluding: file.id)
        // what the other downloads still write is not free for this one
        let free = rawFree >= 0 ? max(0, rawFree - reserved) : rawFree
        if let chosen {
            let companions = chosen.filter { $0.id != file.id && stillMissing($0) }
            let totalNeeded = remainingBytes(for: file, src: src)
                + companions.reduce(0) { $0 + remainingBytes(for: $1, src: source($1.sourceId) ?? src) }
            if free >= 0, totalNeeded > 0, (src.kind != .folder || file.placeholder || companions.contains(where: \.placeholder)), free < totalNeeded + (1 << 30) {
                let msg = Self.lowSpaceMessage(needed: totalNeeded, rawFree: rawFree, reserved: reserved)
                RunJournal.app("download blocked (low space): \(file.name) need=\(totalNeeded) free=\(free) rawFree=\(rawFree) reserved=\(reserved)")
                lastFailedFile = file
                lastFailure = msg
                // an update / DLC keeps its « Réessayer » (with the ones chosen with it), as on a failed download
                retryCompanions = Self.isBase(file) ? nil : [file] + companions
                showFailureAlert = true
                return false
            }
            lastFailure = nil
            lastFailedFile = nil
            retryCompanions = nil
            showFailureAlert = false
            if !companions.isEmpty {
                RunJournal.app("queued companions for \(file.name): \(companions.map(\.name).joined(separator: ", "))")
                queuedCompanions += companions.map { QueuedCompanion(baseId: file.id, file: $0) }
            }
        } else {
            let remaining = remainingBytes(for: file, src: src)
            if free >= 0, remaining > 0, (src.kind != .folder || file.placeholder), free < remaining + (1 << 30) {
                let msg = Self.lowSpaceMessage(needed: remaining, rawFree: rawFree, reserved: reserved)
                RunJournal.app("download blocked (low space): \(file.name) need=\(remaining) free=\(free) rawFree=\(rawFree) reserved=\(reserved)")
                lastFailedFile = file
                lastFailure = msg
                // a queued update / DLC: it and the ones waiting behind it go to « Réessayer », as on a failed download
                if Self.isBase(file) {
                    retryCompanions = nil
                } else {
                    let baseId = parentBaseId ?? file.id
                    var current = retryCompanions ?? []
                    let toAdd = [file] + queuedCompanions.filter { $0.baseId == baseId }.map(\.file)
                    for item in toAdd where !current.contains(where: { $0.id == item.id }) {
                        current.append(item)
                    }
                    retryCompanions = current
                    queuedCompanions.removeAll { $0.baseId == baseId }
                }
                showFailureAlert = true
                return false
            }
        }
        let flag = CancelFlag()
        cancels[file.id] = flag
        activeBaseIds[file.id] = parentBaseId ?? file.id
        speedTrackers[file.id] = DownloadSpeedTracker(windowSeconds: 4.0)
        // what its part already holds is not still to come (`bytesStillComing`): a resumed game counted whole, and its updates were refused for lack of room
        let held = max(0, file.size - remainingBytes(for: file, src: src))
        downloads[file.id] = DownloadState(done: held, total: file.size, rate: 0, etaSeconds: nil, phase: String(localized: "Connexion…"), name: file.display)
        save()
        if let chosen, !chosen.isEmpty {
            drainNextCompanion()
        }
        updateDownloadKeepAlive()
        RunJournal.app("download start: \(file.name) (\(byteText(file.size))) from \(src.name) [\(src.kind.rawValue)]")
        let id = file.id
        // `.utility`: the transfer (SSH decryption on this thread, writes at full speed) leaves the cores to the interface, which scrolls
        // the Library during a download
        Task.detached(priority: .utility) {
            let report: @Sendable (Int64, Int64) -> Void = { done, total in
                Task { @MainActor in
                    guard var s = SourceStore.shared.downloads[id] else { return }
                    let resolvedTotal = total > 0 ? total : s.total
                    var tracker = SourceStore.shared.speedTrackers[id] ?? DownloadSpeedTracker(windowSeconds: 4.0)
                    let now = Date().timeIntervalSinceReferenceDate
                    let (rate, eta) = tracker.record(bytes: done, total: resolvedTotal, at: now)
                    SourceStore.shared.speedTrackers[id] = tracker
                    // published at most once a second (and always at the start and the end): every change of `downloads` re-renders the
                    // views that observe the store, the Library among them
                    let finished = resolvedTotal > 0 && done >= resolvedTotal
                    if s.done > 0, !finished, now - (SourceStore.shared.progressPublishedAt[id] ?? 0) < 1 { return }
                    SourceStore.shared.progressPublishedAt[id] = now
                    s.done = done
                    s.total = resolvedTotal
                    s.rate = rate
                    s.etaSeconds = eta
                    if !SourceStore.shared.pausingIds.contains(id) {
                        s.phase = done > 0 ? String(localized: "Téléchargement") : String(localized: "Connexion…")
                    }
                    SourceStore.shared.downloads[id] = s
                }
            }
            var failure: String?
            var cancelled = false
            do {
                switch src.kind {
                case .folder: try Self.downloadFromFolder(file, src: src, cancel: flag, progress: report)
                case .lan: try Self.downloadFromLAN(file, src: src, cancel: flag, progress: report)
                case .sftp: try Self.downloadFromSFTP(file, src: src, cancel: flag, progress: report)
                }
            } catch {
                failure = error.localizedDescription
                cancelled = (error as? SourceError)?.isCancelled == true
            }
            await MainActor.run {
                let wasPausing = self.pausingIds.remove(id) != nil
                let userCancelled = self.cancelledByUser.remove(id) != nil
                let lastDone = self.downloads[id]?.done ?? 0
                let baseId = self.activeBaseIds.removeValue(forKey: id) ?? id
                self.downloads[id] = nil
                self.cancels[id] = nil
                self.speedTrackers[id] = nil; self.progressPublishedAt[id] = nil
                self.save()
                if wasPausing && failure != nil {
                    BackgroundTransfer.shared.noteOutcome(ok: false, cancelled: true)
                    BackgroundTransfer.shared.notePaused()
                    let partDone = self.partFilePath(for: file, src: src).map { Self.liveFileSize(atPath: $0) } ?? 0
                    let actualDone = max(lastDone, partDone)
                    self.pausedDownloads[id] = PausedDownload(file: file, baseId: baseId, done: actualDone, total: file.size)
                    RunJournal.app("download paused: \(file.name) (\(byteText(actualDone)) / \(byteText(file.size)))")
                } else if cancelled || (userCancelled && failure != nil) {
                    if userCancelled { self.removePartFile(for: file, src: src) }
                    BackgroundTransfer.shared.noteOutcome(ok: false, cancelled: true)
                    RunJournal.app("download cancelled: \(file.name)")
                    if CompanionDownloadScheduler.shouldDropQueuedCompanionsOnCancel(isBase: Self.isBase(file)) {
                        self.queuedCompanions.removeAll { $0.baseId == baseId }
                    }
                } else if let failure {
                    BackgroundTransfer.shared.noteOutcome(ok: false, cancelled: false)
                    RunJournal.app("download failed: \(file.name) — \(failure)")
                    self.lastFailedFile = file
                    self.lastFailure = String(localized: "Téléchargement impossible : \(failure)")
                    if Self.isBase(file) {
                        self.retryCompanions = nil
                        self.queuedCompanions.removeAll { $0.baseId == baseId }
                        self.cancelRunningCompanions(ofBase: baseId, except: id)
                    } else {
                        // One companion failed while up to 3 others may still be running: let them finish and keep only the failed one(s) in « Réessayer ».
                        var current = self.retryCompanions ?? []
                        let nextIds = CompanionDownloadScheduler.appendFailedRetryId(file.id, to: current.map(\.id))
                        if nextIds.count > current.count { current.append(file) }
                        self.retryCompanions = current
                    }
                    self.showFailureAlert = true
                } else {
                    BackgroundTransfer.shared.noteOutcome(ok: true, cancelled: false)
                    RunJournal.app("download ok: \(file.name)")
                    if let cover = RemoteCovers.shared.icon(for: file) {
                        RemoteCovers.shared.persistCover(cover, forFileName: file.name)
                    }
                    let dest = Engine.gamesDir.appendingPathComponent(file.name)
                    // a DLC fetched from the NAS was chosen by the player (« Mises à jour et DLC », « Depuis le NAS »): attached
                    // to its game, even one taken off by hand before; one with no id in its name is read in the background
                    if Self.arrivedDLCNeedsReading(file) {
                        Task.detached(priority: .utility) {
                            DLCStore.registerArrivedDLC(file: dest, explicitChoice: true)
                            await MainActor.run { NotificationCenter.default.post(name: SourceStore.landed, object: nil) }
                        }
                    } else {
                        Self.registerArrivedDLCIfNamed(file, at: dest)
                    }
                }
                self.drainNextCompanion()
                self.updateDownloadKeepAlive()
                NotificationCenter.default.post(name: Self.landed, object: nil)
            }
        }
        return true
    }

    nonisolated private static func downloadFromFolder(_ file: RemoteFile, src: GameSource, cancel: CancelFlag,
                                                       progress: @escaping (Int64, Int64) -> Void) throws {
        guard let bookmark = src.bookmark else { throw SourceError(text: String(localized: "signet perdu")) }
        var stale = false
        let root = try URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale)
        let scoped = root.startAccessingSecurityScopedResource()
        defer { if scoped { root.stopAccessingSecurityScopedResource() } }
        let from = root.appendingPathComponent(file.remote)
        let dest = Engine.gamesDir.appendingPathComponent(file.name)
        _ = try cancel.coordinatedRead(from) { try GameImport.place(src: $0, dest: dest, expected: file.size, cancel: cancel, progress: progress) }
    }

    nonisolated private static func downloadFromLAN(_ file: RemoteFile, src: GameSource, cancel: CancelFlag,
                                                    progress: @escaping (Int64, Int64) -> Void) throws {
        let tmp = Engine.documents.appendingPathComponent("tmp/lan", isDirectory: true)
        try? FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        let part = tmp.appendingPathComponent(file.remote).appendingPathComponent((file.payload ?? "") + ".part")
        // a whole file left by an app killed before the move below: checked again as a part (refused as it is, for ever, once the server's file has changed)
        let whole = part.deletingPathExtension()
        if file.payload?.isEmpty == false, FileManager.default.fileExists(atPath: whole.path) {
            try? FileManager.default.removeItem(at: part)
            let size = (try? FileManager.default.attributesOfItem(atPath: whole.path)[.size] as? NSNumber)?.int64Value
            if file.size > 0, size != file.size {
                try? FileManager.default.removeItem(at: whole)   // another version: nothing of it to resume
            } else {
                try? FileManager.default.moveItem(at: whole, to: part)
            }
        }
        // progress = the size of the .part, read twice a second while the (blocking) call runs
        var out = [CChar](repeating: 0, count: 4096)
        let rc = cancel.bridgingToCore(partPath: part.path, total: file.size, progress: progress) { flag in
            ibuilder_lan_download_cancellable(src.location, file.remote, tmp.path, flag, &out, 4096)
        }
        if rc == SFTP.cancelled { throw SourceError(text: SourceError.cancelledText) }
        if rc != 0 { throw SourceError(text: String(localized: "\(Engine.lastError()) (la reprise est possible : relance le téléchargement)")) }
        let finished = URL(fileURLWithPath: String(cString: out))
        let dest = Engine.gamesDir.appendingPathComponent(file.name)
        let fm = FileManager.default
        try? fm.createDirectory(at: Engine.gamesDir, withIntermediateDirectories: true)
        if fm.fileExists(atPath: dest.path) {
            _ = try fm.replaceItemAt(dest, withItemAt: finished)
        } else {
            try fm.moveItem(at: finished, to: dest)
        }
    }

    /// What shares the NAS's line at this moment, for the journal.
    nonisolated private static func lineUse() -> String {
        DispatchQueue.main.sync {
            MainActor.assumeIsolated {
                "\(SourceStore.shared.downloads.count) téléchargement(s)\(RemoteCovers.shared.running ? " et les couvertures" : ""), chaleur \(ProcessInfo.processInfo.thermalState.rawValue)"
            }
        }
    }

    /// The part lives in `tmp/sftp/<source>/` so a cut connection (or a cancel) is continued by the next download of that file;
    /// progress is the size of the part, read twice a second while the (blocking) call runs.
    nonisolated private static func downloadFromSFTP(_ file: RemoteFile, src: GameSource, cancel: CancelFlag,
                                                     progress: @escaping (Int64, Int64) -> Void) throws {
        guard let cfg = src.sftp, !cfg.hostKey.isEmpty else { throw SourceError(text: String(localized: "la clé du serveur n'est pas enregistrée")) }
        guard let secret = SFTPSecrets.get(source: src.id, field: "secret") else { throw SourceError(text: String(localized: "le mot de passe ou la clé n'est plus dans le Trousseau")) }
        let tmp = Engine.documents.appendingPathComponent("tmp/sftp/\(src.id)", isDirectory: true)
        try? FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        let part = tmp.appendingPathComponent(file.name + ".part")
        let before = lineUse()
        let rc = cancel.bridgingToCore(partPath: part.path, total: file.size, progress: progress) { flag in
            SFTP.download(cfg, secret: secret, passphrase: SFTPSecrets.get(source: src.id, field: "passphrase"),
                          remote: file.remote, part: part.path, cancel: flag)
        }
        if let line = SFTP.lastDownloadStats().line(beside: "au début \(before), à la fin \(lineUse())") { RunJournal.app("download speed: \(file.name) \(line)") }
        if rc == SFTP.cancelled { throw SourceError(text: SourceError.cancelledText) }
        if rc != 0 {
            let core = Engine.lastError()
            throw SourceError(text: rc == SFTP.cutShort ? String(localized: "\(core) (la reprise est possible : relance le téléchargement)") : core)
        }
        let dest = Engine.gamesDir.appendingPathComponent(file.name)
        let fm = FileManager.default
        try? fm.createDirectory(at: Engine.gamesDir, withIntermediateDirectories: true)
        if fm.fileExists(atPath: dest.path) {
            _ = try fm.replaceItemAt(dest, withItemAt: part)
        } else {
            try fm.moveItem(at: part, to: dest)
        }
    }

    /// A file that landed in games/ with no title id in its name nor from its source: only its content metas can say
    /// whether it is a DLC (`DLCStore.registerArrivedDLC` reads them, off the main thread; needs `prod.keys`).
    nonisolated static func arrivedDLCNeedsReading(_ file: RemoteFile) -> Bool {
        !file.name.contains("|") && (file.titleId ?? FolderScan.titleId(in: file.name)) == nil && Engine.keysPresent
            && ["nsp", "nsz", "xci", "xcz"].contains((file.name as NSString).pathExtension.lowercased())
    }

    /// A landed file whose id says DLC: attached to its game's `dlc.list` as the player's own choice (a base game or an update is left alone).
    nonisolated static func registerArrivedDLCIfNamed(_ file: RemoteFile, at dest: URL) {
        guard !file.name.contains("|"), let tid = file.titleId ?? FolderScan.titleId(in: file.name),
              case .dlc = ContentKind.of(titleId: tid) else { return }
        DLCStore.registerArrivedDLC(file: dest, hintTitleId: tid, explicitChoice: true)
    }

    // MARK: Folder import (« Ajouter depuis un dossier sans copier »)

    /// Copies the chosen files of a folder picked once (not kept as a source).  The caller's scope is held
    /// for the duration.
    func importFiles(_ chosen: [RemoteFile], from folder: URL, onDone: @escaping (String) -> Void) {
        let total = chosen.reduce(Int64(0)) { $0 + $1.size }
        let key = "import|folder"
        guard downloads[key] == nil else { return }
        let flag = CancelFlag()
        cancels[key] = flag
        importCancelledByPlayer = false
        downloads[key] = DownloadState(done: 0, total: total, rate: 0, phase: String(localized: "Lecture du dossier"))
        updateDownloadKeepAlive()
        let scoped = folder.startAccessingSecurityScopedResource()
        Task.detached(priority: .userInitiated) {
            defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
            var landed: [String] = []
            var failed: [String] = []
            /// one of them failed by itself, not by being cancelled
            var broke = false
            var tried = 0
            var base: Int64 = 0
            let started = Date()
            for (i, f) in chosen.enumerated() {
                if flag.isSet { break }
                tried = i + 1
                let from = folder.appendingPathComponent(f.remote)
                let dest = Engine.gamesDir.appendingPathComponent(f.name)
                do {
                    let how = try flag.coordinatedRead(from) { readable in
                        try GameImport.place(src: readable, dest: dest, expected: f.size, cancel: flag) { done, _ in
                            let sofar = base + done
                            Task { @MainActor in
                                guard var s = SourceStore.shared.downloads[key] else { return }
                                s.done = sofar; s.total = max(total, sofar)
                                s.rate = Double(sofar) / max(0.001, Date().timeIntervalSince(started))
                                s.phase = String(localized: "\(i + 1) sur \(chosen.count) · \(f.display)")
                                SourceStore.shared.downloads[key] = s
                            }
                        }
                    }
                    // the files of this import were ticked by the player: a DLC among them is attached to its game
                    if SourceStore.arrivedDLCNeedsReading(f) {
                        DLCStore.registerArrivedDLC(file: dest, explicitChoice: true)
                    } else {
                        SourceStore.registerArrivedDLCIfNamed(f, at: dest)
                    }
                    landed.append("\(f.name) (\(GameImport.howText(how)))")
                } catch {
                    failed.append(String(localized: "\(f.name) : \(error.localizedDescription)"))
                    if (error as? SourceError)?.isCancelled != true { broke = true }
                }
                base += f.size
            }
            // those a cancel left untouched are not added either
            failed += chosen.dropFirst(tried).map { String(localized: "\($0.name) : \(String(localized: "annulé"))") }
            let added = landed.isEmpty ? "" : String(localized: "Ajouté : \(landed.joined(separator: ", ")).")
            let notAdded = failed.isEmpty ? "" : String(localized: "Pas ajouté : \(failed.joined(separator: " ; "))")
            let text = [added, notAdded].filter { !$0.isEmpty }.joined(separator: " ")
            let message = text.isEmpty ? String(localized: "Rien n'a été ajouté.") : text
            let importFailed = !failed.isEmpty
            let stoppedByItself = broke
            await MainActor.run {
                BackgroundTransfer.shared.noteOutcome(ok: !importFailed)
                self.downloads[key] = nil
                self.cancels[key] = nil
                // the sheet that started the import is closed: this alert is all that says what was not added, and why (not after the player's own cancel)
                if importFailed, stoppedByItself || !self.importCancelledByPlayer {
                    RunJournal.app("import d'un dossier : \(message)")
                    self.lastFailedFile = nil
                    self.lastFailure = message
                    self.showFailureAlert = true
                }
                self.updateDownloadKeepAlive()
                NotificationCenter.default.post(name: Self.landed, object: nil)
                onDone(message)
            }
        }
    }

    func cancelImport() {
        importCancelledByPlayer = true
        cancels["import|folder"]?.set()
    }
    var importState: DownloadState? { downloads["import|folder"] }
}

// MARK: - Self test (`-sourcesSelftest <folder>`)

extension SourceStore {
    /// Lists `folder` the way a folder source does, places every file into `Documents/games/` (clone, else copy)
    /// and writes the trace to `Documents/.diag/selftest.txt`.  No picker, no bookmark: the simulator checks use
    /// it to exercise the scan and the placement without driving the Files app.
    nonisolated static func selftest(folder: String) {
        let root = URL(fileURLWithPath: folder, relativeTo: Engine.documents)
        var out = "sources selftest: \(root.path)\n"
        let scan = FolderScan.scan(root, sourceId: "selftest")
        out += "scan: \(scan.files.count) fichier(s)" + (scan.note.map { " · \($0)" } ?? "") + "\n"
        for f in scan.files {
            out += "  \(f.remote)  \(f.size) B  titleId=\(f.titleId ?? "-")\n"
            let dest = Engine.gamesDir.appendingPathComponent(f.name)
            do {
                let how = try GameImport.place(src: root.appendingPathComponent(f.remote), dest: dest, expected: f.size, cancel: CancelFlag()) { _, _ in }
                let n = (try? dest.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? -1
                out += "    -> \(how), \(n) B in games/\n"
            } catch { out += "    -> ERREUR \(error.localizedDescription)\n" }
        }
        let diag = Engine.documents.appendingPathComponent(".diag", isDirectory: true)
        try? FileManager.default.createDirectory(at: diag, withIntermediateDirectories: true)
        try? out.write(to: diag.appendingPathComponent("selftest.txt"), atomically: true, encoding: .utf8)
    }
}
