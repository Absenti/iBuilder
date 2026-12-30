import Foundation

// MARK: - Pure logic (ported from nxnative SaveSyncReport.swift)

/// Comparison of this device's save with the cloud's (`DMSYNC1`, `dm/host/save_sync.h`).
struct CloudSaveSyncReport: Equatable, Codable, Sendable {
    static let waitMs: Int32 = 60_000

    var sync = false
    var conflict = false
    /// `1` read, `0` no save there, `-1` not read in time / unavailable.
    var cloud = 0
    var localHash = ""
    var cloudHash = ""
    var cloudDevice = ""
    var localSaved = Date(timeIntervalSince1970: 0)
    var cloudSaved = Date(timeIntervalSince1970: 0)
    var localSize: Int64 = 0
    var cloudSize: Int64 = 0

    init?(line: String) {
        var f: [String: String] = [:]
        for pair in line.split(whereSeparator: { $0.isWhitespace }) {
            let kv = pair.split(separator: "=", maxSplits: 1)
            if kv.count == 2 { f[String(kv[0])] = String(kv[1]) }
        }
        guard let s = f["sync"], let c = f["conflict"], let cl = f["cloud"].flatMap({ Int($0) }) else {
            return nil
        }
        func text(_ k: String) -> String { f[k] == "-" ? "" : (f[k] ?? "") }
        func date(_ k: String) -> Date { Date(timeIntervalSince1970: Double(f[k] ?? "0") ?? 0) }
        sync = s == "1"
        conflict = c == "1"
        cloud = cl
        localHash = text("local")
        cloudHash = text("chash")
        cloudDevice = text("cdevice")
        localSaved = date("saved")
        cloudSaved = date("csaved")
        localSize = Int64(f["size"] ?? "0") ?? 0
        cloudSize = Int64(f["csize"] ?? "0") ?? 0
    }

    enum Step: Equatable, Sendable {
        /// Start with this `DM_SAVE_SYNC_CHOICE` (`nil` leaves it unset).
        case play(String?)
        /// Both sides changed since last sync: ask the player.
        case choose
        /// Cloud save did not arrive in time: play offline, retry, or cancel.
        case unreadable
        /// Cloud shows no save though this device previously synced one there.
        case missing
    }

    static func step(_ r: CloudSaveSyncReport?) -> Step {
        guard let r, r.sync else { return .play(nil) }
        if r.cloud < 0 { return .unreadable }
        if r.conflict { return r.cloud == 0 ? .missing : .choose }
        return .play("ask")
    }

    /// The save was erased on this device (in the game, or by a new blank profile) and the cloud still has the one last synced: there is no local date or size to show.
    var localErased: Bool { conflict && cloud > 0 && localSize == 0 && localSaved.timeIntervalSince1970 == 0 }

    var localChoice: String { "local:" + (cloudHash.isEmpty ? "none" : cloudHash) }
    var cloudChoice: String { "cloud:" + cloudHash }

    var cloudDeviceKind: String {
        if cloudDevice.hasPrefix("iPhone") { return "iPhone" }
        if cloudDevice.hasPrefix("iPad") { return "iPad" }
        if cloudDevice.contains("Mac") { return "Mac" }
        return cloudDevice.isEmpty ? String(localized: "un autre appareil") : cloudDevice
    }

    static func formatDate(_ d: Date) -> String {
        let f = DateFormatter()
        f.doesRelativeDateFormatting = true
        f.dateStyle = .short
        f.timeStyle = .short
        return f.string(from: d)
    }

    static func formatSize(_ n: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: n, countStyle: .file)
    }
}

// MARK: - Security-scoped bookmark & DM_SAVE_SYNC env (ported from nxnative CloudSaves.m)

