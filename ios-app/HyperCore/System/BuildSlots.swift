import Foundation

/// « Plusieurs jeux jouables »: one slot per built game, `Documents/slots/<TitleID>/`.
///
/// WHY.  A build leaves ONE game in Documents (`DmGameProbe.framework`, `extract/flat`, the RomFS image, `profile.tsv`, the stamp): the next build, of any
/// game, rewrites them.  A slot keeps what a game needs to boot, so that two built games are both playable and exportable.
///
/// WHAT A SLOT HOLDS.  Exactly what the boot and the IPA export read, cloned with APFS `clonefile` (copy-on-write: no space and almost no time until one
/// side is written, so the RomFS image of a `.nup` is kept as well as a DirectArchive descriptor):
///   `DmGameProbe.framework`, `extract/flat/`, `extract/RomFS.img`, `extract/RomFS.img.src` (a DirectArchive descriptor), `extract/icon.jpg`,
///   `extract/control.nacp` (the engine reads it beside the RomFS: save and cache storage sizes, error codes, the local-play id of engine-patches-next/0587;
///   without it in the slot, a game played from its slot read the control data of the last game built), `profile.tsv`, `gameapp.framework` (the stamp that says the build finished and with which engine).
/// A slot is whole or it does not exist: it is written beside the final folder and swapped in, and `COMPLETE` is its last file.
///
/// WHEN.  `captureActive()` after every build that succeeded (and a hot re-assembly), before the next build starts, and before a slot replaces the active
/// game; `activate(titleID:)` before « Jouer » or an export when the game is not the one in Documents.  Both run off the main thread (the callers are
/// detached tasks), one at a time (`gate`).  A slot is never activated over a build that runs, was killed, or is paused: that build's files are in Documents.
enum BuildSlots {
    enum Outcome: Equatable {
        case alreadyActive
        case activated
        case failed(String)
    }

    /// (path under Documents, required).  The order is the order of the swap, `profile.tsv` LAST: it names the game that owns the active files.
    private static let items: [(path: String, required: Bool)] = [
        ("DmGameProbe.framework", true),
        ("gameapp.framework", true),
        ("extract/flat", true),
        ("extract/RomFS.img", true),
        ("extract/RomFS.img.src", false),
        ("extract/icon.jpg", false),
        ("extract/control.nacp", false),   // the game's own control data (an older slot has none: missing beats another game's, the swap below removes it)
        // a multi-program game (R9-H8/H10): its manifest read at boot (`DM_PROGRAMS`), the other programs' files and RomFS images;
        // a single-program game has none, and the swap removes another game's
        ("extract/programs.tsv", false),
        ("extract/programs.txt", false),
        ("extract/program", false),
        ("extract/flat_multi", false),
        ("extract/romfs_programs", false),
        ("extract/html", false),
        ("extract/romfs-defaults", false),   // the game's default settings files the build changed (romfs_defaults.rs), read over its RomFS: this build's own
        ("profile.tsv", true),
    ]
    /// Copying (when APFS refuses to clone) is only accepted for small items; a multi-GB image is never duplicated by accident.
    private static let copyLimit: Int64 = 256 << 20

    private static let gate = NSLock()

    nonisolated static var rootDir: URL { Engine.documents.appendingPathComponent("slots", isDirectory: true) }
    nonisolated private static var markerURL: URL { Engine.documents.appendingPathComponent(".slot-activating") }
    nonisolated private static var stampURL: URL { Engine.documents.appendingPathComponent("gameapp.framework") }

    nonisolated static func slotDir(_ titleID: String) -> URL {
        rootDir.appendingPathComponent(titleID.uppercased(), isDirectory: true)
    }

    /// Posted (main thread) when a slot appeared, changed or went: the library re-reads which games are playable.
    static let changed = Notification.Name("ibuildernx.buildSlotsChanged")

    // MARK: - Questions (cheap file checks, fine off the main thread)

