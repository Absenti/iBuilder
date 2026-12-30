import Foundation
import UIKit

/// A game the user opened from the Files app (or shared to iBuilderNX) **in place**: the app keeps a
/// bookmark instead of a copy, so a 30 GB dump costs nothing.
struct ExternalGame: Codable, Identifiable, Hashable {
    var id: String { name + "·" + kind + "·" + String(size) }
    var name: String
    var size: Int64
    var kind: String
    /// from the file's name until the file itself said it (`ExternalLibrary.readTitleIds`)
    var titleId: String?
    var bookmark: Data
    var added: Date
    /// `titleId` was read in the file
    var idFromFile: Bool?
    /// The container name the chain runs under (`ChainRunner.currentContainer`, the URL's last path
    /// component): `name.kind` for a file, the bare folder name for a dump (`name` is already it).
    var containerName: String { kind == "DUMP" ? name : name + "." + kind.lowercased() }
}

/// Where every incoming file lands: the scene delegate's open-in-place URLs and the picker's.
///
/// Rules, straight from what goes wrong on iOS: a URL that arrived as a copy (or that sits in
/// `Documents/Inbox/`) must never be treated as zero-copy; the security scope is taken for the
/// length of the inspection only; the bookmark is written with `options: []` (`.withSecurityScope`
/// does not exist on iOS).
@MainActor
final class IncomingFileRouter: ObservableObject {
    static let shared = IncomingFileRouter()

    @Published private(set) var pendingInbox: URL?
    private var waitingInbox: [URL] = []
    @Published private(set) var lastResult: String?

    static let kinds: Set<String> = ["nsp", "xci", "nsz", "ibz", "nup"]

    private init() {
        Task { @MainActor [weak self] in
            // Run after `HyperCoreApp.init()` / `TemporaryImportCleanup.purgeStaleImports()` and initial view mount.
            try? await Task.sleep(nanoseconds: 500_000_000)
            guard let self, !ExportedGame.isPlayer else { return }
            self.scanPendingInbox()
        }
    }

