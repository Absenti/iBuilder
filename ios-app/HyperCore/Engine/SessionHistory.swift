import Foundation

/// One play session of a game, summed up with the settings it ran with: the « réglages mesurés » history (`games/<tid>/sessions.json`, the last
/// `SessionHistory.maxKept`).  Written by `PerfMeter` with the session record (`last_session.json` stays the timeline of the last one).
struct SessionSummary: Codable, Equatable {
    /// the session's start: its identity (a periodic save of the same session replaces its entry)
    var startedAt: Date
    var durationSec: Int
    var avgFps: Double
    var avgGpuMs: Double?
    var peakThermalRaw: Int
    var peakMemMB: Int
    /// the battery level (0…1) at the start and at the last save; nil where iOS does not say (the simulator, an unknown state)
    var batteryStart: Double?
    var batteryEnd: Double?
    /// plugged in at some point: the levels say nothing about the game's drain
    var charging: Bool
    /// the game's explicit settings (`settings.tsv`) when the session started, with its profile (`DM_PRESET`, the default one when none is set)
    var settings: [String: String]
    /// fingerprint of the build the session ran (`gameapp.framework`: the game's version and the engine it was built with)
    var build: String
    /// fingerprint of the mods, patches and cheats turned on
    var mods: String
    /// « key=value … » when the session was the trial of a suggested change
    var trial: String?
    /// the frame cap the game ran with (the row, else the profile's value; « auto » when the game decides): the battery line's key
    var fpsEffective: String?
    /// a setting that counts (`SessionHistory.comparableSettings`) was changed during the session: it ran with two configurations, never compared
    var changedDuringPlay: Bool?
    /// the session was paused (the app in the background, the screen locked): its battery levels cover time the game did not run
    var paused: Bool?
}

/// Pure (Foundation only): the logic tests compile it alone.
enum SessionHistory {
    static let maxKept = 20
    /// Under this, a session says nothing about a setting (loading screens, menus): the comparison refuses it.
    static let minComparableSec = 90
    /// The battery level moves by 5 % steps on iOS: a drain is only read over a long session that lost at least one step.
    static let minBatterySec = 15 * 60
    /// Rows that change nothing the comparison measures (the counter on screen, the picture's framing, the vibrations): a change of them alone
    /// is not a « change of settings », and their change during a game does not spoil the session.
    static let cosmeticKeys: Set<String> = ["show_fps", "picture", "phone_haptics"]

    static func comparableSettings(_ s: [String: String]) -> [String: String] {
        s.filter { !cosmeticKeys.contains($0.key) }
    }

    /// The seconds the game was really played, from the meter's per-second points: those that measured frames (the boot's and the shader
    /// preparation's seconds have none, and no point is taken while the app is in the background).
    static func playedSeconds(_ points: [SessionPoint]) -> Int {
        points.filter { $0.fps > 0 }.count
    }

    /// Two points more than a few seconds apart: the timer stopped in between (background, locked screen).
    static func wasPaused(_ points: [SessionPoint]) -> Bool {
        zip(points, points.dropFirst()).contains { $1.tSec - $0.tSec > 5 }
    }

    // MARK: Store

    static func url(titleID: String, documents: URL) -> URL {
        documents.appendingPathComponent("games/\(titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased())/sessions.json")
    }

    static func load(titleID: String, documents: URL) -> [SessionSummary] {
        guard let data = try? Data(contentsOf: url(titleID: titleID, documents: documents)) else { return [] }
        let dec = JSONDecoder()
        dec.dateDecodingStrategy = .iso8601
        return (try? dec.decode([SessionSummary].self, from: data)) ?? []
    }

    @discardableResult
    static func record(_ s: SessionSummary, titleID: String, documents: URL) -> Bool {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !tid.isEmpty, !tid.contains("/") else { return false }
        let dst = url(titleID: tid, documents: documents)
        try? FileManager.default.createDirectory(at: dst.deletingLastPathComponent(), withIntermediateDirectories: true)
        let list = upsert(load(titleID: tid, documents: documents), s)
        let enc = JSONEncoder()
        enc.dateEncodingStrategy = .iso8601
        guard let data = try? enc.encode(list) else { return false }
        return (try? data.write(to: dst, options: .atomic)) != nil
    }