    /// The slot is there and whole.
    nonisolated static func hasSlot(_ titleID: String) -> Bool {
        let dir = slotDir(titleID)
        let fm = FileManager.default
        guard fm.fileExists(atPath: dir.appendingPathComponent("COMPLETE").path) else { return false }
        return items.allSatisfy { !$0.required || fm.fileExists(atPath: dir.appendingPathComponent($0.path).path) }
    }

    /// What `hasSlot` saw, for the journal line that says why a game is shown « à construire » (`BuiltStateLogic.notBuiltReason`).
    nonisolated static func slotState(_ titleID: String) -> BuiltStateLogic.SlotState {
        let dir = slotDir(titleID)
        let fm = FileManager.default
        guard fm.fileExists(atPath: dir.path) else { return .absent }
        let complete = fm.fileExists(atPath: dir.appendingPathComponent("COMPLETE").path)
        let missing = items.filter { $0.required && !fm.fileExists(atPath: dir.appendingPathComponent($0.path).path) }.map(\.path)
        return complete && missing.isEmpty ? .whole : .incomplete(complete: complete, missing: missing)
    }

    /// The game whose files are in Documents now (the `title_id` row of `profile.tsv`).
    nonisolated static func owner() -> String? {
        StorageOptimizer.extractionTitle(in: Engine.documents)
    }

    /// The build in Documents is finished (the stamp is there), whole, and not half-way through an activation.
    nonisolated static func activeIsWhole() -> Bool {
        let fm = FileManager.default
        guard !fm.fileExists(atPath: markerURL.path) else { return false }
        return items.allSatisfy { !$0.required || fm.fileExists(atPath: Engine.documents.appendingPathComponent($0.path).path) }
    }

    /// This game is the one Documents boots right now.
    nonisolated static func isActive(_ titleID: String) -> Bool {
        owner() == titleID.uppercased() && activeIsWhole()
    }

    /// The game can be played or exported: it is the active one, or its slot is whole.
    nonisolated static func isPlayable(_ titleID: String) -> Bool { isActive(titleID) || hasSlot(titleID) }

    /// The title id of the game whose build is paused on disk in `docs` (stamp missing + matching `<id>.work`), or nil.
    nonisolated static func pausedOwner(in docs: URL = Engine.documents) -> String? {
        let fm = FileManager.default
        let stamp = docs.appendingPathComponent("gameapp.framework")
        guard !fm.fileExists(atPath: stamp.path),
              let o = StorageOptimizer.extractionTitle(in: docs),
              hasWorkFolder(o, in: docs) else { return nil }
        return o
    }

    /// Why no slot may replace the active files right now, or nil.  Persisted facts only (the files), so it holds after the app was killed too.
    nonisolated static func blocker() -> String? {
        let fm = FileManager.default
        if RunJournal.running { return String(localized: "Un build est en cours : attends sa fin avant de changer de jeu.") }
        if PartialBuild.isDiscarding { return String(localized: "Écartement d'un build partiel en cours : réessaie dans un instant.") }
        if fm.fileExists(atPath: ResumeBuild.killedURL.path) { return String(localized: "Un build interrompu attend d'être repris : reprends-le ou écarte-le avant de changer de jeu.") }
        // paused: the stamp is gone (the chain removes it when a build starts) and the work folder of the shader stage is still there
        if pausedOwner() != nil {
            return String(localized: "Le build de ce jeu est en pause : reprends-le ou écarte-le avant de changer de jeu.")
        }
        return nil
    }

    nonisolated private static func hasWorkFolder(_ tid: String, in docs: URL = Engine.documents) -> Bool {
        let fm = FileManager.default
        let shaders = docs.appendingPathComponent("shaders")
        var places = [shaders]
        places += ((try? fm.contentsOfDirectory(at: shaders, includingPropertiesForKeys: nil)) ?? [])
        // a finished build's kept split (`kept.split`, shader_cache_keep / fast boot) is no pause: the chain's own check skips it too
        return places.contains {
            let w = $0.appendingPathComponent("\(tid).work")
            return fm.fileExists(atPath: w.path) && !fm.fileExists(atPath: w.appendingPathComponent("kept.split").path)
        }
    }

