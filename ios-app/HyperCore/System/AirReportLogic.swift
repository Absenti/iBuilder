import Foundation

/// Pure logic for collecting, parsing, aggregating, redacting, and formatting the device-local AIR compiler report.
/// Reads `pack.txt` (`air_*`, `shaders`, `made`) and optional `air_fallback.tsv` (`# air_fallback v1`,
/// `kind\treason\tcount\texample_key`). Works gracefully when `air_fallback.tsv` is absent.
/// Pure Foundation: compiled directly in `scripts/gate-swift-tests.sh`.
enum AirReportLogic {
    static let fallbackHeader = "# air_fallback v1"
    static let reportFileName = "iBuilderNX-air-report.txt"
    static let infoPlistEmailKey = "IBNXReportEmail"
    static let maxFallbackRows = 2000
    static let maxFieldLength = 256

    struct AirFallbackRow: Equatable {
        let kind: String
        let reason: String
        let count: Int
        let exampleKey: String
    }

    struct KeyValueRow: Equatable {
        let key: String
        let value: String
    }

    struct PackAirSummary: Equatable {
        let shaders: Int?
        let airEmit: Bool?
        let airEmitted: Int?
        let airFallback: Int?
        let airSideEmitted: Int?
        let airSideFallback: Int?
        let airCompilerFP: String?
        let airFallbackTop: String?
        let made: String?
        let rawRows: [KeyValueRow]
    }

    struct GameAirReport: Equatable {
        let title: String
        let titleID: String
        let profile: String
        let pack: PackAirSummary
        let fallbacks: [AirFallbackRow]
        let hasFallbackTsv: Bool
    }

    struct EnvironmentInfo: Equatable {
        let appVersion: String
        let deviceModel: String
        let osVersion: String
    }

    struct AggregatedFallback: Equatable {
        let kind: String
        let reason: String
        let totalCount: Int
        let gameCount: Int
        let exampleKey: String
    }

    struct GlobalTotals: Equatable {
        let packCount: Int
        let totalShaders: Int
        let totalAirEmitted: Int
        let totalAirFallback: Int
        let totalSideEmitted: Int
        let totalSideFallback: Int
        let compilerFingerprints: [String]
    }

    /// True when `raw` is a 16-hex-digit Switch TitleID.
    static func isTitleID(_ raw: String) -> Bool {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard s.count == 16 else { return false }
        return s.unicodeScalars.allSatisfy {
            ($0.value >= 0x30 && $0.value <= 0x39)
                || ($0.value >= 0x41 && $0.value <= 0x46)
                || ($0.value >= 0x61 && $0.value <= 0x66)
        }
    }

    /// Parses an `air_fallback.tsv` file beside `pack.txt`.
    /// Contract: first non-empty line is `# air_fallback v1`, followed by `kind\treason\tcount\texample_key` rows
    /// (`kind` is `core` or `side`). Returns `nil` if the header is missing/mismatched so callers can distinguish
    /// an absent/unknown file from a valid empty file (`[]`).
    static func parseAirFallbackTsv(_ text: String) -> [AirFallbackRow]? {
        let normalized = text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        let lines = normalized.split(separator: "\n", omittingEmptySubsequences: false)
        var sawHeader = false
        var rows: [AirFallbackRow] = []

        for rawLine in lines {
            let line = String(rawLine)
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.isEmpty { continue }

            if !sawHeader {
                guard trimmed == fallbackHeader else { return nil }
                sawHeader = true
                continue
            }

            if trimmed.hasPrefix("#") { continue }
            if rows.count >= maxFallbackRows { break }

            let cols = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard cols.count >= 3 else { continue }

            let kind = sanitizeField(cols[0]).lowercased()
            guard !kind.isEmpty, isValidKind(kind) else { continue }
            let reason = sanitizeField(cols[1])
            guard !reason.isEmpty else { continue }
            guard let count = Int(cols[2].trimmingCharacters(in: .whitespaces)), count > 0 else { continue }
            let exampleKey = cols.count >= 4 ? sanitizeField(cols[3]) : ""

            rows.append(AirFallbackRow(kind: kind, reason: reason, count: count, exampleKey: exampleKey))
        }

        return sawHeader ? rows : nil
    }

