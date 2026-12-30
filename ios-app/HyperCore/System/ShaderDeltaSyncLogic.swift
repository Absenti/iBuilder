import Foundation

/// Pure logic for 6a:
/// 1. Differential shader CAS synchronization over the NAS (`cas-<chain>.pack` / `.idx`), sending only new digests.
/// 2. Multi-device `pso_user.tsv` merging (e.g. iPad -> NAS -> iPhone) that feeds `BootRefill` and `prepare.rs`.
/// 3. Device-local AIR (`.metallib` vs `.metal`) status parsed from `pack.txt` — never presenting Mac numbers as iPhone numbers.
enum ShaderDeltaSyncLogic {
    static let maxDigestCount = 250_000
    static let maxPsoBytes = 16 * 1024 * 1024
    static let maxPsoRows = 200_000
    static let maxRecordPayloadBytes: UInt64 = 65 * 1024 * 1024
    static let streamChunkSize = 256 * 1024
    /// The largest delta file a device fetches: what is larger is sent in several (`exportCasDelta`'s `maxBytes`).
    static let maxDeltaBytes: Int64 = 512 * 1024 * 1024
    static let packMagic = Data("DMSBCASP".utf8)
    static let idxMagic = Data("DMSBIDX2".utf8)
    static let packVersion: UInt32 = 1
    static let packVersionRaw: UInt32 = 2

    /// Matches `packcas.rs`: version 1 (compressed) and version 2 (raw, left by paused/failed builds without `shader_cache_keep`).
    static func isSupportedPackVersion(_ ver: UInt32) -> Bool {
        ver == packVersion || ver == packVersionRaw
    }

    // MARK: - 1. CAS Index & Delta Framing

    /// One user of the CAS translation cache (`shadercache/cas-<chain>.pack` / `.idx`) at a time: the NAS delta export (`pushCasDelta`, detached,
    /// it outlives its build), the delta import (`pullCasDelta`, before a build) and stage 3 (the chain run, `ChainRunner`), which compacts and
    /// appends.  First come, first served; a holder never asks again before it releases, so it cannot deadlock.
    actor CasAccess {
        static let shared = CasAccess()
        private var held = false
        private var waiters: [CheckedContinuation<Void, Never>] = []

        func acquire() async {
            if !held { held = true; return }
            await withCheckedContinuation { waiters.append($0) }
        }

        /// Hands the cache to the next waiter (it stays held), or frees it.
        func release() {
            if waiters.isEmpty { held = false } else { waiters.removeFirst().resume() }
        }
    }

    struct IndexEntry: Equatable {
        var digest: String
        var offset: UInt64
        var totalLen: UInt64
        var lastTouch: UInt64
    }

