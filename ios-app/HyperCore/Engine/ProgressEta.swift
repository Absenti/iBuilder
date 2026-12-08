import Foundation

/// The time left of a long activity (build, shader preparation, transfers), estimated from how fast its fraction advanced over the
/// last minute: what the progress notification says after the percentage (« ~4 min »).  Pure (no UIKit), in the Swift gate.
///
/// * The rate is measured over a sliding window (`window` seconds), so a slow stage followed by a fast one converges in about a minute.
/// * No estimate before `minSpan` seconds of samples and `minProgress` of advance: an early guess is noise, said as nothing.
/// * A fraction going back by more than `resetDrop` is a new run (or a stage restarted from 0): the samples start over.
/// * An estimate past `maxSeconds` is not one (a stalled stage): nothing is said.
struct ProgressEta: Equatable {
    var window: Double = 60
    var minSpan: Double = 10
    var minProgress: Double = 0.01
    var resetDrop: Double = 0.02
    var maxSeconds: Double = 24 * 3600

    private(set) var samples: [Sample] = []

    struct Sample: Equatable { var time: Double; var fraction: Double }

    /// Adds a sample (`time` in seconds, any monotonic origin; `fraction` in 0…1, clamped).
    mutating func add(time: Double, fraction: Double) {
        let f = max(0, min(1, fraction.isFinite ? fraction : 0))
        if let last = samples.last {
            if time < last.time || last.fraction - f > resetDrop { samples.removeAll() }
            else if time == last.time { samples[samples.count - 1].fraction = max(last.fraction, f); return }
        }
        samples.append(Sample(time: time, fraction: samples.last.map { max($0.fraction, f) } ?? f))
        // keep one sample at or before the window's start, so the measured span reaches the full window
        let start = time - window
        while samples.count > 2, samples[1].time <= start { samples.removeFirst() }
    }

    mutating func reset() { samples.removeAll() }

    /// Seconds left, or nil when the samples do not support an estimate yet.
    var remaining: Double? {
        guard let first = samples.first, let last = samples.last else { return nil }
        if last.fraction >= 1 { return 0 }
        let span = last.time - first.time
        let advance = last.fraction - first.fraction
        guard span >= minSpan, advance >= minProgress else { return nil }
        let left = (1 - last.fraction) * span / advance
        guard left.isFinite, left <= maxSeconds else { return nil }
        return left
    }

    /// « < 1 min », « ~7 min », « ~1 h 20 »: minutes rounded up (a promise kept rather than broken), hours past 90 minutes.
    static func label(seconds: Double) -> String {
        if seconds < 60 { return String(localized: "< 1 min") }
        let minutes = Int((seconds / 60).rounded(.up))
        if minutes <= 90 { return String(localized: "~\(minutes) min") }
        let h = minutes / 60, m = (minutes % 60) / 5 * 5
        return m == 0 ? String(localized: "~\(h) h") : String(localized: "~\(h) h \(String(format: "%02d", m))")
    }
}