    /// What the slot occupies (allocated bytes), 0 when there is none.
    nonisolated static func slotBytes(_ titleID: String) -> Int64 { allocated(slotDir(titleID)) }

    // MARK: - Capture

    /// Keeps the game now in Documents as its slot (its id is the profile's).  False, with a line in the journal, when the build in Documents is not whole.
    @discardableResult
    nonisolated static func captureActive() -> Bool {
        gate.lock(); defer { gate.unlock() }
        return captureLocked()
    }

    /// Before a build of `titleID` rewrites Documents.  False when that would destroy the only playable copy of ANOTHER game: its build is whole,
    /// it could not be kept (a full disk) and no earlier slot of it is there.
    nonisolated static func captureBeforeBuild(of titleID: String?) -> Bool {
        gate.lock(); defer { gate.unlock() }
        if captureLocked() { return true }
        guard let tid = owner(), tid != titleID?.uppercased(), activeIsWhole() else { return true }
        return ExportedGame.isPlayer || tid.count != 16 || hasSlot(tid)
    }

    /// Captures a freshly completed build in Documents as its slot, clearing any stale `.slot-activating` marker
    /// left behind by a previously interrupted slot swap so the new build is never stuck as "not built".
    @discardableResult
    nonisolated static func captureAfterBuild() -> Bool {
        gate.lock(); defer { gate.unlock() }
        try? FileManager.default.removeItem(at: markerURL)
        return captureLocked()
    }

    nonisolated private static func captureLocked() -> Bool {
        guard !ExportedGame.isPlayer, let tid = owner(), tid.count == 16, activeIsWhole() else { return false }
        // the active game was deleted from the library (`games/<id>` is gone, `remove` already took its slot): its files in Documents are
        // nobody's any more, and keeping them as a slot would bring back gigabytes no library entry shows.  Nothing to keep is not a failure.
        guard gameFolderExists(tid) else {
            RunJournal.app("emplacement de jeu (\(tid)) non enregistré : le jeu n'est plus dans la bibliothèque")
            return true
        }
        let fm = FileManager.default
        let docs = Engine.documents
        let dest = slotDir(tid)
        let tmp = rootDir.appendingPathComponent(".\(tid).tmp", isDirectory: true)
        do {
            try fm.createDirectory(at: rootDir, withIntermediateDirectories: true)
            try? fm.removeItem(at: tmp)
            try fm.createDirectory(at: tmp, withIntermediateDirectories: true)
            var kept: [String] = []
            for item in items {
                let src = docs.appendingPathComponent(item.path)
                guard fm.fileExists(atPath: src.path) else { continue }
                let dst = tmp.appendingPathComponent(item.path)
                try fm.createDirectory(at: dst.deletingLastPathComponent(), withIntermediateDirectories: true)
                try cloneOrCopy(src, to: dst)
                kept.append(item.path)
            }
            try (kept.joined(separator: "\n") + "\n").write(to: tmp.appendingPathComponent("COMPLETE"), atomically: true, encoding: .utf8)
            if fm.fileExists(atPath: dest.path) {
                _ = try fm.replaceItemAt(dest, withItemAt: tmp)
            } else {
                try fm.moveItem(at: tmp, to: dest)
            }
            RunJournal.app("emplacement de jeu enregistré : \(tid) (\(kept.count) éléments)")
            notifyChanged()
            return true
        } catch {
            try? fm.removeItem(at: tmp)
            RunJournal.app("emplacement de jeu (\(tid)) non enregistré : \(error.localizedDescription)")
            return false
        }
    }

    /// `games/<id>` is there (any case: a hand-copied folder may not be in capitals).
    nonisolated private static func gameFolderExists(_ tid: String) -> Bool {
        let fm = FileManager.default
        if fm.fileExists(atPath: Engine.gameDir(tid).path) { return true }
        let names = (try? fm.contentsOfDirectory(atPath: Engine.gamesDir.path)) ?? []
        return names.contains { $0.caseInsensitiveCompare(tid) == .orderedSame }
    }

    // MARK: - Activation

    /// The game is not the active one and has a slot: the files that make it bootable are about to be swapped in.
    nonisolated static func needsActivation(_ titleID: String) -> Bool {
        !isActive(titleID) && hasSlot(titleID)
    }