    /// Scans `Documents/Inbox/` for supported game files or dump folders left behind after "Plus tard" or a kill,
    /// and re-offers the first pending item via `pendingInbox` if none is currently pending.
    func scanPendingInbox() {
        let inbox = Engine.documents.appendingPathComponent("Inbox", isDirectory: true)
        let supportedKinds = Self.kinds
        Task.detached(priority: .utility) { [weak self] in
            let fm = FileManager.default
            guard let entries = try? fm.contentsOfDirectory(
                at: inbox,
                includingPropertiesForKeys: [.isDirectoryKey, .contentModificationDateKey],
                options: [.skipsHiddenFiles]
            ), !entries.isEmpty else { return }

            var toNormalize: [URL] = []
            var supported: [URL] = []
            for url in entries {
                if Self.needsNormalization(url) {
                    toNormalize.append(url)
                } else {
                    let isDumpDir = DumpFolderLogic.isDumpFolder(url)
                    let ext = url.pathExtension.lowercased()
                    if isDumpDir || supportedKinds.contains(ext) {
                        supported.append(url)
                    }
                }
            }
            toNormalize.sort { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
            supported.sort { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }

            guard !toNormalize.isEmpty || !supported.isEmpty else { return }

            await MainActor.run {
                guard let self else { return }
                let fm = FileManager.default
                let pendingNormalize = toNormalize.filter { fm.fileExists(atPath: $0.path) }
                if !pendingNormalize.isEmpty {
                    var started: [String] = []
                    for url in pendingNormalize where self.stageForNormalization(url: url, inInbox: true) {
                        started.append(url.lastPathComponent)
                    }
                    if !started.isEmpty {
                        PickerLog.shared.add("Inbox à préparer relancé : \(started.joined(separator: ", "))")
                    }
                }
                guard !supported.isEmpty else { return }
                let existing = Set(
                    ([self.pendingInbox].compactMap { $0 } + self.waitingInbox)
                        .map { $0.resolvingSymlinksInPath().standardizedFileURL }
                )
                let fresh = supported.filter {
                    !existing.contains($0.resolvingSymlinksInPath().standardizedFileURL) && fm.fileExists(atPath: $0.path)
                }
                guard !fresh.isEmpty else { return }
                var remaining = fresh
                if self.pendingInbox == nil && self.lastResult == nil {
                    self.pendingInbox = remaining.removeFirst()
                }
                for url in remaining {
                    self.waitingInbox.append(url)
                }
                PickerLog.shared.add("Inbox en attente retrouvé : \(fresh.map(\.lastPathComponent).joined(separator: ", "))")
            }
        }
    }

    /// The nominal path: registers the file, no copy.
    func handle(url: URL, openInPlace: Bool) {
        let inInbox = url.standardizedFileURL.path.contains("/Documents/Inbox/")
        if url.lastPathComponent.lowercased().hasSuffix(".shaders.tar") || ShaderPackNames.isUnfinishedPackName(url.lastPathComponent) {
            importShaderPack(url: url, inInbox: inInbox)
            return
        }
        if Self.needsNormalization(url) {
            stageForNormalization(url: url, inInbox: inInbox)
            return
        }
        let scopedCheck = url.startAccessingSecurityScopedResource()
        let isDumpDir = DumpFolderLogic.isDumpFolder(url)
        if scopedCheck { url.stopAccessingSecurityScopedResource() }
        let ext = url.pathExtension.lowercased()
        guard isDumpDir || Self.kinds.contains(ext) else {
            PickerLog.shared.add("ignoré (extension inconnue) : \(url.lastPathComponent)")
            lastResult = String(localized: "Fichier non pris en charge : \(url.lastPathComponent)")
            return
        }
        PickerLog.shared.add("entrant \(url.lastPathComponent) · openInPlace=\(openInPlace) · inbox=\(inInbox) · dump=\(isDumpDir)")

        let stdPath = url.resolvingSymlinksInPath().standardizedFileURL.path
        let docsPrefix = Engine.documents.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        if !inInbox && !stdPath.contains("/Documents/Inbox/") && stdPath.hasPrefix(docsPrefix)
            && PickedFileLogic.isAdopted(relativePath: String(stdPath.dropFirst(docsPrefix.count)), isFolder: isDumpDir)
        {
            // Already an adopted local file/folder inside Documents (e.g. Documents/games/<file>); do not bookmark as external.
            PickerLog.shared.add("déjà dans Documents : \(url.lastPathComponent)")
            lastResult = nil
            return
        }

        guard openInPlace && !inInbox else {
            // iOS copied it (or dropped it in Inbox): the app says so and offers the instantaneous
            // APFS move, never a silent duplicate.  The Inbox alert says it (RootView): no second message on top of it.
            // one file, two spellings (`/var`, `/private/var`): the launch's own look at the Inbox may have found it first
            let same: (URL) -> Bool = { $0.resolvingSymlinksInPath().standardizedFileURL == url.resolvingSymlinksInPath().standardizedFileURL }
            if let pendingInbox, !same(pendingInbox) {
                if !waitingInbox.contains(where: same) { waitingInbox.append(url) }   // two copies at once: asked one after the other
            } else {
                waitingInbox.removeAll(where: same)
                pendingInbox = url
            }
            lastResult = nil
            return
        }

        if isDumpDir {
            let scoped = url.startAccessingSecurityScopedResource()
            Task.detached(priority: .userInitiated) { [weak self] in
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                let dumpInfo = Engine.inspectDump(path: url.path)
                let dirBytes = Storage.size(of: url)
                let titleId = dumpInfo?.titleId ?? FolderScan.titleId(in: url.lastPathComponent)
                do {
                    let bookmark = try url.bookmarkData(options: [],
                                                        includingResourceValuesForKeys: [.nameKey],
                                                        relativeTo: nil)
                    let game = ExternalGame(
                        name: url.lastPathComponent,
                        size: dirBytes,
                        kind: "DUMP",
                        titleId: titleId,
                        bookmark: bookmark,
                        added: Date())
                    await MainActor.run {
                        ExternalLibrary.add(game)
                        let result = String(localized: "\(game.name) ajouté sans copie (\(fileByteText(dirBytes)))")
                        self?.lastResult = result
                        PickerLog.shared.add("bookmark dump enregistré (\(bookmark.count) octets) · \(result)")
                        NotificationCenter.default.post(name: SourceStore.landed, object: nil)
                    }
                } catch {
                    let desc = error.localizedDescription
                    let errText = "\(error)"
                    await MainActor.run {
                        self?.lastResult = String(localized: "Bookmark impossible : \(desc)")
                        PickerLog.shared.add("bookmarkData (dump) a échoué : \(errText)")
                    }
                }
            }
            return
        }

        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }

        guard let probe = Self.probe(url) else {
            lastResult = String(localized: "Lecture refusée : \(url.lastPathComponent)")
            PickerLog.shared.add("open() a échoué (errno \(errno)) sur \(url.lastPathComponent)")
            return
        }
        do {
            let bookmark = try url.bookmarkData(options: [],
                                                includingResourceValuesForKeys: [.fileSizeKey, .nameKey],
                                                relativeTo: nil)
            let game = ExternalGame(
                name: url.deletingPathExtension().lastPathComponent,
                size: probe.size,
                kind: ext.uppercased(),
                titleId: probe.titleId ?? FolderScan.titleId(in: url.lastPathComponent),
                bookmark: bookmark,
                added: Date())
            ExternalLibrary.add(game)
            lastResult = String(localized: "\(game.name) ajouté sans copie (\(fileByteText(probe.size)))")
            PickerLog.shared.add("bookmark enregistré (\(bookmark.count) octets) · \(lastResult ?? "")")
        } catch {
            lastResult = String(localized: "Bookmark impossible : \(error.localizedDescription)")
            PickerLog.shared.add("bookmarkData a échoué : \(error)")
        }
    }

