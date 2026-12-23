import Foundation

/// Computes smooth rolling download speed (bytes/sec) and ETA (seconds) over a sliding time window,
/// without spiking when resuming an existing `.part` file.
struct DownloadSpeedTracker {
    private struct Sample {
        let time: TimeInterval
        let bytes: Int64
    }

    let windowSeconds: TimeInterval
    private var samples: [Sample] = []
    private var smoothedRate: Double = 0

    init(windowSeconds: TimeInterval = 4.0) {
        self.windowSeconds = max(1.0, windowSeconds)
    }

    mutating func record(bytes: Int64, total: Int64, at now: TimeInterval) -> (speedBytesPerSec: Double, etaSeconds: Double?) {
        // nothing is known while a transfer connects: counted as a sample, that 0 made all a resumed upload had already sent look sent at once
        guard bytes > 0 || total > 0 else { return (0, nil) }
        if let last = samples.last, bytes < last.bytes {
            samples.removeAll(keepingCapacity: true)
            smoothedRate = 0
        }

        samples.append(Sample(time: now, bytes: bytes))

        // Trim samples older than the sliding window while keeping at least the oldest anchor sample
        // if there are >= 2 samples.
        let cutoff = now - windowSeconds
        while samples.count > 2, samples[1].time <= cutoff {
            samples.removeFirst()
        }

        guard let anchor = samples.first else {
            return (0, nil)
        }
        let dt = now - anchor.time
        let dBytes = bytes - anchor.bytes
        if dBytes == 0 && dt >= windowSeconds {
            smoothedRate = smoothedRate < 1024 ? 0 : smoothedRate * 0.5
            return (smoothedRate, eta(bytes: bytes, total: total, speed: smoothedRate))
        }
        guard dt >= 0.25, dBytes > 0 else {
            return (smoothedRate, eta(bytes: bytes, total: total, speed: smoothedRate))
        }

        let instant = Double(dBytes) / dt
        smoothedRate = smoothedRate > 0 ? (0.35 * instant + 0.65 * smoothedRate) : instant
        return (smoothedRate, eta(bytes: bytes, total: total, speed: smoothedRate))
    }

    private func eta(bytes: Int64, total: Int64, speed: Double) -> Double? {
        guard total > 0, speed > 0 else { return nil }
        if bytes >= total { return 0 }
        return Double(total - bytes) / speed
    }
}

/// What one NAS download did, for the journal: the numbers that tell a slow server or line from a slow iPhone (a download that ran 10 times slower until it was paused and
/// resumed, 2026-12-21, had left nothing to judge by).
struct DownloadReport {
    private(set) var values: [String: Int64] = [:]

    init(parsing text: String) {
        for pair in text.split(separator: " ") {
            let kv = pair.split(separator: "=", maxSplits: 1)
            if kv.count == 2, let v = Int64(kv[1]) { values[String(kv[0])] = v }
        }
    }

    /// One line; `beside`: what else used the line when it started or ended.
    func line(beside: String) -> String? {
        guard let bytes = values["bytes"], bytes > 0 else { return nil }
        func v(_ k: String) -> Int64 { values[k] ?? 0 }
        let ms = max(1, v("wait_ms") + v("write_ms"))
        let rate = Double(bytes) / Double(ms) / 1000
        let kb = { (n: Int64) in "\((n + 512) / 1024)" }
        return String(format: "%.1f Mo/s", rate)
            + " (\(bytes / 1_000_000) Mo en \(ms / 1000) s à partir de \(v("from") / 1_000_000) Mo ; connexion \(v("connect_ms")) ms, attente du serveur \(v("wait_ms") / 1000) s, écriture \(v("write_ms") / 1000) s"
            + " ; réponses du serveur : \(v("replies")), la première de \(kb(v("first"))) Kio, de \(kb(v("min"))) à \(kb(v("max"))) Kio, relancées \(v("reprobes")) fois ; \(beside))"
    }
}