    /// The entry of the same session replaced, else appended; the last `maxKept` kept, oldest first.
    static func upsert(_ list: [SessionSummary], _ s: SessionSummary) -> [SessionSummary] {
        var out = list.filter { abs($0.startedAt.timeIntervalSince(s.startedAt)) >= 1 }
        out.append(s)
        out.sort { $0.startedAt < $1.startedAt }
        return Array(out.suffix(maxKept))
    }

    /// FNV-1a 64 of `text`, 12 hex digits: a fingerprint, not a secret.
    static func fingerprint(_ text: String) -> String {
        var h: UInt64 = 0xcbf2_9ce4_8422_2325
        for b in text.utf8 { h ^= UInt64(b); h = h &* 0x0000_0100_0000_01b3 }
        return String(String(format: "%016llx", h).prefix(12))
    }

    // MARK: The player's answers

    /// The suggested change being tried (« fps=30 »), until a session long enough to compare ran with it: `games/<tid>/settings_trial.txt`.
    static func trial(titleID: String, documents: URL) -> String? {
        let t = try? String(contentsOf: sideFile("settings_trial.txt", titleID, documents), encoding: .utf8)
        return t.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.flatMap { $0.isEmpty ? nil : $0 }
    }

    static func setTrial(_ text: String?, titleID: String, documents: URL) {
        let u = sideFile("settings_trial.txt", titleID, documents)
        guard let text, !text.isEmpty else { try? FileManager.default.removeItem(at: u); return }
        try? FileManager.default.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? text.write(to: u, atomically: true, encoding: .utf8)
    }

    /// The two configurations the player weighed (Garder / Revenir): fingerprints of their settings that count.
    struct Answer: Equatable {
        let before: String
        let after: String
        init(_ c: Comparison) {
            before = SessionHistory.settingsFingerprint(c.before.settings)
            after = SessionHistory.settingsFingerprint(c.after.settings)
        }
        init(before: String, after: String) { self.before = before; self.after = after }
    }