    /// An archive, a split-dump part, a `.xcz` / bare `.ncz`, or a split / loose-NCA folder: cannot be
    /// bookmarked in place and is staged into `Documents/games/` so `GamesFolder` normalizes it once
    /// all selected parts have landed (never touching the original outside `games/`).
    nonisolated static func needsNormalization(_ url: URL) -> Bool {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let name = url.lastPathComponent
        let isDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true
        if isDir {
            if DumpFolderLogic.isDumpFolder(url) { return false }
            return GamesFolder.mayNeedPreparing(name, isDirectory: true) || GamesFolder.isLooseNcaFolder(url)
        }
        let lower = name.lowercased()
        let ext = (lower as NSString).pathExtension
        if ["zip", "7z", "rar", "xcz", "ncz"].contains(ext) || DumpFolderLogic.isOldRarVolume(ext) { return true }
        // Split parts (first AND later parts so multi-selecting all volumes copies every part into games/)
        if (ext.hasPrefix("xc") || ext.hasPrefix("ns")) && ext.count > 2 && ext.dropFirst(2).allSatisfy(\.isNumber) {
            return true
        }
        if ext.count >= 2 && ext.allSatisfy(\.isNumber) {
            let stem = ((lower as NSString).deletingPathExtension as NSString).pathExtension
            return ["nsp", "xci", "nsz", "xcz", "7z", "zip"].contains(stem)
        }
        return false
    }

    private static let stagingDestLock = NSLock()
    nonisolated(unsafe) private static var reservedStagingDests = Set<String>()
    private static let stagingSourceLock = NSLock()
    nonisolated(unsafe) private static var activeStagingSources = Set<String>()

    nonisolated private static func beginStagingSource(_ url: URL) -> Bool {
        let key = url.resolvingSymlinksInPath().standardizedFileURL.path
        stagingSourceLock.lock()
        defer { stagingSourceLock.unlock() }
        return activeStagingSources.insert(key).inserted
    }

    nonisolated private static func endStagingSource(_ url: URL) {
        let key = url.resolvingSymlinksInPath().standardizedFileURL.path
        stagingSourceLock.lock()
        activeStagingSources.remove(key)
        stagingSourceLock.unlock()
    }

    nonisolated private static func reserveStagingDest(in gamesDir: URL, for name: String) -> URL {
        stagingDestLock.lock()
        defer { stagingDestLock.unlock() }
        let fm = FileManager.default
        var candidate = gamesDir.appendingPathComponent(name)
        if !fm.fileExists(atPath: candidate.path) && !reservedStagingDests.contains(candidate.path) {
            reservedStagingDests.insert(candidate.path)
            return candidate
        }
        var n = 2
        while true {
            candidate = GamesFolder.uniqueCollisionURL(in: gamesDir, for: name, startingAt: n)
            if !fm.fileExists(atPath: candidate.path) && !reservedStagingDests.contains(candidate.path) {
                reservedStagingDests.insert(candidate.path)
                return candidate
            }
            n += 1
        }
    }

    nonisolated private static func releaseStagingDest(_ url: URL) {
        stagingDestLock.lock()
        reservedStagingDests.remove(url.path)
        stagingDestLock.unlock()
    }

