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
/// wrote them.  The device save is not part of the account save JKSV keeps and is not touched.  Never while the game runs: its files are open.
@MainActor
enum JKSV {
    static var root: URL { Saves.exportsDir.appendingPathComponent("JKSV", isDirectory: true) }

    struct Outcome {
        let ok: Bool
        let message: String
        var url: URL?
    }

    static var zipTypes: [UTType] { [.zip, .folder] }

    private static let nameStamp: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH.mm.ss"
        return f
    }()

    /// A name JKSV and the Files app are both happy with.
    static func safeName(_ n: String) -> String {
        let bad = CharacterSet(charactersIn: "/\\:*?\"<>|\n\r\t")
        let cleaned = n.unicodeScalars.map { bad.contains($0) ? " " : String($0) }.joined()
            .trimmingCharacters(in: CharacterSet.whitespaces.union(CharacterSet(charactersIn: ".")))
        return cleaned.isEmpty ? "Jeu" : String(cleaned.prefix(80))
    }

    /// Writes the JKSV zip of the files in `folder` (the live save, or a snapshot's payload).
    static func export(game: String, folder: URL, now: Date = Date()) -> Outcome {
        let dir = root.appendingPathComponent(safeName(game), isDirectory: true)
        // two exports of the same game in the same second (the live save, then a snapshot) must not replace each other
        let zip = SaveArchiveNaming.uniqueURL(in: dir, base: "\(safeName(game)) - \(nameStamp.string(from: now))", ext: "zip")
        var buf = [CChar](repeating: 0, count: 512)
        let rc = ibuilder_jksv_export(folder.path, zip.path, &buf, Int32(buf.count))
        let said = String(cString: buf)
        guard rc == 0 else { return Outcome(ok: false, message: said.isEmpty ? Engine.lastError() : said) }
        RunJournal.app("JKSV : export de \(game) → \(zip.lastPathComponent) (\(said))")
        return Outcome(ok: true, message: String(localized: "Exporté pour JKSV : JKSV/\(dir.lastPathComponent)/\(zip.lastPathComponent) (\(summary(said))). Copie le dossier JKSV d'Exports sur la carte SD."), url: zip)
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
    nonisolated static func importBackup(from source: URL, titleID: String, gameName: String) -> Outcome {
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

        // Unwrap legacy NSFileCoordinator zip backups that placed entries under a single `save/` directory.
        if let top = try? fm.contentsOfDirectory(at: staging, includingPropertiesForKeys: [.isDirectoryKey], options: []),
           top.count == 1, top[0].lastPathComponent == "save",
           (try? top[0].resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
            // all or nothing: a child that could not be moved up would be lost with the parked folder, and an incomplete save would replace the live one
            let parked = staging.appendingPathComponent(".unwrap-\(UUID().uuidString)", isDirectory: true)
            var unwrapped = false
            if (try? fm.moveItem(at: top[0], to: parked)) != nil {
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
            if !unwrapped {
                try? fm.removeItem(at: staging)
                cleanupEmptyGameDir()
                return Outcome(ok: false, message: String(localized: "Sauvegarde JKSV illisible (dossier « save » impossible à déplier). Rien n'a été remplacé."))
            }
        }

        let live = Saves.liveSave(titleID)
        var kept: Saves.Snapshot?
        if fm.fileExists(atPath: live.path) {
            guard let s = Saves.snapshot(titleID: titleID, origin: .avantImport, label: "avant-import") else {
                try? fm.removeItem(at: staging)
                return Outcome(ok: false, message: String(localized: "Impossible de garder la sauvegarde actuelle : import annulé."))
            }
            kept = s
        }
        // the swap a snapshot restore uses too (`SaveVault.swapIn`): the live save is set aside, never deleted first; if the new one cannot
        // take its place the old one goes back, so « l'ancienne est intacte » stays true; the staging is removed on every failure
        func formatStamp(_ date: Date) -> String {
            let f = DateFormatter()
            f.locale = Locale.current
            f.setLocalizedDateFormatFromTemplate("d MMM yyyy HH:mm")
            return f.string(from: date)
        }
        switch SaveVault.swapIn(staging: staging, live: live) {
        case .swapped:
            break
        case .liveIntact:
            cleanupEmptyGameDir()
            return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : l'ancienne est intacte."))
        case .liveAside(let aside):
            RunJournal.app("JKSV : l'ancienne sauvegarde de \(gameName) est restée dans \(aside.lastPathComponent)")
            // `kept` exists here (a live save is always snapshotted first): that snapshot is where the old save is
            let stamp = kept.map { formatStamp($0.date) } ?? "?"
            return Outcome(ok: false, message: String(localized: "Remplacement de la sauvegarde impossible : restaure le snapshot avant-import du \(stamp)."))
        }
        let nameURL = gameDir.appendingPathComponent("name.txt")
        if !gameName.isEmpty && !fm.fileExists(atPath: nameURL.path) {
            try? gameName.write(to: nameURL, atomically: true, encoding: .utf8)
        }
        RunJournal.app("JKSV : import dans \(gameName) (\(said))" + (kept.map { " · ancienne sauvegarde gardée : \($0.folder)" } ?? ""))
        let what = summary(said)
        let message = kept.map { String(localized: "Sauvegarde JKSV importée dans \(gameName) (\(what)) · l'ancienne est gardée (snapshot avant-import du \(formatStamp($0.date))).") }
            ?? String(localized: "Sauvegarde JKSV importée dans \(gameName) (\(what)).")
        return Outcome(ok: true, message: message)
    }
}