    /// Clones an activation staged and could not swap in: the app was killed in between.  They share the slot's blocks until the slot goes or is rebuilt,
    /// then hold a whole RomFS nothing lists.  At launch, and before an activation stages its own.
    nonisolated static func sweepStaged() {
        for item in items {
            try? FileManager.default.removeItem(at: Engine.documents.appendingPathComponent(item.path + ".ibslot"))
        }
    }

    /// Makes `titleID` the game Documents boots.  Off the main thread; one at a time.
    nonisolated static func activate(titleID: String) -> Outcome {
        gate.lock(); defer { gate.unlock() }
        let tid = titleID.uppercased()
        if isActive(tid) { return .alreadyActive }
        guard !ExportedGame.isPlayer else { return .alreadyActive }
        guard hasSlot(tid) else { return .failed(String(localized: "Ce jeu n'a pas de build gardé : construis-le d'abord.")) }
        if let why = blocker() { return .failed(why) }
        let fm = FileManager.default
        let docs = Engine.documents
        // the game now in Documents must not be lost: its slot is refreshed first (never over a half-made swap: its marker says so)
        if owner() != nil, owner() != tid, !fm.fileExists(atPath: markerURL.path), activeIsWhole() {
            guard captureLocked() else {
                return .failed(String(localized: "Impossible de garder le jeu actuel avant d'en changer (place ou droits) : rien n'a été modifié."))
            }
        }
        sweepStaged()
        let slot = slotDir(tid)
        var staged: [(tmp: URL, dst: URL)] = []
        var swapping = false
        func unstage() { staged.forEach { try? fm.removeItem(at: $0.tmp) } }
        do {
            try fm.createDirectory(at: docs.appendingPathComponent("extract", isDirectory: true), withIntermediateDirectories: true)
            try tid.write(to: markerURL, atomically: true, encoding: .utf8)
            // 1. everything is cloned beside its destination first: a failure here changes nothing that matters
            for item in items {
                let src = slot.appendingPathComponent(item.path)
                guard fm.fileExists(atPath: src.path) else { continue }
                let dst = docs.appendingPathComponent(item.path)
                let tmp = dst.deletingLastPathComponent().appendingPathComponent(dst.lastPathComponent + ".ibslot")
                try? fm.removeItem(at: tmp)
                try cloneOrCopy(src, to: tmp)
                staged.append((tmp, dst))
            }
            // a build that stopped on purpose after its rewrite left its continue note: `extract/ExeFS` stays, but the RomFS and the control data become the
            // other game's here, so continuing would mix the two games.  Without the note that build starts again from the game file.
            for name in ["gameapp.continue", "gameapp.continue.run"] {
                let note = docs.appendingPathComponent(name)
                if fm.fileExists(atPath: note.path) {
                    try fm.removeItem(at: note)
                    RunJournal.app("activation de \(tid) : la continuation d'un autre build (\(name)) est retirée, il repartira du début")
                }
            }
            // 2. then swapped, the profile last
            swapping = true
            for (tmp, dst) in staged {
                if fm.fileExists(atPath: dst.path) {
                    _ = try fm.replaceItemAt(dst, withItemAt: tmp)
                } else {
                    try fm.moveItem(at: tmp, to: dst)
                }
            }
            // an optional item the slot does not have must not survive from the other game (a stale DirectArchive descriptor next to another image)
            for item in items where !item.required && !fm.fileExists(atPath: slot.appendingPathComponent(item.path).path) {
                try? fm.removeItem(at: docs.appendingPathComponent(item.path))
            }
            // nor what the other game's build read and rewrote: a library made at « Jouer » is translated from `extract/ExeFS/main`
            for path in BuildSlotsLogic.buildOnly { try? fm.removeItem(at: docs.appendingPathComponent(path)) }
            // a pending program switch of the game that was active goes; this game's own (`program.owner`) is what its next boot must start
            ProgramSwitch.clearIfNotOwned(by: tid, documentsDir: docs)
            try? fm.removeItem(at: markerURL)
            RunJournal.app("emplacement de jeu activé : \(tid)")
            notifyChanged()
            return .activated
        } catch {
            unstage()
            // the marker stays only once files started to be swapped: then the game is not « active » and the next activation redoes the whole swap
            if !swapping { try? fm.removeItem(at: markerURL) }
            RunJournal.app("activation de l'emplacement (\(tid)) impossible : \(error.localizedDescription)")
            return .failed(String(localized: "Le jeu n'a pas pu être préparé : \(error.localizedDescription)"))
        }
    }