    /// Copies (or moves from Inbox) a file/folder that needs normalization into `Documents/games/`.
    /// An external source is never deleted; `GamesFolder` removes only the staged copy once normalized.
    /// Returns `false` if this source is already being staged.
    @discardableResult
    private func stageForNormalization(url: URL, inInbox: Bool) -> Bool {
        guard Self.beginStagingSource(url) else { return false }
        let name = url.lastPathComponent
        let gamesDir = Engine.gamesRootDir
        let job = LongJob("import-normalize")
        Task.detached(priority: .userInitiated) { [weak self] in
            defer {
                Self.endStagingSource(url)
                Task { @MainActor in job.end() }
            }
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let fm = FileManager.default
            var message: String
            do {
                try fm.createDirectory(at: gamesDir, withIntermediateDirectories: true)
                let initial = gamesDir.appendingPathComponent(name)
                if initial.resolvingSymlinksInPath().standardizedFileURL.path == url.resolvingSymlinksInPath().standardizedFileURL.path {
                    message = String(localized: "\(initial.lastPathComponent) ajouté pour préparation")
                    await MainActor.run {
                        self?.lastResult = message
                        GamesFolder.shared.scan()
                    }
                    return
                }
                let dest = Self.reserveStagingDest(in: gamesDir, for: name)
                defer { Self.releaseStagingDest(dest) }
                let isDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true
                if inInbox {
                    try fm.moveItem(at: url, to: dest)
                } else if isDir {
                    let part = dest.appendingPathExtension("\(UUID().uuidString.prefix(8)).part")
                    try? fm.removeItem(at: part)
                    do {
                        try fm.copyItem(at: url, to: part)
                        try fm.moveItem(at: part, to: dest)
                    } catch {
                        try? fm.removeItem(at: part)
                        throw error
                    }
                } else {
                    _ = try GameImport.place(src: url, dest: dest, expected: 0, cancel: CancelFlag()) { _, _ in }
                }
                message = String(localized: "\(dest.lastPathComponent) ajouté pour préparation")
                await MainActor.run {
                    self?.lastResult = message
                    PickerLog.shared.add("import préparable copié dans games/ : \(dest.lastPathComponent)")
                    GamesFolder.shared.scan()
                }
            } catch {
                message = String(localized: "Copie impossible : \(error.localizedDescription)")
                await MainActor.run {
                    self?.lastResult = message
                    PickerLog.shared.add("copie pour préparation échouée (\(name)) : \(error)")
                }
            }
        }
        return true
    }

