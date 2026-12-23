import Foundation
import SwiftUI

/// « Optimiser le stockage » (`GameAppSlot*.cs` of the reference app, 0073), the way it makes sense with DirectArchive.
///
/// WHAT THE REFERENCE APP DID.  It extracted every game (a 25.6 GB `.nup`, then a 24.4 GB `RomFS.img`), and « Optimiser le stockage » replaced the game's
/// FILE by an empty stub once the extraction held everything, parking that extraction per game (`games/<id>/slot`, renames) so the next build did not wipe it.
///
/// WHY THAT IS NOT PORTED.  A `.nsp` / `.xci` / `.nsz` is no longer extracted: DirectArchive mounts its RomFS in place (`docs/DIRECT-ARCHIVE.md`), so the file
/// IS the game's data at every launch and emptying it would break the game.  A `.nup` is still unpacked, but into the one shared `extract/` that the next
/// build of any game overwrites (this app keeps no per-game slot), so an emptied `.nup` would depend on a folder the next build removes.  Neither is safe.
///
/// WHAT IT IS INSTEAD.  The space a game really occupies, per game (its file, its shaders, its saves, its snapshots, and who owns the shared extraction), and one
/// action that frees what regenerates by itself or is no longer anybody's:
///  * the shader work folders of builds nobody can resume any more (`shaders/…/<id>.work` of a game other than the paused build's, or of a game no longer there);
///  * what an interrupted copy or swap left behind (`*.part` that no transfer is writing and that is not fresh, `.restauration-*`, `.slot-trash`) under Documents and `games/`,
///    and, as old as such a `.part`, a DLC import's staging (`games/.dlc-import-*`) and a re-assembly's (`Documents/.reassembly`);
///  * an unfinished kept build (`slots/<id>` without `COMPLETE`) of a game that is no longer in the library, and a half-written slot (`slots/.<id>.tmp`);
///    a whole slot only when its game is neither in the library nor in `games/` on the disk, and never the active game's (a deleted game's slot goes
///    with it, `BuildSlots.remove`, but not one kept before that rule nor one whose game folder was deleted from Fichiers);
///  * the automatic snapshots the retention policy no longer keeps (`SaveVault.retained`: all from 24 h, one a day for 2 weeks, one a week after; it
///    already runs after each automatic snapshot and at launch, this is the safety net); snapshots the person made or pinned, and the ones taken before
///    a restore, an import or a deletion, are never touched.
/// It never touches a game file, a save, `extract/`, the shader cache, an export, or a game's settings: « Libérer l'extraction » and « Vider le cache » stay
/// the person's own buttons.
/// « Optimiser le stockage » asked from outside the app (Siri, Raccourcis): the app opens on the confirmation, it deletes nothing by itself.
@MainActor
final class StorageOptimizeRequest: ObservableObject {
    static let shared = StorageOptimizeRequest()
    @Published var pending = false
}

@MainActor
enum StorageOptimizer {
    struct GameUsage: Identifiable {
        var id: String { titleID }
        let titleID: String
        let name: String
        let file: Int64
        let shaders: Int64
        let saves: Int64
        let snapshots: Int64
        /// the game's kept build (`BuildSlots`), 0 for the game whose files are in Documents and has no slot yet
        let slot: Int64
        /// `extract/` is this game's (the profile it holds says so)
        let ownsExtraction: Bool
        /// The active game's slot is an APFS clone of the files in Documents (`BuildSlots.captureActive`, copy-on-write): the blocks are the
        /// extraction's, counted once under « Extraction (partagée) », so the slot's size is shown but not added to the game's total.
        var slotSharesExtraction: Bool { ownsExtraction && slot > 0 }
        var total: Int64 { file + shaders + saves + snapshots + (slotSharesExtraction ? 0 : slot) }
    }

    struct Report {
        var games: [GameUsage]
        /// `extract/`, shared by every game: its size and whose it is
        var extractBytes: Int64
        var extractOwner: String?
        var plan: Plan
    }

    struct Plan {
        var folders: [URL] = []
        var files: [URL] = []
        var oldSnapshots: [Saves.Snapshot] = []
        var knownGameIDs: Set<String> = []
        var bytes: Int64 = 0
        var isEmpty: Bool { folders.isEmpty && files.isEmpty && oldSnapshots.isEmpty }
        var count: Int { folders.count + files.count + oldSnapshots.count }
    }

    // MARK: Measuring (off the main thread: the walks are big)

