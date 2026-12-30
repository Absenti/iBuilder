import Foundation

/// The room on the storage for a game's memory files (`hle_svc.c`, `guest_file_thread`): what the engine's stop line said, and whether a launch is
/// short of it.  Pure: in the logic tests.
enum DiskRoomLogic {
    /// `DM_GUEST_FILE_MIN_FREE`'s default: the engine stops the game when the free space, less what the files' dirty pages may still take, falls under it.
    static let engineMinFree: UInt64 = 2 << 30
    /// What iOS shows is said only when it is at least this much over the space really free, in the engine's GB.
    static let clearGap = 2.0

    /// The figures of the stop line, in the GB the engine prints: `free` is `f_bavail`, `shown` adds what the system can purge (nil: less than `clearGap` more).
    struct StopFigures: Equatable {
        let free: Double
        let shown: Double?
    }

    /// The last « stopping the game » line of the guest log (this run's part of it); nil when there is none.
    static func stopFigures(guestLog: String) -> StopFigures? {
        let pattern = #"\[mem\] guest file: ([0-9]+(?:\.[0-9]+)?) GB free on its disk \((-?[0-9]+(?:\.[0-9]+)?) with what the system can purge\).*stopping the game"#
        guard let re = try? NSRegularExpression(pattern: pattern) else { return nil }
        for line in guestLog.split(whereSeparator: \.isNewline).reversed() {
            let s = String(line)
            guard let m = re.firstMatch(in: s, range: NSRange(s.startIndex..., in: s)),
                  let a = Range(m.range(at: 1), in: s), let b = Range(m.range(at: 2), in: s),
                  let free = Double(s[a]), let shown = Double(s[b]) else { continue }
            return StopFigures(free: free, shown: shown - free >= clearGap ? shown : nil)
        }
        return nil
    }

    /// The last « stopping the game » line of `pid`'s run in `guestLogURL` (which may be megabytes long),
    /// scanning backwards in chunks to find the last `==== guest output, pid N` banner without loading the whole file.
    /// Returns nil when the last banner belongs to another process or no banner exists (never attributes another run's figures).
    static func stopFigures(guestLogURL: URL, pid: Int32, chunkBytes: Int = 64 * 1024) -> StopFigures? {
        guard let h = try? FileHandle(forReadingFrom: guestLogURL) else { return nil }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        guard size > 0 else { return nil }

        let marker = Data("==== guest output, pid ".utf8)
        let chunk = max(chunkBytes, marker.count + 32)
        let overlap = marker.count + 32

        var cursor = size
        var bannerOffset: UInt64?
        var bannerPID: Int32?
        while cursor > 0 {
            let readEnd = cursor < size ? min(size, cursor + UInt64(overlap)) : size
            let readStart = cursor > UInt64(chunk) ? cursor - UInt64(chunk) : 0
            try? h.seek(toOffset: readStart)
            guard let data = try? h.read(upToCount: Int(readEnd - readStart)), !data.isEmpty else { break }
            if let r = data.range(of: marker, options: .backwards) {
                let absStart = readStart + UInt64(r.lowerBound)
                let pidText = String(decoding: data[r.upperBound...].prefix(24), as: UTF8.self)
                let digits = pidText.prefix { $0.isNumber }
                bannerOffset = absStart
                bannerPID = Int32(digits)
                break
            }
            if readStart == 0 { break }
            cursor = readStart
        }

        guard let bannerOffset, bannerPID == pid else { return nil }

        let tailStart = max(bannerOffset, size > UInt64(chunk) ? size - UInt64(chunk) : 0)
        try? h.seek(toOffset: tailStart)
        guard let tailData = try? h.readToEnd(), !tailData.isEmpty else { return nil }
        var tail = String(decoding: tailData, as: UTF8.self)
        if tailStart > bannerOffset, let nl = tail.firstIndex(of: "\n") {
            tail = String(tail[tail.index(after: nl)...])
        }
        return stopFigures(guestLog: tail)
    }

    /// A figure of the engine's log (GB = 2^30) in bytes, for the app's size format, which counts as iOS's Settings do.
    static func bytes(engineGB: Double) -> Int64 { Int64((engineGB * 1_073_741_824).rounded()) }

    /// How many bytes to free, or nil (no question).  Only for a game whose memory goes in files (`files`, `pool`: `ibuilder_memory_fit`).  `free`:
    /// `f_bavail`, without what the system can purge.
    ///
    /// The files can take up to about the memory pool, and the engine stops the game with less than `engineMinFree` left: the figure to free is what
    /// is missing from the two, the safe one.  The question is asked only under `engineMinFree` and HALF the pool: the whole pool asked far too often.
    /// Half is a choice, not a guarantee: the most read in a short run's log is 3.3 GB of a 9 GB pool, and a longer session can take more.
    static func shortfall(files: Bool?, pool: UInt64, free: Int64) -> Int64? {
        guard files == true, pool > 0, free >= 0, free < Int64(engineMinFree + pool / 2) else { return nil }
        return Int64(engineMinFree + pool) - free
    }

    /// The window about the stop is shown once.
    static func shouldTell(diskFull: Bool, told: Bool) -> Bool { diskFull && !told }

    /// Single-entry guard for an async pre-play check (`PlayerRoot.start`): a second tap while the check is running
    /// does nothing, and every outcome (refused, cancelled, launched) releases the lock.
    struct PlayStartGate {
        private(set) var active = false

        mutating func begin(canStart: Bool) -> Bool {
            guard !active, canStart else { return false }
            active = true
            return true
        }

        mutating func finish() {
            active = false
        }
    }
}
