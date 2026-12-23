import Foundation

/// The diagnostic logs the user shares (Réglages, a game's page, the exported player, the « nothing drawn » alert): one place, so every door
/// gives the same files and each one is scrubbed by `LogRedactor` before it leaves the device.
enum DiagnosticLogs {
    /// The decisions journal (`hc_core::decisions`, 256 KiB per file, the `.1` the previous generation) is « Pourquoi ? »'s source.
    static let logNames = ["gameapp.chain.log", "pipeline.stages.log", "gameapp.guest.log", "gameapp.ui.log",
                           "gameapp.decisions.tsv.1", "gameapp.decisions.tsv"]
    /// The bytes of each log that are shared (the share sheet does not need megabytes): its head and its tail above that.
    static let tailBytes = 512 * 1024

    /// The scrubbed tail of each log (and the previous run's verdict) written into a new folder of tmp/ (`TempSweepLogic` knows its name).
    static func stage(includePreviousRun: Bool = true) -> (folder: URL, files: [URL]) {
        let fm = FileManager.default
        let stage = fm.temporaryDirectory.appendingPathComponent("logs-\(Int(Date().timeIntervalSince1970))-\(UUID().uuidString.prefix(8))", isDirectory: true)
        try? fm.createDirectory(at: stage, withIntermediateDirectories: true)
        var files: [URL] = []
        for name in logNames {
            guard let data = tail(of: Engine.documents.appendingPathComponent(name)) else { continue }
            let dest = stage.appendingPathComponent(name)
            if (try? Data(LogRedactor.redact(String(decoding: data, as: UTF8.self)).utf8).write(to: dest)) != nil { files.append(dest) }
        }
        if includePreviousRun,
           let prev = try? String(contentsOf: Engine.documents.appendingPathComponent(".diag/previous-run.txt"), encoding: .utf8) {
            let dest = stage.appendingPathComponent("previous-run.txt")
            if (try? LogRedactor.redact(prev).write(to: dest, atomically: true, encoding: .utf8)) != nil { files.append(dest) }
        }
        // the local compatibility records (CompatRecordStore): local data only, sent with the logs when the player shares them
        let compat = CompatRecordStore.allText()
        if !compat.isEmpty {
            let dest = stage.appendingPathComponent("compat-records.txt")
            if (try? LogRedactor.redact(compat).write(to: dest, atomically: true, encoding: .utf8)) != nil { files.append(dest) }
        }
        let airReport = AirReportStore.buildReport()
        if !airReport.games.isEmpty || !files.isEmpty {
            let dest = stage.appendingPathComponent("air-report.txt")
            if (try? airReport.text.write(to: dest, atomically: true, encoding: .utf8)) != nil { files.append(dest) }
        }
        return (stage, files)
    }

    /// Sanitizes a display title into a safe single filename prefix (no `/`, `:`, or leading `.`).
    static func safeArchivePrefix(_ name: String) -> String {
        var s = name
            .replacingOccurrences(of: "/", with: "-")
            .replacingOccurrences(of: "\\", with: "-")
            .replacingOccurrences(of: ":", with: "-")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        while s.hasPrefix(".") { s.removeFirst() }
        s = s.trimmingCharacters(in: .whitespacesAndNewlines)
        return s.isEmpty ? "iBuilderNX" : s
    }

    /// One zip of the staged logs, named « <name> logs.zip » in tmp/ (removed once shared: `ShareSheet`), or nil when there is no log.
    static func zip(name: String) -> URL? {
        let fm = FileManager.default
        let (stage, files) = stage()
        defer { try? fm.removeItem(at: stage) }
        guard !files.isEmpty else { return nil }
        let safeName = safeArchivePrefix(name)
        var out: URL?
        var err: NSError?
        NSFileCoordinator().coordinate(readingItemAt: stage, options: [.forUploading], error: &err) { zipped in
            let dest = fm.temporaryDirectory.appendingPathComponent("\(safeName) logs.zip")
            try? fm.removeItem(at: dest)
            if (try? fm.copyItem(at: zipped, to: dest)) != nil { out = dest }
        }
        return out
    }

    /// One log of Documents/, its tail scrubbed, as a file in tmp/ to share (the log panel's share button).
    static func scrubbedCopy(of name: String) -> URL? {
        guard let data = tail(of: Engine.documents.appendingPathComponent(name)) else { return nil }
        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent("logs-\(Int(Date().timeIntervalSince1970))-\(UUID().uuidString.prefix(8))", isDirectory: true)
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let dest = dir.appendingPathComponent(name)
        return (try? Data(LogRedactor.redact(String(decoding: data, as: UTF8.self)).utf8).write(to: dest)) != nil ? dest : nil
    }