    /// Parses `pack.txt` (`key\tvalue` rows), keeping `shaders`, `made`, and every `air_*` row.
    static func parsePackAirSummary(_ packTxt: String) -> PackAirSummary {
        let normalized = packTxt.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        var rawRows: [KeyValueRow] = []
        var firstByKey: [String: String] = [:]

        for rawLine in normalized.split(separator: "\n", omittingEmptySubsequences: true) {
            guard let tab = rawLine.firstIndex(of: "\t") else { continue }
            let key = String(rawLine[..<tab]).trimmingCharacters(in: .whitespaces)
            let val = sanitizeField(String(rawLine[rawLine.index(after: tab)...]))
            guard !key.isEmpty else { continue }
            if firstByKey[key] == nil { firstByKey[key] = val }
            if key == "shaders" || key == "made" || key.hasPrefix("air_") {
                rawRows.append(KeyValueRow(key: key, value: val))
            }
        }

        let airEmit: Bool? = firstByKey["air_emit"].flatMap { v in
            switch v.lowercased() {
            case "1", "true", "yes", "on": return true
            case "0", "false", "no", "off": return false
            default: return nil
            }
        }

        return PackAirSummary(
            shaders: firstByKey["shaders"].flatMap(Int.init),
            airEmit: airEmit,
            airEmitted: firstByKey["air_emitted"].flatMap(Int.init),
            airFallback: firstByKey["air_fallback"].flatMap(Int.init),
            airSideEmitted: firstByKey["air_side_emitted"].flatMap(Int.init),
            airSideFallback: firstByKey["air_side_fallback"].flatMap(Int.init),
            airCompilerFP: nonEmpty(firstByKey["air_emit_fp"]),
            airFallbackTop: nonEmpty(firstByKey["air_fallback_top"]),
            made: nonEmpty(firstByKey["made"]),
            rawRows: rawRows
        )
    }

    /// Computes global AIR totals across all discovered packs.
    static func computeTotals(_ games: [GameAirReport]) -> GlobalTotals {
        var shaders = 0
        var emitted = 0
        var fallback = 0
        var sideEmitted = 0
        var sideFallback = 0
        var fpSet = Set<String>()

        for g in games {
            shaders += max(0, g.pack.shaders ?? 0)
            emitted += max(0, g.pack.airEmitted ?? 0)
            fallback += max(0, g.pack.airFallback ?? 0)
            sideEmitted += max(0, g.pack.airSideEmitted ?? 0)
            sideFallback += max(0, g.pack.airSideFallback ?? 0)
            if let fp = g.pack.airCompilerFP, !fp.isEmpty {
                fpSet.insert(fp)
            }
        }

        return GlobalTotals(
            packCount: games.count,
            totalShaders: shaders,
            totalAirEmitted: emitted,
            totalAirFallback: fallback,
            totalSideEmitted: sideEmitted,
            totalSideFallback: sideFallback,
            compilerFingerprints: fpSet.sorted()
        )
    }

    /// Aggregates `air_fallback.tsv` rows across all games, grouped by `(kind, reason)` and sorted by
    /// `core` before `side`, then descending total count, then reason name.
    static func aggregateFallbacks(_ games: [GameAirReport]) -> [AggregatedFallback] {
        struct Key: Hashable {
            let kind: String
            let reason: String
        }
        struct Acc {
            var totalCount: Int
            var gameKeys: Set<String>
            var bestExampleCount: Int
            var exampleKey: String
        }

        var map: [Key: Acc] = [:]
        let sortedGames = games.sorted {
            if $0.titleID != $1.titleID { return $0.titleID < $1.titleID }
            return $0.profile < $1.profile
        }

        for g in sortedGames {
            let gameID = "\(g.titleID)/\(g.profile)"
            for row in g.fallbacks {
                let k = Key(kind: row.kind, reason: row.reason)
                if var acc = map[k] {
                    acc.totalCount += row.count
                    acc.gameKeys.insert(gameID)
                    if !row.exampleKey.isEmpty && (acc.exampleKey.isEmpty || row.count > acc.bestExampleCount) {
                        acc.exampleKey = row.exampleKey
                        acc.bestExampleCount = row.count
                    }
                    map[k] = acc
                } else {
                    map[k] = Acc(
                        totalCount: row.count,
                        gameKeys: [gameID],
                        bestExampleCount: row.exampleKey.isEmpty ? 0 : row.count,
                        exampleKey: row.exampleKey
                    )
                }
            }
        }

        return map.map { k, acc in
            AggregatedFallback(
                kind: k.kind,
                reason: k.reason,
                totalCount: acc.totalCount,
                gameCount: acc.gameKeys.count,
                exampleKey: acc.exampleKey
            )
        }.sorted { a, b in
            let rankA = kindSortRank(a.kind)
            let rankB = kindSortRank(b.kind)
            if rankA != rankB { return rankA < rankB }
            if a.kind != b.kind { return a.kind < b.kind }
            if a.totalCount != b.totalCount { return a.totalCount > b.totalCount }
            return a.reason < b.reason
        }
    }

