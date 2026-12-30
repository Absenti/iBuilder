import Foundation
#if canImport(UIKit)
import UIKit
#endif

/// A copy of a game's save made WHILE the game runs (from Overlay C or the TV cover).
///
/// Honest contract: this copies the LAST save already written by the game (not a RAM save-state).
/// It flushes host cloud sync if exported (`save_sync_flush`), takes a point-in-time APFS clone
/// (`hc_clonefile`, never a byte-by-byte copy that could mix two writes) off the main thread,
/// optionally attaches a small `thumb.jpg` captured from the game picture, and immediately migrates
/// the snapshot into `SaveVault` (format 2 content-addressed dedup) so it shows up in `SaveTimeline`
/// with its thumbnail.
enum LiveSaveCopy {
    static let thumbnailFileName = "thumb.jpg"

    #if canImport(UIKit)
    /// Downscales a captured game picture into a compact JPEG thumbnail (<= 320 px wide) for `SaveTimeline`.
    static func encodeThumbnail(_ image: UIImage, maxWidth: CGFloat = 320) -> Data? {
        guard image.size.width > 0, image.size.height > 0 else { return nil }
        let target: CGSize
        if image.size.width > maxWidth {
            let ratio = maxWidth / image.size.width
            target = CGSize(width: maxWidth, height: max(1, (image.size.height * ratio).rounded()))
        } else {
            target = image.size
        }
        let fmt = UIGraphicsImageRendererFormat()
        fmt.scale = 1
        let scaled = UIGraphicsImageRenderer(size: target, format: fmt).image { _ in
            image.draw(in: CGRect(origin: .zero, size: target))
        }
        return scaled.jpegData(compressionQuality: 0.78)
    }
    #endif

    /// Best-effort flush via `save_sync_flush` if the loaded host exports it. Must run off main thread.
    nonisolated static func flushHostSaves(timeoutMs: Int32 = 5_000) {
        guard let p = "save_sync_flush".withCString({ ibuilder_host_symbol($0) }) else { return }
        let flush = unsafeBitCast(p, to: (@convention(c) (Int32) -> Int32).self)
        _ = flush(timeoutMs)
    }

    nonisolated static func snapshot(titleID: String, thumbnailJPEG: Data? = nil) -> (ok: Bool, message: String) {
        let slots = Saves.liveSaveSlots(for: titleID)
        guard !slots.isEmpty else { return (false, String(localized: "Pas encore de sauvegarde pour ce jeu.")) }
        flushHostSaves(timeoutMs: 5_000)

        let targets: [Int]
        if slots.count == 1 {
            targets = slots
        } else {
            let modified = slots.filter { slot in
                guard let liveDate = Saves.liveSaveDate(titleID, user: slot) else { return false }
                guard let snapDate = Saves.newest(for: titleID, user: slot)?.date else { return true }
                return liveDate > snapDate
            }
            if !modified.isEmpty {
                targets = modified
            } else {
                let active = Saves.activeUser(for: titleID)
                let fallback = slots.max { a, b in
                    let da = Saves.liveSaveDate(titleID, user: a) ?? .distantPast
                    let db = Saves.liveSaveDate(titleID, user: b) ?? .distantPast
                    if da != db { return da < db }
                    return a != active && b == active
                } ?? slots[0]
                targets = [fallback]
            }
        }

        let now = Date()
        var copied: [Int] = []
        var lastError: String?
        for slot in targets {
            switch snapshotSlot(titleID: titleID, slot: slot, now: now, thumbnailJPEG: thumbnailJPEG) {
            case .ok:
                copied.append(slot)
            case .failed(let why):
                lastError = why
            }
        }
        guard !copied.isEmpty else {
            return (false, lastError ?? String(localized: "Pas encore de sauvegarde pour ce jeu."))
        }
        if copied.count == 1 {
            let gameDir = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
            let registry = AccountUsersLogic.readRegistry(gameDir: gameDir) ?? .defaultSingle
            let accountName = AccountUsersLogic.displayName(for: copied[0], in: registry)
            return (true, String(localized: "Sauvegarde copiée (\(accountName))."))
        }
        return (true, String(localized: "Sauvegardes copiées (\(copied.count) comptes)."))
    }

    private enum SlotOutcome { case ok(bytes: Int64), failed(String) }

