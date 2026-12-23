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

    /// Bytes actually freed when deleting `url`: skips regular files with `linkCount > 1` (hard links
    /// shared with `games/` or `shaders/`, e.g. in `Exports/`, C2-C-1.10).
    nonisolated private static func exclusiveEntrySize(_ url: URL) -> Int64 {
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &isDir) else { return 0 }
        if !isDir.boolValue {
            let v = try? url.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey, .linkCountKey])
            if let lc = v?.linkCount, lc > 1 { return 0 }
            return Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        var total: Int64 = 0
        let e = fm.enumerator(at: url, includingPropertiesForKeys: [.fileSizeKey, .totalFileAllocatedSizeKey, .linkCountKey, .isRegularFileKey], options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            let v = try? f.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey, .linkCountKey, .isRegularFileKey])
            guard v?.isRegularFile == true else { continue }
            if let lc = v?.linkCount, lc > 1 { continue }
            total += Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        return total
    }

    /// Total build bytes for a single title (`games/<ID>` minus all saves/sidecars + `slots/<ID>`).
    /// Single source of truth shared by `GameSheet`, `Storage.detailedBreakdown()`, and `SettingsHome` (C2-C-2.17 / C2-C-3.33).
    nonisolated static func buildBytes(titleID: String, docs: URL = Engine.documents) -> Int64 {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard tid.count == 16 else { return 0 }
        let fm = FileManager.default
        let gamesDir = docs.appendingPathComponent("games", isDirectory: true)
        let dir = gamesDir.appendingPathComponent(tid, isDirectory: true)
        var total: Int64 = 0
        var isDir: ObjCBool = false
        if fm.fileExists(atPath: dir.path, isDirectory: &isDir), isDir.boolValue, !LibraryStore.isDumpImport(dir, gamesDir: gamesDir) {
            total = entrySize(dir)
            for name in AccountUsersLogic.allSaveDirNames {
                let saveDir = dir.appendingPathComponent(name)
                if fm.fileExists(atPath: saveDir.path) { total -= entrySize(saveDir) }
            }
            let deviceSaveDir = dir.appendingPathComponent(SaveVault.deviceSaveDirName)
            if fm.fileExists(atPath: deviceSaveDir.path) { total -= entrySize(deviceSaveDir) }
            for name in SaveVault.sizeFileNames {
                let szFile = dir.appendingPathComponent(name)
                if fm.fileExists(atPath: szFile.path) { total -= entrySize(szFile) }
            }
            let usersFile = AccountUsersLogic.registryURL(gameDir: dir)
            if fm.fileExists(atPath: usersFile.path) { total -= entrySize(usersFile) }
            total = max(0, total)
        }
        let slotDir = docs.appendingPathComponent("slots", isDirectory: true).appendingPathComponent(tid, isDirectory: true)
        if fm.fileExists(atPath: slotDir.path) {
            total += entrySize(slotDir)
        }
        return total
    }

    /// Bytes of `Documents/extract/` that are NOT shared via APFS clone with the active game's `slots/<owner>/extract`.
    nonisolated private static func unsharedExtractBytes(docs: URL = Engine.documents) -> Int64 {
        let extractDir = docs.appendingPathComponent("extract")
        let extractSize = entrySize(extractDir)
        guard extractSize > 0 else { return 0 }
        guard let owner = StorageOptimizer.extractionTitle(in: docs)?.uppercased(), !owner.isEmpty else {
            return extractSize
        }
        let slotExtract = docs.appendingPathComponent("slots", isDirectory: true)
            .appendingPathComponent(owner, isDirectory: true)
            .appendingPathComponent("extract", isDirectory: true)
        let shared = entrySize(slotExtract)
        return max(0, extractSize - shared)
    }

    /// Bytes of `Documents/DmGameProbe.framework` that are NOT shared via APFS clone with the active game's `slots/<owner>/DmGameProbe.framework`.
    nonisolated private static func unsharedFrameworkBytes(docs: URL = Engine.documents) -> Int64 {
        let fwDir = docs.appendingPathComponent("DmGameProbe.framework")
        let fwSize = entrySize(fwDir)
        guard fwSize > 0 else { return 0 }
        guard let owner = StorageOptimizer.extractionTitle(in: docs)?.uppercased(), !owner.isEmpty else {
            return fwSize
        }
        let slotFW = docs.appendingPathComponent("slots", isDirectory: true)
            .appendingPathComponent(owner, isDirectory: true)
            .appendingPathComponent("DmGameProbe.framework", isDirectory: true)
        let shared = entrySize(slotFW)
        return max(0, fwSize - shared)
    }

    /// Exclusive bytes under `Documents/Exports` (excluding hard links shared with `games/` or `shaders/`, C2-C-1.10).
    nonisolated static func exclusiveExportsBytes(docs: URL = Engine.documents) -> Int64 {
        let fm = FileManager.default
        let exportsDir = docs.appendingPathComponent("Exports")
        let items = (try? fm.contentsOfDirectory(at: exportsDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        return items.reduce(Int64(0)) { $0 + exclusiveEntrySize($1) }
    }

    /// Total build bytes across all games, unshared active framework, and unshared `extract/` (never double-counting the active slot clone, C2-C-3.33 / C2-C-1.10).
    nonisolated static func totalBuildsBytes(docs: URL = Engine.documents) -> Int64 {
        let fm = FileManager.default
        let gamesDir = docs.appendingPathComponent("games", isDirectory: true)
        let slotsDir = docs.appendingPathComponent("slots", isDirectory: true)
        var tids = Set<String>()
        for dir in (try? fm.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? [] {
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            let tid = dir.lastPathComponent.uppercased()
            if isDir, tid.count == 16, !LibraryStore.isDumpImport(dir, gamesDir: gamesDir) {
                tids.insert(tid)
            }
        }
        for dir in (try? fm.contentsOfDirectory(at: slotsDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? [] {
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            let tid = dir.lastPathComponent.uppercased()
            if isDir, tid.count == 16 { tids.insert(tid) }
        }
        var total = tids.reduce(Int64(0)) { $0 + buildBytes(titleID: $1, docs: docs) }
        total += unsharedFrameworkBytes(docs: docs)
        total += unsharedExtractBytes(docs: docs)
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
        // no build yet (a cancelled one leaves files under the id): the name its file has in the library
        let files = [docs.appendingPathComponent("games"), Engine.importsDir].flatMap { (try? FileManager.default.contentsOfDirectory(atPath: $0.path)) ?? [] }
        if let f = files.first(where: { $0.uppercased().contains("[\(tid)]") }) { return cleanName((f as NSString).deletingPathExtension) }
        return tid
    }

    /// Detailed storage breakdown grouped by category and per game (runs off main thread).
    nonisolated static func detailedBreakdown() -> [CategoryBreakdown] {
        let fm = FileManager.default
        let docs = Engine.documents
        let gamesDir = docs.appendingPathComponent("games")

        // 1. Games (.nsp/.xci/.nsz/.nup and dump folders), in games/ and in imports/ (where the Inbox move puts them)
        var gameEntries: [GameBreakdownEntry] = []
        let gameFiles = (try? fm.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        let importFiles = (try? fm.contentsOfDirectory(at: Engine.importsDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        // the library also lists the packages and dump folders left at the root of Documents (`scanImportsOffMain`); `extract/` is a build's (step 2)
        let rootFiles = ((try? fm.contentsOfDirectory(at: docs, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? [])
            .filter { $0.lastPathComponent != "extract" && $0.lastPathComponent != "games" && $0.lastPathComponent != Engine.importsDir.lastPathComponent }
        for url in gameFiles + importFiles + rootFiles {
            let ext = url.pathExtension.lowercased()
            let lowerName = url.lastPathComponent.lowercased()
            // an unpacked dump folder is a game too, whatever its name (as the library lists it); a built game folder stays a build (step 2)
            let isDump = !["nsp", "xci", "nsz", "xcz", "ncz", "nup"].contains(ext)
                && LibraryStore.isDumpImport(url, gamesDir: gamesDir)
            // C2-C-1.8: also surface archives (.7z/.zip/.rar/.xc0/split parts) and `.shaders.tar` left in games/imports so failed preparations can be seen and deleted.
            let isGameOrArchive = isDump
                || ["nsp", "xci", "nsz", "xcz", "ncz", "nup"].contains(ext)
                || IncomingFileRouter.needsNormalization(url)
                || lowerName.hasSuffix(".shaders.tar")
            guard isGameOrArchive else { continue }
            let sz = entrySize(url)
            guard sz > 0 else { continue }
            let base = isDump ? url.lastPathComponent : url.deletingPathExtension().lastPathComponent
            gameEntries.append(GameBreakdownEntry(
                id: "game:" + url.path,
                title: cleanName(base),
                subtitle: isDump ? "dump" : (lowerName.hasSuffix(".shaders.tar") ? ".shaders.tar" : ".\(ext)"),
                bytes: sz,
                deletablePath: url.path
            ))
        }
        gameEntries.sort { $0.bytes > $1.bytes }

        // 2. Builds (per-game folder minus save/ + slots + active framework + unshared extract/)
        var buildEntries: [GameBreakdownEntry] = []
        var seenBuildTIDs = Set<String>()
        for dir in gameFiles {
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            guard isDir else { continue }
            let tid = dir.lastPathComponent.uppercased()
            guard tid.count == 16, !LibraryStore.isDumpImport(dir, gamesDir: gamesDir) else { continue }
            seenBuildTIDs.insert(tid)
            let total = buildBytes(titleID: tid, docs: docs)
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
        let slotsRoot = docs.appendingPathComponent("slots", isDirectory: true)
        for dir in (try? fm.contentsOfDirectory(at: slotsRoot, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? [] {
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            let tid = dir.lastPathComponent.uppercased()
            guard isDir, tid.count == 16, seenBuildTIDs.insert(tid).inserted else { continue }
            let total = buildBytes(titleID: tid, docs: docs)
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
        let activeFWUnshared = unsharedFrameworkBytes(docs: docs)
        if activeFWUnshared > 0 {
            buildEntries.append(GameBreakdownEntry(
                id: "build:active-fw",
                title: String(localized: "Framework actif"),
                subtitle: "DmGameProbe.framework",
                bytes: activeFWUnshared,
                deletablePath: nil
            ))
        }
        let extractDir = docs.appendingPathComponent("extract")
        let extractUnshared = unsharedExtractBytes(docs: docs)
        if extractUnshared > 0 {
            buildEntries.append(GameBreakdownEntry(
                id: "build:extract",
                title: String(localized: "Extraction temporaire"),
                subtitle: "extract/",
                bytes: extractUnshared,
                deletablePath: extractDir.path
            ))
        }
        buildEntries.sort { $0.bytes > $1.bytes }

        // 3. Shaders (per-game packs under Documents/shaders/<profile>/<TID>, the work folders <TID>.work beside them + shadercache/)
        var shaderMap: [String: (title: String, bytes: Int64, paths: [String])] = [:]
        var shaderEntries: [GameBreakdownEntry] = []
        let extractionOwner = StorageOptimizer.extractionTitle(in: docs)
        let killedNoted = fm.fileExists(atPath: ResumeBuild.killedURL.path)
        for f in StorageLeftoverLogic.shaderFolders(in: docs.appendingPathComponent("shaders")) {
            let sz = entrySize(f.url)
            guard sz > 0 else { continue }
            if f.isWork {
                // several GB a build leaves beside the pack: its own row, so that it can go without the pack; a build that can go on keeps it
                let deletable = StorageLeftoverLogic.workIsDeletable(
                    keptSplit: fm.fileExists(atPath: f.url.appendingPathComponent("kept.split").path),
                    hasResume: fm.fileExists(atPath: f.url.appendingPathComponent("resume.json").path),
                    isExtractionOwner: extractionOwner == f.tid, killedBuildNoted: killedNoted)
                shaderEntries.append(GameBreakdownEntry(
                    id: "work:" + f.url.path,
                    title: gameName(for: f.tid, docs: docs),
                    subtitle: deletable ? String(localized: "fichiers de travail du build") : String(localized: "fichiers de travail (build à reprendre)"),
                    bytes: sz,
                    deletablePath: deletable ? f.url.path : nil
                ))
                continue
            }
            var cur = shaderMap[f.tid] ?? (gameName(for: f.tid, docs: docs), 0, [])
            cur.bytes += sz
            cur.paths.append(f.url.path)
            shaderMap[f.tid] = cur
        }
        shaderEntries += shaderMap.map { tid, v in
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

        // 4. Saves (live save + per-account save_user2..8 + Documents/Saves/<TID>[_userN])
        var saveMap: [String: (title: String, bytes: Int64, copies: Int)] = [:]
        for dir in gameFiles {
            let tid = dir.lastPathComponent.uppercased()
            guard tid.count == 16 else { continue }
            var sz: Int64 = 0
            for name in AccountUsersLogic.allSaveDirNames {
                sz += entrySize(dir.appendingPathComponent(name))
            }
            sz += entrySize(dir.appendingPathComponent(SaveVault.deviceSaveDirName))
            for name in SaveVault.sizeFileNames {
                sz += entrySize(dir.appendingPathComponent(name))
            }
            sz += entrySize(AccountUsersLogic.registryURL(gameDir: dir))
            if sz > 0 {
                saveMap[tid] = (gameName(for: tid, docs: docs), sz, 0)
            }
        }
        let savesRoot = docs.appendingPathComponent("Saves")
        let saveDirs = (try? fm.contentsOfDirectory(at: savesRoot, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? []
        for dir in saveDirs {
            let rawName = dir.lastPathComponent
            let baseTid = rawName.split(separator: "_", maxSplits: 1).first.map(String.init) ?? rawName
            let tid = baseTid.uppercased()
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

        // 5. Exports (Documents/Exports/*) — count only exclusive bytes (skip hard links shared with games/shaders, C2-C-1.10).
        let exportsDir = docs.appendingPathComponent("Exports")
        let exportItems = (try? fm.contentsOfDirectory(at: exportsDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        let exportEntries = exportItems.compactMap { url -> GameBreakdownEntry? in
            let sz = exclusiveEntrySize(url)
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
    /// `Exports/` and its game folders, `shaders/` and `shaders/<profile>/`.
    nonisolated static func trashParents() -> [URL] {
        let fm = FileManager.default
        let docs = Engine.documents
        func subdirs(_ dir: URL) -> [URL] {
            ((try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles])) ?? [])
                .filter { (try? $0.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false }
        }
        let exports = docs.appendingPathComponent("Exports", isDirectory: true)
        let shaders = docs.appendingPathComponent("shaders", isDirectory: true)
        return [docs, Engine.gamesDir, Engine.importsDir, exports, shaders] + subdirs(exports) + subdirs(shaders)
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

    /// The shader folders of a game that was deleted (`Shelf.delete`): each is renamed to its trash now, and the trash deleted off the main thread
    /// (`done` then).  Returns the folders that could not be renamed: they are still there, whole.
    static func dropShaders(of titleID: String, done: @escaping @MainActor () -> Void) -> (moved: Int, left: [URL]) {
        let tid = titleID.uppercased()
        var trash: [URL] = []
        var left: [URL] = []
        for f in StorageLeftoverLogic.shaderFolders(in: Engine.documents.appendingPathComponent("shaders", isDirectory: true)) where f.tid == tid {
            if let t = moveToTrash(f.url) { trash.append(t) } else { left.append(f.url) }
        }
        if !trash.isEmpty {
            let gone = trash
            Task {
                await removeOffMain { for t in gone { _ = remove(t) } }
                done()
            }
        }
        return (trash.count, left)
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
        if entry.id == "build:extract" {
            // C2-C-1.10: route `build:extract` through `clearExtractOutcome` so cloned active-slot blocks are never counted as freed.
            return await clearExtractOutcome(bytes: entrySize(url))
        }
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
        // the owner's kept build is an APFS clone of `extract/` (`BuildSlots`): the blocks they share stay on disk
        let shared = await Task.detached(priority: .userInitiated) { () -> Int64 in
            guard let owner = StorageOptimizer.extractionTitle(in: Engine.documents) else { return 0 }
            return size(of: BuildSlots.slotDir(owner).appendingPathComponent("extract"))
        }.value
        return await trashAndRemove(Engine.documents.appendingPathComponent("extract"), bytes: max(0, bytes - shared))
    }

    @discardableResult
    static func clearShaderCache(bytes: Int64) async -> Int64 { await clearShaderCacheOutcome(bytes: bytes).freed }

    static func clearShaderCacheOutcome(bytes: Int64) async -> FreeOutcome {
        await trashAndRemove(Engine.documents.appendingPathComponent("shadercache"), bytes: bytes)
    }

    @discardableResult
    static func clearExports(bytes: Int64) async -> Int64 { await clearExportsOutcome(bytes: bytes).freed }

    static func clearExportsOutcome(bytes: Int64) async -> FreeOutcome {
        // C2-C-1.10: only report exclusive bytes (hard-linked companions keep their blocks on disk).
        let exportsDir = Engine.documents.appendingPathComponent("Exports")
        let exclusive = await Task.detached(priority: .userInitiated) { exclusiveEntrySize(exportsDir) }.value
        return await trashAndRemove(exportsDir, bytes: min(bytes, exclusive))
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
        /// The account (`1...8`) whose `save` / `save_userN` this entry is.
        var user: Int = 1
        /// The account's nickname when the list shows more than the active account (`all(allUsers: true)`), nil otherwise.
        var account: String? = nil
        /// Unique per game and account: the key of a list showing every account.
        var rowID: String { "\(id)#\(user)" }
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

    /// The selected local user slot (`1...8`, default `1`) from `Documents/games/<titleID>/settings.tsv`,
    /// validated against `<gameDir>/save.users` so a corrupt registry or unregistered slot falls back to 1
    /// identically to host `hle_account_users.c` (R10-16).
    nonisolated static func activeUser(for titleID: String) -> Int {
        let gameDir = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
        let url = gameDir.appendingPathComponent("settings.tsv")
        // as the engine and the settings sheet read it: a stray byte or Windows line ends must not send the saves to account 1
        guard let data = try? Data(contentsOf: url) else { return 1 }
        var chosen = 1
        for line in String(decoding: data, as: UTF8.self).split(whereSeparator: \.isNewline) {
            let parts = line.split(separator: "\t", maxSplits: 1)
            if parts.count == 2, (parts[0] == "user" || parts[0] == "DM_USER") {
                let raw = parts[1].trimmingCharacters(in: .whitespacesAndNewlines)
                if raw.count == 1, let digit = raw.first, digit >= "1" && digit <= "8",
                   let slot = Int(raw) {
                    chosen = slot
                    break
                }
            }
        }
        if chosen > 1 {
            // Host falls back to account 1 if `save.users` is corrupt or lacks the slot bit.
            let regURL = AccountUsersLogic.registryURL(gameDir: gameDir)
            if FileManager.default.fileExists(atPath: regURL.path) {
                guard let reg = AccountUsersLogic.readRegistry(gameDir: gameDir),
                      (reg.mask & (1 << (chosen - 1))) != 0 else { return 1 }
            }
        }
        return chosen
    }

    nonisolated static func snapshotsDir(for titleID: String, user: Int? = nil) -> URL {
        let slot = user ?? activeUser(for: titleID)
        return snapshotsDir.appendingPathComponent(
            AccountUsersLogic.snapshotsFolderName(titleID: titleID, slot: slot),
            isDirectory: true
        )
    }

    nonisolated static func liveSave(_ titleID: String, user: Int? = nil) -> URL {
        let slot = user ?? activeUser(for: titleID)
        return Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
            .appendingPathComponent(AccountUsersLogic.saveDirName(for: slot), isDirectory: true)
    }

    /// C-4.3: device save folder (`games/<titleID>/save_device`, `h_fs_MountDeviceSave`), paired with user slot 1.
    nonisolated static func deviceSave(_ titleID: String) -> URL {
        Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
            .appendingPathComponent(SaveVault.deviceSaveDirName, isDirectory: true)
    }

    /// Every replacement of a live save goes through it (`restore`, `switchProfile`, `startBlankProfile`, `JKSV.importBackup`); « Jouer » waits for it.
    nonisolated static let liveSaveGate = SaveVault.LiveSaveGate()

    /// The top-level names in the selected account's live save (and in the console's, for account 1).
    nonisolated static func liveSaveEntries(_ titleID: String) -> [String] {
        let slot = activeUser(for: titleID)
        let folders = [liveSave(titleID, user: slot)] + (slot == 1 ? [deviceSave(titleID)] : [])
        return folders.flatMap { (try? FileManager.default.contentsOfDirectory(atPath: $0.path)) ?? [] }
    }

    /// True when `titleID` holds live save data for `slot` (`save` / `save_userN`, plus `save_device` for slot 1).
    nonisolated static func hasLiveSaveData(_ titleID: String, user: Int? = nil) -> Bool {
        let fm = FileManager.default
        let slot = user ?? activeUser(for: titleID)
        if fm.fileExists(atPath: liveSave(titleID, user: slot).path) { return true }
        return slot == 1 && fm.fileExists(atPath: deviceSave(titleID).path)
    }

    /// Total live save bytes for `slot` (`save` / `save_userN`, plus `save_device` and `.size` records for slot 1).
    nonisolated static func liveSaveBytes(_ titleID: String, user: Int) -> Int64 {
        let fm = FileManager.default
        var total: Int64 = 0
        let live = liveSave(titleID, user: user)
        if fm.fileExists(atPath: live.path) { total += Storage.size(of: live) }
        if user == 1 {
            let dev = deviceSave(titleID)
            if fm.fileExists(atPath: dev.path) { total += Storage.size(of: dev) }
            let gameDir = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
            for name in SaveVault.sizeFileNames {
                let f = gameDir.appendingPathComponent(name)
                if fm.fileExists(atPath: f.path) { total += Storage.size(of: f) }
            }
        }
        return total
    }

    /// Newest modification date across `live` (and `save_device` for slot 1).
    nonisolated static func liveSaveDate(_ titleID: String, user: Int) -> Date? {
        let fm = FileManager.default
        var dates: [Date] = []
        let live = liveSave(titleID, user: user)
        if fm.fileExists(atPath: live.path),
           let d = (try? live.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate {
            dates.append(d)
        }
        if user == 1 {
            let dev = deviceSave(titleID)
            if fm.fileExists(atPath: dev.path),
               let d = (try? dev.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate {
                dates.append(d)
            }
        }
        return dates.max()
    }

    /// One entry per game, for its active account.  `allUsers`: one entry per account that has a save (`save`, `save_user2...8`),
    /// the active one first, so a save of account 2..8 is reachable even when another account is selected (R10-17).
    nonisolated static func all(includeWithoutSave: Bool = false, allUsers: Bool) -> [Entry] {
        let fm = FileManager.default
        return all(includeWithoutSave: includeWithoutSave).flatMap { entry -> [Entry] in
            let gameDir = Engine.gamesDir.appendingPathComponent(entry.id, isDirectory: true)
            let active = activeUser(for: entry.id)
            var present = AccountUsersLogic.saveSlots(present: { fm.fileExists(atPath: gameDir.appendingPathComponent($0).path) })
            if fm.fileExists(atPath: deviceSave(entry.id).path) && !present.contains(1) {
                present.insert(1, at: 0)
            }
            let slots = AccountUsersLogic.savesListSlots(active: active, withSave: present)
            guard allUsers, slots != [active] else {
                var e = entry
                e.user = active
                return [e]
            }
            let registry = AccountUsersLogic.readRegistry(gameDir: gameDir) ?? .defaultSingle
            return slots.map { slot in
                let has = present.contains(slot)
                return Entry(id: entry.id, name: entry.name, bytes: has ? liveSaveBytes(entry.id, user: slot) : 0,
                             date: has ? liveSaveDate(entry.id, user: slot) : nil, hasSave: has,
                             user: slot, account: AccountUsersLogic.displayName(for: slot, in: registry))
            }
        }
    }

    nonisolated static func all(includeWithoutSave: Bool = false) -> [Entry] {
        let fm = FileManager.default
        let dirs = (try? fm.contentsOfDirectory(at: Engine.gamesDir, includingPropertiesForKeys: [.isDirectoryKey],
                                               options: [.skipsHiddenFiles])) ?? []
        return dirs.compactMap { dir in
            let isDir = (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
            guard isDir else { return nil }
            let tid = dir.lastPathComponent
            let active = activeUser(for: tid)
            let hasActiveSave = hasLiveSaveData(tid, user: active)
            let hasAnyUserSave = hasActiveSave
                || fm.fileExists(atPath: deviceSave(tid).path)
                || AccountUsersLogic.allSaveDirNames.contains {
                    fm.fileExists(atPath: dir.appendingPathComponent($0).path)
                }
            let nameURL = dir.appendingPathComponent("name.txt")
            if !hasAnyUserSave {
                guard includeWithoutSave else { return nil }
                let entries = (try? fm.contentsOfDirectory(atPath: dir.path)) ?? []
                guard !BuiltStateLogic.isPreparationLeftover(entries) else { return nil }
                let isGameFolder = fm.fileExists(atPath: nameURL.path) || (tid.count == 16 && tid.allSatisfy(\.isHexDigit))
                guard isGameFolder else { return nil }
            }
            let name = (try? String(contentsOf: nameURL, encoding: .utf8))?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            return Entry(id: tid,
                         name: (name?.isEmpty == false ? name! : tid.uppercased()),
                         bytes: hasActiveSave ? liveSaveBytes(tid, user: active) : 0,
                         date: hasActiveSave ? liveSaveDate(tid, user: active) : nil,
                         hasSave: hasActiveSave, user: active)
        }
        .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    /// A copy, never a move: the game keeps playing with the live save.
    @discardableResult
    nonisolated static func export(_ entry: Entry) -> URL? {
        let fm = FileManager.default
        let stamp = ISO8601DateFormatter().string(from: Date()).replacingOccurrences(of: ":", with: "-")
        let dest = exportsDir.appendingPathComponent("\(entry.id)_\(stamp)", isDirectory: true)
        do {
            try fm.createDirectory(at: dest, withIntermediateDirectories: true)
            let from = liveSave(entry.id, user: entry.user)
            if fm.fileExists(atPath: from.path) {
                for item in (try? fm.contentsOfDirectory(at: from, includingPropertiesForKeys: nil)) ?? [] {
                    try? fm.copyItem(at: item, to: dest.appendingPathComponent(item.lastPathComponent))
                }
            }
            if entry.user == 1 {
                let dev = deviceSave(entry.id)
                if fm.fileExists(atPath: dev.path) {
                    try? fm.copyItem(at: dev, to: dest.appendingPathComponent(SaveVault.deviceSaveDirName))
                }
                let gameDir = Engine.gamesDir.appendingPathComponent(entry.id, isDirectory: true)
                for name in SaveVault.sizeFileNames {
                    let src = gameDir.appendingPathComponent(name)
                    if fm.fileExists(atPath: src.path) {
                        try? fm.copyItem(at: src, to: dest.appendingPathComponent(name))
                    }
                }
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
    nonisolated static func snapshot(_ entry: Entry, origin: Origin = .manuelle, label: String? = nil) -> Snapshot? {
        snapshot(titleID: entry.id, user: entry.user, origin: origin, label: label)
    }

    nonisolated static func store(for titleID: String, user: Int? = nil) -> SaveVault.Store { SaveVault.Store(root: snapshotsDir(for: titleID, user: user)) }

    /// The account a snapshot belongs to (its folder `Saves/<TID>` or `Saves/<TID>_userN`), not the one selected now: the list on screen can
    /// predate a change of account, and a restore or a delete must stay in the snapshot's own store and save.
    nonisolated static func owner(of snap: Snapshot) -> Int {
        AccountUsersLogic.slot(ofSnapshotsFolder: snap.url.deletingLastPathComponent().lastPathComponent)
    }

    nonisolated static func store(of snap: Snapshot) -> SaveVault.Store { store(for: snap.titleID, user: owner(of: snap)) }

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
    nonisolated static func snapshot(titleID: String, user: Int? = nil, origin: Origin = .manuelle, label: String? = nil) -> Snapshot? {
        snapshotOutcome(titleID: titleID, user: user, origin: origin, label: label).snapshot
    }

    /// `snapshot(titleID:)` with the reason when nothing was made.
    @discardableResult
    nonisolated static func snapshotOutcome(titleID: String, user: Int? = nil, origin: Origin = .manuelle, label: String? = nil) -> SnapshotOutcome {
        let fm = FileManager.default
        let slot = user ?? activeUser(for: titleID)
        let source = liveSave(titleID, user: slot)
        let devSource: URL? = slot == 1 ? deviceSave(titleID) : nil
        let sizeDir: URL? = slot == 1 ? Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true) : nil
        let hasLive = fm.fileExists(atPath: source.path)
        let hasDevice = devSource.map { fm.fileExists(atPath: $0.path) } ?? false
        guard hasLive || hasDevice else { return .noSave }
        let store = store(for: titleID, user: slot)
        do {
            switch try SaveVault.takeSnapshot(live: source, store: store, titleID: titleID, origin: origin.rawValue, label: label,
                                              skipIfUnchanged: origin == .auto, app: appVersion,
                                              deviceLive: devSource, sizeFilesDir: sizeDir) {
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
    nonisolated static func snapshots(for titleID: String, user: Int? = nil) -> [Snapshot] {
        SaveVault.list(store(for: titleID, user: user)).map { make($0, titleID: titleID) }
    }

    nonisolated static func latest(for titleID: String, limit: Int = 3) -> [Snapshot] {
        Array(snapshots(for: titleID).prefix(limit))
    }

    nonisolated private static func make(_ s: SaveVault.Stored, titleID: String) -> Snapshot {
        let m = s.manifest
        let bytes = m?.bytes ?? (s.legacyPayload ? Storage.sizeOffMain(s.payload) : 0)
        let combined = m?.isDeduplicated == true ? m?.combinedEntries : nil
        let files = m?.files ?? combined?.count ?? 0
        return Snapshot(titleID: titleID, folder: s.folder, url: s.dir, date: s.date, bytes: bytes, fileCount: files,
                        origin: Origin(rawValue: s.origin ?? "") ?? (s.manifestUnreadable ? .manuelle : .auto),
                        method: m?.method ?? "inconnu",
                        label: m?.label ?? SaveVault.labelFromFolder(s.folder), pinned: s.pinned,
                        entries: combined, dirs: m?.dirs ?? [])
    }

    /// Thread-safe human timestamp formatter for `nonisolated` save operations.
    nonisolated private static func formatHumanStamp(_ date: Date) -> String {
        let f = DateFormatter()
        f.locale = Locale.current
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy HH:mm")
        return f.string(from: date)
    }

    /// Put a snapshot back as the live `save`: the live save is first snapshotted as `avant-restauration`, then the snapshot is
    /// materialized and verified beside `save` and swapped in (the live save is set aside, never deleted first).
    nonisolated static func restore(_ snap: Snapshot) -> Outcome { liveSaveGate.replace { restoreNow(snap) } }

    nonisolated private static func restoreNow(_ snap: Snapshot) -> Outcome {
        let fm = FileManager.default
        guard fm.fileExists(atPath: snap.url.path) else {
            return Outcome(ok: false, message: String(localized: "Snapshot illisible : \(snap.folder)"))
        }
        let gameDir = Engine.gamesDir.appendingPathComponent(snap.titleID, isDirectory: true)
        guard fm.fileExists(atPath: gameDir.path) else {
            return Outcome(ok: false, message: String(localized: "Jeu absent : \(snap.titleID)"))
        }
        let owner = owner(of: snap)
        let live = liveSave(snap.titleID, user: owner)
        let devLive: URL? = owner == 1 ? deviceSave(snap.titleID) : nil
        let sizeDir: URL? = owner == 1 ? gameDir : nil

        var before: Snapshot?
        if fm.fileExists(atPath: live.path) || (devLive.map { fm.fileExists(atPath: $0.path) } ?? false) {
            guard let kept = snapshot(titleID: snap.titleID, user: owner, origin: .avantRestauration, label: "avant-restauration") else {
                return Outcome(ok: false, message: String(localized: "Impossible de conserver l'état courant : restauration annulée."))
            }
            before = kept
        }

        let outcome = SaveVault.restore(snapshotDir: snap.url, store: store(for: snap.titleID, user: owner),
                                        live: live, stagingParent: gameDir,
                                        deviceLive: devLive, sizeFilesDir: sizeDir)
        switch outcome {
        case .unreadable(let why):
            RunJournal.app("restauration refusée (\(snap.titleID)/\(snap.folder)) : \(why)")
            return Outcome(ok: false, message: String(localized: "Snapshot illisible ou abîmé : rien n'a été remplacé."))
        case .swap(.liveIntact):
            return Outcome(ok: false, message: String(localized: "Remplacement de save impossible."))
        case .swap(.liveAside(let aside)):
            RunJournal.app("restauration : l'ancienne sauvegarde de \(snap.titleID) est restée dans \(aside.lastPathComponent)")
            let stamp = before.map { formatHumanStamp($0.date) } ?? "?"
            return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : restaure le snapshot avant-restauration du \(stamp)."))
        case .swap(.swapped):
            break
        }
        // A restored save supersedes any pending blank-start offline marker for this title and account (C2-C-4.2).
        CloudSavesBookmark.clearBlankStart(titleID: snap.titleID, user: owner)
        RunJournal.app("sauvegarde restaurée (\(snap.titleID)) depuis \(snap.folder)")
        let stamp = formatHumanStamp(snap.date)
        let message = before.map { String(localized: "Sauvegarde restaurée depuis le \(stamp) · état précédent conservé (\($0.folder))") }
            ?? String(localized: "Sauvegarde restaurée depuis le \(stamp)")
        return Outcome(ok: true, message: message)
    }

    /// Removes the snapshot, then the contents no other snapshot names; the per-title folder goes with its last snapshot.
    @discardableResult
    nonisolated static func delete(_ snap: Snapshot) -> Bool {
        SaveVault.deleteSnapshot(snap.url, store: store(of: snap))
    }

    // MARK: Save profiles (SaveProfilesLogic)

    nonisolated private static func profileItems(_ titleID: String, user: Int? = nil) -> [SaveProfilesLogic.Item] {
        snapshots(for: titleID, user: user).map { .init(folder: $0.folder, date: $0.date, origin: $0.origin.rawValue, label: $0.label, pinned: $0.pinned) }
    }

    nonisolated static func profiles(for titleID: String, user: Int? = nil) -> [SaveProfilesLogic.Profile] {
        SaveProfilesLogic.profiles(profileItems(titleID, user: user))
    }

    /// One per account: loading a profile on account 2 does not change which profile account 1's save belongs to (account 1 keeps the old key).
    nonisolated private static func activeKey(_ titleID: String, user: Int? = nil) -> String {
        "save_profile." + AccountUsersLogic.snapshotsFolderName(titleID: titleID.uppercased(), slot: user ?? activeUser(for: titleID))
    }

    /// The profile the live save belongs to (nil: none, or it was deleted).
    nonisolated static func activeProfile(for titleID: String, user: Int? = nil) -> String? {
        SaveProfilesLogic.active(AppSettings.string(activeKey(titleID, user: user)), among: profiles(for: titleID, user: user))
    }

    nonisolated private static func setActiveProfile(_ titleID: String, _ name: String?, user: Int? = nil) {
        AppSettings.set(activeKey(titleID, user: user), string: name ?? "")
    }

    /// The live save becomes the newest state of the profile `name` (a new one, or the active one saved again); older states of that profile
    /// return to the ordinary retention.  The live save is untouched.
    nonisolated static func saveProfile(titleID: String, name: String, user: Int? = nil) -> Outcome {
        let slot = user ?? activeUser(for: titleID)
        guard let n = SaveProfilesLogic.clean(name) else { return Outcome(ok: false, message: String(localized: "Donne un nom au profil.")) }
        let taken = snapshotOutcome(titleID: titleID, user: slot, origin: .profil, label: n)
        guard let snap = taken.snapshot else {
            if case .failed(let reason) = taken { return Outcome(ok: false, message: String(localized: "Copie impossible : \(reason)")) }
            return Outcome(ok: false, message: String(localized: "Pas de profil : ce jeu n'a pas encore de sauvegarde."))
        }
        _ = setPinned(snap, true)
        let store = store(for: titleID, user: slot)
        for folder in SaveProfilesLogic.superseded(profileItems(titleID, user: slot), name: n) {
            let dir = Saves.snapshotsDir(for: titleID, user: slot).appendingPathComponent(folder, isDirectory: true)
            _ = try? SaveVault.updateManifest(dir, store: store) { $0.origin = Origin.auto.rawValue; $0.pinned = nil }
        }
        setActiveProfile(titleID, n, user: slot)
        RunJournal.app("profil de sauvegarde « \(n) » enregistré (\(titleID))")
        return Outcome(ok: true, message: String(localized: "Profil « \(n) » enregistré."))
    }

    /// « Restaurer » on a copy of the timeline.  The latest state of ANOTHER profile is a change of profile: restored alone, the active profile would keep its name and take
    /// this one's save at the next switch (C2-G-4.2: works for any account slot, not only the currently active user).
    nonisolated static func restoreChosen(_ snap: Snapshot) -> Outcome {
        let slot = owner(of: snap)
        if snap.origin == .profil, let name = snap.label.flatMap(SaveProfilesLogic.clean),
           activeProfile(for: snap.titleID, user: slot)?.caseInsensitiveCompare(name) != .orderedSame,
           profiles(for: snap.titleID, user: slot).contains(where: { $0.folder == snap.folder }) {
            return switchProfile(titleID: snap.titleID, to: name, user: slot)
        }
        return restore(snap)
    }

    /// Switches to the profile `name`: the live save is first kept as the active profile's newest state (when there is an active profile),
    /// then the active profile marker is cleared, the other profile's newest state is restored, and the new active profile is recorded.
    nonisolated static func switchProfile(titleID: String, to name: String, user: Int? = nil) -> Outcome {
        let slot = user ?? activeUser(for: titleID)
        return liveSaveGate.replace { switchProfileNow(titleID: titleID, to: name, user: slot) }
    }

    nonisolated private static func switchProfileNow(titleID: String, to name: String, user slot: Int) -> Outcome {
        guard let target = profiles(for: titleID, user: slot).first(where: { $0.name.caseInsensitiveCompare(name) == .orderedSame }),
              let snap = snapshots(for: titleID, user: slot).first(where: { $0.folder == target.folder }) else {
            return Outcome(ok: false, message: String(localized: "Profil introuvable : \(name)"))
        }
        if let current = activeProfile(for: titleID, user: slot), current.caseInsensitiveCompare(target.name) != .orderedSame,
           hasLiveSaveData(titleID, user: slot) {
            // the active profile keeps what was played since it was loaded; if that copy fails, nothing is switched
            let kept = saveProfile(titleID: titleID, name: current, user: slot)
            guard kept.ok else { return kept }
        }
        setActiveProfile(titleID, nil, user: slot)
        let r = restore(snap)
        guard r.ok else { return r }
        setActiveProfile(titleID, target.name, user: slot)
        RunJournal.app("profil de sauvegarde « \(target.name) » chargé (\(titleID))")
        return Outcome(ok: true, message: String(localized: "Profil « \(target.name) » chargé."))
    }

    /// A new game on an empty save: the live save is kept as the active profile's newest state (or as a manual copy when there is no active
    /// profile), then set aside, so the game starts from nothing. Saved later under a new name with `saveProfile`.
    nonisolated static func startBlankProfile(titleID: String) -> Outcome { liveSaveGate.replace { startBlankProfileNow(titleID: titleID) } }

    nonisolated private static func startBlankProfileNow(titleID: String) -> Outcome {
        let fm = FileManager.default
        let slot = activeUser(for: titleID)
        let live = liveSave(titleID, user: slot)
        let dev: URL? = slot == 1 ? deviceSave(titleID) : nil
        let hasLive = fm.fileExists(atPath: live.path)
        let hasDev = dev.map { fm.fileExists(atPath: $0.path) } ?? false
        if hasLive || hasDev {
            let kept: Bool
            if let current = activeProfile(for: titleID) {
                kept = saveProfile(titleID: titleID, name: current).ok
            } else {
                kept = snapshot(titleID: titleID, user: slot, origin: .manuelle, label: "avant-nouveau-profil") != nil
            }
            guard kept else { return Outcome(ok: false, message: String(localized: "Impossible de conserver la sauvegarde actuelle : rien n'a été changé.")) }
            let gameDir = live.deletingLastPathComponent()
            var liveAside: URL?
            if hasLive {
                let aside = gameDir.appendingPathComponent(".save-aside-\(UUID().uuidString.prefix(8))", isDirectory: true)
                do { try fm.moveItem(at: live, to: aside); liveAside = aside } catch {
                    return Outcome(ok: false, message: String(localized: "Impossible de vider la sauvegarde : rien n'a été changé."))
                }
            }
            var devAside: URL?
            if hasDev, let dev {
                let aside = gameDir.appendingPathComponent(".save-device-aside-\(UUID().uuidString.prefix(8))", isDirectory: true)
                do { try fm.moveItem(at: dev, to: aside); devAside = aside } catch {
                    if let liveAside { try? fm.moveItem(at: liveAside, to: live) }
                    return Outcome(ok: false, message: String(localized: "Impossible de vider la sauvegarde : rien n'a été changé."))
                }
            }
            if let liveAside { try? fm.removeItem(at: liveAside) }   // its content is in the vault now
            if let devAside { try? fm.removeItem(at: devAside) }
            if slot == 1 {
                for name in SaveVault.sizeFileNames {
                    try? fm.removeItem(at: gameDir.appendingPathComponent(name))
                }
            }
        }
        setActiveProfile(titleID, nil, user: slot)
        // C-3.15 / C2-C-4.2: prevent iCloud sync (`save_sync.c`: empty local dir -> `SS_PULL`) from pulling the previous save back on next launch.
        if CloudSavesBookmark.hasBookmark {
            CloudSavesBookmark.markBlankStart(titleID: titleID, user: slot)
        }
        RunJournal.app("nouvelle partie sur une sauvegarde vide (\(titleID))")
        return Outcome(ok: true, message: String(localized: "Sauvegarde vide : le jeu repart de zéro. Enregistre-la comme profil quand tu veux."))
    }

    /// Pins (kept whatever the retention says) or unpins.  A legacy copy is migrated first.
    @discardableResult
    nonisolated static func setPinned(_ snap: Snapshot, _ pinned: Bool) -> Bool {
        (try? SaveVault.updateManifest(snap.url, store: store(of: snap)) { $0.pinned = pinned ? true : nil }) != nil
    }

    /// Why a profile's copy cannot take this name, or nil.
    nonisolated static func profileRenameProblem(_ snap: Snapshot, label: String) -> String? {
        guard snap.origin == .profil else { return nil }
        guard let n = SaveProfilesLogic.clean(label) else { return String(localized: "Donne un nom au profil.") }
        let taken = snapshots(for: snap.titleID, user: owner(of: snap)).contains {
            $0.origin == .profil && $0.folder != snap.folder && $0.label.flatMap(SaveProfilesLogic.clean)?.caseInsensitiveCompare(n) == .orderedSame
        }
        return taken ? String(localized: "Un profil porte déjà ce nom.") : nil
    }

    /// Names the snapshot (empty: no name).  The folder keeps its name: only the manifest changes.
    @discardableResult
    nonisolated static func rename(_ snap: Snapshot, label: String) -> Bool {
        if snap.origin == .profil {
            // the label IS the profile: never empty, never another profile's, and the active profile keeps being the active one under its new name
            let user = owner(of: snap)
            let old = snap.label.flatMap(SaveProfilesLogic.clean)
            let all = SaveProfilesLogic.profiles(snapshots(for: snap.titleID, user: user)
                .map { .init(folder: $0.folder, date: $0.date, origin: $0.origin.rawValue, label: $0.label, pinned: $0.pinned) })
            guard let n = SaveProfilesLogic.clean(label), profileRenameProblem(snap, label: label) == nil else { return false }
            let wasActive = old != nil && SaveProfilesLogic.active(AppSettings.string(activeKey(snap.titleID, user: user)), among: all)?
                .caseInsensitiveCompare(old ?? "") == .orderedSame
            guard (try? SaveVault.updateManifest(snap.url, store: store(of: snap)) { $0.label = n }) != nil else { return false }
            if wasActive { AppSettings.set(activeKey(snap.titleID, user: user), string: n) }
            return true
        }
        let clean = label.trimmingCharacters(in: .whitespacesAndNewlines)
        return (try? SaveVault.updateManifest(snap.url, store: store(of: snap)) { $0.label = clean.isEmpty ? nil : String(clean.prefix(80)) }) != nil
    }

    /// What changed from `older` to `newer`; nil when either is a legacy copy not migrated yet.
    nonisolated static func diff(from older: Snapshot, to newer: Snapshot) -> SaveVault.Diff? {
        guard let o = older.entries, let n = newer.entries else { return nil }
        return SaveVault.diff(from: o, to: n)
    }

    /// What changed from the snapshot to the live save now (hashing only the files whose size or date moved).
    nonisolated static func diffWithLive(_ snap: Snapshot, live: URL) -> SaveVault.Diff? {
        guard let old = snap.entries else { return nil }
        let fm = FileManager.default
        let isSlot1 = owner(of: snap) == 1
        let gameDir = live.deletingLastPathComponent()
        let dev = gameDir.appendingPathComponent(SaveVault.deviceSaveDirName, isDirectory: true)
        let hasLive = fm.fileExists(atPath: live.path)
        let hasDev = isSlot1 && fm.fileExists(atPath: dev.path)
        guard hasLive || hasDev else { return nil }
        let reuse = Dictionary(old.map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
        var current: [SaveVault.FileEntry] = []
        if hasLive {
            guard let now = try? SaveVault.scan(live, reuse: reuse) else { return nil }
            current += now.entries
        }
        if hasDev {
            let prefix = SaveVault.deviceSaveDirName + "/"
            var devReuse: [String: SaveVault.FileEntry] = [:]
            for e in old where e.path.hasPrefix(prefix) {
                let rel = String(e.path.dropFirst(prefix.count))
                devReuse[rel] = SaveVault.FileEntry(path: rel, hash: e.hash, size: e.size, mode: e.mode, mtime: e.mtime)
            }
            guard let devNow = try? SaveVault.scan(dev, reuse: devReuse) else { return nil }
            current += devNow.entries.map {
                SaveVault.FileEntry(path: prefix + $0.path, hash: $0.hash, size: $0.size, mode: $0.mode, mtime: $0.mtime)
            }
        }
        if isSlot1, let sz = try? SaveVault.scanSizeFiles(in: gameDir, reuse: reuse) {
            current += sz
        }
        return SaveVault.diff(from: old, to: current)
    }

    /// Runs `body` on a folder holding the snapshot's files: the legacy copy, or a temporary materialization removed afterwards.
    /// `includeCompanions`: with the console's save and the capacity records (`SaveVault.readableFolder`).
    nonisolated static func withReadableFolder<T>(_ snap: Snapshot, includeCompanions: Bool = true, _ body: (URL) -> T) -> T? {
        guard let r = try? SaveVault.readableFolder(snapshotDir: snap.url, store: store(of: snap),
                                                    scratchParent: FileManager.default.temporaryDirectory,
                                                    includeCompanions: includeCompanions) else { return nil }
        defer { if let t = r.temporary { try? FileManager.default.removeItem(at: t) } }
        return body(r.folder)
    }

    /// Where the bytes of one file of the snapshot are (its blob, or the file of a legacy copy).
    nonisolated static func contentURL(_ snap: Snapshot, path: String) -> URL? {
        guard SaveVault.isSafeRelativePath(path) else { return nil }
        if let e = snap.entries?.first(where: { $0.path == path }) {
            guard SaveVault.isBlobName(e.hash) else { return nil }
            return store(of: snap).blob(e.hash)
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

    /// Every game with a save folder (`save`, `save_user2..8`, or `save_device`) or snapshots (across all local user slots).
    static func knownTitleIDs() -> [String] {
        let fm = FileManager.default
        var ids = Set<String>()
        for d in (try? fm.contentsOfDirectory(at: Engine.gamesDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        where AccountUsersLogic.allSaveDirNames.contains(where: { fm.fileExists(atPath: d.appendingPathComponent($0).path) })
            || fm.fileExists(atPath: d.appendingPathComponent(SaveVault.deviceSaveDirName).path) {
            ids.insert(d.lastPathComponent)
        }
        for d in (try? fm.contentsOfDirectory(at: snapshotsDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? [] {
            var isDir: ObjCBool = false
            if fm.fileExists(atPath: d.path, isDirectory: &isDir), isDir.boolValue {
                let raw = d.lastPathComponent
                let base = raw.split(separator: "_", maxSplits: 1).first.map(String.init) ?? raw
                ids.insert(base)
            }
        }
        return ids.sorted()
    }

    /// Set by a game starting: the launch pass stops between two games instead of reading saves while one plays.
    static let maintenanceCancel = CancelFlag()

    /// At launch (the session that ended last quit the app, `Engine.quitGameGracefully`): for every game, the legacy copies are migrated,
    /// an automatic snapshot is taken when the save changed since the newest one (« après la partie »), the retention applies, and the
    /// unreferenced blobs go.  Off the main thread; never while `busy()` (a build or a game uses the save folder).
    static func launchMaintenance(titleIDs: [String], busy: @escaping @MainActor () -> Bool) {
        // every account (`save/`, `save_user2..8/` and their `Saves/<TID>_userN` stores, plus `save_device/` and `.size` for slot 1)
        let jobs = titleIDs.flatMap { id in
            (1...AccountUsersLogic.maxUsers).map { (id: id, store: store(for: id, user: $0), live: liveSave(id, user: $0),
                                                    deviceLive: $0 == 1 ? deviceSave(id) : nil,
                                                    sizeDir: $0 == 1 ? Engine.gamesDir.appendingPathComponent(id, isDirectory: true) : nil) }
        }
        let app = appVersion
        let cancel = maintenanceCancel
        Task.detached(priority: .utility) {
            var made = 0
            for job in jobs {
                if cancel.isSet { break }
                if await MainActor.run(body: { busy() }) { break }
                let fm = FileManager.default
                let hasLive = fm.fileExists(atPath: job.live.path)
                    || (job.deviceLive.map { fm.fileExists(atPath: $0.path) } ?? false)
                guard hasLive || fm.fileExists(atPath: job.store.root.path) else { continue }
                let r = SaveVault.migrateAll(job.store)
                if r.migrated + r.cleaned > 0 || !r.skipped.isEmpty {
                    RunJournal.app("snapshots de \(job.id) dédupliqués : \(r.migrated) migré(s), \(r.cleaned) nettoyé(s)"
                                   + (r.skipped.isEmpty ? "" : " ; laissés tels quels : \(r.skipped.joined(separator: " | "))"))
                }
                if hasLive, !cancel.isSet,
                   case .created? = try? SaveVault.takeSnapshot(live: job.live, store: job.store, titleID: job.id, origin: Origin.auto.rawValue,
                                                                label: nil, skipIfUnchanged: true, app: app, note: "après la partie",
                                                                deviceLive: job.deviceLive, sizeFilesDir: job.sizeDir) {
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
    nonisolated static func export(_ snap: Snapshot) -> URL? {
        let fm = FileManager.default
        let dest = exportsDir.appendingPathComponent("\(snap.titleID)_snapshot_\(snap.folder)", isDirectory: true)
        let done: Bool? = withReadableFolder(snap) { folder in
            do {
                try fm.createDirectory(at: dest, withIntermediateDirectories: true)
                for item in (try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)) ?? [] {
                    let name = item.lastPathComponent
                    if name == SaveVault.archiveDeviceSubdir {
                        try? fm.copyItem(at: item, to: dest.appendingPathComponent(SaveVault.deviceSaveDirName))
                    } else if name == SaveVault.archiveMetaSubdir {
                        for meta in (try? fm.contentsOfDirectory(at: item, includingPropertiesForKeys: nil)) ?? [] {
                            try? fm.copyItem(at: meta, to: dest.appendingPathComponent(meta.lastPathComponent))
                        }
                    } else {
                        try? fm.copyItem(at: item, to: dest.appendingPathComponent(name))
                    }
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

    /// Runs `body` on a folder ready to zip with `ibuilder_jksv_export` for a live save:
    /// when `user == 1` and `save_device/` or `.size` files exist, APFS-clones `save/`, `.ibuilder_save_device/`,
    /// and `.ibuilder_save_meta/` into a scratch folder removed afterwards; otherwise passes `liveSave` directly.
    nonisolated static func withLiveSaveArchiveFolder<T>(titleID: String, user: Int, _ body: (URL) -> T) -> T? {
        let fm = FileManager.default
        let live = liveSave(titleID, user: user)
        let hasLive = fm.fileExists(atPath: live.path)
        guard user == 1 else { return hasLive ? body(live) : nil }
        let dev = deviceSave(titleID)
        let hasDev = fm.fileExists(atPath: dev.path)
        let gameDir = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
        let existingSizes = SaveVault.sizeFileNames.filter { fm.fileExists(atPath: gameDir.appendingPathComponent($0).path) }
        guard hasLive || hasDev else { return nil }
        if !hasDev && existingSizes.isEmpty { return body(live) }
        let scratch = fm.temporaryDirectory.appendingPathComponent("save-export-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: scratch) }
        do {
            try fm.createDirectory(at: scratch, withIntermediateDirectories: true)
            if hasLive {
                // a folder that cannot be read fails the export: an archive without the account's save must not pass for a whole one
                for item in try fm.contentsOfDirectory(at: live, includingPropertiesForKeys: nil) {
                    let name = item.lastPathComponent
                    if name == SaveVault.archiveDeviceSubdir || name == SaveVault.archiveMetaSubdir { continue }
                    try fm.copyItem(at: item, to: scratch.appendingPathComponent(name))
                }
            }
            if hasDev {
                try fm.copyItem(at: dev, to: scratch.appendingPathComponent(SaveVault.archiveDeviceSubdir))
            }
            if !existingSizes.isEmpty {
                let metaDir = scratch.appendingPathComponent(SaveVault.archiveMetaSubdir, isDirectory: true)
                try fm.createDirectory(at: metaDir, withIntermediateDirectories: true)
                for name in existingSizes {
                    try fm.copyItem(at: gameDir.appendingPathComponent(name), to: metaDir.appendingPathComponent(name))
                }
            }
        } catch {
            return nil
        }
        return body(scratch)
    }

    struct ArchiveExport {
        let url: URL?
        let message: String
    }

    nonisolated private static func archiveStamp(from date: Date) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH.mm.ss"
        return f.string(from: date)
    }

    /// Exports `folder` (live save or snapshot payload) into a single `.zip` file in `Documents/Exports/`
    /// so iOS Share Sheet / AirDrop can transfer it cleanly to a Mac or PC.
    nonisolated static func exportArchive(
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
            stamp: stamp ?? archiveStamp(from: now)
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

    nonisolated static func exportArchive(_ snap: Snapshot, gameName: String? = nil) -> ArchiveExport {
        withReadableFolder(snap) { folder in exportArchive(titleID: snap.titleID, gameName: gameName, folder: folder, stamp: snap.folder) }
            ?? ArchiveExport(url: nil, message: String(localized: "Snapshot illisible ou abîmé : rien n'a été exporté."))
    }

    nonisolated static func exportArchive(_ entry: Entry) -> ArchiveExport {
        withLiveSaveArchiveFolder(titleID: entry.id, user: entry.user) { folder in
            exportArchive(titleID: entry.id, gameName: entry.name, folder: folder)
        } ?? ArchiveExport(url: nil, message: String(localized: "Aucune sauvegarde à partager pour l'instant."))
    }

    nonisolated static func exportArchive(titleID: String, gameName: String? = nil) -> ArchiveExport {
        withLiveSaveArchiveFolder(titleID: titleID, user: activeUser(for: titleID)) { folder in
            exportArchive(titleID: titleID, gameName: gameName, folder: folder)
        } ?? ArchiveExport(url: nil, message: String(localized: "Aucune sauvegarde à partager pour l'instant."))
    }

    /// Off-main-actor JKSV zip export (`JKSV.export` in `JKSV.swift` is `@MainActor`-isolated).  `folder` holds the account's save alone: on a console,
    /// JKSV writes every file of the zip into the game's real save, where this app's own folders (`.ibuilder_save_device`) have no place.
    nonisolated static func exportJKSVOffMain(game: String, safeGame: String, rootDir: URL, folder: URL, now: Date = Date()) -> JKSV.Outcome {
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: folder.path), !names.isEmpty else {
            return JKSV.Outcome(ok: false, message: String(localized: "Aucune sauvegarde à partager pour l'instant."))
        }
        let dir = rootDir.appendingPathComponent(safeGame, isDirectory: true)
        let zip = SaveArchiveNaming.uniqueURL(in: dir, base: "\(safeGame) - \(archiveStamp(from: now))", ext: "zip")
        var buf = [CChar](repeating: 0, count: 512)
        let rc = ibuilder_jksv_export(folder.path, zip.path, &buf, Int32(buf.count))
        let said = String(cString: buf)
        guard rc == 0 else { return JKSV.Outcome(ok: false, message: said.isEmpty ? Engine.lastError() : said) }
        RunJournal.app("JKSV : export de \(game) → \(zip.lastPathComponent) (\(said))")
        return JKSV.Outcome(
            ok: true,
            message: String(localized: "Exporté pour JKSV : JKSV/\(dir.lastPathComponent)/\(zip.lastPathComponent) (\(JKSV.summary(said))). Copie le dossier JKSV d'Exports sur la carte SD."),
            url: zip
        )
    }

    // MARK: - Snapshot internals

    nonisolated static var appVersion: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
    }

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
