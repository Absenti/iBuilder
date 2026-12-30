import Foundation

/// The game's « fiche de compatibilité »: what was measured for it on this device, as plain text to share.  Pure (the logic tests compile it).
///
/// It states measurements, never a verdict: a game that did not crash is not « compatible » (sound, controls, later chapters are not checked),
/// so the card has no compatibility line, only what was measured and an empty line for the player's own verdict.
enum CompatCardLogic {
    struct Facts {
        var title: String
        var titleID: String
        var appVersion: String
        var device: String
        /// « intégré » or the installed engine's short sha
        var engine: String
        var session: SessionRecord?
        /// the explicit settings of the game (`settings.tsv`), key → value
        var settings: [String: String] = [:]
    }

    /// A session shorter than this proves nothing but a start (the same bar as the settings comparison).
    static let minMeasuredSeconds = 90

    /// The measured line: none, a start only, or a session with its numbers.
    static func measured(_ s: SessionRecord?) -> String {
        guard let s else { return String(localized: "Aucune partie mesurée sur cet appareil.") }
        let secs = s.durationSec
        if secs < minMeasuredSeconds {
            return String(localized: "Le jeu a démarré ; partie trop courte pour mesurer (\(secs) s).")
        }
        let minutes = max(1, secs / 60)
        let fps = String(format: "%.1f", locale: .current, s.avgFps)
        var line = String(localized: "Partie mesurée : \(minutes) min, \(fps) i/s en moyenne, chaleur maximale « \(s.thermalDisplayLabel) », mémoire max \(s.peakMemMB) Mo.")
        if let gpu = s.avgGpuMs { line += " " + String(localized: "GPU \(String(format: "%.1f", locale: .current, gpu)) ms par image.") }
        return line
    }

    static func text(_ f: Facts, now: Date = Date()) -> String {
        let df = ISO8601DateFormatter()
        df.formatOptions = [.withFullDate]
        var out = "iBuilderNX — " + String(localized: "Fiche de jeu") + "\n"
        out += "\(f.title) [\(f.titleID)]\n"
        out += String(localized: "App \(f.appVersion) · \(f.device) · moteur \(f.engine) · \(df.string(from: now))") + "\n\n"
        out += String(localized: "Mesuré :") + " " + measured(f.session) + "\n"
        if let s = f.session { out += String(localized: "Date de la partie : \(df.string(from: s.recordedAt))") + "\n" }
        if !f.settings.isEmpty {
            out += "\n" + String(localized: "Réglages du jeu :") + "\n"
            for k in f.settings.keys.sorted() { out += "· \(k) = \(f.settings[k] ?? "")\n" }
        }
        out += "\n" + String(localized: "Non vérifié par l'app : le son, les commandes, les chapitres suivants. Une partie sans plantage ne dit pas que tout le jeu fonctionne.") + "\n"
        out += String(localized: "Verdict du joueur :") + " \n"
        return out
    }
}

/// A local compatibility record per game (`games/<id>/compat-record.tsv`): how the last run went (plays / menus / crashes), the settings it ran with, the app's version
/// and the game's. Prepared for a future shared compatibility list: nothing is sent anywhere; « Envoyer les logs » includes it (DiagnosticLogs, compat-records.txt).
struct CompatRecord: Equatable {
    enum State: String, CaseIterable {
        /// a session that drew images for at least `playsSeconds`
        case plays
        /// a shorter session (menus, intro), or a game that stopped drawing before that
        case menus
        /// the run failed (the game page's diagnosis)
        case crashes
    }

    /// The session length from which a game « plays » (SessionHistory's comparable length: 90 s).
    static let playsSeconds = 90

    let titleID: String
    let state: State
    let appVersion: String
    /// the update the build ran with (`update.used`'s raw version), 0 for the base game
    let gameVersion: UInt32
    let recordedAt: Date
    let settings: [String: String]

    /// From the seconds that drew images, never the wall clock: a game frozen on a black screen does not « play ».
    static func state(points: [SessionPoint]) -> State { SessionHistory.playedSeconds(points) >= playsSeconds ? .plays : .menus }

    /// `key<TAB>value` lines, then `setting<TAB>key<TAB>value` sorted by key. Tabs and newlines in values become spaces.
    func encode() -> String {
        func clean(_ s: String) -> String { s.replacingOccurrences(of: "\t", with: " ").replacingOccurrences(of: "\n", with: " ") }
        var out = "title_id\t\(clean(titleID))\nstate\t\(state.rawValue)\napp_version\t\(clean(appVersion))\ngame_version\t\(gameVersion)\n"
        out += "recorded_at\t\(Int64(recordedAt.timeIntervalSince1970))\n"
        for k in settings.keys.sorted() { out += "setting\t\(clean(k))\t\(clean(settings[k] ?? ""))\n" }
        return out
    }

    static func decode(_ text: String) -> CompatRecord? {
        var fields: [String: String] = [:]
        var settings: [String: String] = [:]
        for line in text.split(whereSeparator: \.isNewline) {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            if f.count == 3, f[0] == "setting" { settings[f[1]] = f[2] } else if f.count == 2 { fields[f[0]] = f[1] }
        }
        guard let tid = fields["title_id"], !tid.isEmpty, let st = fields["state"].flatMap(State.init(rawValue:)),
              let at = fields["recorded_at"].flatMap(Int64.init) else { return nil }
        return CompatRecord(titleID: tid, state: st, appVersion: fields["app_version"] ?? "?",
                            gameVersion: fields["game_version"].flatMap(UInt32.init) ?? 0,
                            recordedAt: Date(timeIntervalSince1970: TimeInterval(at)), settings: settings)
    }

    /// A session record does not hide a crash of the same build: `crashes` stays until a session that plays.
    static func merged(previous: CompatRecord?, next: CompatRecord) -> CompatRecord {
        guard let previous, previous.state == .crashes, next.state == .menus,
              previous.appVersion == next.appVersion, previous.gameVersion == next.gameVersion else { return next }
        return previous
    }
}