    /// A shader pack from AirDrop or Files: validated by name (`<16 hex digits>.shaders.tar`, so nothing can
    /// land outside Documents or replace another file), copied (or moved when already adopted in Inbox / tmp/import) off the main thread, size-bounded.
    private func importShaderPack(url: URL, inInbox: Bool) {
        let name = url.lastPathComponent
        let inTempImport = url.standardizedFileURL.path.contains("/Documents/tmp/import/")
        let shouldMove = inInbox || inTempImport
        func cleanupAdoptedOnReject() {
            if inTempImport {
                let parent = url.deletingLastPathComponent()
                try? FileManager.default.removeItem(at: url)
                try? FileManager.default.removeItem(at: parent)
            }
        }
        if ShaderPackNames.isUnfinishedPackName(name) {
            cleanupAdoptedOnReject()
            lastResult = ShaderPackTransfer.unfinishedText
            return
        }
        guard ShaderPackTransfer.isPackFileName(name) else {
            cleanupAdoptedOnReject()
            lastResult = String(localized: "Import du pack impossible : le nom doit être « <identifiant du titre>.shaders.tar ».")
            return
        }
        let dest = Engine.documents.appendingPathComponent(String(name.dropLast(".shaders.tar".count)).uppercased() + ".shaders.tar")
        let part = Engine.documents.appendingPathComponent(dest.lastPathComponent + ".\(UUID().uuidString.prefix(8)).part")
        let job = LongJob("import-shader-pack")
        Task.detached(priority: .userInitiated) { [weak self] in
            defer { Task { @MainActor in job.end() } }
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            var message: String
            var movedSource = false
            do {
                let fm = FileManager.default
                let values = try url.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey])
                guard values.isRegularFile == true, Int64(values.fileSize ?? 0) <= ShaderPackSyncLogic.maxPackBytes else {
                    throw ShaderPackTransfer.PackError.failed(String(localized: "fichier trop gros ou illisible"))
                }
                try? fm.removeItem(at: part)
                if shouldMove {
                    try fm.moveItem(at: url, to: part)
                    movedSource = true
                } else {
                    try fm.copyItem(at: url, to: part)
                }
                // made by another version of the app while this game's library is the right one: the next launch would set it aside, so it is said now
                let tid = String(dest.lastPathComponent.dropLast(".shaders.tar".count))
                let pack = Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: Engine.flags(titleId: tid))).appendingPathComponent(tid)
                guard ibuilder_shader_pack_refused(part.path, pack.path, FrameworkCheck.appShaderChain) != 1 else {
                    throw ShaderPackTransfer.PackError.failed(String(localized: "il vient d'une autre version d'iBuilderNX, et ce jeu a déjà les bons shaders"))
                }
                // an older pack is replaced in one step: it is never deleted before the new one is in place
                if fm.fileExists(atPath: dest.path) {
                    _ = try fm.replaceItemAt(dest, withItemAt: part)
                } else {
                    try fm.moveItem(at: part, to: dest)
                }
                if inTempImport {
                    try? fm.removeItem(at: url.deletingLastPathComponent())
                }
                message = String(localized: "Pack de shaders importé : \(dest.lastPathComponent) (installé au prochain lancement ou build)")
            } catch {
                let fm = FileManager.default
                if movedSource, inInbox, fm.fileExists(atPath: part.path), !fm.fileExists(atPath: url.path) {
                    try? fm.moveItem(at: part, to: url)
                } else if inTempImport {
                    try? fm.removeItem(at: url)
                    try? fm.removeItem(at: url.deletingLastPathComponent())
                }
                try? fm.removeItem(at: part)
                message = String(localized: "Import du pack impossible : \(error.localizedDescription)")
            }
            await MainActor.run {
                self?.lastResult = message
                PickerLog.shared.add("shader pack : \(dest.lastPathComponent)")
            }
        }
    }

    /// A copy that landed in `Documents/Inbox/` (a 30 GB one would also fill the disk): the only two
    /// honest options are an APFS move, which is a rename, and deleting it.
    func moveFromInbox() {
        guard let url = pendingInbox else { return }
        // A container of the same name already in `imports/` (another dump or version) is kept: the library or a queued
        // build may point at it. This one takes a free name ("x (2).nsp") instead of replacing it.
        let dest = GamesFolder.uniqueCollisionURL(in: Engine.importsDir, for: url.lastPathComponent)
        let fm = FileManager.default
        do {
            try fm.moveItem(at: url, to: dest)   // rename on the same volume
            lastResult = String(localized: "Déplacé dans imports/ (instantané)")
            PickerLog.shared.add("Inbox -> imports : \(dest.lastPathComponent)")
        } catch {
            lastResult = String(localized: "Déplacement impossible : \(error.localizedDescription)")
        }
        nextInbox()
    }

    /// The next copy waiting for its answer, once this alert has gone.
    private func nextInbox() {
        pendingInbox = nil
        offerWaiting()
    }

    private func offerWaiting() {
        guard !waitingInbox.isEmpty else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in   // a result still on screen: asked when it is closed
            guard let self, self.pendingInbox == nil, self.lastResult == nil else { return }
            let fm = FileManager.default
            while !self.waitingInbox.isEmpty {
                let next = self.waitingInbox.removeFirst()
                if fm.fileExists(atPath: next.path) {
                    self.pendingInbox = next
                    return
                }
            }
        }
    }

    func discardInbox() {
        guard let url = pendingInbox else { return }
        nextInbox()
        do {
            try FileManager.default.removeItem(at: url)
            PickerLog.shared.add("Inbox supprimé : \(url.lastPathComponent)")
            lastResult = String(localized: "Copie supprimée")
        } catch {
            PickerLog.shared.add("Inbox suppression échouée : \(url.lastPathComponent) (\(error.localizedDescription))")
            lastResult = String(localized: "Suppression impossible : \(error.localizedDescription)")
        }
    }

    /// The message of the last incoming file was read (RootView's alert).
    func clearLastResult() {
        lastResult = nil
        offerWaiting()
    }

    /// Dismisses the Inbox prompt without deleting the copy (the "Plus tard" button).
    func dismissInbox() {
        if pendingInbox != nil { nextInbox() }
    }

    struct Probe {
        let size: Int64
        let titleId: String?
    }

    /// Reads the size and the first bytes with POSIX calls: no memory, no copy, and it fails loudly
    /// (`EPERM`/`EACCES`) when the sandbox extension did not come with the URL.
    nonisolated static func probe(_ url: URL) -> Probe? {
        let fd = open(url.path, O_RDONLY)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0 else { return nil }
        var head = [UInt8](repeating: 0, count: 16)
        let n = pread(fd, &head, head.count, 0)
        // Only a sanity peek: a title id is NOT in the first 16 bytes (a .nup carries it in its
        // table of contents).  It stays nil here: `ExternalLibrary.readTitleIds` asks the file, off the main thread.
        _ = n
        return Probe(size: Int64(st.st_size), titleId: nil)
    }
}

