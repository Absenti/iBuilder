import Foundation
import SwiftUI

// MARK: - The sidecar written after a save upload

/// What a save upload needs to write its sidecar (`SaveSyncLogic.Manifest`), read on the main actor before the transfer starts.
struct SaveSidecarPlan: Sendable {
    let titleID: String
    let savedAt: Date
    let deviceName: String
    let deviceID: String
    /// where it goes under the source's folder: the zip's components, the last one swapped for the sidecar's name
    let parts: [String]
}

enum SaveSidecar {
    private static let installKey = "save_sync_install_id"

    /// A random id of this install, made once: a device name is not an identity (« iPhone »).
    static var installID: String {
        if let id = UserDefaults.standard.string(forKey: installKey), !id.isEmpty { return id }
        let id = UUID().uuidString
        UserDefaults.standard.set(id, forKey: installKey)
        return id
    }

    /// nil when `file` is not a snapshot's `Saves/<title id>/<folder>/save` or `parts` does not end with a zip.
    @MainActor
    static func plan(file: URL, parts: [String]) -> SaveSidecarPlan? {
        guard file.lastPathComponent == "save", let zip = parts.last, let sidecarName = SaveSyncLogic.manifestName(forZip: zip) else { return nil }
        let snapshotDir = file.deletingLastPathComponent()
        let titleDir = snapshotDir.deletingLastPathComponent()
        guard titleDir.deletingLastPathComponent().resolvingSymlinksInPath().path == Saves.snapshotsDir.resolvingSymlinksInPath().path else { return nil }
        let titleID = titleDir.lastPathComponent
        guard !titleID.isEmpty else { return nil }
        return SaveSidecarPlan(titleID: titleID,
                               savedAt: SaveVault.readStored(snapshotDir)?.date ?? Date(),
                               deviceName: SaveSyncLogic.sanitizeComponent(UIDevice.current.name),
                               deviceID: installID,
                               parts: Array(parts.dropLast()) + [sidecarName])
    }

    /// Hashes the files of `tree` (the save as it was zipped) and sends the sidecar.  The save is already on the NAS: a failure here is
    /// journaled, never reported as a failed upload.
    nonisolated static func send(_ plan: SaveSidecarPlan, tree: URL, src: GameSource, cancel: CancelFlag) {
        guard let scan = try? SaveVault.scan(tree) else { return }
        let m = SaveSyncLogic.Manifest(
            format: SaveSyncLogic.formatVersion, titleID: plan.titleID, deviceName: plan.deviceName, deviceID: plan.deviceID,
            uploadedAt: Date().timeIntervalSince1970, savedAt: plan.savedAt.timeIntervalSince1970,
            files: Dictionary(scan.entries.map { ($0.path, $0.hash) }, uniquingKeysWith: { a, _ in a }))
        guard let data = SaveSyncLogic.encode(m) else { return }
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("savesync-\(UUID().uuidString).json")
        do {
            try data.write(to: tmp, options: .atomic)
            defer { try? FileManager.default.removeItem(at: tmp) }
            _ = try UploadStore.sendSFTP(tmp, src: src, parts: plan.parts, cancel: cancel, progress: { _, _ in })
        } catch {
            RunJournal.app("sauvegarde \(plan.titleID) : fichier de suivi non envoyé (\(error.localizedDescription))")
        }
    }
}

// MARK: - The check: is the NAS's save newer than this device's?

/// Looks, in the background and never while a game plays or builds, for a save of a game that ANOTHER device put on the NAS after this
/// device's save last changed and that holds other bytes.  One listing of the `SaveBackups` folder per source, then the few newest sidecars
/// of each title (a few hundred bytes each).  Nothing happens without an SFTP source.  The game's page shows what it found.
@MainActor
final class SaveSyncCheck: ObservableObject {
    static let shared = SaveSyncCheck()

    struct Found: Equatable, Identifiable {
        let titleID: String
        let manifest: SaveSyncLogic.Manifest
        /// the zip to fetch (the existing restore reads it)
        let zip: RemoteSourceFile
        var id: String { zip.id }
        var savedAt: Date { Date(timeIntervalSince1970: manifest.savedAt) }
    }

    @Published private(set) var found: [String: Found] = [:]
    private var lastCheck: [String: Date] = [:]
    private var running = false
    private static let dismissedKey = "save_sync_dismissed"

    nonisolated private static func key(_ titleID: String) -> String { titleID.trimmingCharacters(in: .whitespaces).uppercased() }

    /// The newer NAS save to tell about, unless the person already waved this one away.
    func newer(for titleID: String) -> Found? {
        guard let f = found[Self.key(titleID)] else { return nil }
        let dismissed = UserDefaults.standard.stringArray(forKey: Self.dismissedKey) ?? []
        return dismissed.contains(SaveSyncLogic.dismissKey(titleID: titleID, manifest: f.manifest)) ? nil : f
    }

    func dismiss(_ f: Found) {
        var all = UserDefaults.standard.stringArray(forKey: Self.dismissedKey) ?? []
        all.append(SaveSyncLogic.dismissKey(titleID: f.titleID, manifest: f.manifest))
        UserDefaults.standard.set(Array(all.suffix(50)), forKey: Self.dismissedKey)
        objectWillChange.send()
    }

    /// After a restore: this device now holds that save.
    func clear(titleID: String) {
        found[Self.key(titleID)] = nil
        lastCheck[Self.key(titleID)] = nil
    }

