import Foundation
import SwiftUI
import UniformTypeIdentifiers

/// JKSV, the Switch's save manager: import and export of a game's save in its folder layout (`GameAppSaves.cs` of the reference app).
///
/// JKSV keeps a backup as a zip whose entries are the save's own files at the root of the archive (or as a plain folder of those files), under
/// `JKSV/<game name>/` on the SD card.  So:
///  * « Exporter vers JKSV » writes `Documents/Exports/JKSV/<game>/<game> - <date>.zip` from the live save or from a snapshot: copy the `JKSV` folder
///    (Files › iBuilderNX › Exports) to the SD card's `JKSV` folder and JKSV lists it, or restore it from JKSV's own menu;
///  * « Importer une sauvegarde JKSV » takes a JKSV `.zip` or folder, reads it with the Rust core (`ibuilder_jksv_import`: an entry that leaves the folder
///    refuses the whole import, `__MACOSX` and `.DS_Store` are skipped) into a folder beside the save, keeps the current save as a snapshot
///    « avant-import », then swaps the import in with the same atomic replacement a restore uses.  An import can be undone by restoring that snapshot.
/// The save's own folder (`games/<id>/save`) is the zip's root, exactly as `GameSaves.SaveDir` of the reference app: a game's files stay where the engine
/// wrote them.  The console's own save is not part of the account save JKSV keeps and is not in the zip.  An archive of this app (« Exporter », the NAS)
/// also holds `.ibuilder_save_device/` (`save_device/`) and `.ibuilder_save_meta/` (`save.size`, `save_device.size`) for user slot 1: they are restored
/// beside `save/` on import.  Never while the game runs: its files are open.
@MainActor
enum JKSV {
    static var root: URL { Saves.exportsDir.appendingPathComponent("JKSV", isDirectory: true) }

    struct Outcome {
        let ok: Bool
        let message: String
        var url: URL?
    }

    static var zipTypes: [UTType] { [.zip, .folder] }

    /// A name JKSV and the Files app are both happy with.
    static func safeName(_ n: String) -> String {
        let bad = CharacterSet(charactersIn: "/\\:*?\"<>|\n\r\t")
        let cleaned = n.unicodeScalars.map { bad.contains($0) ? " " : String($0) }.joined()
            .trimmingCharacters(in: CharacterSet.whitespaces.union(CharacterSet(charactersIn: ".")))
        return cleaned.isEmpty ? "Jeu" : String(cleaned.prefix(80))
    }

    /// Writes the JKSV zip of the files in `folder` (the live save, or a snapshot's payload).
    static func export(game: String, folder: URL, now: Date = Date()) -> Outcome {
        Saves.exportJKSVOffMain(game: game, safeGame: safeName(game), rootDir: root, folder: folder, now: now)
    }

    /// "12 fichiers · 4,2 Mo" from `files=N bytes=M`.
    nonisolated static func summary(_ said: String) -> String {
        var files = 0, bytes: Int64 = 0
        for part in said.split(separator: " ") {
            let kv = part.split(separator: "=")
            guard kv.count == 2 else { continue }
            if kv[0] == "files" { files = Int(kv[1]) ?? 0 } else if kv[0] == "bytes" { bytes = Int64(kv[1]) ?? 0 }
        }
        return files == 1 ? String(localized: "1 fichier · \(byteText(bytes))") : String(localized: "\(files) fichiers · \(byteText(bytes))")
    }

    /// Puts a JKSV backup (a zip or a folder, read where it is: the caller holds its security scope) in place of the game's save.
    /// The current save is kept first as a snapshot « avant-import ».
    /// `user`: the account whose save is replaced (nil: the selected one).
    nonisolated static func importBackup(from source: URL, titleID: String, gameName: String, user: Int? = nil) -> Outcome {
        Saves.liveSaveGate.replace { importNow(from: source, titleID: titleID, gameName: gameName, user: user) }
    }