/// Manages the iCloud Drive / cloud-folder security-scoped bookmark for `nxnative` `DMSYNC1`
/// save synchronization (`DM_SAVE_SYNC` and `DM_SAVE_SYNC_CHOICE`).
enum CloudSavesBookmark {
    /// An unresolved DMSYNC1 conflict for one title, persisted across relaunches until resolved or cleared.
    struct PendingConflict: Equatable, Codable, Sendable {
        let titleID: String
        let report: CloudSaveSyncReport
        let recordedAt: Date

        /// `DM_SAVE_SYNC_CHOICE` value that pushes this device's save over iCloud (`local:<hash>` or `local:none`).
        var localChoice: String { report.localChoice }
        /// `DM_SAVE_SYNC_CHOICE` value that pulls iCloud's save (`cloud:<hash>`), nil when iCloud holds no save (`cloud == 0`).
        var cloudChoice: String? { report.cloud > 0 && !report.cloudHash.isEmpty ? report.cloudChoice : nil }
        /// True when iCloud has no save even though this device had previously synced one (`cloud == 0`).
        var cloudMissing: Bool { report.cloud == 0 }
    }

    static let stateDidChange = Notification.Name("ibuildernx.cloudSavesStateDidChange")

    private static let bookmarkKey = "cloudSavesBookmark"
    private static let modeKey = "cloudSavesChoiceMode"
    private static let blankStartKey = "cloudSavesBlankStartTitles"
    private static let pendingConflictsKey = "cloudSavesPendingConflicts"
    private static let pendingChoicesKey = "cloudSavesPendingChoices"
    private static let lock = NSLock()
    private static var openedURL: URL?
    private static var setByBookmark = false
    /// The game this process booted (one at most), and the account it plays.
    private static var bootedTitleID: String?
    private static var bootedUser = 1

    /// The key of the records of this title and account (`user` nil: the account the game plays).
    private static func recordKey(_ titleID: String, user: Int?) -> String {
        CloudSaveAccountLogic.key(titleID: titleID, user: user ?? playedUser(titleID))
    }

    private static func playedUser(_ titleID: String) -> Int { Saves.activeUser(for: CloudSaveAccountLogic.key(titleID: titleID, user: 1)) }

    private static func postStateDidChange() {
        if Thread.isMainThread {
            NotificationCenter.default.post(name: stateDidChange, object: nil)
        } else {
            DispatchQueue.main.async {
                NotificationCenter.default.post(name: stateDidChange, object: nil)
            }
        }
    }

    private static func readBlankStartsLocked() -> Set<String> {
        Set(UserDefaults.standard.stringArray(forKey: blankStartKey) ?? [])
    }

    private static func writeBlankStartsLocked(_ titles: Set<String>) {
        if titles.isEmpty {
            UserDefaults.standard.removeObject(forKey: blankStartKey)
        } else {
            UserDefaults.standard.set(titles.sorted(), forKey: blankStartKey)
        }
    }

    private static func readPendingConflictsLocked() -> [String: PendingConflict] {
        guard let data = UserDefaults.standard.data(forKey: pendingConflictsKey),
              let map = try? JSONDecoder().decode([String: PendingConflict].self, from: data) else {
            return [:]
        }
        return map
    }

    private static func writePendingConflictsLocked(_ map: [String: PendingConflict]) {
        if map.isEmpty {
            UserDefaults.standard.removeObject(forKey: pendingConflictsKey)
        } else if let data = try? JSONEncoder().encode(map) {
            UserDefaults.standard.set(data, forKey: pendingConflictsKey)
        }
    }

    private static func readPendingChoicesLocked() -> [String: String] {
        UserDefaults.standard.dictionary(forKey: pendingChoicesKey) as? [String: String] ?? [:]
    }

    private static func writePendingChoicesLocked(_ map: [String: String]) {
        if map.isEmpty {
            UserDefaults.standard.removeObject(forKey: pendingChoicesKey)
        } else {
            UserDefaults.standard.set(map, forKey: pendingChoicesKey)
        }
    }