    /// `interval`: a title looked at less than this long ago is skipped (10 minutes in the foreground, shorter when its page opens).
    func check(titleIDs: [String], interval: TimeInterval = SaveSyncLogic.throttleInterval) {
        guard !running, !ExportedGame.isPlayer else { return }
        let sources = UploadStore.shared.targets.filter { $0.kind == .sftp }
        guard !sources.isEmpty else { return }
        let now = Date()
        var due: [String] = []
        for id in titleIDs where !id.isEmpty && !due.contains(id) {
            if SaveSyncLogic.shouldCheck(last: lastCheck[Self.key(id)], now: now, interval: interval) { due.append(id) }
        }
        guard !due.isEmpty else { return }
        running = true
        let ownID = SaveSidecar.installID
        Task {
            let (results, reached) = await Task.detached(priority: .utility) { Self.look(titleIDs: due, sources: sources, ownDeviceID: ownID) }.value
            // no source answered (network down, NAS asleep): what was found before stays said and the titles stay due on reconnect
            SaveSyncLogic.applyCheckResult(due: due, now: now, reached: reached, results: results, found: &found, lastCheck: &lastCheck)
            running = false
        }
    }

    /// Off the main thread.  Failures (network, sources) leave a title without a result: nothing is said.
    /// `reached`: at least one source answered its `SaveBackups` listing (including an empty folder).
    nonisolated private static func look(titleIDs: [String], sources: [GameSource], ownDeviceID: String) -> (found: [String: Found], reached: Bool) {
        var best: [String: Found] = [:]
        var reached = false
        for src in sources {
            guard let listing = SourceRemoteFiles.sftpSaveBackupListingResult(src) else { continue }
            reached = true
            guard !listing.isEmpty else { continue }
            for id in titleIDs {
                let sidecars = SaveSyncLogic.newestManifests(listing, titleID: id, relOf: { $0.rel })
                guard !sidecars.isEmpty else { continue }
                var manifests: [(SaveSyncLogic.Manifest, SFTP.Entry)] = []
                for entry in sidecars {
                    if let m = fetch(entry, src: src), m.titleID.caseInsensitiveCompare(id) == .orderedSame { manifests.append((m, entry)) }
                }
                let others = manifests.filter { $0.0.deviceID != ownDeviceID }
                guard !others.isEmpty else { continue }
                let (hashes, changed) = localState(titleID: id)
                guard let pick = SaveSyncLogic.newestNewer(others.map(\.0), local: hashes, localChangedAt: changed, ownDeviceID: ownDeviceID),
                      let entry = others.first(where: { $0.0 == pick })?.1,
                      let zipRel = SaveSyncLogic.zipName(forManifest: (entry.rel as NSString).lastPathComponent).map({ ((entry.rel as NSString).deletingLastPathComponent as NSString).appendingPathComponent($0) }),
                      let zipEntry = listing.first(where: { $0.rel == zipRel }) else { continue }
                let zip = RemoteSourceFile(sourceId: src.id, sourceName: src.name, name: (zipEntry.rel as NSString).lastPathComponent,
                                           rel: zipEntry.rel, remotePath: zipEntry.path, size: zipEntry.size)
                let f = Found(titleID: id, manifest: pick, zip: zip)
                if let prev = best[key(id)], prev.manifest.savedAt >= pick.savedAt { continue }
                best[key(id)] = f
            }
        }
        return (best, reached)
    }

    nonisolated private static func fetch(_ entry: SFTP.Entry, src: GameSource) -> SaveSyncLogic.Manifest? {
        // a sidecar is a few KB: anything big is not one
        guard entry.size > 0, entry.size <= 4 * 1024 * 1024,
              let cfg = src.sftp, let secret = SFTPSecrets.get(source: src.id, field: "secret") else { return nil }
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("savesync-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: tmp) }
        let cancel = CancelFlag()
        let rc = cancel.bridgingToCore(partPath: tmp.path, total: entry.size, progress: nil) { flag in
            SFTP.download(cfg, secret: secret, passphrase: SFTPSecrets.get(source: src.id, field: "passphrase"), remote: entry.path, part: tmp.path, cancel: flag)
        }
        guard rc == 0, let data = try? Data(contentsOf: tmp) else { return nil }
        return SaveSyncLogic.decode(data)
    }

    /// The live save's files (path -> hash, the files of the newest snapshot not read again when their size and date match) and when it last changed.
    nonisolated private static func localState(titleID: String) -> ([String: String], Date?) {
        let live = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true).appendingPathComponent("save", isDirectory: true)
        guard FileManager.default.fileExists(atPath: live.path) else { return ([:], nil) }
        var reuse: [String: SaveVault.FileEntry] = [:]
        let store = SaveVault.Store(root: Engine.documents.appendingPathComponent("Saves", isDirectory: true).appendingPathComponent(titleID, isDirectory: true))
        if let entries = SaveVault.list(store).first?.manifest?.entries {
            for e in entries { reuse[e.path] = e }
        }
        guard let tree = try? SaveVault.scan(live, reuse: reuse) else { return ([:], nil) }
        let hashes = Dictionary(tree.entries.map { ($0.path, $0.hash) }, uniquingKeysWith: { a, _ in a })
        let changed = tree.entries.compactMap { $0.mtime }.max().map { Date(timeIntervalSince1970: $0) }
        return (hashes, changed)
    }
}