    nonisolated private static func importNow(from source: URL, titleID: String, gameName: String, user: Int?) -> Outcome {
        let fm = FileManager.default
        guard !titleID.isEmpty else { return Outcome(ok: false, message: String(localized: "Jeu absent : \(titleID)")) }
        let gameDir = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
        let createdGameDir = !fm.fileExists(atPath: gameDir.path)
        if createdGameDir {
            do {
                try fm.createDirectory(at: gameDir, withIntermediateDirectories: true)
            } catch {
                return Outcome(ok: false, message: String(localized: "Jeu absent : \(titleID)"))
            }
        }
        func cleanupEmptyGameDir() {
            if createdGameDir, ((try? fm.contentsOfDirectory(atPath: gameDir.path)) ?? []).isEmpty {
                try? fm.removeItem(at: gameDir)
            }
        }
        let staging = gameDir.appendingPathComponent(".import-\(UUID().uuidString)", isDirectory: true)
        var buf = [CChar](repeating: 0, count: 512)
        let rc = ibuilder_jksv_import(source.path, staging.path, &buf, Int32(buf.count))
        let said = String(cString: buf)
        guard rc == 0 else {
            try? fm.removeItem(at: staging)
            cleanupEmptyGameDir()
            return Outcome(ok: false, message: String(localized: "\(said.isEmpty ? Engine.lastError() : said) Rien n'a été remplacé."))
        }

        // Unwrap single wrapper folder at zip root: macOS Finder / `ditto --keepParent` zips that wrap all files inside `<zipStem>/`
        // (at most once), then legacy NSFileCoordinator `save/` wrapper (at most once; C2-C-1.9).
        // `options: []` preserves hidden game/companion folders (`.ibuilder_save_device`, `.ibuilder_save_meta`) so we never unwrap when siblings exist;
        // `ibuilder_jksv_import` already strips `__MACOSX/`, `.DS_Store`, and `._*`.
        let zipStem = source.deletingPathExtension().lastPathComponent
        func singleTopDir() -> URL? {
            guard let top = try? fm.contentsOfDirectory(at: staging, includingPropertiesForKeys: [.isDirectoryKey], options: []),
                  top.count == 1,
                  (try? top[0].resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { return nil }
            return top[0]
        }
        if let dir = singleTopDir(),
           case .rejectOtherGame(let otherID) = JKSVUnwrapLogic.decision(dirName: dir.lastPathComponent, zipStem: zipStem, titleID: titleID) {
            try? fm.removeItem(at: staging)
            cleanupEmptyGameDir()
            return Outcome(ok: false, message: String(localized: "Cette archive de sauvegarde appartient à un autre jeu (\(otherID))."))
        }
        func unwrapOnce(if matches: (String) -> Bool) -> Bool {
            guard let dir = singleTopDir(),
                  matches(dir.lastPathComponent) else { return true }
            // all or nothing: a child that could not be moved up would be lost with the parked folder, and an incomplete save would replace the live one
            let parked = staging.appendingPathComponent(".unwrap-\(UUID().uuidString)", isDirectory: true)
            var unwrapped = false
            if (try? fm.moveItem(at: dir, to: parked)) != nil {
                unwrapped = true
                let children = (try? fm.contentsOfDirectory(at: parked, includingPropertiesForKeys: nil, options: [])) ?? []
                for child in children {
                    let dst = staging.appendingPathComponent(child.lastPathComponent)
                    if (try? fm.moveItem(at: child, to: dst)) == nil { unwrapped = false; break }
                }
                if unwrapped, ((try? fm.contentsOfDirectory(atPath: parked.path)) ?? []).isEmpty {
                    try? fm.removeItem(at: parked)
                } else {
                    unwrapped = false
                }
            }
            return unwrapped
        }
        let step1 = unwrapOnce { dirName in
            JKSVUnwrapLogic.decision(dirName: dirName, zipStem: zipStem, titleID: titleID) == .unwrap
        }
        let step2 = step1 && unwrapOnce { $0 == "save" }
        if !step2 {
            try? fm.removeItem(at: staging)
            cleanupEmptyGameDir()
            return Outcome(ok: false, message: String(localized: "Sauvegarde JKSV illisible (dossier « save » impossible à déplier). Rien n'a été remplacé."))
        }

        // C-4.3: extract optional companion device save (`.ibuilder_save_device`) and capacity sidecars (`.ibuilder_save_meta`)
        // out of `staging` before swapping into `save/` so they never pollute the account save folder.
        let effectiveUser = user ?? Saves.activeUser(for: titleID)
        var deviceStaging: URL?
        var metaStaging: URL?
        func cleanupStagedCompanions() {
            if let d = deviceStaging { try? fm.removeItem(at: d); deviceStaging = nil }
            if let m = metaStaging { try? fm.removeItem(at: m); metaStaging = nil }
        }
        defer { cleanupStagedCompanions() }
        let stagedDev = staging.appendingPathComponent(SaveVault.archiveDeviceSubdir, isDirectory: true)
        var stagedDevIsDir: ObjCBool = false
        if fm.fileExists(atPath: stagedDev.path, isDirectory: &stagedDevIsDir), stagedDevIsDir.boolValue {
            let parked = gameDir.appendingPathComponent(".import-device-\(UUID().uuidString)", isDirectory: true)
            do {
                try fm.moveItem(at: stagedDev, to: parked)
                deviceStaging = parked
            } catch {
                try? fm.removeItem(at: staging)
                cleanupStagedCompanions()
                cleanupEmptyGameDir()
                return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : l'ancienne est intacte."))
            }
        }
        let stagedMeta = staging.appendingPathComponent(SaveVault.archiveMetaSubdir, isDirectory: true)
        var stagedMetaIsDir: ObjCBool = false
        if fm.fileExists(atPath: stagedMeta.path, isDirectory: &stagedMetaIsDir), stagedMetaIsDir.boolValue {
            let parked = gameDir.appendingPathComponent(".import-meta-\(UUID().uuidString)", isDirectory: true)
            do {
                try fm.moveItem(at: stagedMeta, to: parked)
                metaStaging = parked
            } catch {
                try? fm.removeItem(at: staging)
                cleanupStagedCompanions()
                cleanupEmptyGameDir()
                return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : l'ancienne est intacte."))
            }
        }

        let hasAccountEntries = !((try? fm.contentsOfDirectory(atPath: staging.path)) ?? []).isEmpty
        if !hasAccountEntries && (effectiveUser != 1 || deviceStaging == nil) {
            try? fm.removeItem(at: staging)
            cleanupStagedCompanions()
            cleanupEmptyGameDir()
            return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : l'ancienne est intacte."))
        }

        let live = Saves.liveSave(titleID, user: effectiveUser)
        let deviceLive = Saves.deviceSave(titleID)
        var kept: Saves.Snapshot?
        if fm.fileExists(atPath: live.path) || (effectiveUser == 1 && fm.fileExists(atPath: deviceLive.path)) {
            guard let s = Saves.snapshot(titleID: titleID, user: effectiveUser, origin: .avantImport, label: "avant-import") else {
                try? fm.removeItem(at: staging)
                return Outcome(ok: false, message: String(localized: "Impossible de garder la sauvegarde actuelle : import annulé."))
            }
            kept = s
        }
        // the swap a snapshot restore uses too (`SaveVault.swapIn`): the live save is set aside, never deleted first; if the new one cannot
        // take its place the old one goes back, so « l'ancienne est intacte » stays true; the staging is removed on every failure
        // a folder's files were copied with their old dates: the save just imported would lose to the older one of the cloud or the NAS (« the most recent wins »)
        SaveVault.dateStagingsFromNow([staging, deviceStaging])
        if hasAccountEntries {
            switch SaveVault.swapIn(staging: staging, live: live) {
            case .swapped:
                break
            case .liveIntact:
                cleanupStagedCompanions()
                cleanupEmptyGameDir()
                return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : l'ancienne est intacte."))
            case .liveAside(let aside):
                RunJournal.app("JKSV : l'ancienne sauvegarde de \(gameName) est restée dans \(aside.lastPathComponent)")
                // `kept` exists here (a live save is always snapshotted first): that snapshot is where the old save is
                let stamp = kept.map { Saves.formatHumanStamp($0.date) } ?? "?"
                return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : restaure le snapshot avant-import du \(stamp)."))
            }
        } else {
            try? fm.removeItem(at: staging)
        }
        if effectiveUser == 1, let devStaging = deviceStaging {
            deviceStaging = nil
            switch SaveVault.swapIn(staging: devStaging, live: deviceLive) {
            case .swapped:
                break
            case .liveIntact:
                cleanupStagedCompanions()
                if let kept {
                    return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : restaure le snapshot avant-import du \(Saves.formatHumanStamp(kept.date))."))
                }
                // no save was there before: the account's half just put in place goes too, so that nothing has changed
                if hasAccountEntries { try? fm.removeItem(at: live) }
                cleanupEmptyGameDir()
                return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : l'ancienne est intacte."))
            case .liveAside(let aside):
                RunJournal.app("JKSV : l'ancienne sauvegarde de console de \(gameName) est restée dans \(aside.lastPathComponent)")
                let stamp = kept.map { Saves.formatHumanStamp($0.date) } ?? "?"
                return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : restaure le snapshot avant-import du \(stamp)."))
            }
        }
        if effectiveUser == 1, let meta = metaStaging {
            for name in SaveVault.sizeFileNames {
                let src = meta.appendingPathComponent(name)
                var isDir: ObjCBool = false
                guard fm.fileExists(atPath: src.path, isDirectory: &isDir), !isDir.boolValue else { continue }
                let dst = gameDir.appendingPathComponent(name)
                if fm.fileExists(atPath: dst.path) {
                    _ = try? fm.replaceItemAt(dst, withItemAt: src)
                } else {
                    try? fm.moveItem(at: src, to: dst)
                }
            }
        }
        // an account made on another device: the game lists those of `save.users` only
        AccountUsersLogic.registerSlot(effectiveUser, in: gameDir)
        let nameURL = gameDir.appendingPathComponent("name.txt")
        if !gameName.isEmpty && !fm.fileExists(atPath: nameURL.path) {
            try? gameName.write(to: nameURL, atomically: true, encoding: .utf8)
        }
        RunJournal.app("JKSV : import dans \(gameName) (\(said))" + (kept.map { " · ancienne sauvegarde gardée : \($0.folder)" } ?? ""))
        let what = summary(said)
        let message = kept.map { String(localized: "Sauvegarde JKSV importée dans \(gameName) (\(what)) · l'ancienne est gardée (snapshot avant-import du \(Saves.formatHumanStamp($0.date))).") }
            ?? String(localized: "Sauvegarde JKSV importée dans \(gameName) (\(what)).")
        return Outcome(ok: true, message: message)
    }
}