    static func settingsFingerprint(_ s: [String: String]) -> String {
        fingerprint(comparableSettings(s).sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: "\n"))
    }

    /// The last answer: `games/<tid>/settings_compared.txt`, « <before> <after> » fingerprints.
    static func answered(titleID: String, documents: URL) -> Answer? {
        guard let t = try? String(contentsOf: sideFile("settings_compared.txt", titleID, documents), encoding: .utf8) else { return nil }
        let v = t.split(whereSeparator: \.isWhitespace).map(String.init)
        guard v.count == 2, v.allSatisfy({ $0.count == 12 && $0.allSatisfy(\.isHexDigit) }) else { return nil }
        return Answer(before: v[0], after: v[1])
    }

    static func setAnswered(_ c: Comparison, titleID: String, documents: URL) {
        let u = sideFile("settings_compared.txt", titleID, documents)
        let a = Answer(c)
        try? FileManager.default.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? "\(a.before) \(a.after)".write(to: u, atomically: true, encoding: .utf8)
    }

    /// The comparison weighs the same two configurations the player already answered, in either order: after « Garder » the next sessions
    /// with the kept settings are still compared with the old ones, after « Revenir » the old ones with the tried ones.  The player already
    /// said; any other configuration makes a new card.
    static func isAnswered(_ c: Comparison, by a: Answer?) -> Bool {
        guard let a else { return false }
        let x = Answer(c)
        return (x.before == a.before && x.after == a.after) || (x.before == a.after && x.after == a.before)
    }

    private static func sideFile(_ name: String, _ titleID: String, _ documents: URL) -> URL {
        url(titleID: titleID, documents: documents).deletingLastPathComponent().appendingPathComponent(name)
    }

    // MARK: Battery

    /// Minimum cumulative percentage lost per frame-cap group before `batteryByFps` shows a drain rate (iOS steps by 5 %).
    static let minBatteryLossPct = 10.0

    /// Percent per hour lost, from a session long enough, on battery all along, that lost at least one step; nil otherwise.
    static func batteryPerHour(_ s: SessionSummary) -> Double? {
        guard !s.charging, s.paused != true, s.durationSec >= minBatterySec, let a = s.batteryStart, let b = s.batteryEnd, a > b else { return nil }
        return (a - b) * 100 / (Double(s.durationSec) / 3600)
    }

    /// Measured drain by frame cap (`fps` row; « auto » when the game decides): total percent lost (including 0 %-loss sessions)
    /// over total hours, shown only once the group lost at least `minBatteryLossPct`.
    static func batteryByFps(_ list: [SessionSummary]) -> [(fps: String, perHour: Double, sessions: Int)] {
        var acc: [String: (lostPct: Double, durationSec: Int, sessions: Int)] = [:]
        for s in list {
            guard !s.charging, s.paused != true, s.durationSec >= minBatterySec,
                  let a = s.batteryStart, let b = s.batteryEnd, a >= b else { continue }
            let key = s.fpsEffective ?? s.settings["fps"] ?? "auto"
            var entry = acc[key] ?? (0, 0, 0)
            entry.lostPct += (a - b) * 100
            entry.durationSec += s.durationSec
            entry.sessions += 1
            acc[key] = entry
        }
        return acc.keys.sorted().compactMap { k in
            guard let v = acc[k], v.durationSec > 0, v.lostPct + 1e-6 >= minBatteryLossPct else { return nil }
            return (k, v.lostPct / (Double(v.durationSec) / 3600), v.sessions)
        }
    }

    // MARK: Comparison

    struct Change: Equatable {
        let key: String
        /// nil: not set (the profile's value)
        let from: String?
        let to: String?
    }

    struct Comparison: Equatable {
        let before: SessionSummary
        let after: SessionSummary
        let changes: [Change]
        var fpsDelta: Double { after.avgFps - before.avgFps }
        var gpuDelta: Double? { (after.avgGpuMs != nil && before.avgGpuMs != nil) ? after.avgGpuMs! - before.avgGpuMs! : nil }
        var batteryDelta: Double? {
            guard let a = SessionHistory.batteryPerHour(after), let b = SessionHistory.batteryPerHour(before) else { return nil }
            return a - b
        }
    }

    enum Refusal: Error, Equatable {
        /// fewer than two sessions, or no earlier session with other settings
        case nothingToCompare
        /// one of the two is shorter than `minComparableSec`
        case tooShort
        /// the game was rebuilt in between (an update, another engine)
        case otherBuild
        /// the mods changed in between
        case otherMods
    }

    /// A session that can stand for its settings: long enough, and one configuration all along.
    static func comparable(_ s: SessionSummary) -> Bool {
        s.durationSec >= minComparableSec && s.changedDuringPlay != true
    }

    /// The last comparable session against the most recent earlier comparable one with other settings (the cosmetic rows aside).  Short
    /// sessions and sessions whose settings changed in play are skipped, never compared.  Refused (never a guess) when the game, its engine or
    /// its mods changed in between: the difference would not be the settings'.  `.tooShort` when a change exists but its sessions are too short.
    static func compare(_ list: [SessionSummary]) -> Result<Comparison, Refusal> {
        let usable = list.filter(comparable)
        guard let after = usable.last,
              let before = usable.dropLast().last(where: { comparableSettings($0.settings) != comparableSettings(after.settings) }) else {
            // a change that only short (or mixed) sessions saw: say it waits for a longer one
            if let last = list.last, list.dropLast().contains(where: { comparableSettings($0.settings) != comparableSettings(last.settings) }) {
                return .failure(.tooShort)
            }
            return .failure(.nothingToCompare)
        }
        guard after.build == before.build else { return .failure(.otherBuild) }
        guard after.mods == before.mods else { return .failure(.otherMods) }
        let a = comparableSettings(after.settings), b = comparableSettings(before.settings)
        let keys = Set(a.keys).union(b.keys).sorted()
        let changes = keys.compactMap { k -> Change? in
            b[k] == a[k] ? nil : Change(key: k, from: b[k], to: a[k])
        }
        return .success(Comparison(before: before, after: after, changes: changes))
    }
}