    /// Validates an optional recipient email read from `Info.plist` (`IBNXReportEmail`).
    /// Returns `nil` when empty or malformed so no recipient is prefilled.
    static func sanitizeRecipientEmail(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !s.isEmpty, s.count <= 254 else { return nil }
        guard !s.unicodeScalars.contains(where: { $0.value <= 0x20 || $0.value == 0x7F }) else { return nil }
        let parts = s.split(separator: "@", omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[0].isEmpty, !parts[1].isEmpty else { return nil }
        let domain = parts[1]
        guard domain.contains("."), !domain.hasPrefix("."), !domain.hasSuffix(".") else { return nil }
        return s
    }

    /// Replaces any local container/Documents paths with `<container>` before `LogRedactor.redact` runs.
    static func redactPaths(_ text: String, containerPaths: [String]) -> String {
        var out = text
        let unique = Set(containerPaths.map { p -> String in
            var s = p.trimmingCharacters(in: .whitespacesAndNewlines)
            while s.count > 1 && s.hasSuffix("/") { s.removeLast() }
            return s
        }).filter { !$0.isEmpty && $0 != "/" }
        for path in unique.sorted(by: { $0.count > $1.count }) {
            out = out.replacingOccurrences(of: path, with: "<container>")
        }
        return out
    }

    /// Formats the complete plain-text AIR diagnostic report (safe to attach to an email or share sheet).
    static func formatReport(env: EnvironmentInfo, games: [GameAirReport], generatedAt: Date = Date()) -> String {
        let df = ISO8601DateFormatter()
        df.formatOptions = [.withInternetDateTime]
        let totals = computeTotals(games)
        let aggregated = aggregateFallbacks(games)
        let sortedGames = games.sorted {
            if $0.titleID != $1.titleID { return $0.titleID < $1.titleID }
            return $0.profile < $1.profile
        }

        var lines: [String] = []
        lines.append("# iBuilderNX AIR Report v1")
        lines.append("generated_at: \(df.string(from: generatedAt))")
        lines.append("app_version: \(sanitizeField(env.appVersion))")
        lines.append("device: \(sanitizeField(env.deviceModel))")
        lines.append("os: \(sanitizeField(env.osVersion))")
        lines.append("packs: \(totals.packCount)")
        lines.append("")

        lines.append("[Summary]")
        lines.append("shaders_total: \(totals.totalShaders)")
        lines.append("air_emitted_total: \(totals.totalAirEmitted)")
        lines.append("air_fallback_total: \(totals.totalAirFallback)")
        let measuredTotal = totals.totalAirEmitted + totals.totalAirFallback
        if measuredTotal > 0 {
            let pct = (Double(totals.totalAirEmitted) * 100.0) / Double(measuredTotal)
            lines.append(String(format: "air_share_pct: %.2f%%", pct))
        } else {
            lines.append("air_share_pct: n/a")
        }
        if totals.totalSideEmitted > 0 || totals.totalSideFallback > 0 {
            lines.append("air_side_emitted_total: \(totals.totalSideEmitted)")
            lines.append("air_side_fallback_total: \(totals.totalSideFallback)")
        }
        if !totals.compilerFingerprints.isEmpty {
            lines.append("air_emit_fp: \(totals.compilerFingerprints.joined(separator: ", "))")
        }
        lines.append("")

        lines.append("[Fallbacks (aggregated)]")
        if !aggregated.isEmpty {
            lines.append("kind\tcount\tgames\treason\texample_key")
            for row in aggregated {
                lines.append("\(row.kind)\t\(row.totalCount)\t\(row.gameCount)\t\(row.reason)\t\(row.exampleKey)")
            }
        } else {
            let topFallbackPacks = sortedGames.compactMap { g -> String? in
                guard let top = g.pack.airFallbackTop, !top.isEmpty else { return nil }
                return "\(g.titleID) [\(g.profile)]: \(top)"
            }
            if topFallbackPacks.isEmpty {
                lines.append("(none)")
            } else {
                lines.append("# air_fallback.tsv absent; pack.txt air_fallback_top summary:")
                lines.append(contentsOf: topFallbackPacks)
            }
        }
        lines.append("")

        lines.append("[Games]")
        if sortedGames.isEmpty {
            lines.append("(no installed shader packs)")
        } else {
            for g in sortedGames {
                let displayTitle = sanitizeField(g.title.isEmpty ? g.titleID : g.title)
                lines.append("## \(displayTitle) (\(g.titleID)) [profile: \(sanitizeField(g.profile))]")
                for kv in g.pack.rawRows {
                    lines.append("\(kv.key): \(kv.value)")
                }
                if g.hasFallbackTsv {
                    lines.append("fallback_tsv: present (\(g.fallbacks.count) rows)")
                    let sortedRows = g.fallbacks.sorted { a, b in
                        let ra = kindSortRank(a.kind)
                        let rb = kindSortRank(b.kind)
                        if ra != rb { return ra < rb }
                        if a.kind != b.kind { return a.kind < b.kind }
                        if a.count != b.count { return a.count > b.count }
                        return a.reason < b.reason
                    }
                    if !sortedRows.isEmpty {
                        lines.append("kind\tcount\treason\texample_key")
                        for row in sortedRows {
                            lines.append("\(row.kind)\t\(row.count)\t\(row.reason)\t\(row.exampleKey)")
                        }
                    }
                } else {
                    lines.append("fallback_tsv: absent (pack.txt only)")
                }
                lines.append("")
            }
        }

        return lines.joined(separator: "\n") + "\n"
    }

    static func mailSubject(env: EnvironmentInfo, packCount: Int, includesLogs: Bool = false) -> String {
        let model = sanitizeField(env.deviceModel)
        let ver = sanitizeField(env.appVersion)
        let kind = includesLogs ? "Logs" : "AIR Report"
        return "iBuilderNX \(kind) — \(model) (\(ver), \(packCount) packs)"
    }

    static func mailBody(env: EnvironmentInfo, games: [GameAirReport], attachmentName: String = reportFileName, includesLogs: Bool = false) -> String {
        let totals = computeTotals(games)
        let measured = totals.totalAirEmitted + totals.totalAirFallback
        let shareText: String
        if measured > 0 {
            let pct = (Double(totals.totalAirEmitted) * 100.0) / Double(measured)
            shareText = String(format: "%.1f%% (%ld/%ld)", pct, totals.totalAirEmitted, measured)
        } else {
            shareText = "n/a"
        }
        let header = includesLogs
            ? "iBuilderNX diagnostic logs and AIR report attached (\(sanitizeField(attachmentName)))."
            : "iBuilderNX AIR diagnostic report attached (\(sanitizeField(attachmentName)))."
        return """
        \(header)

        App: \(sanitizeField(env.appVersion))
        Device: \(sanitizeField(env.deviceModel)) (\(sanitizeField(env.osVersion)))
        Shader packs: \(totals.packCount)
        AIR (.metallib): \(shareText), fallback (.metal): \(totals.totalAirFallback)

        No personal keys, saves, or local container paths are included.
        """
    }

    private static func kindSortRank(_ kind: String) -> Int {
        switch kind {
        case "core": return 0
        case "side": return 1
        default: return 2
        }
    }

    private static func isValidKind(_ kind: String) -> Bool {
        kind.count <= 32 && kind.unicodeScalars.allSatisfy {
            ($0.value >= 0x61 && $0.value <= 0x7A)
                || ($0.value >= 0x30 && $0.value <= 0x39)
                || $0.value == 0x5F || $0.value == 0x2D
        }
    }

    private static func sanitizeField(_ s: String) -> String {
        let cleaned = s.unicodeScalars.map { scalar -> Character in
            if scalar.value == 0x0A || scalar.value == 0x0D || scalar.value == 0x09 { return " " }
            if scalar.value < 0x20 || scalar.value == 0x7F { return " " }
            return Character(scalar)
        }
        let trimmed = String(cleaned).trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.count <= maxFieldLength { return trimmed }
        return String(trimmed.prefix(maxFieldLength))
    }

    private static func nonEmpty(_ s: String?) -> String? {
        guard let s, !s.isEmpty else { return nil }
        return s
    }
}

/// Which bytes of a log are shared when it is larger than the budget: the head (the boot: profile, mapping, shader loading, the first frames)
/// and the tail (the end of the session). A log flooded by repeated lines (Naruto Storm 4, 2026-12-11: one `[slowframe]` line per frame
/// for ten minutes) otherwise kept only its last 512 KB and the boot was lost. Pure: compiled in `scripts/gate-swift-tests.sh`.
enum LogExcerptLogic {
    struct Plan: Equatable {
        /// Bytes `0..<head` are kept (0 when the whole file fits).
        let head: UInt64
        /// The tail starts at this offset (0 when the whole file fits).
        let tailFrom: UInt64
        var whole: Bool { head == 0 && tailFrom == 0 }
    }