    /// Off the main thread for the caller that is on it.
    static func ensureActive(titleID: String) async -> Outcome {
        await Task.detached(priority: .userInitiated) { activate(titleID: titleID) }.value
    }

    // MARK: - Removal

    /// The build in Documents is this game's and finished (its stamp is there), even with its extraction freed, and no swap was cut short.
    nonisolated static func ownsFinishedBuild(_ titleID: String) -> Bool {
        let fm = FileManager.default
        return owner() == titleID.uppercased() && fm.fileExists(atPath: stampURL.path) && !fm.fileExists(atPath: markerURL.path)
    }

    /// The game goes (library delete): so does its slot, and its build in Documents when it was the active one (`BuildSlotsLogic.takesBootFiles`).
    /// Under the gate: a build, a swap or an export waits here before it touches Documents.  The renamed folders are deleted after it.
    nonisolated static func remove(_ titleID: String) {
        gate.lock()
        let fm = FileManager.default
        let tid = titleID.uppercased()
        try? fm.removeItem(at: slotDir(tid))
        var trash: [URL] = []
        if !ExportedGame.isPlayer,
           BuildSlotsLogic.takesBootFiles(owner: owner(), titleID: tid, finished: ownsFinishedBuild(tid), folderExists: gameFolderExists(tid),
                                          running: RunJournal.running || PartialBuild.isDiscarding, activating: fm.fileExists(atPath: markerURL.path)) {
            trash = BuildSlotsLogic.takeBootFiles(in: Engine.documents, trashPrefix: Storage.trashPrefix)
            RunJournal.app("jeu supprimé (\(tid)) : son build dans Documents est retiré aussi")
        }
        gate.unlock()
        for url in trash { try? fm.removeItem(at: url) }
        notifyChanged()
    }

    nonisolated private static func notifyChanged() {
        DispatchQueue.main.async { NotificationCenter.default.post(name: changed, object: nil) }
    }

    // MARK: - Files

    /// `hc_clonefile` (clone_shim.h, what `Saves` uses): `dst` must not exist.  A clone that APFS refuses is a copy only when the item is small.
    nonisolated private static func cloneOrCopy(_ src: URL, to dst: URL) throws {
        let rc = src.path.withCString { s in dst.path.withCString { d in hc_clonefile(s, d) } }
        if rc == 0 { return }
        let reason = String(cString: hc_clonefile_error(rc))
        guard allocated(src) <= copyLimit else {
            throw SlotError.tooBigToCopy(String(localized: "\(src.lastPathComponent) : clonage impossible (\(reason)) et trop gros pour être copié"))
        }
        try FileManager.default.copyItem(at: src, to: dst)
    }

    enum SlotError: LocalizedError {
        case tooBigToCopy(String)
        var errorDescription: String? {
            switch self { case .tooBigToCopy(let s): s }
        }
    }

    nonisolated private static func allocated(_ url: URL) -> Int64 {
        let fm = FileManager.default
        var dir: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &dir) else { return 0 }
        if !dir.boolValue {
            let v = try? url.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
            return Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        var total: Int64 = 0
        let e = fm.enumerator(at: url, includingPropertiesForKeys: [.totalFileAllocatedSizeKey, .fileSizeKey], options: [], errorHandler: nil)
        while let f = e?.nextObject() as? URL {
            let v = try? f.resourceValues(forKeys: [.totalFileAllocatedSizeKey, .fileSizeKey])
            total += Int64(v?.totalFileAllocatedSize ?? v?.fileSize ?? 0)
        }
        return total
    }
}
