import Foundation

// MARK: - SaveSyncLogic

/// « Une sauvegarde plus récente est sur le NAS » : the pure rules.  Foundation only, so the gate compiles and tests it on its own.
///
/// Every save upload to a NAS (`UploadStore.upload`, kind `.save`) is followed by a small sidecar next to the zip:
///
///     SaveBackups/<Game> [<title id>]/<date> <origin> (<device>).zip
///     SaveBackups/<Game> [<title id>]/<date> <origin> (<device>).savesync.json
///
/// The sidecar says which title, which device, when the save was taken and the SHA-256 of each of its files.  Another device lists the
/// folder, downloads the newest sidecars only (a few hundred bytes each) and compares them with its own save.  The listing of a source
/// reads one level of subfolders, so the device is in the file name, not in a folder of its own.
enum SaveSyncLogic {
    static let manifestSuffix = ".savesync.json"
    static let formatVersion = 1
    /// how many sidecars (newest first) one title downloads per check
    static let manifestsPerTitle = 3
    /// seconds a foreground check waits before looking at the same title again
    static let throttleInterval: TimeInterval = 600
    /// two clocks, two devices: closer than this is not « newer »
    static let clockTolerance: TimeInterval = 2

    struct Manifest: Codable, Equatable {
        var format: Int
        var titleID: String
        /// the device's name as it appears in the file name (sanitized)
        var deviceName: String
        /// a random id of the install (a generic device name, « iPhone », is not an identity)
        var deviceID: String
        /// seconds since 1970: when the files were uploaded
        var uploadedAt: Double
        /// seconds since 1970: when the snapshot that was uploaded was taken (what « newer » compares)
        var savedAt: Double
        /// file path under the save folder -> lowercase hex SHA-256
        var files: [String: String]
    }

    static func encode(_ m: Manifest) -> Data? {
        let e = JSONEncoder()
        e.outputFormatting = [.sortedKeys, .prettyPrinted]
        return try? e.encode(m)
    }

    /// nil: not JSON, a format this build does not know, or no title.
    static func decode(_ data: Data) -> Manifest? {
        guard let m = try? JSONDecoder().decode(Manifest.self, from: data),
              m.format == formatVersion, !m.titleID.trimmingCharacters(in: .whitespaces).isEmpty else { return nil }
        return m
    }

    // MARK: Names

    /// A device name as one path component, and as the `(…)` of a file name: no separator, no bracket, no control character, no leading
    /// dot, at most 40 characters; `fallback` when nothing is left.
    static func sanitizeComponent(_ name: String, fallback: String = "Appareil") -> String {
        let bad = CharacterSet(charactersIn: "/\\:*?\"<>|()[]").union(.controlCharacters).union(.newlines)
        var t = String(name.unicodeScalars.map { bad.contains($0) ? " " : Character($0) })
        t = t.split(whereSeparator: { $0 == " " }).joined(separator: " ")
        while let f = t.first, f == "." || f == "-" || f == " " { t.removeFirst() }
        t = String(t.prefix(40)).trimmingCharacters(in: .whitespaces)
        return t.isEmpty ? fallback : t
    }

    /// `<date> <origin> (<device>).zip`
    static func backupFileName(stamp: String, origin: String, device: String) -> String {
        "\(stamp) \(origin) (\(sanitizeComponent(device))).zip"
    }

    /// The sidecar's name for a zip's name (nil: not a zip).
    static func manifestName(forZip zip: String) -> String? {
        guard zip.lowercased().hasSuffix(".zip") else { return nil }
        return String(zip.dropLast(4)) + manifestSuffix
    }

    /// The zip's name for a sidecar's name (nil: not a sidecar).
    static func zipName(forManifest name: String) -> String? {
        guard name.lowercased().hasSuffix(manifestSuffix) else { return nil }
        return String(name.dropLast(manifestSuffix.count)) + ".zip"
    }

    /// A sidecar of `titleID` in a listing (`rel` is `<folder>/<file>`): `[<title id>]` in the path, the sidecar suffix.
    static func isManifestFile(_ rel: String, titleID: String) -> Bool {
        let id = titleID.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !id.isEmpty else { return false }
        let lower = rel.lowercased()
        return lower.hasSuffix(manifestSuffix) && lower.contains("[\(id)]")
    }

    /// The title ids a path names between brackets in its folder component (`Game [01006F8002326000]/…`), lowercased; nil when none.
    static func titleID(inRel rel: String) -> String? {
        let folder = rel.split(separator: "/").first.map(String.init) ?? rel
        guard let close = folder.lastIndex(of: "]"), let open = folder[..<close].lastIndex(of: "[") else { return nil }
        let id = folder[folder.index(after: open)..<close].trimmingCharacters(in: .whitespaces).lowercased()
        return id.isEmpty ? nil : id
    }

    /// The newest sidecars of the title (the file name starts with the date), at least the last of every device: each names them after its own clock, and three
    /// older ones of a device further east hid the newest.  Not those a device sent while its date was ahead (players move it for some games): they would stay
    /// the newest for months.  A day more than now, for the time zones.
    static func newestManifests<T>(_ items: [T], titleID: String, now: Date = Date(), relOf: (T) -> String) -> [T] {
        let ahead = now.addingTimeInterval(2 * 86_400).formatted(.iso8601.year().month().day())
        let mine = items.filter { isManifestFile(relOf($0), titleID: titleID) && (relOf($0) as NSString).lastPathComponent < ahead }
        func name(_ item: T) -> String { (relOf(item) as NSString).lastPathComponent }
        var devices = Set<String>(), lasts: [T] = [], others: [T] = []
        for item in AutoSaveSyncLogic.newestBackupFirst(mine, nameOf: name) {
            if devices.insert(name(item).components(separatedBy: "(").last ?? "").inserted { lasts.append(item) } else { others.append(item) }
        }
        return lasts + others.prefix(max(0, manifestsPerTitle - lasts.count))
    }

