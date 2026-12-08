import Foundation

/// « Diagnostic » of the game sheet: what the logs of the run that just failed say, in plain French, and one fix the player confirms.
///
/// * It speaks only about a run that FAILED (a return code that is not 0, 130 = cancelled, 131 = paused) and only on the page of the game that failed
///   (`ChainRunner.lastRunGameID`), never for another game and never for a build that ended well or was paused on purpose.
/// * It reads the real tail of the logs (`RunJournal.tailText`, 64 KiB each) off the main thread, and looks for a cause only in the lines that REPORT an error:
///   the chain's heartbeat prints the memory in use and every stage prints « shaders », so a plain word search would blame the memory or the shaders for everything.
/// * A process killed by iOS leaves no return code: that case comes from the launch's verdict (`RunJournal.previousRun()`, which wraps
///   `ibuilder_classify_previous_run_exit`) for the same container, not from words in a log.
/// * The fix is one button that asks first, and writes only rows `GameSettingsFile` knows the core accepts (`GameSettingsFile.accepts`).  No engine switch name
///   is shown to the player.
enum CrashDoctor {
    /// What the fix changes, in the player's words, and the rows it writes.
    struct Fix: Equatable {
        let title: String
        /// what will be written, said before it is
        let question: String
        let rows: [(key: String, value: String)]
        let done: String

        static func == (a: Fix, b: Fix) -> Bool { a.title == b.title }
    }

    struct Diagnosis: Equatable {
        let headline: String
        let explanation: String
        let fix: Fix?
    }

    /// Codes that are not failures: 0 ended well, 75 continuing after stage 2, 130 cancelled, 131 paused.
    /// The one rule (FlagDoctorLogic.isFailureCode, shared with the Médecin automatique).
    nonisolated static func isFailure(_ rc: Int32?) -> Bool {
        guard let rc else { return false }
        return FlagDoctorLogic.isFailureCode(rc)
    }

    /// Reads the logs (off the main thread) and names the likely cause.  nil when the run did not fail.
    static func diagnose(rc: Int32?, container: String?) async -> Diagnosis? {
        guard isFailure(rc), let rc else { return nil }
        return await Task.detached(priority: .utility) { classify(rc: rc, container: container) }.value
    }