/// Human-readable formatting for active download speed, ETA, and transferred ratio.
enum DownloadMetricsFormatter {
    private static let formatterLock = NSLock()
    private static let oneDecimalFormatter: NumberFormatter = {
        let f = NumberFormatter()
        f.numberStyle = .decimal
        f.minimumFractionDigits = 1
        f.maximumFractionDigits = 1
        return f
    }()
    private nonisolated(unsafe) static let byteCountFormatter: ByteCountFormatter = {
        let f = ByteCountFormatter()
        f.countStyle = .file
        f.allowsNonnumericFormatting = false
        return f
    }()

    private static func formatOneDecimal(_ value: Double) -> String {
        formatterLock.lock()
        defer { formatterLock.unlock() }
        return oneDecimalFormatter.string(from: NSNumber(value: value)) ?? String(format: "%.1f", value)
    }

    static func formatSpeed(_ bytesPerSec: Double) -> String {
        guard bytesPerSec > 0 else { return "—" }
        let mbPerSec = bytesPerSec / 1_000_000.0
        if mbPerSec >= 1.0 {
            let num = formatOneDecimal(mbPerSec)
            return String(localized: "\(num) Mo/s")
        }
        let kbPerSec = max(1, Int((bytesPerSec / 1_000.0).rounded()))
        return String(localized: "\(kbPerSec) Ko/s")
    }

    static func formatETA(_ seconds: Double?) -> String {
        guard let seconds, seconds.isFinite, seconds > 0, seconds <= 7 * 86400 else {
            return "—"
        }
        let totalSecs = Int(seconds.rounded(.up))
        if totalSecs < 60 {
            return String(localized: "\(totalSecs) s rest.")
        }
        let mins = totalSecs / 60
        let secs = totalSecs % 60
        if mins < 60 {
            return secs > 0
                ? String(localized: "\(mins) min \(secs) rest.")
                : String(localized: "\(mins) min rest.")
        }
        let hours = mins / 60
        let remMins = mins % 60
        let paddedMins = String(format: "%02ld", remMins)
        return String(localized: "\(hours) h \(paddedMins) rest.")
    }

    static func formatTransferred(done: Int64, total: Int64) -> String {
        guard total > 0 else {
            formatterLock.lock()
            defer { formatterLock.unlock() }
            return byteCountFormatter.string(fromByteCount: max(0, done))
        }
        let gb: Double = 1_000_000_000
        let mb: Double = 1_000_000
        if Double(total) >= gb {
            let doneGB = Double(max(0, done)) / gb
            let totalGB = Double(total) / gb
            let dStr = formatOneDecimal(doneGB)
            let tStr = formatOneDecimal(totalGB)
            return String(localized: "\(dStr) / \(tStr) Go")
        }
        let doneMB = Int((Double(max(0, done)) / mb).rounded())
        let totalMB = max(1, Int((Double(total) / mb).rounded()))
        return String(localized: "\(doneMB) / \(totalMB) Mo")
    }
}

/// The title of the system transfer progress (`BackgroundTransfer`, iOS 26's live progress): pure, in the logic tests.
enum TransferTitle {
    /// One download: its game's name; one upload: its own title; several: how many, by kind. A download whose name is not known (a folder import)
    /// reads as a generic transfer.
    static func make(downloadNames: [String?], uploadTitles: [String]) -> String {
        switch (downloadNames.count, uploadTitles.count) {
        case (0, 0): return String(localized: "Transferts en cours")
        case (1, 0):
            if let n = downloadNames[0]?.trimmingCharacters(in: .whitespacesAndNewlines), !n.isEmpty { return n }
            return String(localized: "Transfert en cours")
        case (0, 1): return uploadTitles[0]
        case (let d, 0): return String(localized: "\(d) téléchargements")
        case (0, let u): return String(localized: "\(u) envois")
        case (let d, let u): return String(localized: "Transferts en cours (\(d + u))")
        }
    }
}