    static func isValidDigest(_ s: String) -> Bool {
        !s.isEmpty && s.utf8.count <= 128 && s.utf8.allSatisfy {
            ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) || ($0 >= 97 && $0 <= 102) || $0 == 95 || $0 == 45
        }
    }

    /// Parses a newline-separated digest manifest (`digests.txt`).
    static func parseDigestManifest(_ text: String) -> Set<String> {
        var out: Set<String> = []
        for raw in text.split(separator: "\n") {
            let d = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if d.isEmpty || d.hasPrefix("#") { continue }
            guard isValidDigest(d) else { continue }
            out.insert(d)
            if out.count >= maxDigestCount { break }
        }
        return out
    }

    static func formatDigestManifest(_ digests: Set<String>) -> String {
        digests.sorted().joined(separator: "\n") + (digests.isEmpty ? "" : "\n")
    }

    /// Digests present locally that the remote NAS does not have yet.
    static func missingOnRemote(local: Set<String>, remote: Set<String>) -> Set<String> {
        local.subtracting(remote)
    }

    /// Remote NAS folder components for CAS differential sync (`ShaderPacks/cas/<chain>`).
    static func casRemoteDirComponents(chain: String) -> [String]? {
        guard ShaderPackNames.isChainName(chain) else { return nil }
        return [ShaderPackSyncLogic.rootFolder, "cas", chain]
    }

    /// Remote NAS folder components for per-game `pso_user.tsv` sync (`ShaderPacks/pso/<TitleID>`).
    static func psoRemoteDirComponents(titleID: String) -> [String]? {
        let tid = titleID.uppercased()
        guard ShaderPackNames.isTitleID(tid) else { return nil }
        return [ShaderPackSyncLogic.rootFolder, "pso", tid]
    }

    /// Parses a `DMSBIDX2` append-only index log into live entries (latest record per digest wins).
    static func parseIndexLog(_ data: Data) -> [String: IndexEntry]? {
        parseIndexLogPrefix(data)?.entries
    }

    /// `parseIndexLog`, and the length of its readable part: a record torn by an interrupted write (or damaged) ends the log for every reader, so
    /// anything appended after it would never be seen; `importCasDelta` cuts the file there before it appends.  `validLength == data.count` when
    /// nothing is torn (also when the digest cap stops the parse: those records are readable).
    static func parseIndexLogPrefix(_ data: Data) -> (entries: [String: IndexEntry], validLength: Int)? {
        guard data.count >= 8, data.prefix(8) == idxMagic else { return nil }
        let base = data.startIndex
        var pos = 8
        var entries: [String: IndexEntry] = [:]
        while pos < data.count {
            let recordStart = pos
            guard pos + 2 <= data.count else { return (entries, recordStart) }
            let dlen = Int(readU16LE(data, at: base + pos))
            pos += 2
            guard dlen > 0, dlen <= 1024, pos + dlen + 24 <= data.count else { return (entries, recordStart) }
            guard let digest = String(data: data[(base + pos)..<(base + pos + dlen)], encoding: .utf8),
                  isValidDigest(digest) else { return (entries, recordStart) }
            pos += dlen
            let offset = readU64LE(data, at: base + pos)
            let totalLen = readU64LE(data, at: base + pos + 8)
            let lastTouch = readU64LE(data, at: base + pos + 16)
            pos += 24
            entries[digest] = IndexEntry(digest: digest, offset: offset, totalLen: totalLen, lastTouch: lastTouch)
            if entries.count > maxDigestCount { break }
        }
        return (entries, data.count)
    }

    /// Encodes one `DMSBIDX2` index record.
    static func encodeIndexRecord(_ e: IndexEntry) -> Data {
        let db = Data(e.digest.utf8)
        var out = Data(capacity: 2 + db.count + 24)
        appendU16LE(&out, UInt16(db.count))
        out.append(db)
        appendU64LE(&out, e.offset)
        appendU64LE(&out, e.totalLen)
        appendU64LE(&out, e.lastTouch)
        return out
    }

    /// Key identifying an already-applied NAS CAS delta file (`<name>\t<size>`).
    static func deltaSignature(name: String, size: Int64) -> String {
        "\(name)\t\(size)"
    }

    static func parseAppliedDeltas(_ text: String) -> Set<String> {
        var out: Set<String> = []
        for raw in text.split(separator: "\n") {
            let line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if line.isEmpty || line.hasPrefix("#") { continue }
            out.insert(line)
            if out.count >= 10_000 { break }
        }
        return out
    }

    static func formatAppliedDeltas(_ entries: Set<String>) -> String {
        let sorted = entries.sorted()
        return sorted.isEmpty ? "" : (sorted.joined(separator: "\n") + "\n")
    }

    /// Streams `DMSBCASP` headers directly from `packURL` to rebuild an index without loading payloads into RAM.
    static func scanPackRecords(packURL: URL, nowUnix: UInt64 = UInt64(Date().timeIntervalSince1970)) -> [String: IndexEntry] {
        guard let fh = try? FileHandle(forReadingFrom: packURL) else { return [:] }
        defer { try? fh.close() }
        let fileSize = (try? fh.seekToEnd()) ?? 0
        var pos: UInt64 = 0
        var entries: [String: IndexEntry] = [:]
        while pos < fileSize && entries.count < maxDigestCount {
            guard fileSize - pos >= 22 else { break }
            do { try fh.seek(toOffset: pos) } catch { break }
            guard let hdr = try? fh.read(upToCount: 14), hdr.count == 14,
                  hdr.prefix(8) == packMagic,
                  isSupportedPackVersion(readU32LE(hdr, at: 8)) else { break }
            let dlen = Int(readU16LE(hdr, at: 12))
            guard dlen > 0, dlen <= 1024, fileSize - pos >= UInt64(14 + dlen + 8) else { break }
            guard let meta = try? fh.read(upToCount: dlen + 8), meta.count == dlen + 8 else { break }
            guard let digest = String(data: meta[0..<dlen], encoding: .utf8),
                  isValidDigest(digest) else { break }
            let clen = readU64LE(meta, at: dlen)
            guard clen <= maxRecordPayloadBytes else { break }
            let headerBytes = UInt64(14 + dlen + 8)
            let (total, overflow) = headerBytes.addingReportingOverflow(clen)
            guard !overflow, total <= fileSize - pos else { break }
            entries[digest] = IndexEntry(digest: digest, offset: pos, totalLen: total, lastTouch: nowUnix)
            pos += total
        }
        return entries
    }

    private static func copyStreamBytes(from src: FileHandle, offset: UInt64, length: UInt64, to dst: FileHandle) throws {
        try src.seek(toOffset: offset)
        var remaining = length
        while remaining > 0 {
            let chunk = Int(min(UInt64(streamChunkSize), remaining))
            guard let buf = try src.read(upToCount: chunk), !buf.isEmpty else {
                throw NSError(domain: "ShaderDeltaSync", code: 7, userInfo: [NSLocalizedDescriptionKey: "lecture flux CAS tronquée"])
            }
            try dst.write(contentsOf: buf)
            remaining -= UInt64(buf.count)
        }
    }

    /// Streams only `DMSBCASP` records whose digest is NOT in `excludeDigests` from `packURL` / `idxURL`
    /// into `deltaOutURL` using constant memory (never loads the pack or delta into RAM).
    /// The delta stops before `maxBytes` (`more`: records are left for another one, made with this one's digests excluded too).
    /// Returns `(exportedCount, skippedCount, bytes, digests, more)`: `digests` are the records really written into the delta (an index entry whose
    /// record is out of bounds or unreadable is left out, so it is not announced as sent).
    static func exportCasDelta(
        packURL: URL,
        idxURL: URL,
        excludeDigests: Set<String>,
        deltaOutURL: URL,
        maxBytes: Int64 = maxDeltaBytes
    ) throws -> (exported: Int, skipped: Int, bytes: Int64, digests: Set<String>, more: Bool) {
        let idxData = try Data(contentsOf: idxURL)
        guard let entries = parseIndexLog(idxData) else {
            throw NSError(domain: "ShaderDeltaSync", code: 1, userInfo: [NSLocalizedDescriptionKey: "index CAS illisible"])
        }
        let fh = try FileHandle(forReadingFrom: packURL)
        defer { try? fh.close() }
        let fileSize = (try? fh.seekToEnd()) ?? 0

        let fm = FileManager.default
        let parent = deltaOutURL.deletingLastPathComponent()
        try fm.createDirectory(at: parent, withIntermediateDirectories: true)
        let tmpURL = parent.appendingPathComponent(".\(deltaOutURL.lastPathComponent).tmp-\(UUID().uuidString)")
        var keepTmp = false
        defer {
            if !keepTmp { try? fm.removeItem(at: tmpURL) }
        }
        guard fm.createFile(atPath: tmpURL.path, contents: nil) else {
            throw NSError(domain: "ShaderDeltaSync", code: 8, userInfo: [NSLocalizedDescriptionKey: "création du delta CAS impossible"])
        }
        let outFH = try FileHandle(forWritingTo: tmpURL)
        var outClosed = false
        defer { if !outClosed { try? outFH.close() } }

        let sorted = entries.values.sorted { $0.digest < $1.digest }
        var exported = 0
        var skipped = 0
        var totalBytes: Int64 = 0
        var written: Set<String> = []
        var more = false
        for e in sorted {
            if excludeDigests.contains(e.digest) {
                skipped += 1
                continue
            }
            guard e.totalLen >= 22,
                  e.totalLen <= UInt64(14 + 1024 + 8) + maxRecordPayloadBytes,
                  e.offset <= fileSize,
                  e.totalLen <= fileSize - e.offset else { continue }
            try fh.seek(toOffset: e.offset)
            guard let magic = try fh.read(upToCount: 8), magic == packMagic else { continue }
            guard Int64(e.totalLen) <= maxBytes else { continue }
            if totalBytes + Int64(e.totalLen) > maxBytes || exported >= maxDigestCount {
                more = true
                break
            }
            try copyStreamBytes(from: fh, offset: e.offset, length: e.totalLen, to: outFH)
            exported += 1
            totalBytes += Int64(e.totalLen)
            written.insert(e.digest)
        }
        if exported > 0 {
            try outFH.synchronize()
            try outFH.close()
            outClosed = true
            if fm.fileExists(atPath: deltaOutURL.path) {
                _ = try fm.replaceItemAt(deltaOutURL, withItemAt: tmpURL)
            } else {
                try fm.moveItem(at: tmpURL, to: deltaOutURL)
            }
            keepTmp = true
        }
        return (exported, skipped, totalBytes, exported > 0 ? written : [], more)
    }

    /// Streams and validates every `DMSBCASP` record in `deltaURL` (constant memory, overflow-safe)
    /// and appends only missing digests to `packURL` + `idxURL`. If `packURL` already has data but
    /// `idxURL` is missing or unreadable, existing records are scanned first so nothing is hidden.
    static func importCasDelta(
        deltaURL: URL,
        packURL: URL,
        idxURL: URL,
        nowUnix: UInt64 = UInt64(Date().timeIntervalSince1970)
    ) throws -> (imported: Int, skippedExisting: Int, bytes: Int64) {
        let deltaFH = try FileHandle(forReadingFrom: deltaURL)
        defer { try? deltaFH.close() }
        let deltaSize = try deltaFH.seekToEnd()

        // Pass 1: validate every record header and payload bounds without loading payloads into RAM.
        var parsed: [(digest: String, offset: UInt64, totalLen: UInt64)] = []
        var pos: UInt64 = 0
        while pos < deltaSize {
            guard deltaSize - pos >= 14 else {
                throw NSError(domain: "ShaderDeltaSync", code: 2, userInfo: [NSLocalizedDescriptionKey: "en-tête delta CAS invalide"])
            }
            try deltaFH.seek(toOffset: pos)
            guard let hdr = try deltaFH.read(upToCount: 14), hdr.count == 14, hdr.prefix(8) == packMagic else {
                throw NSError(domain: "ShaderDeltaSync", code: 2, userInfo: [NSLocalizedDescriptionKey: "en-tête delta CAS invalide"])
            }
            let ver = readU32LE(hdr, at: 8)
            guard isSupportedPackVersion(ver) else {
                throw NSError(domain: "ShaderDeltaSync", code: 3, userInfo: [NSLocalizedDescriptionKey: "version delta CAS non gérée"])
            }
            let dlen = Int(readU16LE(hdr, at: 12))
            guard dlen > 0, dlen <= 1024, deltaSize - pos >= UInt64(14 + dlen + 8) else {
                throw NSError(domain: "ShaderDeltaSync", code: 4, userInfo: [NSLocalizedDescriptionKey: "digest delta CAS tronqué"])
            }
            guard let meta = try deltaFH.read(upToCount: dlen + 8), meta.count == dlen + 8,
                  let digest = String(data: meta[0..<dlen], encoding: .utf8),
                  isValidDigest(digest) else {
                throw NSError(domain: "ShaderDeltaSync", code: 5, userInfo: [NSLocalizedDescriptionKey: "digest delta CAS invalide"])
            }
            let clen = readU64LE(meta, at: dlen)
            // Bound `clen` BEFORE adding or converting to Int to avoid integer overflow on damaged NAS data.
            guard clen <= maxRecordPayloadBytes else {
                throw NSError(domain: "ShaderDeltaSync", code: 6, userInfo: [NSLocalizedDescriptionKey: "charge delta CAS hors limites"])
            }
            let headerBytes = UInt64(14 + dlen + 8)
            let (total, overflow) = headerBytes.addingReportingOverflow(clen)
            guard !overflow, total <= deltaSize - pos else {
                throw NSError(domain: "ShaderDeltaSync", code: 6, userInfo: [NSLocalizedDescriptionKey: "charge delta CAS tronquée"])
            }
            parsed.append((digest, pos, total))
            pos += total
            if parsed.count > maxDigestCount {
                throw NSError(domain: "ShaderDeltaSync", code: 9, userInfo: [NSLocalizedDescriptionKey: "trop d'entrées dans le delta CAS"])
            }
        }

        let fm = FileManager.default
        try fm.createDirectory(at: packURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        if !fm.fileExists(atPath: packURL.path) {
            try Data().write(to: packURL)
        }
        let packSize = (try? fm.attributesOfItem(atPath: packURL.path)[.size] as? NSNumber)?.uint64Value ?? 0

        var existing: [String: IndexEntry] = [:]
        var idxValid = false
        if let idxData = try? Data(contentsOf: idxURL), let parsedIdx = parseIndexLogPrefix(idxData) {
            existing = parsedIdx.entries
            idxValid = true
            if parsedIdx.validLength < idxData.count {
                // a torn last record: the records appended below would sit behind it, invisible to every reader
                let cut = try FileHandle(forUpdating: idxURL)
                try cut.truncate(atOffset: UInt64(parsedIdx.validLength))
                try cut.close()
            }
        }
        // Recover pre-existing pack records if `.idx` was absent/corrupt on a non-empty pack.
        if !idxValid && packSize > 0 {
            existing = scanPackRecords(packURL: packURL, nowUnix: nowUnix)
        }
        if !fm.fileExists(atPath: idxURL.path) || !idxValid {
            var header = Data(idxMagic)
            for e in existing.values.sorted(by: { $0.offset < $1.offset }) {
                header.append(encodeIndexRecord(e))
            }
            try header.write(to: idxURL, options: .atomic)
        }

        let packFH = try FileHandle(forUpdating: packURL)
        defer { try? packFH.close() }
        var endOffset = try packFH.seekToEnd()

        let idxFH = try FileHandle(forUpdating: idxURL)
        defer { try? idxFH.close() }
        _ = try idxFH.seekToEnd()

        var imported = 0
        var skipped = 0
        var bytes: Int64 = 0
        for item in parsed {
            if existing[item.digest] != nil {
                skipped += 1
                continue
            }
            try copyStreamBytes(from: deltaFH, offset: item.offset, length: item.totalLen, to: packFH)
            let entry = IndexEntry(digest: item.digest, offset: endOffset, totalLen: item.totalLen, lastTouch: nowUnix)
            try idxFH.write(contentsOf: encodeIndexRecord(entry))
            endOffset += item.totalLen
            existing[item.digest] = entry
            imported += 1
            bytes += Int64(item.totalLen)
        }
        return (imported, skipped, bytes)
    }

    // MARK: - 2. Multi-device pso_user.tsv merge

    struct PsoMergeResult: Equatable {
        var mergedText: String
        var localRows: Int
        var remoteRows: Int
        var addedFromRemote: Int
        var totalRows: Int
        var changedLocal: Bool
        var remoteMissingLocalRows: Bool
    }

    /// Merges local and remote `pso_user.tsv` files while preserving local priority order first,
    /// appending any new pipeline rows discovered on another device (e.g. iPad -> iPhone) so
    /// `BootRefill` and `prepare.rs` warm them automatically.
    static func mergePsoUser(localText: String, remoteText: String) -> PsoMergeResult {
        func cleanRows(_ text: String) -> (headers: [String], rows: [String]) {
            var headers: [String] = []
            var rows: [String] = []
            var seen: Set<String> = []
            for rawLine in text.split(separator: "\n", omittingEmptySubsequences: false) {
                let line = rawLine.trimmingCharacters(in: CharacterSet(charactersIn: "\r"))
                let trimmed = line.trimmingCharacters(in: .whitespaces)
                if trimmed.isEmpty { continue }
                if trimmed.hasPrefix("#") {
                    if !headers.contains(trimmed) { headers.append(trimmed) }
                    continue
                }
                // Reject lines containing control characters other than TAB.
                if line.unicodeScalars.contains(where: { $0.value < 0x20 && $0.value != 0x09 }) { continue }
                if seen.insert(line).inserted {
                    rows.append(line)
                    if rows.count >= maxPsoRows { break }
                }
            }
            return (headers, rows)
        }

        let loc = cleanRows(localText)
        let rem = cleanRows(remoteText)

        var mergedHeaders = loc.headers
        for h in rem.headers where !mergedHeaders.contains(h) {
            mergedHeaders.append(h)
        }
        var mergedRows = loc.rows
        var seen = Set(loc.rows)
        var addedFromRemote = 0
        for r in rem.rows {
            if mergedRows.count >= maxPsoRows { break }
            if seen.insert(r).inserted {
                mergedRows.append(r)
                addedFromRemote += 1
            }
        }
        let remoteSet = Set(rem.rows)
        let remoteMissingLocal = loc.rows.contains { !remoteSet.contains($0) }

        var lines: [String] = []
        lines.append(contentsOf: mergedHeaders)
        lines.append(contentsOf: mergedRows)
        let mergedText = lines.isEmpty ? "" : (lines.joined(separator: "\n") + "\n")
        return PsoMergeResult(
            mergedText: mergedText,
            localRows: loc.rows.count,
            remoteRows: rem.rows.count,
            addedFromRemote: addedFromRemote,
            totalRows: mergedRows.count,
            changedLocal: addedFromRemote > 0,
            remoteMissingLocalRows: remoteMissingLocal
        )
    }

    // MARK: - 3. Device-local AIR status (from pack.txt)

    struct AirPackStats: Equatable {
        enum State: Equatable {
            case noPack
            case mslOnly(totalShaders: Int)
            case airEnabledNoBreakdown(totalShaders: Int, compilerFP: String?)
            case airMeasured(metallib: Int, metalFallback: Int, compilerFP: String?, topFallbackReasons: String?)
        }

        var state: State

        var metallibSharePercent: Double? {
            guard case .airMeasured(let m, let f, _, _) = state else { return nil }
            let total = m + f
            guard total > 0 else { return nil }
            return (Double(m) / Double(total)) * 100.0
        }
    }

    /// Parses this device's installed `pack.txt` for AIR `.metallib` vs `.metal` statistics.
    /// Never synthesizes or displays Mac benchmark percentages.
    static func parseAirStats(packTxt: String?) -> AirPackStats {
        guard let packTxt, !packTxt.isEmpty else {
            return AirPackStats(state: .noPack)
        }
        let rows = ShaderPackSyncLogic.packRows(packTxt)
        let total = rows["shaders"].flatMap(Int.init) ?? 0
        let airOn = rows["air_emit"].map { ["1", "on", "yes", "true"].contains($0.lowercased()) } ?? false
        let fp = rows["air_emit_fp"]
        if !airOn {
            return AirPackStats(state: .mslOnly(totalShaders: total))
        }
        if let emitted = rows["air_emitted"].flatMap(Int.init),
           let fallback = rows["air_fallback"].flatMap(Int.init),
           emitted >= 0, fallback >= 0 {
            return AirPackStats(state: .airMeasured(
                metallib: emitted,
                metalFallback: fallback,
                compilerFP: fp,
                topFallbackReasons: rows["air_fallback_top"]
            ))
        }
        return AirPackStats(state: .airEnabledNoBreakdown(totalShaders: total, compilerFP: fp))
    }

    // MARK: - Little-endian helpers

    private static func readU16LE(_ data: Data, at i: Int) -> UInt16 {
        UInt16(data[i]) | (UInt16(data[i + 1]) << 8)
    }

    private static func readU32LE(_ data: Data, at i: Int) -> UInt32 {
        UInt32(data[i])
            | (UInt32(data[i + 1]) << 8)
            | (UInt32(data[i + 2]) << 16)
            | (UInt32(data[i + 3]) << 24)
    }

    private static func readU64LE(_ data: Data, at i: Int) -> UInt64 {
        var v: UInt64 = 0
        for b in 0..<8 {
            v |= UInt64(data[i + b]) << (UInt64(b) * 8)
        }
        return v
    }

    private static func appendU16LE(_ out: inout Data, _ v: UInt16) {
        out.append(UInt8(v & 0xFF))
        out.append(UInt8((v >> 8) & 0xFF))
    }

    private static func appendU64LE(_ out: inout Data, _ v: UInt64) {
        for b in 0..<8 {
            out.append(UInt8((v >> (UInt64(b) * 8)) & 0xFF))
        }
    }
}
