import Foundation
import UIKit

/// « Conseil » of the game sheet: one suggestion, from what the phone says (its heat, the GPU time the last session measured, whether the screen reaches 120 Hz).
///
/// It only ever writes what its own text says, nothing else: no `memless` (still experimental), no `mode`, no `prewarm`.  It may have nothing to say (`recommend` returns nil),
/// and it says nothing a setting already says.
@MainActor
enum QualityAdvisor {
    struct Advice {
        let title: String
        /// the journal's French line (never translated)
        let logTitle: String
        /// what is wrong and what will be written, in the player's words
        let detail: String
        /// the rows it writes (key of settings.tsv, value) and nothing more
        let rows: [(key: String, value: String)]
    }

    static func recommend(for gameID: String) -> Advice? {
        guard !gameID.isEmpty else { return nil }
        let candidate: Advice?
        if BuildHeat.state >= BuildHeat.serious {
            candidate = Advice(
                title: String(localized: "Réduire la chauffe"), logTitle: "Réduire la chauffe",
                detail: String(localized: "L'\(DeviceCompat.deviceWord) est chaud. Limiter ce jeu à 30 images par seconde et passer l'upscaling en MetalFX Performance."),
                rows: [("fps", "30"), ("upscaler", "metalfx_performance")])
        } else if let p95 = measuredGpuP95(for: gameID), p95 > 24 {
            candidate = Advice(
                title: String(localized: "Le GPU peine"), logTitle: "Le GPU peine",
                detail: String(localized: "La dernière partie a dépassé \(String(format: "%.0f", p95)) ms de GPU sur 5 % des images. Limiter ce jeu à 30 images par seconde."),
                rows: [("fps", "30")])
        } else if UIScreen.main.maximumFramesPerSecond >= 120, GameSettingsFile.supports40(gameID) {
            // only where the engine build honours 40 (GameSettingsFile.fps40Games): elsewhere the row does nothing
            candidate = Advice(
                title: String(localized: "40 images par seconde"), logTitle: "40 images par seconde",
                detail: String(localized: "Cet écran va à 120 Hz : 40 images par seconde y sont régulières (une image sur trois) et chauffent moins que 60."),
                rows: [("fps", "40")])
        } else {
            candidate = nil
        }
        guard let advice = candidate else { return nil }
        // only what the core accepts, and only what is not already set
        guard advice.rows.allSatisfy({ GameSettingsFile.accepts(key: $0.key, value: $0.value) }) else { return nil }
        if advice.rows.allSatisfy({ GameSettingsFile.effective(gameID, $0.key)?.value == $0.value }) { return nil }
        return advice
    }

    /// Reads GPU p95 from live `PerfMeter` when still in memory, otherwise falls back to the persisted
    /// `last_session.json` (quitting a game terminates the process on iOS, clearing `PerfMeter.shared`).
    private static func measuredGpuP95(for gameID: String) -> Double? {
        if PerfMeter.shared.lastGameID?.caseInsensitiveCompare(gameID) == .orderedSame,
           let p95 = PerfMeter.shared.p95, PerfMeter.shared.count >= 120 {
            return p95
        }
        guard let rec = SessionTelemetryStore.load(titleID: gameID, documentsDir: Engine.documents),
              rec.durationSec >= 60 else { return nil }
        let samples = rec.points.compactMap(\.gpuMs).filter { $0.isFinite && $0 > 0 }.sorted()
        if samples.count >= 10 {
            let idx = min(samples.count - 1, Int((Double(samples.count - 1) * 0.95).rounded()))
            return samples[idx]
        }
        return rec.avgGpuMs
    }

    /// Writes exactly the advice's rows.  Returns the line to show.
    static func apply(_ advice: Advice, to gameID: String) -> String {
        guard !gameID.isEmpty else { return String(localized: "Ce jeu n'a pas d'identifiant : rien n'a été écrit.") }
        for r in advice.rows { GameSettingsFile.set(gameID, r.key, r.value) }
        RunJournal.app("conseil (\(gameID)) : \(advice.logTitle) — " + advice.rows.map { "\($0.key)=\($0.value)" }.joined(separator: " "))
        return String(localized: "Conseil appliqué : \(advice.title).")
    }
}