/// The arithmetic of the system transfer progress (`BackgroundTransfer`): pure, so the logic tests check it.
enum TransferProgressMath {
    /// Sums the transfers: a transfer whose size is unknown yet (`total` 0) or was under-announced counts its bytes done as its size, so the
    /// fraction stays in `0...1` and is never NaN.
    static func aggregate(_ items: [(done: Int64, total: Int64)]) -> (done: Int64, total: Int64, fraction: Double) {
        let done = items.reduce(Int64(0)) { $0 + max(0, $1.done) }
        let total = items.reduce(Int64(0)) { $0 + max(max(0, $1.done), $1.total) }
        let fraction = total > 0 ? max(0, min(1, Double(done) / Double(total))) : 0
        return (done, total, fraction)
    }

    /// The next completed-unit count of a progress of `units` units: it follows the fraction, never goes back, and creeps by one unit while
    /// the fraction stalls (the system UI shows the transfer alive) without reaching `units` before the end.
    static func nextUnits(fraction: Double, last: Int64, units: Int64) -> Int64 {
        let clamped = fraction.isFinite ? max(0, min(1, fraction)) : 0
        var target = Int64((clamped * Double(units)).rounded())
        if target <= last {
            target = last >= units ? units : min(units - 1, last + 1)
        }
        return target
    }
}

/// Pure scheduling rules for parallel companion (update / DLC) downloads and pause/resume behavior (`SourceStore`).
enum CompanionDownloadScheduler {
    /// Maximum concurrent downloads auto-started from the companion queue (base + updates/DLCs).
    static let maxParallelDownloads = 4

    struct QueueEntry: Equatable {
        let id: String
        let baseId: String
    }

    /// Selects the next queued companion indices to start immediately, up to `maxParallel`, skipping entries whose `baseId` is currently paused.
    static func nextIndicesToStart(
        queue: [QueueEntry],
        activeCount: Int,
        pausedBaseIds: Set<String>,
        maxParallel: Int = maxParallelDownloads
    ) -> [Int] {
        let slots = max(0, maxParallel - max(0, activeCount))
        guard slots > 0 else { return [] }
        var picked: [Int] = []
        picked.reserveCapacity(slots)
        for (idx, entry) in queue.enumerated() {
            if pausedBaseIds.contains(entry.baseId) { continue }
            picked.append(idx)
            if picked.count >= slots { break }
        }
        return picked
    }

    /// A paused or queued download as it was saved, with what is still true of it at launch.
    struct SavedEntry: Equatable {
        let id: String
        let baseId: String
        /// what it had received when it was saved
        var done: Int64 = 0
        var hasSource = true
        var hasPart = false
        var onDevice = false
    }

    /// The saved pauses and queue at launch, where nothing starts by itself: the pauses to keep, the companions that go on waiting behind a paused game, and the ones
    /// whose game is not paused (it ended, or ran when the app was killed): paused too, as when the transfers are stopped out of sight, else the next drain starts them.
    static func atLaunch(paused: [SavedEntry], queued: [SavedEntry]) -> (paused: [String], waiting: [String], parked: [String]) {
        // a pause with bytes needs its `.part` (the storage sweep may have removed an old one); one that had received nothing never had a part
        let kept = paused.filter { $0.hasSource && ($0.hasPart || ($0.done == 0 && !$0.onDevice)) }.map(\.id)
        let held = Set(kept)
        let left = queued.filter { $0.hasSource && !$0.onDevice && !held.contains($0.id) }
        return (kept, left.filter { held.contains($0.baseId) }.map(\.id), left.filter { !held.contains($0.baseId) }.map(\.id))
    }

    /// Cancelling a base game drops its queued companions; cancelling one companion leaves the rest of the queue running.
    static func shouldDropQueuedCompanionsOnCancel(isBase: Bool) -> Bool {
        isBase
    }

    /// Appends a failed companion id to the retry list without duplicating existing entries, preserving order.
    static func appendFailedRetryId(_ id: String, to existing: [String]) -> [String] {
        existing.contains(id) ? existing : existing + [id]
    }
}