/// The external games, in `Documents/library.json`.  The bookmark is the only handle: it is resolved
/// at use time, and refreshed when iOS says it is stale.
enum ExternalLibrary {
    static var url: URL { Engine.documents.appendingPathComponent("library.json") }
    private static let ioLock = NSLock()

    static func all() -> [ExternalGame] {
        ioLock.withLock { readAllUnlocked() }
    }

    private static func readAllUnlocked() -> [ExternalGame] {
        Engine.readCappedData(at: url, maxBytes: maxBytes).flatMap(decode) ?? []
    }

    private static let maxBytes = 4 * 1024 * 1024

    private static func decode(_ data: Data) -> [ExternalGame]? {
        let iso = JSONDecoder()
        iso.dateDecodingStrategy = .iso8601
        if let list = try? iso.decode([ExternalGame].self, from: data) {
            return list
        }
        // Fallback for any pre-ISO-8601 file written with Foundation's default numeric timestamps.
        return try? JSONDecoder().decode([ExternalGame].self, from: data)
    }

    static func add(_ game: ExternalGame) {
        ioLock.withLock {
            var list = readAllUnlocked().filter { $0.id != game.id }
            list.append(game)
            saveUnlocked(list)
        }
        // C2-C-1.7: re-opening or re-adding a file resets its `idFromFile`, so clear any cached probe for it.
        forgetAsked(game.id)
    }

    private static let askedLock = NSLock()
    /// The files asked in this launch, keyed by `(game.id, prod.keys stamp)`: replacing `prod.keys` or
    /// re-adding the game re-probes it; evicted iCloud (`SF_DATALESS`) files are not recorded until downloaded (C2-C-1.7 / C2-K.2).
    nonisolated(unsafe) private static var asked = Set<String>()

    private static func forgetAsked(_ gameId: String) {
        let prefix = gameId + "|"
        askedLock.withLock {
            asked = asked.filter { !$0.hasPrefix(prefix) }
        }
    }

    private static func prodKeysStamp() -> String {
        guard let a = try? FileManager.default.attributesOfItem(atPath: Engine.keysURL.path) else { return "none" }
        let size = (a[.size] as? NSNumber)?.int64Value ?? 0
        let mtime = (a[.modificationDate] as? Date)?.timeIntervalSince1970 ?? 0
        return "\(size)|\(mtime)"
    }

    /// The title ids the files opened in place say (`Engine.fileTitleId`), by `ExternalGame.id`, for those not read yet.  Blocking: off the main thread.
    static func readTitleIds() -> [String: String] {
        let keysStamp = prodKeysStamp()
        var out: [String: String] = [:]
        enum ReadState { case unavailable, probed(String?) }
        for g in all() where g.idFromFile != true && LateTitleIdLogic.readable.contains(g.kind) {
            let key = "\(g.id)|\(keysStamp)"
            let already = askedLock.withLock { asked.contains(key) }
            guard !already else { continue }
            let state = withURL(g) { url -> ReadState in
                // a cloud file that is not on the device: one read would download all of it; leave unasked so it is read once downloaded
                var st = stat()
                guard stat(url.path, &st) == 0, st.st_flags & UInt32(SF_DATALESS) == 0 else { return .unavailable }
                return .probed(LateTitleIdLogic.read(kind: g.kind, nupHead: { Engine.readNupHead(path: url.path)?.titleId },
                                                     container: { Engine.fileTitleId(path: url.path) }))
            }
            guard case .probed(let id) = state else { continue }
            askedLock.withLock { _ = asked.insert(key) }
            if let id { out[g.id] = id }
        }
        return out
    }

