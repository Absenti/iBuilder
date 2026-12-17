import Foundation
import UIKit

/// A game the user opened from the Files app (or shared to iBuilderNX) **in place**: the app keeps a
/// bookmark instead of a copy, so a 30 GB dump costs nothing.
struct ExternalGame: Codable, Identifiable, Hashable {
    var id: String { name + "·" + kind + "·" + String(size) }
    var name: String
    var size: Int64
    var kind: String
    var titleId: String?
    var bookmark: Data
    var added: Date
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
    @Published private(set) var lastResult: String?

    static let kinds: Set<String> = ["nsp", "xci", "nsz", "ibz", "nup"]

    /// The nominal path: registers the file, no copy.
    func handle(url: URL, openInPlace: Bool) {
        let inInbox = url.standardizedFileURL.path.contains("/Documents/Inbox/")
        if url.lastPathComponent.lowercased().hasSuffix(".shaders.tar") {
            importShaderPack(url: url, inInbox: inInbox)
            return
        }
        if Self.needsNormalization(url) {
            stageForNormalization(url: url, inInbox: inInbox)
            return
        }
        let ext = url.pathExtension.lowercased()
        guard Self.kinds.contains(ext) else {
            PickerLog.shared.add("ignoré (extension inconnue) : \(url.lastPathComponent)")
            return
        }
        PickerLog.shared.add("entrant \(url.lastPathComponent) · openInPlace=\(openInPlace) · inbox=\(inInbox)")

        guard openInPlace && !inInbox else {
            // iOS copied it (or dropped it in Inbox): the app says so and offers the instantaneous
            // APFS move, never a silent duplicate.  The Inbox alert says it (RootView): no second message on top of it.
            pendingInbox = url
            lastResult = nil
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
            return GamesFolder.mayNeedPreparing(name, isDirectory: true) || GamesFolder.isLooseNcaFolder(url)
        }
        let lower = name.lowercased()
        let ext = (lower as NSString).pathExtension
        if ["zip", "7z", "rar", "xcz", "ncz"].contains(ext) { return true }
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
    private func stageForNormalization(url: URL, inInbox: Bool) {
        let name = url.lastPathComponent
        let gamesDir = Engine.gamesRootDir
        Task.detached(priority: .userInitiated) { [weak self] in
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
    }

    /// A shader pack from AirDrop or Files: validated by name (`<16 hex digits>.shaders.tar`, so nothing can
    /// land outside Documents or replace another file), copied off the main thread, size-bounded.
    private func importShaderPack(url: URL, inInbox: Bool) {
        let name = url.lastPathComponent
        guard ShaderPackTransfer.isPackFileName(name) else {
            lastResult = String(localized: "Import du pack impossible : le nom doit être « <identifiant du titre>.shaders.tar ».")
            return
        }
        let dest = Engine.documents.appendingPathComponent(String(name.dropLast(".shaders.tar".count)).uppercased() + ".shaders.tar")
        let part = Engine.documents.appendingPathComponent(dest.lastPathComponent + ".\(UUID().uuidString.prefix(8)).part")
        Task.detached(priority: .userInitiated) { [weak self] in
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            var message: String
            var movedFromInbox = false
            do {
                let fm = FileManager.default
                let values = try url.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey])
                guard values.isRegularFile == true, Int64(values.fileSize ?? 0) <= ShaderPackTransfer.maxPackBytes else {
                    throw ShaderPackTransfer.PackError.failed(String(localized: "fichier trop gros ou illisible"))
                }
                try? fm.removeItem(at: part)
                if inInbox {
                    try fm.moveItem(at: url, to: part)
                    movedFromInbox = true
                } else {
                    try fm.copyItem(at: url, to: part)
                }
                // an older pack is replaced in one step: it is never deleted before the new one is in place
                if fm.fileExists(atPath: dest.path) {
                    _ = try fm.replaceItemAt(dest, withItemAt: part)
                } else {
                    try fm.moveItem(at: part, to: dest)
                }
                message = String(localized: "Pack de shaders importé : \(dest.lastPathComponent) (installé au prochain build)")
            } catch {
                let fm = FileManager.default
                if movedFromInbox, fm.fileExists(atPath: part.path), !fm.fileExists(atPath: url.path) {
                    try? fm.moveItem(at: part, to: url)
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
        let dest = Engine.importsDir.appendingPathComponent(url.lastPathComponent)
        let fm = FileManager.default
        do {
            // a game of the same name is replaced in one step, never deleted first (a failed move would lose both)
            if fm.fileExists(atPath: dest.path) {
                _ = try fm.replaceItemAt(dest, withItemAt: url)
            } else {
                try fm.moveItem(at: url, to: dest)   // rename on the same volume
            }
            lastResult = String(localized: "Déplacé dans imports/ (instantané)")
            PickerLog.shared.add("Inbox -> imports : \(url.lastPathComponent)")
        } catch {
            lastResult = String(localized: "Déplacement impossible : \(error.localizedDescription)")
        }
        pendingInbox = nil
    }

    func discardInbox() {
        guard let url = pendingInbox else { return }
        pendingInbox = nil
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
    }

    /// Dismisses the Inbox prompt without deleting the copy (the "Plus tard" button).
    func dismissInbox() {
        pendingInbox = nil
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
        // table of contents).  It stays nil here -- the chain, or the icon reader, is the judge.
        _ = n
        return Probe(size: Int64(st.st_size), titleId: nil)
    }
}

/// The external games, in `Documents/library.json`.  The bookmark is the only handle: it is resolved
/// at use time, and refreshed when iOS says it is stale.
enum ExternalLibrary {
    static var url: URL { Engine.documents.appendingPathComponent("library.json") }

    static func all() -> [ExternalGame] {
        guard let data = Engine.readCappedData(at: url, maxBytes: 4 * 1024 * 1024) else { return [] }
        let iso = JSONDecoder()
        iso.dateDecodingStrategy = .iso8601
        if let list = try? iso.decode([ExternalGame].self, from: data) {
            return list
        }
        // Fallback for any pre-ISO-8601 file written with Foundation's default numeric timestamps.
        return (try? JSONDecoder().decode([ExternalGame].self, from: data)) ?? []
    }

    static func add(_ game: ExternalGame) {
        var list = all().filter { $0.id != game.id }
        list.append(game)
        save(list)
    }

    static func remove(_ game: ExternalGame) {
        save(all().filter { $0.id != game.id })
    }

    static func save(_ list: [ExternalGame]) {
        let enc = JSONEncoder()
        enc.dateEncodingStrategy = .iso8601
        if let data = try? enc.encode(list) { try? data.write(to: url, options: .atomic) }
    }

    /// Removes bookmarks that actually point to files already inside `Documents/` (left by earlier copy-import flows).
    static func pruneDuplicatesInDocuments() {
        let current = all()
        guard !current.isEmpty else { return }
        let docsPrefix = Engine.documents.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        let kept = current.filter { game in
            var stale = false
            guard let resolved = try? URL(resolvingBookmarkData: game.bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale) else {
                return true
            }
            return !resolved.resolvingSymlinksInPath().standardizedFileURL.path.hasPrefix(docsPrefix)
        }
        if kept.count != current.count {
            save(kept)
        }
    }

    /// Resolves a bookmark and keeps the security scope open for the caller's closure.  `isStale`
    /// rewrites the entry so the URL does not rot.
    static func withURL<T>(_ game: ExternalGame, _ body: (URL) throws -> T) rethrows -> T? {
        var stale = false
        guard let url = try? URL(resolvingBookmarkData: game.bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &stale)
        else { return nil }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        if stale, let fresh = try? url.bookmarkData(options: [], includingResourceValuesForKeys: [.fileSizeKey, .nameKey], relativeTo: nil) {
            var updated = game
            updated.bookmark = fresh
            add(updated)
        }
        return try body(url)
    }
}