    nonisolated private static func classify(rc: Int32, container: String?) -> Diagnosis {
        let docs = Engine.documents
        let chainText = RunJournal.tailText(RunJournal.chainLog)
        let guestText = RunJournal.tailText(RunJournal.guestLog)
        let prevText = RunJournal.tailText(docs.appendingPathComponent(".diag/previous-run.txt"), bytes: 16 * 1024)

        // killed by iOS (no return code existed): the launch's verdict for this very build
        if let v = RunJournal.lastVerdict, v.code >= 4, !v.game.isEmpty, v.game == container {
            return Diagnosis(
                headline: String(localized: "iOS a arrêté le build (mémoire probable)"),
                explanation: String(localized: "Le système a tué l'app pendant le build, le plus souvent faute de mémoire. Le profil « Mémoire » demande moins : 30 images par seconde, une 3D à moitié taille, et pas de préparation de shaders en arrière-plan pendant la partie."),
                fix: memoryFix)
        }

        // the lines that report a problem, newest 200
        func errorLines(_ text: String) -> [String] {
            let words = ["error", "erreur", "failed", "échec", "echec", "fatal", "panic", "refus", "cannot", "impossible", "abort"]
            return text.split(separator: "\n").suffix(400).map { $0.lowercased() }.filter { l in words.contains { l.contains($0) } }.suffix(200).map { $0 }
        }
        let errors = errorLines(chainText) + errorLines(guestText) + errorLines(prevText)
        func has(_ needles: [String], and also: [String] = []) -> Bool {
            errors.contains { l in needles.contains { l.contains($0) } && (also.isEmpty || also.contains { l.contains($0) }) }
        }

        // the guest's own fault (the core's classifier reads the last lines the logs left)
        let stage = RunJournal.tail(RunJournal.stageFile)
        let chainLast = RunJournal.tail(RunJournal.chainLog)
        let guestLast = RunJournal.tail(RunJournal.guestLog)
        let cause = RunJournal.lastExitCause()
        let verdict = ibuilder_classify_previous_run_exit(stage.isEmpty ? nil : stage, chainLast.isEmpty ? nil : chainLast, guestLast.isEmpty ? nil : guestLast, cause.isEmpty ? nil : cause)

        if has(["out of memory", "jetsam", "memory pressure", "mémoire insuffisante", "mmap", "alloc"], and: ["fail", "échec", "cannot", "error", "impossible", "out of memory", "jetsam"]) {
            return Diagnosis(
                headline: String(localized: "Mémoire insuffisante"),
                explanation: String(localized: "Le jeu a demandé plus de mémoire qu'iOS n'en laisse. Le profil « Mémoire » demande moins : 30 images par seconde, une 3D à moitié taille, et pas de préparation de shaders en arrière-plan pendant la partie."),
                fix: memoryFix)
        }
        if has(["prod.keys", "header_key", "titlekek", "master_key"]) {
            return Diagnosis(
                headline: String(localized: "Clés Switch manquantes ou incompatibles"),
                explanation: String(localized: "Vérifie que ton prod.keys est à jour pour la révision de ce jeu ou de sa mise à jour (Réglages › Clés)."),
                fix: nil)
        }
        if has(["solid"], and: ["ncz", "nsz", "xcz"]) {
            return Diagnosis(
                headline: String(localized: "Archive compressée en flux continu"),
                explanation: String(localized: "Ce .nsz est compressé en un seul flux : il ne peut pas être lu par morceaux. Convertis-le en .nsp, ou en .nsz compressé par blocs, puis reconstruis."),
                fix: nil)
        }
        if has([".nro", "ro_load_aot_nro"]) {
            return Diagnosis(
                headline: String(localized: "Module du jeu non préparé"),
                explanation: String(localized: "Le jeu a voulu charger un module dynamique (.nro) que le build n'a pas préparé. Reconstruis le jeu ; si cela revient, partage les logs."),
                fix: nil)
        }
        if has(["shader", "spirv", "msl", "metal"], and: ["error", "erreur", "failed", "échec", "echec", "fatal"]) {
            return Diagnosis(
                headline: String(localized: "Un shader n'a pas pu être traduit"),
                explanation: String(localized: "Au lieu de s'arrêter, le jeu peut continuer sans l'effet manquant. Tu peux aussi lancer « Préparer les shaders » depuis la page du jeu."),
                fix: Fix(title: String(localized: "Continuer sans les shaders manquants"),
                         question: String(localized: "Dans les réglages de ce jeu, « Shaders manquants » passera sur « Continuer » : le jeu ne se met plus en pause quand un shader manque, il l'ignore."),
                         rows: [("DM_LIVE_SHADERS", "skip")],
                         done: String(localized: "« Shaders manquants » est sur « Continuer ».")))
        }
        if verdict == 3 {
            return Diagnosis(
                headline: String(localized: "Le jeu a planté dans son propre code"),
                explanation: String(localized: "Le log du jeu s'arrête sur une faute. Essaie le profil « Standard » ou reconstruis ; partage les logs si cela se reproduit."),
                fix: nil)
        }
        return Diagnosis(
            headline: String(localized: "L'échec n'a pas de cause connue (code \(rc))"),
            explanation: String(localized: "Les logs récents ne montrent aucune des causes que l'app sait reconnaître. « Logs » les exporte si le problème persiste."),
            fix: nil)
    }

    nonisolated private static var memoryFix: Fix {
        Fix(title: String(localized: "Appliquer le profil Mémoire"),
            question: String(localized: "Dans les réglages de ce jeu, « Profil rapide » passera sur « Mémoire » : 30 images par seconde, 3D à moitié taille, moins de préparation de shaders. Tu pourras le changer ensuite."),
            rows: [("DM_PRESET", "memory")],
            done: String(localized: "« Profil rapide » est sur « Mémoire »."))
    }

    /// Writes the fix's rows, each one only if the core accepts it; returns the sentence to show.
    @MainActor
    static func apply(_ fix: Fix, to titleID: String) -> String {
        guard !titleID.isEmpty else { return String(localized: "Ce jeu n'a pas d'identifiant : rien n'a été écrit.") }
        let usable = fix.rows.filter { GameSettingsFile.accepts(key: $0.key, value: $0.value) }
        guard usable.count == fix.rows.count else { return String(localized: "Ce correctif n'est plus pris en charge par cette version : rien n'a été écrit.") }
        for r in usable { GameSettingsFile.set(titleID, r.key, r.value) }
        RunJournal.app("diagnostic (\(titleID)) : \(fix.title)")
        return fix.done
    }
}