    /// Updates `titleId` / `idFromFile` for the given external game ids (serialized by `ioLock`).  What was kept for a card under its earlier
    /// identity follows it: hidden, and the program and version picked in a .nup.
    @MainActor
    static func setTitleIds(_ ids: [String: String]) {
        var changed: [(game: ExternalGame, oldId: String?, id: String)] = []
        ioLock.withLock {
            var list = readAllUnlocked()
            for i in list.indices {
                guard let id = ids[list[i].id] else { continue }
                let old = Shelf.tid(of: list[i])
                if old != id { changed.append((list[i], old, id)) }
                list[i].titleId = id
                list[i].idFromFile = true
            }
            saveUnlocked(list)
        }
        for c in changed { keepSettings(of: c.game, oldId: c.oldId, id: c.id) }
    }

    @MainActor
    private static func keepSettings(of game: ExternalGame, oldId: String?, id: String) {
        UIPrefs.hidden = LateTitleIdLogic.hidden(UIPrefs.hidden, cardName: Shelf.clean(game.name), oldId: oldId, id: id,
                                                 hasFolder: FileManager.default.fileExists(atPath: Engine.gameDir(id).path))
        guard game.kind == "NUP" else { return }
        // where they were kept: under the card's id, else the file's (`GameSheet.nupSelKey`).  A choice already made for the title wins.
        let key = oldId ?? game.id
        if Engine.NupSelectionStore.program(for: id) == nil, let p = Engine.NupSelectionStore.program(for: key) {
            Engine.NupSelectionStore.setProgram(p, for: id)
        }
        if Engine.NupSelectionStore.version(for: id) == nil, let v = Engine.NupSelectionStore.version(for: key) {
            Engine.NupSelectionStore.setVersion(v, for: id)
        }
        // the file's own key moves: left there, it came back over a later « automatique » when the file was opened again
        if oldId == nil {
            Engine.NupSelectionStore.setProgram(nil, for: key)
            Engine.NupSelectionStore.setVersion(nil, for: key)
        }
    }

    static func remove(_ game: ExternalGame) {
        ioLock.withLock {
            saveUnlocked(readAllUnlocked().filter { $0.id != game.id })
        }
        forgetAsked(game.id)
    }

    static func save(_ list: [ExternalGame]) {
        ioLock.withLock { saveUnlocked(list) }
    }

    private static func saveUnlocked(_ list: [ExternalGame]) {
        guard StoreGuard.mayOverwrite(url, reads: { $0.count <= maxBytes && decode($0) != nil }) else { return }
        let enc = JSONEncoder()
        enc.dateEncodingStrategy = .iso8601
        if let data = try? enc.encode(list) { try? data.write(to: url, options: .atomic) }
    }

    /// Removes bookmarks that actually point to files already inside `Documents/` (left by earlier copy-import flows).
    static func pruneDuplicatesInDocuments() {
        let current = all()
        guard !current.isEmpty else { return }
        let docsPrefix = Engine.documents.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        var toDrop = Set<String>()
        for game in current {
            var stale = false
            guard let resolved = try? URL(resolvingBookmarkData: game.bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else {
                continue
            }
            if resolved.resolvingSymlinksInPath().standardizedFileURL.path.hasPrefix(docsPrefix) {
                toDrop.insert(game.id)
            }
        }
        guard !toDrop.isEmpty else { return }
        ioLock.withLock {
            let latest = readAllUnlocked()
            let kept = latest.filter { !toDrop.contains($0.id) }
            if kept.count != latest.count { saveUnlocked(kept) }
        }
    }

    /// Resolves a bookmark and keeps the security scope open for the caller's closure.  `isStale`
    /// refreshes the bookmark only if the entry is still present in `library.json` (C2-G-1.25).
    static func withURL<T>(_ game: ExternalGame, _ body: (URL) throws -> T) rethrows -> T? {
        var stale = false
        guard let url = try? URL(resolvingBookmarkData: game.bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale)
        else { return nil }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        if stale, let fresh = try? url.bookmarkData(options: [], includingResourceValuesForKeys: [.fileSizeKey, .nameKey], relativeTo: nil) {
            ioLock.withLock {
                var list = readAllUnlocked()
                if let i = list.firstIndex(where: { $0.id == game.id }) {
                    list[i].bookmark = fresh
                    saveUnlocked(list)
                }
            }
        }
        return try body(url)
    }
}
