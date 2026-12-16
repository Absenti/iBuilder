import Foundation
import UIKit

/// What the app occupies, and the two things that grow until deleted: `extract/` (the unpacked game
/// and its RomFS image, tens of gigabytes) and the shader cache.  Reported and freed from Réglages,
/// because a 25 GB dump leaves no room for a second one.
@MainActor
enum Storage {
    struct Item: Identifiable {
        let id = UUID()
        let name: String
        let path: String
        let bytes: Int64
    }

    nonisolated static func size(of url: URL) -> Int64 {
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &isDir) else { return 0 }
        if !isDir.boolValue {
            return (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? 0
        }
        var total: Int64 = 0
        let e = fm.enumerator(at: url, includingPropertiesForKeys: [.fileSizeKey, .totalFileAllocatedSizeKey],
                              options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            let v = try? f.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
            total += Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        return total
    }

    /// Everything the app can reclaim, biggest first.
    nonisolated static func breakdown() -> [Item] {
        let docs = Engine.documents
        let candidates: [(String, URL)] = [
            (String(localized: "Extraction (jeu décompressé)"), docs.appendingPathComponent("extract")),
            (String(localized: "Jeux construits (frameworks)"), docs.appendingPathComponent("DmGameProbe.framework")),
            (String(localized: "Builds gardés par jeu"), docs.appendingPathComponent("slots")),
            (String(localized: "Shaders"), docs.appendingPathComponent("shaders")),
            (String(localized: "Cache de shaders"), docs.appendingPathComponent("shadercache")),
            (String(localized: "Exports"), docs.appendingPathComponent("Exports")),
            (String(localized: "Snapshots de sauvegarde"), docs.appendingPathComponent("Saves")),
        ]
        return candidates
            .map { Item(name: $0.0, path: $0.1.path, bytes: size(of: $0.1)) }
            .filter { $0.bytes > 0 }
            .sorted { $0.bytes > $1.bytes }
    }

    static var total: Int64 { breakdown().reduce(0) { $0 + $1.bytes } }

    enum CategoryKind: String, CaseIterable, Identifiable {
        case games, builds, shaders, saves, exports
        var id: String { rawValue }
    }

    struct GameBreakdownEntry: Identifiable, Hashable {
        let id: String
        let title: String
        let subtitle: String?
        let bytes: Int64
        let deletablePath: String?
    }

    struct CategoryBreakdown: Identifiable {
        let kind: CategoryKind
        let title: String
        let bytes: Int64
        let entries: [GameBreakdownEntry]
        var id: String { kind.id }
    }

    nonisolated private static func entrySize(_ url: URL) -> Int64 {
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &isDir) else { return 0 }
        if !isDir.boolValue {
            return (try? url.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey]))
                .map { Int64($0.totalFileAllocatedSize ?? $0.fileSize ?? 0) } ?? 0
        }
        var total: Int64 = 0
        let e = fm.enumerator(at: url, includingPropertiesForKeys: [.fileSizeKey, .totalFileAllocatedSizeKey], options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            let v = try? f.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
            total += Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        return total
    }

    nonisolated private static func cleanName(_ raw: String) -> String {
        let c = raw.replacingOccurrences(of: #"\s*\[[^\]]*\]"#, with: "", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return c.isEmpty ? raw : c
    }

    nonisolated private static func gameName(for titleID: String, docs: URL) -> String {
        let tid = titleID.uppercased()
        let nameFile = docs.appendingPathComponent("games").appendingPathComponent(tid).appendingPathComponent("name.txt")
        if let txt = try? String(contentsOf: nameFile, encoding: .utf8)
            .split(whereSeparator: \.isNewline).first.map({ String($0).trimmingCharacters(in: .whitespacesAndNewlines) }),
           !txt.isEmpty {
            return txt
        }
        return tid
    }

    /// Detailed storage breakdown grouped by category and per game (runs off main thread).
    nonisolated static func detailedBreakdown() -> [CategoryBreakdown] {
        let fm = FileManager.default
        let docs = Engine.documents
        let gamesDir = docs.appendingPathComponent("games")

        // 1. Games (.nsp/.xci/.nsz/.nup), in games/ and in imports/ (where the Inbox move puts them)
        var gameEntries: [GameBreakdownEntry] = []
        let gameFiles = (try? fm.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        let importFiles = (try? fm.contentsOfDirectory(at: Engine.importsDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        for url in gameFiles + importFiles {
            let ext = url.pathExtension.lowercased()
            guard ["nsp", "xci", "nsz", "xcz", "ncz", "nup"].contains(ext) else { continue }
            let sz = entrySize(url)
            guard sz > 0 else { continue }
            let base = url.deletingPathExtension().lastPathComponent
            gameEntries.append(GameBreakdownEntry(
                id: "game:" + url.path,
                title: cleanName(base),
                subtitle: ".\(ext)",
                bytes: sz,
                deletablePath: url.path
            ))
        }
        gameEntries.sort { $0.bytes > $1.bytes }

        // 2. Builds (per-game folder minus save/ + slots + active framework + extract/)
        var buildEntries: [GameBreakdownEntry] = []
        for dir in gameFiles {
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            guard isDir else { continue }
            let tid = dir.lastPathComponent.uppercased()
            guard tid.count == 16 else { continue }
            var total = entrySize(dir)
            let saveDir = dir.appendingPathComponent("save")
            if fm.fileExists(atPath: saveDir.path) { total -= entrySize(saveDir) }
            let slotDir = docs.appendingPathComponent("slots").appendingPathComponent(tid)
            if fm.fileExists(atPath: slotDir.path) { total += entrySize(slotDir) }
            if total > 0 {
                buildEntries.append(GameBreakdownEntry(
                    id: "build:" + tid,
                    title: gameName(for: tid, docs: docs),
                    subtitle: tid,
                    bytes: total,
                    deletablePath: nil
                ))
            }
        }
        let activeFW = docs.appendingPathComponent("DmGameProbe.framework")
        let activeFWSize = entrySize(activeFW)
        if activeFWSize > 0 {
            buildEntries.append(GameBreakdownEntry(
                id: "build:active-fw",
                title: String(localized: "Framework actif"),
                subtitle: "DmGameProbe.framework",
                bytes: activeFWSize,
                deletablePath: nil
            ))
        }
        let extractDir = docs.appendingPathComponent("extract")
        let extractSize = entrySize(extractDir)
        if extractSize > 0 {
            buildEntries.append(GameBreakdownEntry(
                id: "build:extract",
                title: String(localized: "Extraction temporaire"),
                subtitle: "extract/",
                bytes: extractSize,
                deletablePath: extractDir.path
            ))
        }
        buildEntries.sort { $0.bytes > $1.bytes }

        // 3. Shaders (per-game packs under Documents/shaders/<profile>/<TID> + shadercache/)
        var shaderMap: [String: (title: String, bytes: Int64, paths: [String])] = [:]
        let shadersRoot = docs.appendingPathComponent("shaders")
        let profiles = (try? fm.contentsOfDirectory(at: shadersRoot, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        for prof in profiles {
            let isProfDir = (try? prof.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            guard isProfDir else { continue }
            let tids = (try? fm.contentsOfDirectory(at: prof, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
            for tidDir in tids {
                let tid = tidDir.lastPathComponent.uppercased()
                guard tid.count == 16 else { continue }
                let sz = entrySize(tidDir)
                guard sz > 0 else { continue }
                var cur = shaderMap[tid] ?? (gameName(for: tid, docs: docs), 0, [])
                cur.bytes += sz
                cur.paths.append(tidDir.path)
                shaderMap[tid] = cur
            }
        }
        var shaderEntries = shaderMap.map { tid, v in
            GameBreakdownEntry(
                id: "shader:" + tid,
                title: v.title,
                subtitle: tid,
                bytes: v.bytes,
                deletablePath: v.paths.count == 1 ? v.paths[0] : nil
            )
        }
        let cacheDir = docs.appendingPathComponent("shadercache")
        let cacheSize = entrySize(cacheDir)
        if cacheSize > 0 {
            shaderEntries.append(GameBreakdownEntry(
                id: "shader:cache",
                title: String(localized: "Cache temporaire"),
                subtitle: "shadercache/",
                bytes: cacheSize,
                deletablePath: cacheDir.path
            ))
        }
        shaderEntries.sort { $0.bytes > $1.bytes }

        // 4. Saves (live save + Documents/Saves/<TID>)
        var saveMap: [String: (title: String, bytes: Int64, copies: Int)] = [:]
        for dir in gameFiles {
            let tid = dir.lastPathComponent.uppercased()
            guard tid.count == 16 else { continue }
            let live = dir.appendingPathComponent("save")
            let sz = entrySize(live)
            if sz > 0 {
                saveMap[tid] = (gameName(for: tid, docs: docs), sz, 0)
            }
        }
        let savesRoot = docs.appendingPathComponent("Saves")
        let saveDirs = (try? fm.contentsOfDirectory(at: savesRoot, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        for dir in saveDirs {
            let tid = dir.lastPathComponent.uppercased()
            let sz = entrySize(dir)
            let snaps = ((try? fm.contentsOfDirectory(atPath: dir.path)) ?? []).filter { !$0.hasPrefix(".") }.count
            guard sz > 0 || snaps > 0 else { continue }
            var cur = saveMap[tid] ?? (gameName(for: tid, docs: docs), 0, 0)
            cur.bytes += sz
            cur.copies += snaps
            saveMap[tid] = cur
        }
        let saveEntries = saveMap.map { tid, v in
            let sub = v.copies == 0 ? tid : (v.copies == 1 ? String(localized: "1 copie") : String(localized: "\(v.copies) copies"))
            return GameBreakdownEntry(id: "save:" + tid, title: v.title, subtitle: sub, bytes: v.bytes, deletablePath: nil)
        }.sorted { $0.bytes > $1.bytes }

        // 5. Exports (Documents/Exports/*)
        let exportsDir = docs.appendingPathComponent("Exports")
        let exportItems = (try? fm.contentsOfDirectory(at: exportsDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        let exportEntries = exportItems.compactMap { url -> GameBreakdownEntry? in
            let sz = entrySize(url)
            guard sz > 0 else { return nil }
            return GameBreakdownEntry(id: "export:" + url.path, title: url.lastPathComponent, subtitle: nil, bytes: sz, deletablePath: url.path)
        }.sorted { $0.bytes > $1.bytes }

        var categories: [CategoryBreakdown] = [
            CategoryBreakdown(kind: .games, title: String(localized: "Jeux"), bytes: gameEntries.reduce(0) { $0 + $1.bytes }, entries: gameEntries),
            CategoryBreakdown(kind: .builds, title: String(localized: "Builds"), bytes: buildEntries.reduce(0) { $0 + $1.bytes }, entries: buildEntries),
            CategoryBreakdown(kind: .shaders, title: String(localized: "Shaders"), bytes: shaderEntries.reduce(0) { $0 + $1.bytes }, entries: shaderEntries),
            CategoryBreakdown(kind: .saves, title: String(localized: "Sauvegardes"), bytes: saveEntries.reduce(0) { $0 + $1.bytes }, entries: saveEntries),
        ]
        if !exportEntries.isEmpty {
            categories.append(CategoryBreakdown(kind: .exports, title: String(localized: "Exports"), bytes: exportEntries.reduce(0) { $0 + $1.bytes }, entries: exportEntries))
        }
        return categories
    }

    /// The hidden name a deleted item is renamed to in its own folder before its (long) delete: `.trash-<UUID>`.
    nonisolated static let trashPrefix = ".trash-"

    /// Renames `url` to a `.trash-<UUID>` sibling, on the main actor and at once (a rename in the same folder): from then on nothing
    /// sees, rewrites or races the old item, as after a synchronous delete, and only the anonymous trash is left to delete off the main
    /// thread.  nil when the rename fails (or there is nothing there): the caller deletes `url` itself, as before.
    static func moveToTrash(_ url: URL) -> URL? {
        let trash = url.deletingLastPathComponent().appendingPathComponent(trashPrefix + UUID().uuidString)
        do {
            try FileManager.default.moveItem(at: url, to: trash)
            return trash
        } catch {
            return nil
        }
    }

    /// The folders a storage delete leaves its `.trash-*` in: Documents (`extract/`, `shadercache/`, `Exports/`), `games/`, `imports/`,
    /// `Exports/` and its game folders, `shaders/<profile>/`.
    nonisolated static func trashParents() -> [URL] {
        let fm = FileManager.default
        let docs = Engine.documents
        func subdirs(_ dir: URL) -> [URL] {
            ((try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? [])
                .filter { (try? $0.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false }
        }
        let exports = docs.appendingPathComponent("Exports", isDirectory: true)
        return [docs, Engine.gamesDir, Engine.importsDir, exports] + subdirs(exports)
            + subdirs(docs.appendingPathComponent("shaders", isDirectory: true))
    }

    /// At launch: what a delete the app was killed in the middle of left as `.trash-*` goes, off the main thread.
    static func purgeTrashAtLaunch() {
        Task.detached(priority: .utility) {
            let fm = FileManager.default
            for dir in trashParents() {
                for name in (try? fm.contentsOfDirectory(atPath: dir.path)) ?? [] where name.hasPrefix(trashPrefix) {
                    try? fm.removeItem(at: dir.appendingPathComponent(name))
                }
            }
        }
    }

    /// Runs a delete off the main thread (`shadercache/` holds tens of thousands of files, `extract/` tens of GB): `ShaderPrep.clearing` is up meanwhile,
    /// so the delete buttons stay off and the shader preparation waits.
    private static func removeOffMain<T: Sendable>(_ body: @escaping @Sendable () -> T) async -> T {
        let prep = ShaderPrep.shared
        prep.setClearing(true)
        defer { prep.setClearing(false) }
        return await Task.detached(priority: .userInitiated, operation: body).value
    }

    /// What a delete freed, and why it failed (`freed` is then 0: nothing is announced as freed when the delete did not go through).
    struct FreeOutcome: Sendable {
        let freed: Int64
        let error: String?
    }

    /// `removeItem`, an item already gone counting as removed.
    nonisolated private static func remove(_ url: URL) -> String? {
        do {
            try FileManager.default.removeItem(at: url)
            return nil
        } catch let e as CocoaError where e.code == .fileNoSuchFile {
            return nil
        } catch {
            return error.localizedDescription
        }
    }

    /// Moves `url` to its trash now (`moveToTrash`), then deletes the trash off the main thread; when the rename fails, `url` itself is deleted there.
    private static func trashAndRemove(_ url: URL, bytes: Int64) async -> FreeOutcome {
        let target = moveToTrash(url) ?? url
        return await removeOffMain {
            if let error = remove(target) { return FreeOutcome(freed: 0, error: error) }
            return FreeOutcome(freed: bytes, error: nil)
        }
    }

    /// `entry.bytes`, the size the page shows, is what it frees (not walked again).
    @discardableResult
    static func deleteEntry(_ entry: GameBreakdownEntry) async -> Int64 {
        await deleteEntryOutcome(entry).freed
    }

    static func deleteEntryOutcome(_ entry: GameBreakdownEntry) async -> FreeOutcome {
        guard let path = entry.deletablePath else { return FreeOutcome(freed: 0, error: nil) }
        let url = URL(fileURLWithPath: path)
        let bytes = entry.bytes
        // an exported IPA takes the RomFS.img / shader pack its export left in Exports/<game>/ with it
        let exportsDir = IPAExport.exportsDir
        if url.pathExtension.lowercased() == "ipa",
           url.deletingLastPathComponent().standardizedFileURL.path == exportsDir.standardizedFileURL.path {
            return await deleteIPA(at: url, exportsDir: exportsDir)
        }
        return await trashAndRemove(url, bytes: bytes)
    }

    /// The IPA and its companions (`ExportedAppsModel.deletePlan`, read off the main thread: it opens the other IPAs' central directories)
    /// are moved to their trash together on the main actor, then deleted off it.
    private static func deleteIPA(at url: URL, exportsDir: URL) async -> FreeOutcome {
        let prep = ShaderPrep.shared
        prep.setClearing(true)
        defer { prep.setClearing(false) }
        let plan = await Task.detached(priority: .userInitiated) { ExportedAppsModel.deletePlan(at: url, exportsDir: exportsDir) }.value
        let ipa = moveToTrash(url) ?? url
        let companions = plan.beside.map { (url: $0, target: moveToTrash($0) ?? $0) }
        for c in companions { IPAExport.noteCompanion(c.url, written: false) }
        let error = await Task.detached(priority: .userInitiated) { () -> String? in
            var first = remove(ipa)
            for c in companions {
                if let e = remove(c.target), first == nil { first = e }
                IPAExport.removeFolderIfDone(c.url.deletingLastPathComponent())
            }
            return first
        }.value
        return FreeOutcome(freed: error == nil ? plan.freed : 0, error: error)
    }

    /// Frees `extract/`: the RomFS image and the rewritten modules are rebuilt from the container.  `bytes`: the size the page showed.
    @discardableResult
    static func clearExtract(bytes: Int64) async -> Int64 { await clearExtractOutcome(bytes: bytes).freed }

    static func clearExtractOutcome(bytes: Int64) async -> FreeOutcome {
        await trashAndRemove(Engine.documents.appendingPathComponent("extract"), bytes: bytes)
    }

    @discardableResult
    static func clearShaderCache(bytes: Int64) async -> Int64 { await clearShaderCacheOutcome(bytes: bytes).freed }

    static func clearShaderCacheOutcome(bytes: Int64) async -> FreeOutcome {
        await trashAndRemove(Engine.documents.appendingPathComponent("shadercache"), bytes: bytes)
    }

    @discardableResult
    static func clearExports(bytes: Int64) async -> Int64 { await clearExportsOutcome(bytes: bytes).freed }

    static func clearExportsOutcome(bytes: Int64) async -> FreeOutcome {
        await trashAndRemove(Engine.documents.appendingPathComponent("Exports"), bytes: bytes)
    }

    static func openExports() {
        let url = Engine.documents.appendingPathComponent("Exports", isDirectory: true)
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        let path = url.path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? url.path
        if let deep = URL(string: "shareddocuments://\(path)"), UIApplication.shared.canOpenURL(deep) {
            UIApplication.shared.open(deep)
        } else if let root = URL(string: "shareddocuments://") {
            UIApplication.shared.open(root)
        }
    }
}

/// Saves: the chain writes `<id>/save` through a work directory and swaps it in atomically.  A copy
/// into `Documents/Exports/<id>_<date>/` is what the user can take out through the Files app.
///
/// Snapshots are the local history (« Frise des sauvegardes », `Library/SaveTimeline.swift`): `Documents/Saves/<TitleID>/<horodatage>/manifest.json`
/// names each file by the SHA-256 of its bytes, and the bytes live once in `Documents/Saves/<TitleID>/.blobs/` (`System/SaveVault.swift`):
/// a snapshot of an unchanged save costs a manifest, a changed one costs only its changed files.  The full copies of the earlier format
/// (`<horodatage>/save/`) are still listed and restorable, and are migrated in the background (launch, opening the timeline, next snapshot).
/// Restoring materializes the snapshot in a staging folder beside `save`, checks every byte against its hash, then swaps it in without
/// ever deleting the live save first (`SaveVault.swapIn`, the swap JKSV uses too) -- after snapshotting the live save as
/// `avant-restauration`, so a restore is itself undoable.
@MainActor
enum Saves {
    struct Entry: Identifiable {
        let id: String          // the title id
        let name: String
        let bytes: Int64
        let date: Date?
        let hasSave: Bool
    }

    /// Why a snapshot exists.  `avantRestauration` is written by `restore` before it swaps.
    enum Origin: String, Codable, CaseIterable {
        case manuelle
        case auto
        case avantRestauration = "avant-restauration"
        /// written by the JKSV import before it swaps the imported save in
        case avantImport = "avant-import"
        /// a save profile's state (`SaveProfilesLogic`): pinned, named by the profile
        case profil

        var label: String {
            switch self {
            case .manuelle: String(localized: "manuelle")
            case .auto: String(localized: "auto")
            case .avantRestauration: String(localized: "avant-restauration")
            case .avantImport: String(localized: "avant-import")
            case .profil: String(localized: "profil")
            }
        }
    }

    struct Snapshot: Identifiable, Hashable {
        let titleID: String
        let folder: String      // 2026-11-27_14-32-05
        let url: URL
        let date: Date
        let bytes: Int64
        let fileCount: Int
        let origin: Origin
        let method: String      // "dedup"; for a legacy full copy "clonefile" or "copie"
        /// the name the person gave it (or the label of its folder)
        var label: String? = nil
        /// kept whatever the retention says
        var pinned = false
        /// the files (path -> hash); nil for a legacy full copy not migrated yet
        var entries: [SaveVault.FileEntry]? = nil
        var dirs: [String] = []

        var id: String { "\(titleID)/\(folder)" }
        /// Where a legacy snapshot's `save` tree lives.  A deduplicated snapshot has no such folder: `Saves.withReadableFolder` (and an
        /// upload, `UploadStore.upload`) materializes its files on demand.
        var payload: URL { url.appendingPathComponent("save", isDirectory: true) }
        var manifest: URL { url.appendingPathComponent("manifest.json") }
        var isDeduplicated: Bool { entries != nil }
        var tree: SaveVault.Tree? { entries.map { SaveVault.Tree(entries: $0, dirs: dirs) } }
    }

    struct Outcome {
        let ok: Bool
        let message: String
    }

    nonisolated static var exportsDir: URL { Engine.documents.appendingPathComponent("Exports", isDirectory: true) }
    nonisolated static var snapshotsDir: URL { Engine.documents.appendingPathComponent("Saves", isDirectory: true) }
    nonisolated static func snapshotsDir(for titleID: String) -> URL {
        snapshotsDir.appendingPathComponent(titleID, isDirectory: true)
    }

    nonisolated static func liveSave(_ titleID: String) -> URL {
        Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
            .appendingPathComponent("save", isDirectory: true)
    }

    nonisolated static func all(includeWithoutSave: Bool = false) -> [Entry] {
        let fm = FileManager.default
        let dirs = (try? fm.contentsOfDirectory(at: Engine.gamesDir, includingPropertiesForKeys: [.isDirectoryKey],
                                               options: [.skipsHiddenFiles])) ?? []
        return dirs.compactMap { dir in
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            guard isDir else { return nil }
            let save = dir.appendingPathComponent("save")
            let hasSave = fm.fileExists(atPath: save.path)
            let nameURL = dir.appendingPathComponent("name.txt")
            if !hasSave {
                guard includeWithoutSave else { return nil }
                let tid = dir.lastPathComponent
                let entries = (try? fm.contentsOfDirectory(atPath: dir.path)) ?? []
                guard !BuiltStateLogic.isPreparationLeftover(entries) else { return nil }
                let isGameFolder = fm.fileExists(atPath: nameURL.path) || (tid.count == 16 && tid.allSatisfy(\.isHexDigit))
                guard isGameFolder else { return nil }
            }
            let name = (try? String(contentsOf: nameURL, encoding: .utf8))?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            let date = hasSave ? (try? save.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate : nil
            return Entry(id: dir.lastPathComponent,
                         name: (name?.isEmpty == false ? name! : dir.lastPathComponent.uppercased()),
                         bytes: hasSave ? Storage.size(of: save) : 0, date: date, hasSave: hasSave)
        }
        .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    /// A copy, never a move: the game keeps playing with the live save.
    @discardableResult
    static func export(_ entry: Entry) -> URL? {
        let fm = FileManager.default
        let stamp = exportStamp.string(from: Date()).replacingOccurrences(of: ":", with: "-")
        let dest = exportsDir.appendingPathComponent("\(entry.id)_\(stamp)", isDirectory: true)
        do {
            try fm.createDirectory(at: dest, withIntermediateDirectories: true)
            let from = liveSave(entry.id)
            for item in (try? fm.contentsOfDirectory(at: from, includingPropertiesForKeys: nil)) ?? [] {
                try? fm.copyItem(at: item, to: dest.appendingPathComponent(item.lastPathComponent))
            }
            return dest
        } catch {
            return nil
        }
    }

    // MARK: - Snapshots

    /// Snapshot `save` into `Documents/Saves/<TitleID>/<horodatage>/` (a manifest, plus the blobs of the contents not stored yet).
    /// `label` is appended to the folder name (`...-avant-restauration`) so a listing reads without opening the manifests.
    @discardableResult
    static func snapshot(_ entry: Entry, origin: Origin = .manuelle, label: String? = nil) -> Snapshot? {
        snapshot(titleID: entry.id, origin: origin, label: label)
    }

    nonisolated static func store(for titleID: String) -> SaveVault.Store { SaveVault.Store(root: snapshotsDir(for: titleID)) }

    /// What a snapshot attempt gave: a copy, no save to copy (or nothing new for `auto`), or a failure with its reason (disk full, ...),
    /// so a failed copy is not said as "no save yet".
    enum SnapshotOutcome {
        case made(Snapshot)
        case noSave
        case unchanged
        case failed(String)

        var snapshot: Snapshot? { if case .made(let s) = self { return s } else { return nil } }
    }

    /// `auto`: nothing is made when the save holds what the newest snapshot already holds (whatever that snapshot's origin), and the
    /// retention runs after.  Manual, before-restore and before-import snapshots are always made (a manifest only, when nothing changed).
    @discardableResult
    nonisolated static func snapshot(titleID: String, origin: Origin = .manuelle, label: String? = nil) -> Snapshot? {
        snapshotOutcome(titleID: titleID, origin: origin, label: label).snapshot
    }

    /// `snapshot(titleID:)` with the reason when nothing was made.
    @discardableResult
    nonisolated static func snapshotOutcome(titleID: String, origin: Origin = .manuelle, label: String? = nil) -> SnapshotOutcome {
        let source = liveSave(titleID)
        guard FileManager.default.fileExists(atPath: source.path) else { return .noSave }
        let store = store(for: titleID)
        do {
            switch try SaveVault.takeSnapshot(live: source, store: store, titleID: titleID, origin: origin.rawValue, label: label,
                                              skipIfUnchanged: origin == .auto, app: appVersion) {
            case .unchanged:
                RunJournal.app("sauvegarde inchangée : pas de nouvelle copie (\(titleID))")
                return .unchanged
            case .created(let folder, _):
                if origin == .auto {
                    let removed = SaveVault.applyRetention(store)
                    RunJournal.app("copie auto de la sauvegarde (\(titleID)) ; \(removed) ancienne(s) copie(s) auto retirée(s) par la règle de conservation")
                }
                guard let made = SaveVault.readStored(store.root.appendingPathComponent(folder, isDirectory: true)).map({ make($0, titleID: titleID) }) else {
                    RunJournal.app("copie de la sauvegarde illisible après écriture (\(titleID)) : \(folder)")
                    return .failed(String(localized: "la copie a été écrite mais ne se relit pas"))
                }
                return .made(made)
            }
        } catch {
            RunJournal.app("copie de la sauvegarde impossible (\(titleID)) : \(error)")
            return .failed(error.localizedDescription)
        }
    }

    /// Newest first.  A legacy snapshot directory without a readable manifest still lists: its date comes from the filesystem.
    /// Reads the manifests only: callable off the main thread (`AutoSaveSync`).
    nonisolated static func snapshots(for titleID: String) -> [Snapshot] {
        SaveVault.list(store(for: titleID)).map { make($0, titleID: titleID) }
    }

    static func latest(for titleID: String, limit: Int = 3) -> [Snapshot] {
        Array(snapshots(for: titleID).prefix(limit))
    }

    nonisolated private static func make(_ s: SaveVault.Stored, titleID: String) -> Snapshot {
        let m = s.manifest
        let bytes = m?.bytes ?? (s.legacyPayload ? Storage.sizeOffMain(s.payload) : 0)
        let files = m?.entries?.count ?? m?.files ?? 0
        return Snapshot(titleID: titleID, folder: s.folder, url: s.dir, date: s.date, bytes: bytes, fileCount: files,
                        origin: Origin(rawValue: s.origin ?? "") ?? (s.manifestUnreadable ? .manuelle : .auto),
                        method: m?.method ?? "inconnu",
                        label: m?.label ?? SaveVault.labelFromFolder(s.folder), pinned: s.pinned,
                        entries: m?.isDeduplicated == true ? m?.entries : nil, dirs: m?.dirs ?? [])
    }

    /// Put a snapshot back as the live `save`: the live save is first snapshotted as `avant-restauration`, then the snapshot is
    /// materialized and verified beside `save` and swapped in (the live save is set aside, never deleted first).
    static func restore(_ snap: Snapshot) -> Outcome {
        let fm = FileManager.default
        guard fm.fileExists(atPath: snap.url.path) else {
            return Outcome(ok: false, message: String(localized: "Snapshot illisible : \(snap.folder)"))
        }
        let gameDir = Engine.gamesDir.appendingPathComponent(snap.titleID, isDirectory: true)
        guard fm.fileExists(atPath: gameDir.path) else {
            return Outcome(ok: false, message: String(localized: "Jeu absent : \(snap.titleID)"))
        }
        let live = liveSave(snap.titleID)

        var before: Snapshot?
        if fm.fileExists(atPath: live.path) {
            guard let kept = snapshot(titleID: snap.titleID, origin: .avantRestauration, label: "avant-restauration") else {
                return Outcome(ok: false, message: String(localized: "Impossible de conserver l'état courant : restauration annulée."))
            }
            before = kept
        }

        let outcome = SaveVault.restore(snapshotDir: snap.url, store: store(for: snap.titleID), live: live, stagingParent: gameDir)
        switch outcome {
        case .unreadable(let why):
            RunJournal.app("restauration refusée (\(snap.titleID)/\(snap.folder)) : \(why)")
            return Outcome(ok: false, message: String(localized: "Snapshot illisible ou abîmé : rien n'a été remplacé."))
        case .swap(.liveIntact):
            return Outcome(ok: false, message: String(localized: "Remplacement de save impossible."))
        case .swap(.liveAside(let aside)):
            RunJournal.app("restauration : l'ancienne sauvegarde de \(snap.titleID) est restée dans \(aside.lastPathComponent)")
            let stamp = before.map { humanStamp.string(from: $0.date) } ?? "?"
            return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : restaure le snapshot avant-restauration du \(stamp)."))
        case .swap(.swapped):
            break
        }
        RunJournal.app("sauvegarde restaurée (\(snap.titleID)) depuis \(snap.folder)")
        let stamp = humanStamp.string(from: snap.date)
        let message = before.map { String(localized: "Sauvegarde restaurée depuis le \(stamp) · état précédent conservé (\($0.folder))") }
            ?? String(localized: "Sauvegarde restaurée depuis le \(stamp)")
        return Outcome(ok: true, message: message)
    }

    /// Removes the snapshot, then the contents no other snapshot names; the per-title folder goes with its last snapshot.
    @discardableResult
    static func delete(_ snap: Snapshot) -> Bool {
        SaveVault.deleteSnapshot(snap.url, store: store(for: snap.titleID))
    }

    // MARK: Save profiles (SaveProfilesLogic)

    private static func profileItems(_ titleID: String) -> [SaveProfilesLogic.Item] {
        snapshots(for: titleID).map { .init(folder: $0.folder, date: $0.date, origin: $0.origin.rawValue, label: $0.label, pinned: $0.pinned) }
    }

    static func profiles(for titleID: String) -> [SaveProfilesLogic.Profile] {
        SaveProfilesLogic.profiles(profileItems(titleID))
    }

    private static func activeKey(_ titleID: String) -> String { "save_profile.\(titleID.uppercased())" }

    /// The profile the live save belongs to (nil: none, or it was deleted).
    static func activeProfile(for titleID: String) -> String? {
        SaveProfilesLogic.active(AppSettings.string(activeKey(titleID)), among: profiles(for: titleID))
    }

    private static func setActiveProfile(_ titleID: String, _ name: String?) {
        AppSettings.set(activeKey(titleID), string: name ?? "")
    }

    /// The live save becomes the newest state of the profile `name` (a new one, or the active one saved again); older states of that profile
    /// return to the ordinary retention.  The live save is untouched.
    static func saveProfile(titleID: String, name: String) -> Outcome {
        guard let n = SaveProfilesLogic.clean(name) else { return Outcome(ok: false, message: String(localized: "Donne un nom au profil.")) }
        guard let snap = snapshot(titleID: titleID, origin: .profil, label: n) else {
            return Outcome(ok: false, message: String(localized: "Pas de profil : ce jeu n'a pas encore de sauvegarde."))
        }
        _ = setPinned(snap, true)
        let store = store(for: titleID)
        for folder in SaveProfilesLogic.superseded(profileItems(titleID), name: n) {
            let dir = Saves.snapshotsDir(for: titleID).appendingPathComponent(folder, isDirectory: true)
            _ = try? SaveVault.updateManifest(dir, store: store) { $0.origin = Origin.auto.rawValue; $0.pinned = nil }
        }
        setActiveProfile(titleID, n)
        RunJournal.app("profil de sauvegarde « \(n) » enregistré (\(titleID))")
        return Outcome(ok: true, message: String(localized: "Profil « \(n) » enregistré."))
    }

    /// Switches to the profile `name`: the live save is first kept as the active profile's newest state (when there is an active profile),
    /// then the other profile's newest state is restored (`restore` keeps its own copy of the live save first as well).
    static func switchProfile(titleID: String, to name: String) -> Outcome {
        guard let target = profiles(for: titleID).first(where: { $0.name.caseInsensitiveCompare(name) == .orderedSame }),
              let snap = snapshots(for: titleID).first(where: { $0.folder == target.folder }) else {
            return Outcome(ok: false, message: String(localized: "Profil introuvable : \(name)"))
        }
        if let current = activeProfile(for: titleID), current.caseInsensitiveCompare(target.name) != .orderedSame,
           FileManager.default.fileExists(atPath: liveSave(titleID).path) {
            // the active profile keeps what was played since it was loaded; if that copy fails, nothing is switched
            let kept = saveProfile(titleID: titleID, name: current)
            guard kept.ok else { return kept }
        }
        let r = restore(snap)
        guard r.ok else { return r }
        setActiveProfile(titleID, target.name)
        RunJournal.app("profil de sauvegarde « \(target.name) » chargé (\(titleID))")
        return Outcome(ok: true, message: String(localized: "Profil « \(target.name) » chargé."))
    }

    /// A new game on an empty save: the live save is kept as the active profile's newest state (or as a manual copy when there is no active
    /// profile), then set aside, so the game starts from nothing. Saved later under a new name with `saveProfile`.
    static func startBlankProfile(titleID: String) -> Outcome {
        let fm = FileManager.default
        let live = liveSave(titleID)
        if fm.fileExists(atPath: live.path) {
            let kept: Bool
            if let current = activeProfile(for: titleID) {
                kept = saveProfile(titleID: titleID, name: current).ok
            } else {
                kept = snapshot(titleID: titleID, origin: .manuelle, label: "avant-nouveau-profil") != nil
            }
            guard kept else { return Outcome(ok: false, message: String(localized: "Impossible de conserver la sauvegarde actuelle : rien n'a été changé.")) }
            let aside = live.deletingLastPathComponent().appendingPathComponent(".save-aside-\(UUID().uuidString.prefix(8))", isDirectory: true)
            do { try fm.moveItem(at: live, to: aside) } catch {
                return Outcome(ok: false, message: String(localized: "Impossible de vider la sauvegarde : rien n'a été changé."))
            }
            try? fm.removeItem(at: aside)   // its content is in the vault now
        }
        setActiveProfile(titleID, nil)
        RunJournal.app("nouvelle partie sur une sauvegarde vide (\(titleID))")
        return Outcome(ok: true, message: String(localized: "Sauvegarde vide : le jeu repart de zéro. Enregistre-la comme profil quand tu veux."))
    }

    /// Pins (kept whatever the retention says) or unpins.  A legacy copy is migrated first.
    @discardableResult
    static func setPinned(_ snap: Snapshot, _ pinned: Bool) -> Bool {
        (try? SaveVault.updateManifest(snap.url, store: store(for: snap.titleID)) { $0.pinned = pinned ? true : nil }) != nil
    }

    /// Names the snapshot (empty: no name).  The folder keeps its name: only the manifest changes.
    @discardableResult
    static func rename(_ snap: Snapshot, label: String) -> Bool {
        let clean = label.trimmingCharacters(in: .whitespacesAndNewlines)
        return (try? SaveVault.updateManifest(snap.url, store: store(for: snap.titleID)) { $0.label = clean.isEmpty ? nil : String(clean.prefix(80)) }) != nil
    }

    /// What changed from `older` to `newer`; nil when either is a legacy copy not migrated yet.
    static func diff(from older: Snapshot, to newer: Snapshot) -> SaveVault.Diff? {
        guard let o = older.entries, let n = newer.entries else { return nil }
        return SaveVault.diff(from: o, to: n)
    }

    /// What changed from the snapshot to the live save now (hashing only the files whose size or date moved).
    nonisolated static func diffWithLive(_ snap: Snapshot, live: URL) -> SaveVault.Diff? {
        guard let old = snap.entries else { return nil }
        let reuse = Dictionary(old.map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
        guard let now = try? SaveVault.scan(live, reuse: reuse) else { return nil }
        return SaveVault.diff(from: old, to: now.entries)
    }

    /// Runs `body` on a folder holding the snapshot's files: the legacy copy, or a temporary materialization removed afterwards.
    static func withReadableFolder<T>(_ snap: Snapshot, _ body: (URL) -> T) -> T? {
        guard let r = try? SaveVault.readableFolder(snapshotDir: snap.url, store: store(for: snap.titleID),
                                                    scratchParent: FileManager.default.temporaryDirectory) else { return nil }
        defer { if let t = r.temporary { try? FileManager.default.removeItem(at: t) } }
        return body(r.folder)
    }

    /// Where the bytes of one file of the snapshot are (its blob, or the file of a legacy copy).
    static func contentURL(_ snap: Snapshot, path: String) -> URL? {
        guard SaveVault.isSafeRelativePath(path) else { return nil }
        if let e = snap.entries?.first(where: { $0.path == path }) {
            guard SaveVault.isBlobName(e.hash) else { return nil }
            return store(for: snap.titleID).blob(e.hash)
        }
        let u = snap.payload.appendingPathComponent(path)
        return FileManager.default.fileExists(atPath: u.path) ? u : nil
    }

    /// The space a game's snapshots really take (blobs once, manifests, legacy copies).
    nonisolated static func storedBytes(_ folder: URL) -> Int64 { SaveVault.diskBytes(folder) }

    /// Migrates a game's legacy full copies and collects its unreferenced blobs, off the main thread.
    static func migrate(titleID: String) async -> SaveVault.MigrationReport {
        let store = store(for: titleID)
        return await Task.detached(priority: .utility) {
            let r = SaveVault.migrateAll(store)
            if r.migrated + r.cleaned > 0 || !r.skipped.isEmpty {
                RunJournal.app("snapshots de \(titleID) dédupliqués : \(r.migrated) migré(s), \(r.cleaned) nettoyé(s)"
                               + (r.skipped.isEmpty ? "" : " ; laissés tels quels : \(r.skipped.joined(separator: " | "))"))
            }
            SaveVault.gc(store)
            return r
        }.value
    }

    /// Every game with a save folder or snapshots.
    static func knownTitleIDs() -> [String] {
        let fm = FileManager.default
        var ids = Set<String>()
        for d in (try? fm.contentsOfDirectory(at: Engine.gamesDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        where fm.fileExists(atPath: d.appendingPathComponent("save").path) {
            ids.insert(d.lastPathComponent)
        }
        for d in (try? fm.contentsOfDirectory(at: snapshotsDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? [] {
            var isDir: ObjCBool = false
            if fm.fileExists(atPath: d.path, isDirectory: &isDir), isDir.boolValue { ids.insert(d.lastPathComponent) }
        }
        return ids.sorted()
    }

    /// Set by a game starting: the launch pass stops between two games instead of reading saves while one plays.
    static let maintenanceCancel = CancelFlag()

    /// At launch (the session that ended last quit the app, `Engine.quitGameGracefully`): for every game, the legacy copies are migrated,
    /// an automatic snapshot is taken when the save changed since the newest one (« après la partie »), the retention applies, and the
    /// unreferenced blobs go.  Off the main thread; never while `busy()` (a build or a game uses the save folder).
    static func launchMaintenance(titleIDs: [String], busy: @escaping @MainActor () -> Bool) {
        let jobs = titleIDs.map { (id: $0, store: store(for: $0), live: liveSave($0)) }
        let app = appVersion
        let cancel = maintenanceCancel
        Task.detached(priority: .utility) {
            var made = 0
            for job in jobs {
                if cancel.isSet { break }
                if await MainActor.run(body: { busy() }) { break }
                let fm = FileManager.default
                let hasLive = fm.fileExists(atPath: job.live.path)
                guard hasLive || fm.fileExists(atPath: job.store.root.path) else { continue }
                let r = SaveVault.migrateAll(job.store)
                if r.migrated + r.cleaned > 0 || !r.skipped.isEmpty {
                    RunJournal.app("snapshots de \(job.id) dédupliqués : \(r.migrated) migré(s), \(r.cleaned) nettoyé(s)"
                                   + (r.skipped.isEmpty ? "" : " ; laissés tels quels : \(r.skipped.joined(separator: " | "))"))
                }
                if hasLive, !cancel.isSet,
                   case .created? = try? SaveVault.takeSnapshot(live: job.live, store: job.store, titleID: job.id, origin: Origin.auto.rawValue,
                                                                label: nil, skipIfUnchanged: true, app: app, note: "après la partie") {
                    made += 1
                }
                if fm.fileExists(atPath: job.store.root.path) {
                    SaveVault.applyRetention(job.store)
                    SaveVault.gc(job.store)
                }
            }
            if made > 0 { RunJournal.app("lancement : \(made) copie(s) auto de sauvegarde (changée depuis la dernière copie)") }
        }
    }

    /// A snapshot travels with its manifest: the export is a plain folder the Files app can take.
    @discardableResult
    static func export(_ snap: Snapshot) -> URL? {
        let fm = FileManager.default
        let dest = exportsDir.appendingPathComponent("\(snap.titleID)_snapshot_\(snap.folder)", isDirectory: true)
        let done: Bool? = withReadableFolder(snap) { folder in
            do {
                try fm.createDirectory(at: dest, withIntermediateDirectories: true)
                for item in (try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)) ?? [] {
                    try? fm.copyItem(at: item, to: dest.appendingPathComponent(item.lastPathComponent))
                }
                if fm.fileExists(atPath: snap.manifest.path) {
                    try? fm.copyItem(at: snap.manifest, to: dest.appendingPathComponent("manifest.json"))
                }
                return true
            } catch {
                return false
            }
        }
        return done == true ? dest : nil
    }

    struct ArchiveExport {
        let url: URL?
        let message: String
    }

    /// Exports `folder` (live save or snapshot payload) into a single `.zip` file in `Documents/Exports/`
    /// so iOS Share Sheet / AirDrop can transfer it cleanly to a Mac or PC.
    static func exportArchive(
        titleID: String,
        gameName: String? = nil,
        folder: URL,
        stamp: String? = nil,
        now: Date = Date()
    ) -> ArchiveExport {
        let fm = FileManager.default
        guard fm.fileExists(atPath: folder.path) else {
            return ArchiveExport(url: nil, message: String(localized: "Aucune sauvegarde à partager pour l'instant."))
        }
        let trimmedGame = gameName?.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedName: String
        if let g = trimmedGame, !g.isEmpty {
            resolvedName = g
        } else if let txt = try? String(contentsOf: Engine.gameDir(titleID).appendingPathComponent("name.txt"), encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines), !txt.isEmpty {
            resolvedName = txt
        } else {
            resolvedName = titleID
        }
        let zipURL = SaveArchiveNaming.uniqueZipURL(
            in: exportsDir,
            game: resolvedName,
            titleID: titleID,
            stamp: stamp ?? SaveArchiveNaming.stamp(from: now)
        )
        var buf = [CChar](repeating: 0, count: 512)
        let rc = ibuilder_jksv_export(folder.path, zipURL.path, &buf, Int32(buf.count))
        let said = String(cString: buf)
        guard rc == 0 else {
            let errMsg = !said.isEmpty ? said : (!Engine.lastError().isEmpty ? Engine.lastError() : String(localized: "Export impossible."))
            return ArchiveExport(url: nil, message: errMsg)
        }
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: zipURL.path, isDirectory: &isDir), !isDir.boolValue else {
            return ArchiveExport(url: nil, message: String(localized: "Export impossible."))
        }
        RunJournal.app("export zip sauvegarde : \(resolvedName) → \(zipURL.lastPathComponent) (\(said))")
        return ArchiveExport(
            url: zipURL,
            message: String(localized: "Exportée : \(zipURL.lastPathComponent) (Fichiers › iBuilderNX › Exports)")
        )
    }

    static func exportArchive(_ snap: Snapshot, gameName: String? = nil) -> ArchiveExport {
        withReadableFolder(snap) { folder in exportArchive(titleID: snap.titleID, gameName: gameName, folder: folder, stamp: snap.folder) }
            ?? ArchiveExport(url: nil, message: String(localized: "Snapshot illisible ou abîmé : rien n'a été exporté."))
    }

    static func exportArchive(_ entry: Entry) -> ArchiveExport {
        exportArchive(titleID: entry.id, gameName: entry.name, folder: liveSave(entry.id))
    }

    static func exportArchive(titleID: String, gameName: String? = nil) -> ArchiveExport {
        exportArchive(titleID: titleID, gameName: gameName, folder: liveSave(titleID))
    }

    // MARK: - Snapshot internals

    nonisolated static var appVersion: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
    }

    private static let exportStamp: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        return f
    }()

    /// "27 nov. 2026 à 14:32" -- the wording the rest of the French UI uses.
    static let humanStamp: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale.current
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy HH:mm")
        return f
    }()

    /// Same, with seconds: two snapshots taken in the same minute must not read alike in a list.
    static let humanStampPrecise: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale.current
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy HH:mm:ss")
        return f
    }()

    static func openInFiles() { Storage.openExports() }

    nonisolated static func exports() -> [URL] {
        let fm = FileManager.default
        let items = (try? fm.contentsOfDirectory(at: exportsDir, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        return items.sorted {
            let l = (try? $0.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
            let r = (try? $1.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
            return l > r
        }
    }
}