    /// Tokens identifying critical diagnostic lines preserved from the skipped middle of a truncated log.
    static let criticalTokens: [String] = [
        "CRASH", "FATAL", "SIGABRT", "SIGSEGV", "SIGBUS", "Exception", "[RED]"
    ]
    /// Half of them the first ones (where it began), half the last ones: a crash after a flood of `[RED]` lines is kept.
    static let maxCriticalLines = 64
    static let maxCriticalBytes = 16 * 1024
    static let maxCriticalLineBytes = 1024

    /// True when `line` contains any critical diagnostic marker.
    static func isCriticalLine(_ line: String) -> Bool {
        criticalTokens.contains { line.contains($0) }
    }

    /// Streaming scanner for extracting critical diagnostic lines from the skipped middle chunk in O(1) memory.
    struct CriticalLineScanner {
        private static let tokenBytes: [[UInt8]] = criticalTokens.map { Array($0.utf8) }
        private var first: [String] = []
        private var firstBytes = 0
        private var firstFull = false
        private var last: [String] = []
        private var lastBytes = 0
        /// The kept lines, in the log's order (what is missing was between the first and the last ones).
        var lines: [String] { first + last }
        private(set) var omittedCount: Int = 0
        private var pending = Data()
        private var pendingTruncated = false

        mutating func feed(_ chunk: Data) {
            chunk.withUnsafeBytes { raw in
                guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
                let count = raw.count
                var segStart = 0
                var i = 0
                while i < count {
                    if base[i] == 0x0A {
                        if pending.isEmpty && !pendingTruncated {
                            processRawLine(base + segStart, length: i - segStart)
                        } else {
                            appendToPending(base + segStart, length: i - segStart)
                            flushPending()
                        }
                        segStart = i + 1
                    }
                    i += 1
                }
                if segStart < count {
                    appendToPending(base + segStart, length: count - segStart)
                }
            }
        }