    // MARK: Verdict

    enum Verdict: Equatable { case newer, same, older, unknown }

    /// What the NAS's save is, compared with the one on the device.
    /// - `local`: path -> hash of the live save (empty: no file).
    /// - `localChangedAt`: when the live save last changed (nil: unknown, or no file).
    static func verdict(local: [String: String], localChangedAt: Date?, remote: Manifest) -> Verdict {
        if remote.files.isEmpty { return .unknown }
        if local == remote.files { return .same }
        guard let changed = localChangedAt?.timeIntervalSince1970 else {
            // nothing on the device: what the NAS holds is the only save there is; files whose date cannot be read: no opinion
            return local.isEmpty ? .newer : .unknown
        }
        let gap = remote.savedAt - changed
        if gap > clockTolerance { return .newer }
        if gap < -clockTolerance { return .older }
        return .unknown
    }

    /// The newest sidecar, from another install, that is `.newer` than the device's save; nil when none is.  A save dated in the future says nothing of its age.
    static func newestNewer(_ manifests: [Manifest], local: [String: String], localChangedAt: Date?, ownDeviceID: String, now: Date = Date()) -> Manifest? {
        manifests
            .filter { $0.deviceID != ownDeviceID && $0.savedAt <= now.timeIntervalSince1970 + SaveVault.clockSlack && verdict(local: local, localChangedAt: localChangedAt, remote: $0) == .newer }
            .max { $0.savedAt < $1.savedAt }
    }

    // MARK: Throttle and dismissal

    /// False when the title was checked less than `interval` ago.  A clock that went back counts as due.
    static func shouldCheck(last: Date?, now: Date, interval: TimeInterval = throttleInterval) -> Bool {
        guard let last else { return true }
        let elapsed = now.timeIntervalSince(last)
        return elapsed < 0 || elapsed >= interval
    }

    /// The live save holds nothing the engine's sync counts as a save (`save_sync.c has_entries`): iCloud's would be brought in.
    static func isBlankSave(entries: [String]) -> Bool { entries.allSatisfy { $0 == ".DS_Store" } }

    /// Canonical title-id key for `SaveSyncCheck`'s state dictionaries.
    static func stateKey(_ titleID: String) -> String {
        titleID.trimmingCharacters(in: .whitespaces).uppercased()
    }

    /// Applies one `SaveSyncCheck` run to `found` and `lastCheck`, tracking per-source reachability.
    /// - When no queried source answered (`reachedSourceIDs.isEmpty`), both previously found banners and throttle
    ///   timestamps stay untouched so a transient outage neither hides a newer save nor blocks the next check.
    /// - An existing `found[k]` is only cleared when its source ID was reached (or is no longer among `queriedSourceIDs`).
    ///   When an existing banner's source was unreachable, a result from another reached source replaces it only when
    ///   `isNewer(incoming, existing)` holds.
    /// - `lastCheck[k]` is only updated when every queried SFTP source answered (`allReached`), so unreachable sources
    ///   stay due on reconnect.
    static func applyCheckResult<V>(
        due: [String],
        now: Date,
        queriedSourceIDs: Set<String>,
        reachedSourceIDs: Set<String>,
        results: [String: V],
        sourceIDOf: (V) -> String,
        isNewer: (V, V) -> Bool = { _, _ in true },
        found: inout [String: V],
        lastCheck: inout [String: Date]
    ) {
        guard !queriedSourceIDs.isEmpty, !reachedSourceIDs.isEmpty else { return }
        let allReached = queriedSourceIDs.isSubset(of: reachedSourceIDs)
        for id in due {
            let k = stateKey(id)
            let existing = found[k]
            let existingAuthoritative: Bool = {
                guard let existing else { return true }
                let src = sourceIDOf(existing)
                return reachedSourceIDs.contains(src) || !queriedSourceIDs.contains(src)
            }()
            if let incoming = results[k] {
                if let existing, !existingAuthoritative {
                    if isNewer(incoming, existing) { found[k] = incoming }
                } else {
                    found[k] = incoming
                }
            } else if existing != nil && existingAuthoritative {
                found[k] = nil
            }
            if allReached {
                lastCheck[k] = now
            }
        }
    }

    /// Single-source convenience overload of `applyCheckResult`.
    /// When `reached == false`, both previously found banners and throttle timestamps stay untouched;
    /// when `reached == true`, each checked title gets its new result (`nil` clears a stale banner) and its throttle timestamp.
    static func applyCheckResult<V>(due: [String], now: Date, reached: Bool, results: [String: V],
                                    found: inout [String: V], lastCheck: inout [String: Date]) {
        applyCheckResult(
            due: due,
            now: now,
            queriedSourceIDs: ["*"],
            reachedSourceIDs: reached ? ["*"] : [],
            results: results,
            sourceIDOf: { _ in "*" },
            found: &found,
            lastCheck: &lastCheck
        )
    }

    /// What « Ignorer » remembers: one NAS save of one title (a newer one asks again).
    static func dismissKey(titleID: String, manifest: Manifest) -> String {
        "\(titleID.trimmingCharacters(in: .whitespaces).uppercased())|\(manifest.deviceID)|\(Int(manifest.savedAt))"
    }
}