    /// The whole log when it fits `tailBytes`, else its head (the boot), any critical lines from the skipped middle, and its tail (`LogExcerptLogic`).
    private static func tail(of url: URL) -> Data? {
        guard let h = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        let plan = LogExcerptLogic.plan(size: size, budget: UInt64(tailBytes))
        try? h.seek(toOffset: 0)
        if plan.whole { return (try? h.read(upToCount: tailBytes)) ?? Data() }
        let head = (try? h.read(upToCount: Int(plan.head))) ?? Data()
        try? h.seek(toOffset: plan.tailFrom)
        let tailCount = Int(min(size - plan.tailFrom, UInt64(tailBytes)))
        let tail = (try? h.read(upToCount: tailCount)) ?? Data()
        let middle = LogExcerptLogic.skippedRange(head: head, tail: tail, tailFrom: plan.tailFrom, size: size)
        var scanner = LogExcerptLogic.CriticalLineScanner()
        if !middle.isEmpty {
            let chunkSize = 64 * 1024
            let maxScan: UInt64 = 16 * 1024 * 1024
            let headCap: UInt64 = 2 * 1024 * 1024
            let span = middle.upperBound - middle.lowerBound
            let ranges: [Range<UInt64>] = span <= maxScan
                ? [middle]
                : [
                    middle.lowerBound..<(middle.lowerBound + headCap),
                    (middle.upperBound - (maxScan - headCap))..<middle.upperBound,
                ]
            for (idx, r) in ranges.enumerated() {
                if idx > 0 { scanner.feed(Data([0x0a])) }
                try? h.seek(toOffset: r.lowerBound)
                var remaining = r.upperBound - r.lowerBound
                while remaining > 0 {
                    let toRead = Int(min(UInt64(chunkSize), remaining))
                    let readBytes: Int = autoreleasepool {
                        guard let chunk = try? h.read(upToCount: toRead), !chunk.isEmpty else { return 0 }
                        scanner.feed(chunk)
                        return chunk.count
                    }
                    if readBytes == 0 { break }
                    remaining -= UInt64(readBytes)
                }
            }
            scanner.finish()
        }
        return LogExcerptLogic.join(head: head, tail: tail, size: size,
                                    criticalLines: scanner.lines, omittedCritical: scanner.omittedCount)
    }
}

/// Scans installed shader packs under `Documents/shaders/`, collects `pack.txt` + optional `air_fallback.tsv`,
/// redacts local paths & sensitive strings, and writes a temporary report file for Mail or `ShareSheet`.
enum AirReportStore {
    struct Payload: Identifiable {
        let id = UUID()
        let url: URL
        let mimeType: String
        let fileName: String
        let recipient: String?
        let subject: String
        let body: String
    }

    static func currentEnvironment() -> AirReportLogic.EnvironmentInfo {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        return AirReportLogic.EnvironmentInfo(
            appVersion: HostSurfaceProbe.appVersion,
            deviceModel: DeviceCompat.hardwareModel(),
            osVersion: "iOS \(v.majorVersion).\(v.minorVersion).\(v.patchVersion)"
        )
    }

    static func recipientEmail() -> String? {
        AirReportLogic.sanitizeRecipientEmail(
            Bundle.main.object(forInfoDictionaryKey: AirReportLogic.infoPlistEmailKey) as? String
        )
    }