        mutating func finish() {
            if !pending.isEmpty || pendingTruncated {
                flushPending()
            }
        }

        private mutating func appendToPending(_ ptr: UnsafePointer<UInt8>, length: Int) {
            guard length > 0 else { return }
            let room = LogExcerptLogic.maxCriticalLineBytes - pending.count
            if room > 0 {
                pending.append(ptr, count: min(room, length))
            }
            if length > room {
                pendingTruncated = true
            }
        }

        private mutating func flushPending() {
            let wasTruncated = pendingTruncated
            let lineData = pending
            pending.removeAll(keepingCapacity: true)
            pendingTruncated = false
            lineData.withUnsafeBytes { raw in
                guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
                processRawLine(base, length: raw.count, alreadyTruncated: wasTruncated)
            }
        }

        private mutating func processRawLine(_ ptr: UnsafePointer<UInt8>, length rawLen: Int, alreadyTruncated: Bool = false) {
            var len = rawLen
            if len > 0, ptr[len - 1] == 0x0D { len -= 1 }
            guard len > 0 else { return }
            let scanLen = min(len, LogExcerptLogic.maxCriticalLineBytes)
            guard Self.containsCriticalToken(ptr, length: scanLen) else { return }
            var line = String(decoding: Data(bytes: ptr, count: scanLen), as: UTF8.self)
            if alreadyTruncated || len > scanLen {
                line += "…"
            }
            let cost = line.utf8.count + 1
            let maxLines = LogExcerptLogic.maxCriticalLines / 2, maxBytes = LogExcerptLogic.maxCriticalBytes / 2
            if !firstFull, first.count < maxLines, firstBytes + cost <= maxBytes {
                first.append(line)
                firstBytes += cost
                return
            }
            firstFull = true
            last.append(line)
            lastBytes += cost
            while last.count > maxLines || lastBytes > maxBytes {
                lastBytes -= last.removeFirst().utf8.count + 1
                omittedCount += 1
            }
        }

