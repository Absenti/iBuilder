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
        // the full persisted session (`last_session.json`, C2-C-2.22), not `PerfMeter.shared`'s 300-frame (~5 s) exit-menu window
        let last = SessionTelemetryStore.load(titleID: gameID, documentsDir: Engine.documents)
        if BuildHeat.state >= BuildHeat.serious {
            // a game measured at 30 or less gains nothing from a cap of 30 (one never measured keeps it), and MetalFX cools only where it makes the 3D
            // smaller: elsewhere it is one more pass
            let caps = last?.ranAbove30 != false, scales = GameSettingsFile.honoursRenderScale(gameID) == true
            let detail = caps && scales
                ? String(localized: "L'\(DeviceCompat.deviceWord) est chaud. Limiter ce jeu à 30 images par seconde et passer l'upscaling en MetalFX Performance.")
                : caps ? String(localized: "L'\(DeviceCompat.deviceWord) est chaud. Limiter ce jeu à 30 images par seconde.")
                : String(localized: "L'\(DeviceCompat.deviceWord) est chaud. Passer l'upscaling de ce jeu en MetalFX Performance.")
            let rows: [(key: String, value: String)] = (caps ? [("fps", "30")] : []) + (scales ? [("upscaler", "metalfx_performance")] : [])
            candidate = rows.isEmpty ? nil : Advice(title: String(localized: "Réduire la chauffe"), logTitle: "Réduire la chauffe", detail: detail, rows: rows)
        } else if let p95 = last?.gpuP95ForAdvice, p95 > 24 {
            // nothing for a game already at 30 or less: not a higher cap either, its GPU is busy as it is
            candidate = last?.ranAbove30 == true
                ? Advice(
                    title: String(localized: "Le GPU peine"), logTitle: "Le GPU peine",
                    detail: String(localized: "La dernière partie a dépassé \(String(format: "%.0f", p95)) ms de GPU sur 5 % des images. Limiter ce jeu à 30 images par seconde."),
                    rows: [("fps", "30")])
                : nil
        } else if GameSettingsFile.screenIs120Hz, allows40Advice(for: gameID) {
            // advised where 40 applies: the build's own 40 (GameSettingsFile.fps40Games), or the engine's generic 40 on a game that presents
            // at the display's rate (`present_interval display`) without an `fps_target > 40` unlocked by the table (C2-C-4.4)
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

    /// True when 40 fps can be advised for `gameID` on a 120 Hz display (C2-C-4.4):
    /// natively supported 40 fps, or `present_interval display` without a table-unlocked `fps_target > 40`.
    nonisolated static func allows40Advice(for gameID: String, documentsDir: URL = Engine.documents, bundleDir: URL? = Bundle.main.bundleURL) -> Bool {
        if GameSettingsFile.natively40(gameID) { return true }
        guard let text = UnrealGameDetector.gameTsvText(titleID: gameID, documentsDir: documentsDir, bundleDir: bundleDir) else {
            return false
        }
        return allowsGeneric40(gameTsv: text)
    }

    nonisolated static func allowsGeneric40(gameTsv text: String) -> Bool {
        guard UnrealGameDetector.gameTsvPresentsAtDisplayRate(text) else { return false }
        if let target = UnrealGameDetector.gameTsvFpsTarget(text), target > 40 {
            return false
        }
        return true
    }

    /// Writes exactly the advice's rows.  Returns the line to show.
    static func apply(_ advice: Advice, to gameID: String) -> String {
        guard !gameID.isEmpty else { return String(localized: "Ce jeu n'a pas d'identifiant : rien n'a été écrit.") }
        for r in advice.rows { GameSettingsFile.set(gameID, r.key, r.value) }
        RunJournal.app("conseil (\(gameID)) : \(advice.logTitle) — " + advice.rows.map { "\($0.key)=\($0.value)" }.joined(separator: " "))
        return String(localized: "Conseil appliqué : \(advice.title).")
    }
}