    static func collectGames(docs: URL = Engine.documents) -> [AirReportLogic.GameAirReport] {
        let fm = FileManager.default
        let shadersRoot = docs.appendingPathComponent("shaders", isDirectory: true)
        guard let topEntries = try? fm.contentsOfDirectory(
            at: shadersRoot,
            includingPropertiesForKeys: [.isDirectoryKey],
            options: [.skipsHiddenFiles]
        ) else { return [] }

        var results: [AirReportLogic.GameAirReport] = []

        func readPack(dir: URL, titleID: String, profile: String) {
            let packURL = dir.appendingPathComponent("pack.txt")
            let tsvURL = dir.appendingPathComponent("air_fallback.tsv")
            let packTxt = try? String(contentsOf: packURL, encoding: .utf8)
            let tsvTxt = try? String(contentsOf: tsvURL, encoding: .utf8)
            guard packTxt != nil || tsvTxt != nil else { return }

            let summary = AirReportLogic.parsePackAirSummary(packTxt ?? "")
            let parsedTsv = tsvTxt.flatMap { AirReportLogic.parseAirFallbackTsv($0) }
            let title = gameTitle(for: titleID, docs: docs)
            results.append(AirReportLogic.GameAirReport(
                title: title,
                titleID: titleID,
                profile: profile,
                pack: summary,
                fallbacks: parsedTsv ?? [],
                hasFallbackTsv: parsedTsv != nil
            ))
        }

        for entry in topEntries {
            guard (try? entry.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { continue }
            let name = entry.lastPathComponent
            if AirReportLogic.isTitleID(name) {
                readPack(dir: entry, titleID: name.uppercased(), profile: "legacy")
                continue
            }
            guard let subEntries = try? fm.contentsOfDirectory(
                at: entry,
                includingPropertiesForKeys: [.isDirectoryKey],
                options: [.skipsHiddenFiles]
            ) else { continue }
            for sub in subEntries {
                guard (try? sub.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { continue }
                let tid = sub.lastPathComponent
                guard AirReportLogic.isTitleID(tid) else { continue }
                readPack(dir: sub, titleID: tid.uppercased(), profile: name)
            }
        }

        return results.sorted {
            if $0.titleID != $1.titleID { return $0.titleID < $1.titleID }
            return $0.profile < $1.profile
        }
    }

    static func buildReport(docs: URL = Engine.documents) -> (env: AirReportLogic.EnvironmentInfo, games: [AirReportLogic.GameAirReport], text: String) {
        let env = currentEnvironment()
        let games = collectGames(docs: docs)
        let raw = AirReportLogic.formatReport(env: env, games: games)
        let containerPaths = [
            docs.path,
            docs.deletingLastPathComponent().path,
            FileManager.default.temporaryDirectory.path,
        ]
        let redacted = LogRedactor.redact(AirReportLogic.redactPaths(raw, containerPaths: containerPaths))
        return (env, games, redacted)
    }

    static func preparePayload(docs: URL = Engine.documents) -> Payload? {
        let (env, games, text) = buildReport(docs: docs)
        if docs == Engine.documents, let zipURL = DiagnosticLogs.zip(name: "iBuilderNX") {
            let name = zipURL.lastPathComponent
            return Payload(
                url: zipURL,
                mimeType: "application/zip",
                fileName: name,
                recipient: recipientEmail(),
                subject: AirReportLogic.mailSubject(env: env, packCount: games.count, includesLogs: true),
                body: AirReportLogic.mailBody(env: env, games: games, attachmentName: name, includesLogs: true)
            )
        }
        let dest = FileManager.default.temporaryDirectory.appendingPathComponent(AirReportLogic.reportFileName)
        guard (try? Data(text.utf8).write(to: dest, options: .atomic)) != nil else { return nil }
        return Payload(
            url: dest,
            mimeType: "text/plain",
            fileName: AirReportLogic.reportFileName,
            recipient: recipientEmail(),
            subject: AirReportLogic.mailSubject(env: env, packCount: games.count, includesLogs: false),
            body: AirReportLogic.mailBody(env: env, games: games, attachmentName: AirReportLogic.reportFileName, includesLogs: false)
        )
    }

    private static func gameTitle(for titleID: String, docs: URL) -> String {
        let nameFile = docs.appendingPathComponent("games/\(titleID)/name.txt")
        if let raw = try? String(contentsOf: nameFile, encoding: .utf8) {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty { return trimmed }
        }
        return titleID
    }
}

/// The local compatibility records (`games/<id>/compat-record.tsv`, `CompatRecord`): written after a session (PerfLog) and after a failed run (the game page's
/// diagnosis). No network: they leave the device only inside the logs the player shares.
enum CompatRecordStore {
    static let fileName = "compat-record.tsv"

    static func url(_ titleID: String) -> URL { Engine.gameDir(titleID).appendingPathComponent(fileName) }

    static func read(_ titleID: String) -> CompatRecord? {
        (try? String(contentsOf: url(titleID), encoding: .utf8)).flatMap(CompatRecord.decode)
    }

    /// The game's version the build ran with: the raw version of `update.used` (0 for the base game).
    static func gameVersion(_ titleID: String) -> UInt32 {
        let stamp = UpdateSelectionLogic.BuiltUpdateStamp.stampURL(gameDir: Engine.gameDir(titleID))
        return (try? String(contentsOf: stamp, encoding: .utf8)).flatMap(UpdateSelectionLogic.BuiltUpdateStamp.parse)?.version ?? 0
    }

    static var appVersion: String {
        let short = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        let build = Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?"
        return "\(short) (\(build))"
    }

    /// Records the state with the settings the game runs with now (the effective rows: the player's and the profile's).
    static func record(_ titleID: String, state: CompatRecord.State, settings: [String: String]) {
        guard !titleID.isEmpty else { return }
        let next = CompatRecord(titleID: titleID.uppercased(), state: state, appVersion: appVersion, gameVersion: gameVersion(titleID),
                                recordedAt: Date(), settings: settings)
        let rec = CompatRecord.merged(previous: read(titleID), next: next)
        try? FileManager.default.createDirectory(at: Engine.gameDir(titleID), withIntermediateDirectories: true)
        try? rec.encode().write(to: url(titleID), atomically: true, encoding: .utf8)
    }

    /// Every game's record, one after the other (for the shared logs).
    static func allText() -> String {
        let fm = FileManager.default
        guard let ids = try? fm.contentsOfDirectory(atPath: Engine.gamesDir.path) else { return "" }
        var out = ""
        for id in ids.sorted() {
            guard let text = try? String(contentsOf: url(id), encoding: .utf8), CompatRecord.decode(text) != nil else { continue }
            out += "# \(id)\n" + text + "\n"
        }
        return out
    }
}
