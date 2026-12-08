import CryptoKit
import Foundation
import UIKit

/// `-snapshotSelftest`: the snapshot chain, exercised end to end against a game that is already in
/// `Documents/games/`, with the outcome written to `Documents/.diag/selftest.txt`.
///
/// The point is that a simulator run needs no tap and no Mac: create, list, mutate, restore, export,
/// delete -- and every line says what was actually read back from disk, not what was intended.
@MainActor
enum SavesSelftest {
    @discardableResult
    static func run() -> String {
        let text = exercise()
        let diag = Engine.documents.appendingPathComponent(".diag", isDirectory: true)
        try? FileManager.default.createDirectory(at: diag, withIntermediateDirectories: true)
        try? text.write(to: diag.appendingPathComponent("selftest.txt"), atomically: true, encoding: .utf8)
        return text
    }

    // MARK: - The scenario

    private static func exercise() -> String {
        var out: [String] = []
        var pass = 0
        var fail = 0

        func check(_ label: String, _ ok: Bool, _ detail: String = "") {
            if ok { pass += 1 } else { fail += 1 }
            let dots = String(repeating: ".", count: max(2, 46 - label.count))
            out.append("   check  \(label) \(dots) \(ok ? "OK" : "ÉCHEC")\(detail.isEmpty ? "" : "  (\(detail))")")
        }

        out.append("=== iBuilderNX · selftest des snapshots ===")
        out.append("date      \(Saves.humanStamp.string(from: Date()))")
        out.append("app       \(Saves.appVersion) build \(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?")")
        out.append("appareil  \(UIDevice.current.model) · iOS \(UIDevice.current.systemVersion)")
        out.append("documents \(Engine.documents.path)")
        out.append("")

        let games = Saves.all()
        guard let entry = games.first(where: { $0.id == "TESTID" }) ?? games.first else {
            out.append("aucun jeu avec un dossier save dans Documents/games/ : rien à tester.")
            out.append("")
            out.append("RÉSULTAT : 0/1 · ÉCHEC")
            return out.joined(separator: "\n") + "\n"
        }

        let live = Saves.liveSave(entry.id)
        let gameData = live.appendingPathComponent("GameData.bin")
        let originalHash = sha(gameData)
        let beforeCount = Saves.snapshots(for: entry.id).count

        out.append("jeu       \(entry.id) · \(entry.name) · \(sizeText(entry.bytes)) · \(beforeCount) snapshot(s) avant le test")
        out.append("")

        // 1. create
        out.append("1. création")
        guard let snap = Saves.snapshot(entry, origin: .manuelle) else {
            check("snapshot créé", false)
            out.append("")
            out.append("RÉSULTAT : \(pass)/\(pass + fail) · ÉCHEC")
            return out.joined(separator: "\n") + "\n"
        }
        check("dossier Documents/Saves/<TitleID>/<horodatage>/", FileManager.default.fileExists(atPath: snap.url.path),
              "Saves/\(entry.id)/\(snap.folder)")
        check("save enregistré dans le snapshot", Saves.contentURL(snap, path: "GameData.bin").map { FileManager.default.fileExists(atPath: $0.path) } ?? false)
        check("snapshot dédupliqué (manifest + contenus)", snap.isDeduplicated && snap.method == SaveVault.method, snap.method)
        check("taille et nombre de fichiers", snap.bytes > 0 && snap.fileCount > 0,
              "\(sizeText(snap.bytes)) · \(snap.fileCount) fichier(s)")
        let manifestData = (try? Data(contentsOf: snap.manifest)) ?? Data()
        let manifestJSON = (try? JSONSerialization.jsonObject(with: manifestData)) as? [String: Any]
        check("manifest.json lisible", manifestJSON != nil)
        check("manifest : date, taille, fichiers, origine",
              manifestJSON?["date"] != nil && manifestJSON?["bytes"] != nil
                && manifestJSON?["files"] != nil && (manifestJSON?["origin"] as? String) == "manuelle")
        check("manifest : chemin → empreinte", ((manifestJSON?["entries"] as? [[String: Any]]) ?? []).contains { ($0["path"] as? String) == "GameData.bin" })
        out.append("   folder    \(entry.id)/\(snap.folder)")
        out.append("   manifest  \(String(data: manifestData, encoding: .utf8)?.replacingOccurrences(of: "\n", with: " ") ?? "?")")
        out.append("")

        // 2. list
        out.append("2. listing")
        let listed = Saves.snapshots(for: entry.id)
        check("snapshot listé", listed.contains { $0.id == snap.id })
        check("le plus récent en tête", listed.first?.id == snap.id)
        check("compteur +1", listed.count == beforeCount + 1, "\(listed.count)")
        check("3 derniers exposés à l'UI", Saves.latest(for: entry.id).count == min(3, listed.count))
        out.append("")

        // 3. restore
        out.append("3. restauration")
        let marker = Data("\nSELFTEST-MUTATION \(UUID().uuidString)\n".utf8)
        if let handle = try? FileHandle(forWritingTo: gameData) {
            handle.seekToEndOfFile()
            handle.write(marker)
            try? handle.close()
        }
        let mutatedHash = sha(gameData)
        check("contenu altéré avant restauration", mutatedHash != originalHash, "sha \(mutatedHash)")

        let clonedHash = Saves.contentURL(snap, path: "GameData.bin").map { sha($0) } ?? "absent"
        check("le snapshot ne suit pas les écritures (contenu indépendant)", clonedHash == originalHash, "sha \(clonedHash)")

        let outcome = Saves.restore(snap)
        check("restauration acceptée", outcome.ok, outcome.message)
        let restoredHash = sha(gameData)
        check("contenu restauré identique à l'origine", restoredHash == originalHash, "sha \(restoredHash)")
        let afterRestore = Saves.snapshots(for: entry.id)
        let kept = afterRestore.first { $0.origin == .avantRestauration }
        check("état courant conservé en avant-restauration", kept != nil, kept?.folder ?? "absent")
        check("compteur +2", afterRestore.count == beforeCount + 2, "\(afterRestore.count)")
        out.append("")

        // 4. export of that snapshot
        out.append("4. export du snapshot")
        let exported = Saves.export(snap)
        let exportedGameData = exported?.appendingPathComponent("GameData.bin")
        check("export dans Exports/", exported != nil, exported?.lastPathComponent ?? "échec")
        check("export : contenu identique au snapshot", exportedGameData.map { sha($0) } == originalHash)
        check("export : manifest.json joint", exported.map { FileManager.default.fileExists(atPath: $0.appendingPathComponent("manifest.json").path) } ?? false)
        if let exported { try? FileManager.default.removeItem(at: exported) }
        out.append("")

        // 5. delete
        out.append("5. suppression")
        if let kept {
            check("snapshot supprimé", Saves.delete(kept))
            check("disparu du listing", !Saves.snapshots(for: entry.id).contains { $0.id == kept.id })
        } else {
            check("snapshot supprimé", false, "aucun avant-restauration à supprimer")
        }
        out.append("")

        let finalCount = Saves.snapshots(for: entry.id).count
        out.append("état final : \(finalCount) snapshot(s) · \(Saves.snapshotsDir(for: entry.id).path)")
        out.append("RÉSULTAT : \(pass)/\(pass + fail) · \(fail == 0 ? "PASS" : "ÉCHEC")")
        return out.joined(separator: "\n") + "\n"
    }

    // MARK: - helpers

    /// The first 16 hex of the SHA-256: enough to compare, short enough to read in a log line.
    private static func sha(_ url: URL) -> String {
        guard let data = try? Data(contentsOf: url) else { return "absent" }
        let hex = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
        return String(hex.prefix(16))
    }

    /// Bytes and kilobytes both read; `byteText` only speaks MB, which turns a 55-byte save into 0.
    private static func sizeText(_ n: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: n, countStyle: .file)
    }
}
