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
        // `<TID>_userN` (accounts 2..8): no sidecar, the NAS check follows account 1 only
        guard !titleID.isEmpty, AccountUsersLogic.slot(ofSnapshotsFolder: titleID) == 1 else { return nil }
        // C2-C-1.1: date the sidecar from the newest file mtime in the manifest (`entries` + `deviceEntries`),
        // not the snapshot creation date, so a delayed auto-snapshot of an old save never looks newer on another device.
        let stored = SaveVault.readStored(snapshotDir)
        let manifestEntries = (stored?.manifest?.entries ?? []) + (stored?.manifest?.deviceEntries ?? [])
        let latestFileMtime = manifestEntries.compactMap { $0.mtime }.filter { $0 > 0 }.max()
        // never later than the snapshot: a file written while the device's date was ahead keeps that date for good
        let taken = stored?.date ?? Date()
        let savedAt = latestFileMtime.map { min(Date(timeIntervalSince1970: $0), taken) } ?? taken
        return SaveSidecarPlan(titleID: titleID,
                               savedAt: savedAt,
                               deviceName: SaveSyncLogic.sanitizeComponent(UIDevice.current.name),
                               deviceID: installID,
                               parts: Array(parts.dropLast()) + [sidecarName])
    }

    /// Hashes the files of `tree` (the save as it was zipped) and sends the sidecar.  The save is already on the NAS: a failure here is
    /// journaled, never reported as a failed upload.  False: the other devices were not told, the save is to be sent again.
    nonisolated static func send(_ plan: SaveSidecarPlan, tree: URL, src: GameSource, cancel: CancelFlag) -> Bool {
        func failed(_ why: String) -> Bool {
            RunJournal.app("sauvegarde \(plan.titleID) : fichier de suivi non envoyé (\(why))")
            return false
        }
        guard let scan = try? SaveVault.scan(tree) else { return failed("copie illisible") }
        let m = SaveSyncLogic.Manifest(
            format: SaveSyncLogic.formatVersion, titleID: plan.titleID, deviceName: plan.deviceName, deviceID: plan.deviceID,
            uploadedAt: Date().timeIntervalSince1970, savedAt: plan.savedAt.timeIntervalSince1970,
            files: Dictionary(scan.entries.map { ($0.path, $0.hash) }, uniquingKeysWith: { a, _ in a }))
        guard let data = SaveSyncLogic.encode(m) else { return failed("contenu illisible") }
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("savesync-\(UUID().uuidString).json")
        do {
            try data.write(to: tmp, options: .atomic)
            defer { try? FileManager.default.removeItem(at: tmp) }
            _ = try UploadStore.sendSFTP(tmp, src: src, parts: plan.parts, cancel: cancel, progress: { _, _ in })
            return true
        } catch {
            return failed(error.localizedDescription)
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
        // the NAS copies are compared to account 1's save (`save`): offered to another account, « Restaurer » would put account 1's
        // progress into that account's save
        guard Saves.activeUser(for: titleID) == 1 else { return nil }
        let dismissed = UserDefaults.standard.stringArray(forKey: Self.dismissedKey) ?? []
        return dismissed.contains(SaveSyncLogic.dismissKey(titleID: titleID, manifest: f.manifest)) ? nil : f
    }

    func dismiss(_ f: Found) {
        var all = UserDefaults.standard.stringArray(forKey: Self.dismissedKey) ?? []
        all.append(SaveSyncLogic.dismissKey(titleID: f.titleID, manifest: f.manifest))
        UserDefaults.standard.set(Array(all.suffix(50)), forKey: Self.dismissedKey)
        objectWillChange.send()
    }

    private var clearedDuringRun: Set<String> = []

    /// After a restore: this device now holds that save.
    func clear(titleID: String) {
        let k = Self.key(titleID)
        found[k] = nil
        lastCheck[k] = nil
        if running { clearedDuringRun.insert(k) }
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
        clearedDuringRun.removeAll()
        let ownID = SaveSidecar.installID
        let queriedSourceIDs = Set(sources.map(\.id))
        Task {
            let (results, reachedSourceIDs) = await Task.detached(priority: .utility) { Self.look(titleIDs: due, sources: sources, ownDeviceID: ownID) }.value
            let due = due.filter { !clearedDuringRun.contains(Self.key($0)) }
            clearedDuringRun.removeAll()
            // per-source reachability: an unreachable NAS neither clears its own banner nor advances the throttle for all sources
            if !due.isEmpty {
                SaveSyncLogic.applyCheckResult(
                    due: due,
                    now: now,
                    queriedSourceIDs: queriedSourceIDs,
                    reachedSourceIDs: reachedSourceIDs,
                    results: results,
                    sourceIDOf: { $0.zip.sourceId },
                    isNewer: { $0.manifest.savedAt > $1.manifest.savedAt },
                    found: &found,
                    lastCheck: &lastCheck
                )
            }
            running = false
        }
    }

    /// Off the main thread.  Failures (network, sources) leave a title without a result: nothing is said.
    /// `reachedSourceIDs`: every source that answered its `SaveBackups` listing (including an empty folder).
    nonisolated private static func look(titleIDs: [String], sources: [GameSource], ownDeviceID: String) -> (found: [String: Found], reachedSourceIDs: Set<String>) {
        var best: [String: Found] = [:]
        var reachedSourceIDs = Set<String>()
        for src in sources {
            guard let listing = SourceRemoteFiles.sftpSaveBackupListingResult(src) else { continue }
            reachedSourceIDs.insert(src.id)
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
        return (best, reachedSourceIDs)
    }

    /// The sidecars read since the launch: one is never written again, and each took a connection of its own, at every check.  One `look` runs at a time.
    nonisolated(unsafe) private static var read: [String: SaveSyncLogic.Manifest] = [:]

    nonisolated private static func fetch(_ entry: SFTP.Entry, src: GameSource) -> SaveSyncLogic.Manifest? {
        let key = "\(src.id)|\(entry.path)|\(entry.size)"
        if let known = read[key] { return known }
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
        read[key] = SaveSyncLogic.decode(data)
        return read[key]
    }

    /// The live save's files (path -> hash, matching `SaveVault.materializedPayload`: account save + optional `.ibuilder_save_device/`
    /// and `.ibuilder_save_meta/` for user slot 1) and when it last changed.
    nonisolated private static func localState(titleID: String) -> ([String: String], Date?) {
        let fm = FileManager.default
        let live = Saves.liveSave(titleID, user: 1)
        let device = Saves.deviceSave(titleID)
        let gameDir = Engine.gamesDir.appendingPathComponent(titleID, isDirectory: true)
        let hasLive = fm.fileExists(atPath: live.path)
        let hasDevice = fm.fileExists(atPath: device.path)
        guard hasLive || hasDevice else { return ([:], nil) }
        let latestManifest = SaveVault.list(Saves.store(for: titleID, user: 1)).first?.manifest
        var hashes: [String: String] = [:]
        var mtimes: [Double] = []
        if hasLive {
            var reuse: [String: SaveVault.FileEntry] = [:]
            for e in latestManifest?.entries ?? [] { reuse[e.path] = e }
            guard let tree = try? SaveVault.scan(live, reuse: reuse) else { return ([:], nil) }
            for e in tree.entries {
                hashes[e.path] = e.hash
                if let m = e.mtime { mtimes.append(m) }
            }
        }
        if hasDevice {
            var devReuse: [String: SaveVault.FileEntry] = [:]
            for e in latestManifest?.deviceEntries ?? [] { devReuse[e.path] = e }
            guard let devTree = try? SaveVault.scan(device, reuse: devReuse) else { return ([:], nil) }
            for e in devTree.entries {
                hashes["\(SaveVault.archiveDeviceSubdir)/\(e.path)"] = e.hash
                if let m = e.mtime { mtimes.append(m) }
            }
        }
        var sizeReuse: [String: SaveVault.FileEntry] = [:]
        for e in latestManifest?.sizeFiles ?? [] { sizeReuse[e.path] = e }
        if let sizeEntries = try? SaveVault.scanSizeFiles(in: gameDir, reuse: sizeReuse) {
            for e in sizeEntries {
                hashes["\(SaveVault.archiveMetaSubdir)/\(e.path)"] = e.hash
                if let m = e.mtime { mtimes.append(m) }
            }
        }
        let changed = mtimes.max().map { Date(timeIntervalSince1970: $0) }
        return (hashes, changed)
    }
}