    /// User preference for `DM_SAVE_SYNC_CHOICE` when no interactive host probe ran beforehand:
    /// `""` (auto: newest wins), `"ask"` (never overwrite silently on conflict), `"offline"` (skip sync).
    static var choiceMode: String {
        get { UserDefaults.standard.string(forKey: modeKey) ?? "" }
        set { UserDefaults.standard.set(newValue, forKey: modeKey) }
    }

    static var hasBookmark: Bool {
        guard let data = UserDefaults.standard.data(forKey: bookmarkKey) else { return false }
        return !data.isEmpty
    }

    private static func closeScopeLocked() {
        openedURL?.stopAccessingSecurityScopedResource()
        openedURL = nil
    }

    private static func freshBookmark(for url: URL, alreadyScoped: Bool = false) -> Data? {
        let scoped = alreadyScoped ? false : url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        return try? url.bookmarkData(options: [], includingResourceValuesForKeys: nil, relativeTo: nil)
    }

    /// Resolves the stored security-scoped bookmark and keeps access open while the host uses it.
    static func resolvePath(stale: inout Bool) -> String? {
        stale = false
        lock.lock()
        defer { lock.unlock() }
        guard let bookmark = UserDefaults.standard.data(forKey: bookmarkKey), !bookmark.isEmpty else {
            closeScopeLocked()
            return nil
        }
        var isStale = false
        guard let url = try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &isStale) else {
            closeScopeLocked()
            stale = true
            return nil
        }
        if let opened = openedURL, opened.path != url.path {
            closeScopeLocked()
        }
        if openedURL == nil {
            guard url.startAccessingSecurityScopedResource() else {
                stale = true
                return nil
            }
            openedURL = url
        }
        if isStale {
            if let again = freshBookmark(for: url, alreadyScoped: true) {
                UserDefaults.standard.set(again, forKey: bookmarkKey)
                stale = false
            } else {
                stale = true
            }
        }
        return url.path
    }

    static func statusSummary() -> (active: Bool, folderName: String?, stale: Bool) {
        var stale = false
        if let path = resolvePath(stale: &stale) {
            return (true, URL(fileURLWithPath: path).lastPathComponent, stale)
        }
        return (false, nil, stale && hasBookmark)
    }

    @discardableResult
    static func store(_ url: URL) -> Bool {
        var checkStale = false
        guard let bookmark = freshBookmark(for: url),
              (try? URL(resolvingBookmarkData: bookmark, options: [], relativeTo: nil, bookmarkDataIsStale: &checkStale)) != nil else {
            return false
        }
        lock.lock()
        UserDefaults.standard.set(bookmark, forKey: bookmarkKey)
        closeScopeLocked()
        lock.unlock()
        return true
    }

    static func clear() {
        lock.lock()
        UserDefaults.standard.removeObject(forKey: bookmarkKey)
        UserDefaults.standard.removeObject(forKey: blankStartKey)
        UserDefaults.standard.removeObject(forKey: pendingConflictsKey)
        UserDefaults.standard.removeObject(forKey: pendingChoicesKey)
        closeScopeLocked()
        lock.unlock()
        postStateDidChange()
    }

    // MARK: - One-shot blank-start marker (C-3.15)

    /// Records a one-shot `offline` sync override for `titleID` so the next launch after « Repartir d'une sauvegarde vide »
    /// does not pull the previous save back from iCloud (`save_sync.c`: empty local dir otherwise returns `SS_PULL`).
    /// `user`: the account whose save was emptied, whichever account plays next.
    static func markBlankStart(titleID: String, user: Int = 1) {
        let tid = CloudSaveAccountLogic.key(titleID: titleID, user: user)
        guard !tid.isEmpty else { return }
        lock.lock()
        var blank = readBlankStartsLocked()
        blank.insert(tid)
        writeBlankStartsLocked(blank)
        // Starting blank supersedes any previous conflict or queued conflict resolution for this title.
        var conflicts = readPendingConflictsLocked()
        conflicts.removeValue(forKey: tid)
        writePendingConflictsLocked(conflicts)
        var choices = readPendingChoicesLocked()
        choices.removeValue(forKey: tid)
        writePendingChoicesLocked(choices)
        lock.unlock()
        RunJournal.app("sync iCloud (DMSYNC1) : sauvegarde vide demandée pour \(tid), sync hors-ligne au prochain lancement")
        postStateDidChange()
    }

    /// The player put another save on this device (a restore, an import): it is the one the next launch plays. The blank start is over, and a
    /// « Garder iCloud » picked before is withdrawn: applied now, it would replace the save just put back.  `user`: the account that got the save.
    static func clearBlankStart(titleID: String, user: Int = 1) {
        let tid = CloudSaveAccountLogic.key(titleID: titleID, user: user)
        guard !tid.isEmpty else { return }
        lock.lock()
        var blank = readBlankStartsLocked()
        var changed = blank.remove(tid) != nil
        if changed { writeBlankStartsLocked(blank) }
        var choices = readPendingChoicesLocked()
        if choices[tid]?.hasPrefix("cloud:") == true {
            choices.removeValue(forKey: tid)
            writePendingChoicesLocked(choices)
            changed = true
        }
        lock.unlock()
        if changed { postStateDidChange() }
    }

    // MARK: - Unresolved iCloud conflict state & one-shot choice override (C-3.16)

    /// Returns any unresolved iCloud sync conflict recorded for `titleID` (here and below, `user` nil is the account the game plays).
    static func pendingConflict(for titleID: String, user: Int? = nil) -> PendingConflict? {
        let tid = recordKey(titleID, user: user)
        guard !tid.isEmpty else { return nil }
        lock.lock()
        let conflict = readPendingConflictsLocked()[tid]
        lock.unlock()
        return conflict
    }

    /// Returns unresolved iCloud sync conflicts across accounts `1...AccountUsersLogic.maxUsers`, ordered by account slot.
    static func pendingConflicts(for titleID: String, excludingUser: Int? = nil) -> [(user: Int, conflict: PendingConflict)] {
        let base = CloudSaveAccountLogic.key(titleID: titleID, user: 1)
        guard !base.isEmpty else { return [] }
        lock.lock()
        let conflicts = readPendingConflictsLocked()
        lock.unlock()
        var out: [(user: Int, conflict: PendingConflict)] = []
        for slot in 1...AccountUsersLogic.maxUsers where slot != excludingUser {
            let key = CloudSaveAccountLogic.key(titleID: base, user: slot)
            if let conflict = conflicts[key] {
                out.append((user: slot, conflict: conflict))
            }
        }
        return out
    }

    /// Persists an unresolved conflict from a `CloudSaveSyncReport`, or clears any stale conflict when the report
    /// confirms both sides are in sync (`report.sync && report.cloud >= 0 && !report.conflict`).
    static func recordConflict(_ report: CloudSaveSyncReport, for titleID: String, user: Int? = nil, now: Date = Date()) {
        let tid = recordKey(titleID, user: user)
        guard !tid.isEmpty, report.sync else { return }
        var changed = false
        var recordedConflict = false
        lock.lock()
        var conflicts = readPendingConflictsLocked()
        switch CloudSaveSyncReport.step(report) {
        case .choose, .missing:
            let queued = readPendingChoicesLocked()[tid]
            let alreadyResolved = queued == report.localChoice
                || (report.cloud > 0 && !report.cloudHash.isEmpty && queued == report.cloudChoice)
            if !alreadyResolved {
                let next = PendingConflict(titleID: CloudSaveAccountLogic.key(titleID: titleID, user: 1), report: report, recordedAt: now)
                if conflicts[tid]?.report != report {
                    conflicts[tid] = next
                    writePendingConflictsLocked(conflicts)
                    changed = true
                    recordedConflict = true
                }
            }
        case .play:
            if conflicts.removeValue(forKey: tid) != nil {
                writePendingConflictsLocked(conflicts)
                changed = true
            }
        case .unreadable:
            break
        }
        lock.unlock()
        if recordedConflict {
            RunJournal.app("sync iCloud (DMSYNC1) : conflit détecté pour \(tid) (cloud=\(report.cloud))")
        }
        if changed { postStateDidChange() }
    }

    static func clearConflict(for titleID: String, user: Int? = nil) {
        let tid = recordKey(titleID, user: user)
        guard !tid.isEmpty else { return }
        lock.lock()
        var conflicts = readPendingConflictsLocked()
        let changed = conflicts.removeValue(forKey: tid) != nil
        if changed { writePendingConflictsLocked(conflicts) }
        lock.unlock()
        if changed { postStateDidChange() }
    }

    /// Queues a one-shot `DM_SAVE_SYNC_CHOICE` (e.g. `local:<hash>`, `local:none`, `cloud:<hash>`, `offline`)
    /// to be consumed on the next launch of `titleID`, clearing any pending conflict or blank-start marker for it.
    static func setOneShotChoice(_ choice: String, for titleID: String, user: Int? = nil) {
        let tid = recordKey(titleID, user: user)
        let clean = choice.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !tid.isEmpty, !clean.isEmpty else { return }
        lock.lock()
        var choices = readPendingChoicesLocked()
        choices[tid] = clean
        writePendingChoicesLocked(choices)
        var conflicts = readPendingConflictsLocked()
        conflicts.removeValue(forKey: tid)
        writePendingConflictsLocked(conflicts)
        var blank = readBlankStartsLocked()
        blank.remove(tid)
        writeBlankStartsLocked(blank)
        lock.unlock()
        let kind = clean.split(separator: ":", maxSplits: 1).first.map(String.init) ?? clean
        RunJournal.app("sync iCloud (DMSYNC1) : choix unique enregistré pour \(tid) (\(kind))")
        postStateDidChange()
    }

    static func pendingChoice(for titleID: String, user: Int? = nil) -> String? {
        let tid = recordKey(titleID, user: user)
        guard !tid.isEmpty else { return nil }
        lock.lock()
        let value = readPendingChoicesLocked()[tid]
        lock.unlock()
        return value
    }

    /// Probes the loaded host (`save_sync_report_user`) for `titleID` against the configured iCloud folder
    /// and updates the stored conflict state. Blocking: call off main thread.
    @discardableResult
    static func probeAndRecordConflict(
        saveDir: String,
        titleID: String,
        userSlot: Int32 = 0,
        waitMs: Int32 = CloudSaveSyncReport.waitMs
    ) -> CloudSaveSyncReport? {
        var stale = false
        guard let folder = resolvePath(stale: &stale), !folder.isEmpty else { return nil }
        guard let report = probeHostReport(saveDir: saveDir, titleID: titleID, folder: folder, userSlot: userSlot, waitMs: waitMs) else {
            return nil
        }
        recordConflict(report, for: titleID, user: Int(userSlot) + 1)
        return report
    }

    /// Computes `(name, value)` pairs for `DM_SAVE_SYNC` and `DM_SAVE_SYNC_CHOICE` to be applied by
    /// `ChainRunner` before booting a game (`nil` value means unset). Respects an explicit external `DM_SAVE_SYNC`.
    /// When `titleID` is provided, also applies any per-title one-shot conflict choice (`setOneShotChoice`, consumed later by
    /// `consumeChoice(for:)` once the launch actually boots) or blank-start offline marker (`markBlankStart`). The marker holds until the new game has a save of its own:
    /// a first session quit before its first save would otherwise get the old one back from iCloud at the second launch.
    static func launchEnvironment(
        externalSaveSyncPresent: Bool,
        titleID: String? = nil
    ) -> [(String, String?)] {
        var ops: [(String, String?)] = []
        lock.lock()
        let external = externalSaveSyncPresent && !setByBookmark
        lock.unlock()
        if !external {
            var stale = false
            if let folder = resolvePath(stale: &stale), !folder.isEmpty {
                lock.lock(); setByBookmark = true; lock.unlock()
                ops.append(("DM_SAVE_SYNC", folder))
                RunJournal.app("sync iCloud (DMSYNC1) : DM_SAVE_SYNC=\(URL(fileURLWithPath: folder).lastPathComponent)")
            } else {
                lock.lock()
                let wasSet = setByBookmark
                setByBookmark = false
                lock.unlock()
                if wasSet {
                    ops.append(("DM_SAVE_SYNC", nil))
                }
                if stale && hasBookmark {
                    RunJournal.app("sync iCloud (DMSYNC1) : signet expiré, dossier à re-sélectionner dans Réglages")
                }
            }
        }
        var perTitleChoice: String?
        var blankStart = false
        if let rawTitleID = titleID {
            let user = playedUser(rawTitleID)
            let tid = CloudSaveAccountLogic.key(titleID: rawTitleID, user: user)
            if !tid.isEmpty {
                var checkBlank = false
                lock.lock()
                let choices = readPendingChoicesLocked()
                if let queued = choices[tid], !queued.isEmpty {
                    perTitleChoice = queued
                } else if readBlankStartsLocked().contains(tid) {
                    checkBlank = true
                }
                lock.unlock()
                if checkBlank {
                    // DMSYNC1 syncs the account save (`save/`), not `save_device/`: check only the account folder off-lock.
                    let accountEntries = (try? FileManager.default.contentsOfDirectory(atPath: Saves.liveSave(CloudSaveAccountLogic.key(titleID: rawTitleID, user: 1), user: user).path)) ?? []
                    let stillBlank = SaveSyncLogic.isBlankSave(entries: accountEntries)
                    lock.lock()
                    var blank = readBlankStartsLocked()
                    if blank.contains(tid) {
                        if stillBlank {
                            perTitleChoice = "offline"
                            blankStart = true
                        } else {
                            blank.remove(tid)
                            writeBlankStartsLocked(blank)
                        }
                    }
                    lock.unlock()
                }
                if blankStart {
                    RunJournal.app("sync iCloud (DMSYNC1) : lancement hors-ligne pour \(tid) (nouvelle sauvegarde vide)")
                }
            }
        }
        let choice = perTitleChoice ?? (choiceMode.isEmpty ? nil : choiceMode)
        ops.append(("DM_SAVE_SYNC_CHOICE", (choice?.isEmpty == false) ? choice : nil))
        return ops
    }

    /// The boot starts: the one-shot conflict choice `launchEnvironment` applied is used up. Returned for `setOneShotChoice`, when the launch is
    /// cancelled or refused before the engine reads it.
    static func consumeChoice(for titleID: String?) -> String? {
        let user = titleID.map(playedUser) ?? 1
        let tid = titleID.map { CloudSaveAccountLogic.key(titleID: $0, user: user) } ?? ""
        // the player went back to « Auto » after a conflict: this launch settles it by itself, and its banner would stay for ever
        if let titleID, CloudSaveAccountLogic.bootSettlesConflict(folder: getenv("DM_SAVE_SYNC").map { String(cString: $0) },
                                                                  choice: getenv("DM_SAVE_SYNC_CHOICE").map { String(cString: $0) }) {
            clearConflict(for: titleID, user: user)
        }
        lock.lock()
        bootedTitleID = titleID
        bootedUser = user
        var choice: String?
        if !tid.isEmpty {
            var choices = readPendingChoicesLocked()
            if let queued = choices.removeValue(forKey: tid), !queued.isEmpty {
                writePendingChoicesLocked(choices)
                choice = queued
            }
        }
        lock.unlock()
        if let choice {
            let kind = choice.split(separator: ":", maxSplits: 1).first.map(String.init) ?? choice
            RunJournal.app("sync iCloud (DMSYNC1) : choix unique appliqué pour \(tid) (\(kind))")
            postStateDidChange()
        }
        return choice
    }

    /// The player's Quit (or background flush before swipe-close), before the host goes: the only moment its report can be asked for
    /// (no host is loaded before a boot, and a torn down one answers nothing), and the game's own save mount is long over.
    /// Probes the booted account first and then every other account slot that has a save folder or `.sync` sidecar, within `waitMs` total.
    /// Only when the sync asks instead of choosing. Blocking: off the main thread.
    static func recordConflictBeforeTeardown(waitMs: Int32 = 3_000) {
        guard waitMs > 0, ibuilder_host_torn_down() == 0, let titleID = titleToProbe else { return }
        // the account the game runs with first, not the one a setting changed since would give it
        lock.lock(); let primary = bootedUser; lock.unlock()
        let fm = FileManager.default
        var slots: [Int] = []
        if (1...AccountUsersLogic.maxUsers).contains(primary) {
            slots.append(primary)
        }
        for slot in 1...AccountUsersLogic.maxUsers where slot != primary {
            let savePath = Saves.liveSave(titleID, user: slot).path
            if fm.fileExists(atPath: savePath) || fm.fileExists(atPath: savePath + ".sync") {
                slots.append(slot)
            }
        }
        let deadlineNs = DispatchTime.now().uptimeNanoseconds &+ UInt64(waitMs) &* 1_000_000
        for slot in slots {
            guard ibuilder_host_torn_down() == 0 else { return }
            let nowNs = DispatchTime.now().uptimeNanoseconds
            guard nowNs < deadlineNs else { return }
            let remainingMs = Int32(min(Int64(waitMs), max(1, Int64((deadlineNs - nowNs) / 1_000_000))))
            _ = probeAndRecordConflict(saveDir: Saves.liveSave(titleID, user: slot).path, titleID: titleID, userSlot: Int32(slot - 1), waitMs: remainingMs)
        }
    }

    /// The booted game, when its sync asks instead of choosing: only then can a conflict be left without an answer.
    static var titleToProbe: String? {
        lock.lock(); let booted = bootedTitleID; lock.unlock()
        guard let booted, !booted.isEmpty, let choice = getenv("DM_SAVE_SYNC_CHOICE").map({ String(cString: $0) }), !choice.isEmpty, choice != "offline" else { return nil }
        return booted
    }

    /// Calls `save_sync_report_user` in the loaded host if exported. `saveDir`: the committed save folder itself (`games/<id>/save`, `save_userN`). Blocking: call off main thread.
    static func probeHostReport(saveDir: String, titleID: String, folder: String, userSlot: Int32 = 0, waitMs: Int32 = CloudSaveSyncReport.waitMs) -> CloudSaveSyncReport? {
        guard let sym = "save_sync_report_user".withCString({ ibuilder_host_symbol($0) }) else {
            return nil
        }
        typealias Fn = @convention(c) (
            UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>,
            Int32, Int32, UnsafeMutablePointer<CChar>, Int
        ) -> Int32
        let fn = unsafeBitCast(sym, to: Fn.self)
        var buf = [CChar](repeating: 0, count: 1024)
        let rc: Int32 = saveDir.withCString { sPtr in
            titleID.withCString { tPtr in
                folder.withCString { fPtr in
                    buf.withUnsafeMutableBufferPointer { b in
                        fn(sPtr, tPtr, fPtr, userSlot, waitMs, b.baseAddress!, b.count)
                    }
                }
            }
        }
        guard rc == 0 else { return nil }
        return CloudSaveSyncReport(line: String(cString: buf))
    }
}
