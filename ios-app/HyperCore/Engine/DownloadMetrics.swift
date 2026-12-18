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

/// Human-readable formatting for active download speed, ETA, and transferred ratio.
enum DownloadMetricsFormatter {
    static func formatSpeed(_ bytesPerSec: Double) -> String {
        guard bytesPerSec > 0 else { return "—" }
        let mbPerSec = bytesPerSec / 1_000_000.0
        if mbPerSec >= 1.0 {
            let f = NumberFormatter()
            f.numberStyle = .decimal
            f.minimumFractionDigits = 1
            f.maximumFractionDigits = 1
            let num = f.string(from: NSNumber(value: mbPerSec)) ?? String(format: "%.1f", mbPerSec)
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
            let f = ByteCountFormatter()
            f.countStyle = .file
            f.allowsNonnumericFormatting = false
            return f.string(fromByteCount: max(0, done))
        }
        let gb: Double = 1_000_000_000
        let mb: Double = 1_000_000
        if Double(total) >= gb {
            let doneGB = Double(max(0, done)) / gb
            let totalGB = Double(total) / gb
            let f = NumberFormatter()
            f.numberStyle = .decimal
            f.minimumFractionDigits = 1
            f.maximumFractionDigits = 1
            let dStr = f.string(from: NSNumber(value: doneGB)) ?? String(format: "%.1f", doneGB)
            let tStr = f.string(from: NSNumber(value: totalGB)) ?? String(format: "%.1f", totalGB)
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
