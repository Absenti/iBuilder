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
        let fps = String(format: "%.1f", s.avgFps)
        var line = String(localized: "Partie mesurée : \(minutes) min, \(fps) i/s en moyenne, chaleur maximale « \(s.thermalDisplayLabel) », mémoire max \(s.peakMemMB) Mo.")
        if let gpu = s.avgGpuMs { line += " " + String(localized: "GPU \(String(format: "%.1f", gpu)) ms par image.") }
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