    nonisolated private static func snapshotSlot(titleID: String, slot: Int, now: Date, thumbnailJPEG: Data?) -> SlotOutcome {
        let fm = FileManager.default
        let source = Saves.liveSave(titleID, user: slot)
        let hasLive = fm.fileExists(atPath: source.path)
        let devSource = slot == 1 ? Saves.deviceSave(titleID) : nil
        let hasDevice = devSource.map { fm.fileExists(atPath: $0.path) } ?? false
        guard hasLive || hasDevice else { return .failed(String(localized: "Pas encore de sauvegarde pour ce jeu.")) }
        let stampFormat = DateFormatter()
        stampFormat.locale = Locale(identifier: "en_US_POSIX")
        stampFormat.dateFormat = "yyyy-MM-dd_HH-mm-ss"
        let root = Saves.snapshotsDir(for: titleID, user: slot)
        do { try fm.createDirectory(at: root, withIntermediateDirectories: true) } catch {
            return .failed(String(localized: "Copie impossible : \(error.localizedDescription)"))
        }
        // Staged in a hidden `.pending-<UUID>` directory (skipped by `SaveVault.list` / `migrateAll`) and published by a rename, all under
        // the store's lock: `SaveVault.gc` removes every `.pending-*` it finds (an interrupted operation's), so a GC run by another
        // checkpoint's migration or a background clean-up must not see this one half made.  The clone is copy-on-write: the lock is short.
        let store = SaveVault.Store(root: root)
        let base = stampFormat.string(from: now) + "-pendant-la-partie"
        enum Staged { case done(folder: String, bytes: Int64), failed(String) }
        let staged: Staged = SaveVault.withLock(store) {
            let staging = root.appendingPathComponent(".pending-\(UUID().uuidString)", isDirectory: true)
            var moved = false
            defer { if !moved { try? fm.removeItem(at: staging) } }
            do { try fm.createDirectory(at: staging, withIntermediateDirectories: false) } catch {
                return .failed(String(localized: "Copie impossible : \(error.localizedDescription)"))
            }
            if hasLive {
                let payload = staging.appendingPathComponent("save", isDirectory: true)
                let rc = source.path.withCString { s in payload.path.withCString { d in hc_clonefile(s, d) } }
                guard rc == 0 else {
                    return .failed(String(localized: "Copie impossible pendant la partie (\(String(cString: hc_clonefile_error(rc)))). Fais-la depuis la page du jeu, après avoir quitté."))
                }
            }
            // account 1's copy carries the console's own save and the capacity records too, beside `save`, where `SaveVault.migrate` takes them
            if slot == 1 {
                let gameDir = source.deletingLastPathComponent()
                for name in [SaveVault.deviceSaveDirName] + SaveVault.sizeFileNames {
                    let from = gameDir.appendingPathComponent(name)
                    guard fm.fileExists(atPath: from.path) else { continue }
                    let to = staging.appendingPathComponent(name)
                    let rc = from.path.withCString { s in to.path.withCString { d in hc_clonefile(s, d) } }
                    guard rc == 0 else {
                        return .failed(String(localized: "Copie impossible pendant la partie (\(String(cString: hc_clonefile_error(rc)))). Fais-la depuis la page du jeu, après avoir quitté."))
                    }
                }
            }
            let bytes = Storage.size(of: staging)
            if let thumbnailJPEG, !thumbnailJPEG.isEmpty {
                try? thumbnailJPEG.write(to: staging.appendingPathComponent(thumbnailFileName), options: .atomic)
            }
            let manifest: [String: Any] = [
                "titleID": titleID,
                "date": ISO8601DateFormatter().string(from: now),
                "origin": "manuelle",
                "bytes": bytes,
                "method": "clonefile",
                "app": Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?",
                "note": "copie de la dernière sauvegarde écrite par le jeu",
            ]
            if let data = try? JSONSerialization.data(withJSONObject: manifest, options: [.prettyPrinted, .sortedKeys]) {
                try? data.write(to: staging.appendingPathComponent("manifest.json"), options: .atomic)
            }
            // two checkpoints in the same second get distinct folder names
            var candidate = base
            var n = 2
            while fm.fileExists(atPath: root.appendingPathComponent(candidate).path) {
                candidate = "\(base)-\(n)"
                n += 1
            }
            do { try fm.moveItem(at: staging, to: root.appendingPathComponent(candidate, isDirectory: true)) } catch {
                return .failed(String(localized: "Copie impossible : \(error.localizedDescription)"))
            }
            moved = true
            return .done(folder: candidate, bytes: bytes)
        }
        let finalFolder: String, bytes: Int64
        switch staged {
        case .failed(let why): return .failed(why)
        case .done(let f, let b): (finalFolder, bytes) = (f, b)
        }

        // Immediately deduplicate into SaveVault format 2 (preserves thumb.jpg beside manifest.json).
        if let stored = SaveVault.list(store).first(where: { $0.folder == finalFolder }) {
            _ = SaveVault.migrate(stored, store: store)
        }
        RunJournal.app("copie de la sauvegarde pendant la partie : \(titleID) (compte \(slot), \(bytes) octets)")
        return .ok(bytes: bytes)
    }
}