    nonisolated private static func size(_ url: URL) -> Int64 {
        let fm = FileManager.default
        var dir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &dir) else { return 0 }
        if !dir.boolValue { return Int64((try? url.resourceValues(forKeys: [.fileSizeKey]))?.fileSize ?? 0) }
        var total: Int64 = 0
        let e = fm.enumerator(at: url, includingPropertiesForKeys: [.totalFileAllocatedSizeKey, .fileSizeKey], options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            let v = try? f.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
            total += Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        return total
    }

    /// The newest modification of `url` and, for a folder, of everything in it (a copy writes into a file, not into its folder).
    nonisolated private static func newestModification(_ url: URL) -> Date {
        let key = URLResourceKey.contentModificationDateKey
        var newest = (try? url.resourceValues(forKeys: [key]))?.contentModificationDate ?? .distantPast
        var dir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: url.path, isDirectory: &dir), dir.boolValue else { return newest }
        let e = FileManager.default.enumerator(at: url, includingPropertiesForKeys: [key], options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            if let d = (try? f.resourceValues(forKeys: [key]))?.contentModificationDate, d > newest { newest = d }
        }
        return newest
    }

    /// The title id of the build `extract/` and `profile.tsv` belong to.
    nonisolated static func extractionTitle(in docs: URL) -> String? {
        let url = docs.appendingPathComponent("profile.tsv")
        guard let text = Engine.readCappedString(at: url, maxBytes: 1_048_576) else { return nil }
        guard let line = text.split(separator: "\n").first(where: { $0.hasPrefix("title_id\t") }) else { return nil }
        return line.split(separator: "\t").dropFirst().first.map { String($0).uppercased() }
    }

    /// A build that can still be resumed keeps its work folder: the one the chain is running, the one paused in this session, the one a kill left a note for.
    static func buildsToKeep(chain: ChainRunner, games: [GameEntry]) -> Set<String> {
        var keep = Set<String>()
        func add(_ container: String?) {
            guard let c = container else { return }
            if let t = FolderScan.titleId(in: c) { keep.insert(t.uppercased()) }
            let name = Shelf.clean((c as NSString).deletingPathExtension)
            if let g = games.first(where: { $0.isNamed(name) }) { keep.insert(g.id.uppercased()) }
        }
        add(chain.pausedContainer)
        if chain.running { add(chain.currentContainer) }
        add(ResumeBuild.shared.note?.game)
        if let id = chain.lastRunGameID, chain.running { keep.insert(id) }
        return keep
    }

    /// A work folder a paused build goes on from: its `resume.json`, and no `kept.split` (what a finished build leaves), as `shaders.rs other_paused_work_exists`.
    /// Several games can be paused at once; `buildsToKeep` only knows the last one.
    nonisolated static func isPausedWork(_ folder: URL) -> Bool {
        let fm = FileManager.default
        return fm.fileExists(atPath: folder.appendingPathComponent("resume.json").path)
            && !fm.fileExists(atPath: folder.appendingPathComponent("kept.split").path)
    }

    /// Everything the Réglages card shows.  `games` and `imports` come from the library; `keepWorkFor` are the titles whose build can still be resumed (their work folder is kept);
    /// `transfersRunning`: a download or an upload is writing a `.part` somewhere.
    static func report(games: [GameEntry], imports: [ImportEntry], keepWorkFor: Set<String>, transfersRunning: Bool, snapshotsOf: @escaping @Sendable (String) -> [Saves.Snapshot],
                       liveSave: @escaping @Sendable (String) -> [URL]) async -> Report {
        let docs = Engine.documents
        let gamesDir = Engine.gamesDir
        let owner = extractionTitle(in: docs)
        // what the snapshots take on disk: the blobs once, not the sum of the snapshots' sizes (they share their contents)
        // every account's folder (`Saves/<TID>`, `Saves/<TID>_user2..8`), not only the one selected now
        let snapFolders = Dictionary(uniqueKeysWithValues: games.map { g in
            (g.id, (1...AccountUsersLogic.maxUsers).map { Saves.snapshotsDir(for: g.id, user: $0) })
        })
        let fileSizes: [String: Int64] = Dictionary(imports.compactMap { e in
            (e.titleId ?? FolderScan.titleId(in: URL(fileURLWithPath: e.id).lastPathComponent)).map { ($0.uppercased(), e.size) }
        }, uniquingKeysWith: { $0 + $1 })
        return await Task.detached(priority: .utility) {
            let fm = FileManager.default
            let snaps = Dictionary(uniqueKeysWithValues: games.map { ($0.id, snapshotsOf($0.id)) })
            let saves = Dictionary(uniqueKeysWithValues: games.map { ($0.id, liveSave($0.id)) })
            let shaders = docs.appendingPathComponent("shaders")
            let caches = (try? fm.contentsOfDirectory(at: shaders, includingPropertiesForKeys: nil)) ?? []
            var usage: [GameUsage] = []
            for g in games {
                let tid = g.id.uppercased()
                let names = g.id == tid ? [g.id] : [g.id, tid]
                var seenIds = Set<AnyHashable>()
                var packs: Int64 = 0
                for c in caches {
                    for n in names {
                        let u = c.appendingPathComponent(n)
                        if let rid = (try? u.resourceValues(forKeys: [.fileResourceIdentifierKey]))?.fileResourceIdentifier as? AnyHashable {
                            guard seenIds.insert(rid).inserted else { continue }
                        }
                        packs += size(u)
                    }
                }
                let snapBytes = (snapFolders[g.id] ?? []).reduce(Int64(0)) { $0 + size($1) }
                let saveBytes = (saves[g.id] ?? []).reduce(Int64(0)) { $0 + size($1) }
                usage.append(GameUsage(titleID: g.id, name: g.name, file: fileSizes[tid] ?? 0, shaders: packs, saves: saveBytes,
                                       snapshots: snapBytes, slot: size(BuildSlots.slotDir(tid)), ownsExtraction: owner == tid))
            }
            var plan = Plan()
            // 1. work folders nobody can resume
            var workFolders: [URL] = []
            for dir in [shaders] + caches {
                for u in (try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? [] where u.lastPathComponent.hasSuffix(".work") {
                    workFolders.append(u)
                }
            }
            let inLibrary = Set(games.map { $0.id.uppercased() })
            plan.knownGameIDs = inLibrary
            for w in workFolders {
                let tid = String(w.lastPathComponent.dropLast(".work".count)).uppercased()
                if keepWorkFor.contains(tid) || tid == owner { continue }   // a build that can be resumed, or the current build's
                if inLibrary.contains(tid), isPausedWork(w) { continue }
                plan.folders.append(w)
            }
            // 2. what an interrupted copy, import, swap or re-assembly left behind (`StorageLeftoverLogic.isLeftover`)
            var leftovers: [URL] = []
            for (dir, place) in [(docs, StorageLeftoverLogic.Place.documents), (gamesDir, .games)] {
                for u in (try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? [] {
                    if StorageLeftoverLogic.isLeftover(name: u.lastPathComponent, in: place, age: Date().timeIntervalSince(newestModification(u)),
                                                       transfersRunning: transfersRunning) {
                        leftovers.append(u)
                    }
                }
            }
            for g in (try? fm.contentsOfDirectory(at: gamesDir, includingPropertiesForKeys: nil)) ?? [] {
                for u in (try? fm.contentsOfDirectory(at: g, includingPropertiesForKeys: nil)) ?? [] where u.lastPathComponent.hasPrefix(".restauration-") || u.lastPathComponent.hasPrefix(".import-") {
                    if Date().timeIntervalSince(newestModification(u)) >= 3600 {
                        leftovers.append(u)
                    }
                }
                let modsDir = g.appendingPathComponent("mods", isDirectory: true)
                for u in (try? fm.contentsOfDirectory(at: modsDir, includingPropertiesForKeys: nil)) ?? [] where u.lastPathComponent.hasPrefix(".import-") {
                    if Date().timeIntervalSince(newestModification(u)) >= 3600 {
                        leftovers.append(u)
                    }
                }
            }
            // Abandoned resumable NAS (SFTP) and LAN downloads (`Documents/tmp/{sftp,lan}/<id>/*.part`),
            // swept when no transfer is running and the partial file has been untouched for at least 1 hour.
            if !transfersRunning {
                let tmpDir = docs.appendingPathComponent("tmp", isDirectory: true)
                for sub in ["sftp", "lan"] {
                    let subDir = tmpDir.appendingPathComponent(sub, isDirectory: true)
                    for bucket in (try? fm.contentsOfDirectory(at: subDir, includingPropertiesForKeys: nil)) ?? [] {
                        for u in (try? fm.contentsOfDirectory(at: bucket, includingPropertiesForKeys: nil)) ?? [] where u.pathExtension.lowercased() == "part" {
                            if Date().timeIntervalSince(newestModification(u)) >= 3600 {
                                leftovers.append(u)
                            }
                        }
                    }
                }
            }
            // 2b. a half-written slot, an unfinished one (no `COMPLETE`) of a game that is gone, and a whole one whose `games/<id>` is gone from
            // the disk too (`StorageLeftoverLogic.isLeftoverSlot`).  Measured only once the library has loaded (`SettingsView.measureUsageNow`).
            let known = Set(games.map { $0.id.uppercased() })
            // `games/<id>` is there, in any case (as `BuildSlots.gameFolderExists`)
            let gameFolders = Set(((try? fm.contentsOfDirectory(atPath: gamesDir.path)) ?? []).map { $0.uppercased() })
            for u in (try? fm.contentsOfDirectory(at: BuildSlots.rootDir, includingPropertiesForKeys: [.contentModificationDateKey], options: [])) ?? [] {
                let n = u.lastPathComponent
                let modified = (try? u.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
                if StorageLeftoverLogic.isLeftoverSlot(name: n, age: Date().timeIntervalSince(modified),
                                                       complete: fm.fileExists(atPath: u.appendingPathComponent("COMPLETE").path),
                                                       inLibrary: known.contains(n.uppercased()), isActive: n.uppercased() == owner,
                                                       gameFolderExists: gameFolders.contains(n.uppercased())) {
                    leftovers.append(u)
                }
            }
            plan.files += leftovers.filter { var d: ObjCBool = false; return fm.fileExists(atPath: $0.path, isDirectory: &d) && !d.boolValue }
            plan.folders += leftovers.filter { var d: ObjCBool = false; return fm.fileExists(atPath: $0.path, isDirectory: &d) && d.boolValue }
            // 3. automatic snapshots the retention policy no longer keeps (never a pinned one, never one of another origin)
            var snapshotBytes: Int64 = 0
            let now = Date()
            // the retention runs per account: one account's many snapshots never push out another account's last ones
            for all in games.flatMap({ g in Dictionary(grouping: snaps[g.id] ?? [], by: { Saves.owner(of: $0) }).values }) {
                let keep = SaveVault.retained(all.map { .init(id: $0.id, date: $0.date, isAuto: $0.origin == .auto, pinned: $0.pinned) }, now: now)
                let old = all.filter { $0.origin == .auto && !$0.pinned && !keep.contains($0.id) }
                plan.oldSnapshots += old
                // a deduplicated snapshot frees only the contents no kept snapshot names; a legacy copy frees its own size
                let kept = all.filter { keep.contains($0.id) }
                snapshotBytes += SaveVault.exclusiveBytes(removing: old.compactMap(\.entries), keeping: kept.compactMap(\.entries))
                    + old.filter { !$0.isDeduplicated }.reduce(Int64(0)) { $0 + $1.bytes }
            }
            plan.bytes = plan.folders.reduce(Int64(0)) { $0 + size($1) } + plan.files.reduce(Int64(0)) { $0 + size($1) } + snapshotBytes
            let extract = size(docs.appendingPathComponent("extract"))
            let ownerName = owner.flatMap { o in games.first { $0.id.uppercased() == o }?.name }
            return Report(games: usage.sorted { $0.total > $1.total }, extractBytes: extract, extractOwner: ownerName ?? owner, plan: plan)
        }.value
    }

    /// Applies the plan; returns what was freed.
    static func optimize(_ plan: Plan) async -> Int64 {
        let prep = ShaderPrep.shared
        prep.setClearing(true)
        defer { prep.setClearing(false) }

        guard !RunJournal.running, !prep.busyElsewhere else { return 0 }

        let snaps = plan.oldSnapshots
        let folders = plan.folders, files = plan.files
        let docs = Engine.documents
        let gamesDir = Engine.gamesDir
        let shadersDir = docs.appendingPathComponent("shaders", isDirectory: true)
        let slotsDir = BuildSlots.rootDir
        var protectedWorkIDs = Set<String>()
        if let cur = prep.current { protectedWorkIDs.insert(cur.uppercased()) }
        if let head = prep.queue.first, !prep.stopped { protectedWorkIDs.insert(head.id.uppercased()) }
        if let note = ResumeBuild.shared.note, let tid = FolderScan.titleId(in: note.game) {
            protectedWorkIDs.insert(tid.uppercased())
        }
        let protectedWork = protectedWorkIDs
        let knownGameIDs = plan.knownGameIDs

        let total = await Task.detached(priority: .utility) { () -> Int64 in
            let fm = FileManager.default
            var n: Int64 = 0
            for f in folders {
                if RunJournal.running { break }
                // the plan was made earlier: a NAS / LAN download resumed since then writes to its old `.part` again
                // and a paused download's `.part` is what « Reprendre » goes on from, however long ago it was paused
                let activeTransfers = f.lastPathComponent.lowercased().hasSuffix(".part") ? await MainActor.run { Self.hasActiveTransfers() } : false
                guard isSafeToRemove(f, docs: docs, gamesDir: gamesDir, shadersDir: shadersDir, slotsDir: slotsDir,
                                     protectedWorkIDs: protectedWork, knownGameIDs: knownGameIDs, activeTransfers: activeTransfers) else { continue }
                let sz = size(f)
                if (try? fm.removeItem(at: f)) != nil { n += sz }
            }
            for f in files {
                if RunJournal.running { break }
                let activeTransfers = f.lastPathComponent.lowercased().hasSuffix(".part") ? await MainActor.run { Self.hasActiveTransfers() } : false
                guard isSafeToRemove(f, docs: docs, gamesDir: gamesDir, shadersDir: shadersDir, slotsDir: slotsDir,
                                     protectedWorkIDs: protectedWork, knownGameIDs: knownGameIDs, activeTransfers: activeTransfers) else { continue }
                let sz = size(f)
                if (try? fm.removeItem(at: f)) != nil { n += sz }
            }
            // measured, not summed: deleting a deduplicated snapshot frees only what no other snapshot shares
            if !RunJournal.running {
                let snapFolders = Set(snaps.map { Saves.snapshotsDir(for: $0.titleID, user: Saves.owner(of: $0)) }) // each snapshot's own account
                let before = snapFolders.reduce(Int64(0)) { $0 + size($1) }
                for s in snaps {
                    if RunJournal.running { break }
                    _ = Saves.delete(s)
                }
                n += max(0, before - snapFolders.reduce(Int64(0)) { $0 + size($1) })
            }
            return n
        }.value
        RunJournal.app("stockage optimisé : \(plan.count) élément(s), \(byteText(total)) libérés")
        return total
    }

    private static func hasActiveTransfers() -> Bool {
        !SourceStore.shared.downloads.isEmpty
            || !SourceStore.shared.pausedDownloads.isEmpty
            || !UploadStore.shared.jobs.isEmpty
    }

    /// Re-validates immediately before deleting that an item from an earlier plan has not become live.
    nonisolated private static func isSafeToRemove(
        _ f: URL,
        docs: URL,
        gamesDir: URL,
        shadersDir: URL,
        slotsDir: URL,
        protectedWorkIDs: Set<String>,
        knownGameIDs: Set<String>,
        activeTransfers: Bool
    ) -> Bool {
        if RunJournal.running { return false }
        let fm = FileManager.default
        let resolved = f.resolvingSymlinksInPath().standardizedFileURL
        let p = resolved.path
        let parent = resolved.deletingLastPathComponent().path
        let name = resolved.lastPathComponent
        let shadersPrefix = shadersDir.resolvingSymlinksInPath().standardizedFileURL.path + "/"
        let gamesPath = gamesDir.resolvingSymlinksInPath().standardizedFileURL.path
        let slotsPath = slotsDir.resolvingSymlinksInPath().standardizedFileURL.path

        if p.hasPrefix(shadersPrefix), name.hasSuffix(".work") {
            let tid = String(name.dropLast(".work".count)).uppercased()
            // C2-C-1.13: a paused `.work` folder only stays protected while its game is still known in the library.
            if protectedWorkIDs.contains(tid) || tid == extractionTitle(in: docs) { return false }
            if knownGameIDs.contains(tid), isPausedWork(f) { return false }
            return true
        }

        if parent == slotsPath {
            if name.hasPrefix(".") {
                return name.hasSuffix(".tmp") && Date().timeIntervalSince(newestModification(f)) > StorageLeftoverLogic.slotTmpMinAge
            }
            let tid = name.uppercased()
            if tid == extractionTitle(in: docs) { return false }
            let complete = fm.fileExists(atPath: f.appendingPathComponent("COMPLETE").path)
            let gameFolders = Set(((try? fm.contentsOfDirectory(atPath: gamesDir.path)) ?? []).map { $0.uppercased() })
            if complete && gameFolders.contains(tid) { return false }
            return true
        }

        if name.lowercased().hasSuffix(".part") {
            let minAge: TimeInterval = (p.contains("/tmp/sftp/") || p.contains("/tmp/lan/")) ? 3600 : StorageLeftoverLogic.stagingMinAge
            return !activeTransfers && Date().timeIntervalSince(newestModification(f)) >= minAge
        }

        if name.hasPrefix(".dlc-import-") || name == ".reassembly" || name == ".oodle-load" {
            return Date().timeIntervalSince(newestModification(f)) > StorageLeftoverLogic.stagingMinAge
        }

        if (name.hasPrefix(".restauration-") || name.hasPrefix(".import-")),
           p.hasPrefix(gamesPath + "/"), parent != gamesPath {
            return Date().timeIntervalSince(newestModification(f)) >= 3600
        }

        return true
    }
}