        private static func containsCriticalToken(_ ptr: UnsafePointer<UInt8>, length: Int) -> Bool {
            guard length >= 5 else { return false }
            var i = 0
            while i < length {
                let b = ptr[i]
                // First bytes of criticalTokens: 'C'(67), 'E'(69), 'F'(70), 'S'(83), '['(91).
                if b == 67 || b == 69 || b == 70 || b == 83 || b == 91 {
                    for tok in tokenBytes {
                        let tlen = tok.count
                        guard tok[0] == b, i + tlen <= length else { continue }
                        var match = true
                        var j = 1
                        while j < tlen {
                            if ptr[i + j] != tok[j] { match = false; break }
                            j += 1
                        }
                        if match { return true }
                    }
                }
                i += 1
            }
            return false
        }
    }

    /// Scans an in-memory middle chunk and returns preserved critical lines (capped at `maxCriticalLines` / `maxCriticalBytes`).
    static func extractCriticalLines(from data: Data) -> (lines: [String], omitted: Int) {
        var scanner = CriticalLineScanner()
        scanner.feed(data)
        scanner.finish()
        return (scanner.lines, scanner.omittedCount)
    }

    /// Exact byte range skipped by `join(head:tail:size:)` (aligned to line boundaries so lines straddling `head` or `tailFrom` are scanned whole).
    static func skippedRange(head: Data, tail: Data, tailFrom: UInt64, size: UInt64) -> Range<UInt64> {
        let start = head.lastIndex(of: 0x0A).map { UInt64($0 - head.startIndex) + 1 } ?? 0
        let end = min(size, tail.firstIndex(of: 0x0A).map { tailFrom + UInt64($0 - tail.startIndex) + 1 } ?? size)
        return start < end ? start..<end : start..<start
    }

    /// The marker written between the head and the tail.
    static func gapMarker(skipped: UInt64) -> String {
        "\n[iBuilderNX] … \(skipped / 1024) KB of the log skipped here (the head and the tail are kept) …\n"
    }

    /// Marker block holding critical lines preserved from the skipped middle.
    static func criticalBlock(lines: [String], omitted: Int = 0) -> String {
        guard !lines.isEmpty else { return "" }
        let suffix = omitted > 0 ? " (+\(omitted) more omitted between the first and the last ones)" : ""
        var block = "[iBuilderNX] --- \(lines.count) critical line(s) preserved from skipped middle\(suffix) ---\n"
        for line in lines {
            block += line
            block += "\n"
        }
        block += "[iBuilderNX] --- end of preserved critical lines ---\n"
        return block
    }

    /// A file of `size` bytes within `budget`: whole; above it, a quarter of the budget from the head and the rest from the tail.
    static func plan(size: UInt64, budget: UInt64) -> Plan {
        guard size > budget, budget >= 4 else { return Plan(head: 0, tailFrom: 0) }
        let head = budget / 4
        return Plan(head: head, tailFrom: size - (budget - head))
    }

    /// The head cut after its last full line, the tail started after its first (partial) line: no cut multi-byte character or half a secret is shared.
    /// Any `criticalLines` extracted from the skipped middle are placed inside a clear marker block between head and tail.
    static func join(head: Data, tail: Data, size: UInt64, criticalLines: [String] = [], omittedCritical: Int = 0) -> Data {
        var h = head
        if let nl = h.lastIndex(of: 0x0A) { h = h.prefix(through: nl) } else { h = Data() }
        var t = tail
        if let nl = t.firstIndex(of: 0x0A) { t = t.suffix(from: t.index(after: nl)) } else { t = Data() }
        let kept = UInt64(h.count) + UInt64(t.count)
        let skipped = size > kept ? size - kept : 0
        var out = h
        out.append(Data(gapMarker(skipped: skipped).utf8))
        if !criticalLines.isEmpty {
            out.append(Data(criticalBlock(lines: criticalLines, omitted: omittedCritical).utf8))
        }
        out.append(t)
        return out
    }
}
