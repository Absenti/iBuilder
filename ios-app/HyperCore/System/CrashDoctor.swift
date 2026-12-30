import Foundation

/// « Diagnostic » of the game sheet: what the logs of the run that just failed say, in plain French, and one fix the player confirms.
///
/// * It speaks only about a run that FAILED (a return code that is not 0, 130 = cancelled, 131 = paused) and only on the page of the game that failed
///   (`ChainRunner.lastRunGameID`), never for another game and never for a build that ended well or was paused on purpose.
/// * It reads the real tail of the logs (`RunJournal.tailText`, 64 KiB each) off the main thread, and looks for a cause only in the lines that REPORT an error:
///   the chain's heartbeat prints the memory in use and every stage prints « shaders », so a plain word search would blame the memory or the shaders for everything.
///   A build that failed says why in one line of its own log (`CrashDoctorLogic.buildFailure`).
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
        /// a rule of `ProfileFixRules` (the OpenGL capture marker, the « Mémoire » profile): undoable with « Revenir au profil d'origine »
        var action: ProfileFixRules.Action? = nil

        static func == (a: Fix, b: Fix) -> Bool { a.title == b.title }
    }

    struct Diagnosis: Equatable {
        let headline: String
        let explanation: String
        let fix: Fix?
        /// false: iOS refused to load the game, nothing of it ran (the failure says nothing about the game's compatibility)
        var gameStarted = true
        /// true: missing, mismatched or refused signing certificate (.p12) -> GameSheet offers certificate import buttons
        var certificate = false
    }

    /// Codes that are not failures: 0 ended well, 75 continuing after stage 2, 130 cancelled, 131 paused.
    /// The one rule (FlagDoctorLogic.isFailureCode, shared with the Médecin automatique).
    nonisolated static func isFailure(_ rc: Int32?) -> Bool {
        guard let rc else { return false }
        return FlagDoctorLogic.isFailureCode(rc)
    }

    /// Reads the logs (off the main thread) and names the likely cause.  nil when the run did not fail.
    /// `wasPlay`: the run was a « Jouer », not a build.  `refusedReason`: the reason written before the chain started.
    static func diagnose(rc: Int32?, container: String?, wasPlay: Bool, refusedReason: String = "") async -> Diagnosis? {
        guard isFailure(rc), let rc else { return nil }
        return await Task.detached(priority: .utility) { classify(rc: rc, container: container, wasPlay: wasPlay, refusedReason: refusedReason) }.value
    }

    /// This run's output of the game (its run ended in this process), "" for a build.  A long session's header is further back than the usual tail.
    nonisolated private static func guestLog(wasPlay: Bool) -> String {
        guard wasPlay else { return "" }
        let pid = ProcessInfo.processInfo.processIdentifier
        let near = CrashDoctorLogic.guestLog(RunJournal.tailText(RunJournal.guestLog), wasPlay: wasPlay, pid: pid)
        return near.isEmpty ? CrashDoctorLogic.guestLog(RunJournal.tailText(RunJournal.guestLog, bytes: 4 << 20), wasPlay: wasPlay, pid: pid) : near
    }

    nonisolated private static func classify(rc: Int32, container: String?, wasPlay: Bool, refusedReason: String = "") -> Diagnosis {
        // this run's lines only: another run's cause (another game's, or one solved since) is not this one's
        let chainText = CrashDoctorLogic.lastRun(chainLog: RunJournal.tailText(RunJournal.chainLog))
        let guestText = guestLog(wasPlay: wasPlay)

        // before the words of the logs (the refusal's own lines say « shaders » and « failed »)
        if CrashDoctorLogic.playRefusedForShaders(rc: rc, wasPlay: wasPlay) {
            return Diagnosis(
                headline: String(localized: "La bibliothèque de shaders manque"),
                explanation: String(localized: "Le jeu n'a pas démarré : sa bibliothèque de shaders n'est plus là et n'a pas pu être refaite. Reconstruis le jeu."),
                fix: nil, gameStarted: false)
        }

        // A build or play refused before entering the chain leaves the previous run's lines in the logs.
        if !wasPlay, !CrashDoctorLogic.reachedTheChain(chainText) {
            return Diagnosis(
                headline: String(localized: "Le build n'a pas démarré"),
                explanation: refusedReason.isEmpty ? String(localized: "Les logs récents ne montrent aucune des causes que l'app sait reconnaître. « Logs » les exporte si le problème persiste.") : refusedReason,
                fix: nil, gameStarted: false)
        }
        if wasPlay, !CrashDoctorLogic.playReachedTheChain(chainText) {
            return Diagnosis(
                headline: String(localized: "Le jeu n'a pas démarré"),
                explanation: refusedReason.isEmpty ? String(localized: "Les logs récents ne montrent aucune des causes que l'app sait reconnaître. « Logs » les exporte si le problème persiste.") : refusedReason,
                fix: nil, gameStarted: false)
        }

        // before any word of older lines: the game never started
        if ProfileFixRules.sandboxBlockedMmap(chainLog: chainText) {
            return Diagnosis(
                headline: String(localized: "Ce certificat ne permet pas de jouer dans l'app"),
                explanation: String(localized: "iOS bloque le chargement du jeu avec un certificat de distribution. Exporte le jeu en IPA pour y jouer comme app dédiée, ou installe iBuilderNX avec un certificat de développement."),
                fix: nil, gameStarted: false)
        }
        if ProfileFixRules.signatureRefused(chainLog: chainText) {
            return Diagnosis(
                headline: String(localized: "iOS a refusé la signature du jeu"),
                explanation: String(localized: "Le jeu n'a pas démarré : le certificat (.p12) a changé ou expiré. Importe le bon dans Réglages › Certificat, puis touche « Re-signer le jeu (nouveau .p12) » sur sa fiche."),
                fix: nil, gameStarted: false, certificate: true)
        }

        if !wasPlay, CrashDoctorLogic.reachedTheChain(chainText),
           let d = failedBuild(CrashDoctorLogic.buildCause(CrashDoctorLogic.buildFailure(stagesLog: RunJournal.tailText(RunJournal.stagesLog)), lastRun: chainText)) {
            return d
        }

        // the profile-fix rules (FlagDoctorLogic.swift): whole log lines, not only the error ones (« draw with no usable program » has no error word)
        switch CrashDoctorLogic.cause(wasPlay: wasPlay, logText: chainText + "\n" + guestText) {
        case .rebuild?:
            return Diagnosis(
                headline: String(localized: "Un module du jeu manque au build"),
                explanation: String(localized: "Le lancement a cherché un module de code (subsdk) que le build ne contient pas. Reconstruis le jeu ; si cela revient, partage les logs."),
                fix: nil)
        case .glCapture?:
            return Diagnosis(
                headline: String(localized: "Le jeu dessine sans programme OpenGL"),
                explanation: String(localized: "Les programmes OpenGL de ce jeu n'ont pas été capturés : il dessine sans eux. La capture OpenGL les enregistre au prochain lancement."),
                fix: Fix(title: String(localized: "Activer la capture OpenGL"),
                         question: String(localized: "Le prochain lancement enregistrera les programmes OpenGL du jeu (un peu plus lent au début). « Revenir au profil d'origine » l'annule."),
                         rows: [],
                         done: String(localized: "La capture OpenGL est active pour le prochain lancement."),
                         action: .glCapture))
        case .memoryPreset?:
            return outOfMemory(wasPlay: wasPlay)
        case nil:
            break
        }

        // the lines that report a problem, newest 200
        func errorLines(_ text: String) -> [String] {
            let words = ["error", "erreur", "failed", "échec", "echec", "fatal", "panic", "refus", "cannot", "impossible", "abort"]
            return text.split(separator: "\n").suffix(400).map { $0.lowercased() }.filter { l in words.contains { l.contains($0) } }.suffix(200).map { $0 }
        }
        let errors = errorLines(chainText) + errorLines(guestText)
        func has(_ needles: [String], and also: [String] = []) -> Bool {
            errors.contains { l in needles.contains { l.contains($0) } && (also.isEmpty || also.contains { l.contains($0) }) }
        }

        // the guest's own fault (the core's classifier reads the last lines the logs left)
        let stage = RunJournal.tail(RunJournal.stageFile)
        let chainLast = RunJournal.lastRunLine()
        let guestLast = guestText.split(separator: "\n").last.map(String.init) ?? ""
        let cause = guestText.isEmpty ? "" : RunJournal.lastExitCause()
        let verdict = ibuilder_classify_previous_run_exit(stage.isEmpty ? nil : stage, chainLast.isEmpty ? nil : chainLast, guestLast.isEmpty ? nil : guestLast, cause.isEmpty ? nil : cause)

        if has(["out of memory", "jetsam", "memory pressure", "mémoire insuffisante", "mmap", "alloc"], and: ["fail", "échec", "cannot", "error", "impossible", "out of memory", "jetsam"]) {
            return outOfMemory(wasPlay: wasPlay)
        }
        if has(["prod.keys", "header_key", "titlekek", "master_key"]) { return keysProblem }
        if wasPlay, has([".nro", "ro_load_aot_nro"]) {
            return Diagnosis(
                headline: String(localized: "Module du jeu non préparé"),
                explanation: String(localized: "Le jeu a voulu charger un module dynamique (.nro) que le build n'a pas préparé. Reconstruis le jeu ; si cela revient, partage les logs."),
                fix: nil)
        }
        // a setting of the game that runs: it changes nothing in a build, nor on Vulkan / OpenGL shader lines
        if wasPlay, has(["shader", "spirv", "msl", "metal"], and: ["error", "erreur", "failed", "échec", "echec", "fatal"]),
           CrashDoctorLogic.offersLiveShadersSkip(errors: errors) {
            return Diagnosis(
                headline: String(localized: "Un shader n'a pas pu être traduit"),
                explanation: String(localized: "Au lieu de s'arrêter, le jeu peut continuer sans l'effet manquant. Tu peux aussi lancer « Préparer les shaders » depuis la page du jeu."),
                fix: Fix(title: String(localized: "Continuer sans les shaders manquants"),
                         question: String(localized: "Dans les réglages de ce jeu, « Shaders manquants en partie » passera sur « Continuer » : le jeu ne se met plus en pause, l'effet manquant apparaît un instant après."),
                         rows: [("DM_LIVE_SHADERS", "skip")],
                         done: String(localized: "« Shaders manquants en partie » est sur « Continuer ».")))
        }
        if wasPlay, verdict == 3 {   // a build refused before the chain leaves the lines of the last game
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

    nonisolated private static var keysProblem: Diagnosis {
        Diagnosis(headline: String(localized: "Clés Switch manquantes ou incompatibles"),
                  explanation: String(localized: "Vérifie que ton prod.keys est à jour pour la révision de ce jeu ou de sa mise à jour (Réglages › Clés)."),
                  fix: nil)
    }

    /// A build that failed, by the cause its own log gives; nil when it gives none the app knows.
    nonisolated private static func failedBuild(_ cause: CrashDoctorLogic.BuildCause) -> Diagnosis? {
        let headline: String, explanation: String
        var certificate = false
        switch cause {
        case .unknown: return nil
        case .memory: return outOfMemory(wasPlay: false)
        case .keys: return keysProblem
        case .missingFile:
            headline = String(localized: "Le fichier du jeu est introuvable")
            explanation = String(localized: "Il a été déplacé ou supprimé. Importe-le à nouveau, puis relance le build.")
        case .missingAddOn:
            headline = String(localized: "La mise à jour ou un DLC du jeu est introuvable")
            explanation = String(localized: "Le fichier a été déplacé ou supprimé. Importe-le à nouveau, ou retire-le de la fiche du jeu, puis relance le build.")
        case .room:
            headline = String(localized: "Espace libre insuffisant")
            explanation = String(localized: "Pas assez de place : libère de l'espace, puis réessaie.")
        case .noCertificate:
            certificate = true
            headline = String(localized: "Aucun .p12 importé")
            explanation = String(localized: "Aucun certificat .p12 importé : importe-le puis relance.")
        case .signatureRefused:
            certificate = true
            headline = String(localized: "iOS a refusé la signature du jeu")
            explanation = String(localized: "Le certificat importé ne correspond pas ou est invalide : importe le bon .p12 puis relance.")
        case .certificate:
            certificate = true
            headline = String(localized: "Le jeu n'a pas pu être signé")
            explanation = String(localized: "Le certificat importé ne correspond pas ou est invalide : importe le bon .p12 puis relance.")
        case .locked:
            headline = String(localized: "Le jeu n'a pas pu être signé")
            explanation = String(localized: "L'appareil était verrouillé et le certificat n'a pas pu être lu. Déverrouille-le, puis relance le build.")
        case .unreadShaders:
            headline = String(localized: "Cette version ne sait pas lire les shaders de ce jeu")
            explanation = String(localized: "Relancer le build n'y changera rien. Partage les logs, puis réessaie avec une version plus récente de l'app.")
        case .shaders(let kept):
            headline = String(localized: "L'étape des shaders a échoué")
            explanation = kept ? String(localized: "Les shaders déjà traduits sont gardés : relance le build, il les réutilise. Si cela revient, partage les logs.")
                : String(localized: "Relance le build. Si cela revient, partage les logs.")
        }
        return Diagnosis(headline: headline, explanation: explanation, fix: nil, certificate: certificate)
    }

    /// The game's « Mémoire » profile helps a game that runs; it changes nothing in a build, which takes less with fewer tasks at once.
    nonisolated private static func outOfMemory(wasPlay: Bool) -> Diagnosis {
        guard wasPlay else {
            return Diagnosis(headline: String(localized: "Mémoire insuffisante"),
                             explanation: String(localized: "Le build a demandé plus de mémoire qu'iOS n'en laisse. Dans Réglages, mets « Cadence de build » sur « Doux », ferme les autres apps, puis relance le build : les shaders déjà faits sont gardés."),
                             fix: nil)
        }
        // the game just played is the one whose build is in Documents
        if let id = BuildSlots.owner(),
           CrashDoctorLogic.profileInPlace("memory", current: GameSettingsFile.preset(id), wantedRows: GameSettingsFile.presetRows("memory", for: id),
                                           value: { GameSettingsFile.value(id, $0) }) {
            return Diagnosis(
                headline: String(localized: "Mémoire insuffisante"),
                explanation: String(localized: "Le jeu a demandé plus de mémoire qu'iOS n'en laisse, et le profil « Mémoire » est déjà en place pour ce jeu. Ferme les autres apps avant de le relancer."),
                fix: nil)
        }
        return Diagnosis(
            headline: String(localized: "Mémoire insuffisante"),
            explanation: String(localized: "Le jeu a demandé plus de mémoire qu'iOS n'en laisse. Le profil « Mémoire » demande moins : 30 images par seconde, une 3D à moitié taille (jeux compatibles), et pas de préparation des paires de shaders avant la première image."),
            fix: memoryFix)
    }

    nonisolated private static var memoryFix: Fix {
        Fix(title: String(localized: "Appliquer le profil Mémoire"),
            question: String(localized: "Dans les réglages de ce jeu, « Profil rapide » passera sur « Mémoire » : 30 images par seconde, 3D à moitié taille (jeux compatibles), moins de préparation de shaders. Les réglages du jeu qui s'y opposent sont retirés, et « Revenir au profil d'origine » les remet."),
            rows: [("DM_PRESET", "memory")],
            done: String(localized: "« Profil rapide » est sur « Mémoire »."),
            action: .memoryPreset)
    }

    /// Writes the fix's rows, each one only if the core accepts it; returns the sentence to show.
    @MainActor
    static func apply(_ fix: Fix, to titleID: String) -> String {
        guard !titleID.isEmpty else { return String(localized: "Ce jeu n'a pas d'identifiant : rien n'a été écrit.") }
        let usable = fix.rows.filter { GameSettingsFile.accepts(key: $0.key, value: $0.value) }
        guard usable.count == fix.rows.count else { return String(localized: "Ce correctif n'est plus pris en charge par cette version : rien n'a été écrit.") }
        let hadUndo = undoAvailable(titleID)
        // the game's own rows win over a profile: without this the « Mémoire » profile was said applied and the game ran as before
        var cleared: [String: String] = [:]
        if fix.action == .memoryPreset {
            cleared = CrashDoctorLogic.rowsToClear(oldRows: GameSettingsFile.presetRows(GameSettingsFile.preset(titleID), for: titleID),
                                                   newRows: GameSettingsFile.presetRows("memory", for: titleID),
                                                   value: { GameSettingsFile.value(titleID, $0) })
        }
        if let action = fix.action, !saveUndo(action, titleID: titleID, rows: Dictionary(usable.map { ($0.key, $0.value) }) { _, new in new }, removed: cleared) {
            return String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé.")
        }
        // the rows go last: a write that failed before them has taken nothing away
        guard usable.allSatisfy({ GameSettingsFile.set(titleID, $0.key, $0.value) }), GameSettingsFile.remove(titleID, keys: Array(cleared.keys)) else {
            if fix.action != nil, !hadUndo { _ = undo(titleID) }  // the rows written before the failure, and the record
            return String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé.")
        }
        if fix.action == .glCapture, !createGLCaptureMarker(titleID) {
            if !hadUndo { _ = undo(titleID) }
            return String(localized: "La capture OpenGL n'a pas pu être activée.")
        }
        RunJournal.app("diagnostic (\(titleID)) : \(fix.title)")
        return fix.done
    }

    // MARK: - « Revenir au profil d'origine »

    nonisolated static func undoURL(_ titleID: String) -> URL { Engine.gameDir(titleID).appendingPathComponent("profile-fix-undo.tsv") }
    nonisolated static func glCaptureMarker(_ titleID: String) -> URL {
        Engine.documents.appendingPathComponent("profile-derived/\(titleID.uppercased())/gl_capture.tsv")
    }

    /// A profile fix was applied and can be undone.
    nonisolated static func undoAvailable(_ titleID: String) -> Bool {
        !titleID.isEmpty && FileManager.default.fileExists(atPath: undoURL(titleID).path)
    }

    /// Saves settings.tsv as it is before the fix (once: a second fix keeps the first original), and whether a capture marker is a fix's own
    /// (also when the capture fix comes after another fix).  False: nothing could be noted, the fix must not be applied.
    private static func saveUndo(_ action: ProfileFixRules.Action, titleID: String, rows: [String: String], removed: [String: String]) -> Bool {
        let url = undoURL(titleID)
        let existing = (try? String(contentsOf: url, encoding: .utf8)).flatMap(ProfileFixRules.Undo.decode)
        // read as `GameSettingsFile` reads it: a stray non-UTF-8 byte must not note "no setting before the fix"
        let current = existing == nil ? (try? Data(contentsOf: GameSettingsFile.url(titleID))).map { String(decoding: $0, as: UTF8.self) } : nil
        let markerExisted = FileManager.default.fileExists(atPath: glCaptureMarker(titleID).path)
        let undo = ProfileFixRules.Undo.record(existing: existing, action: action, settingsText: current, markerExisted: markerExisted, rows: rows, removed: removed)
        if undo == existing { return true }
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        return (try? undo.encode().write(to: url, atomically: true, encoding: .utf8)) != nil
    }

    /// The chain's `glcapture::wanted`: a `gl_capture.tsv` in the game's table folder (profile-derived is one of them).
    private static func createGLCaptureMarker(_ titleID: String) -> Bool {
        let url = glCaptureMarker(titleID)
        if FileManager.default.fileExists(atPath: url.path) { return true }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try "key\n".write(to: url, atomically: true, encoding: .utf8)
            return true
        } catch {
            return false
        }
    }

    /// Puts settings.tsv back as it was before the fix and removes the capture marker the fix created; returns the sentence to show and whether it
    /// worked.  A write that failed keeps the record: the button stays, and undoing again finishes the work.
    @MainActor
    static func undo(_ titleID: String) -> (line: String, ok: Bool) {
        let url = undoURL(titleID)
        let failed = String(localized: "Les réglages d'avant n'ont pas pu être écrits.")
        let data = try? Data(contentsOf: url)
        if data == nil, FileManager.default.fileExists(atPath: url.path) { return (failed, false) }
        guard let data, let undo = ProfileFixRules.Undo.decode(String(decoding: data, as: UTF8.self)) else {
            try? FileManager.default.removeItem(at: url)
            return (String(localized: "Rien à annuler : le profil d'origine n'a pas été trouvé."), true)
        }
        func removed(_ u: URL) -> Bool {
            try? FileManager.default.removeItem(at: u)
            return !FileManager.default.fileExists(atPath: u.path)
        }
        var ok = true
        let settings = GameSettingsFile.url(titleID)
        if !undo.fixRows.isEmpty {
            // only the fix's own rows, and only while they still hold the fix's value: what the player changed since then stays
            for r in undo.restoreRows(current: { GameSettingsFile.value(titleID, $0) }) {
                let done = if let v = r.value { GameSettingsFile.set(titleID, r.key, v) } else { GameSettingsFile.remove(titleID, keys: [r.key]) }
                ok = ok && done
                if !ok { break }   // the fix's own rows stay, so the next try still gives the removed ones back
            }
        } else if undo.action != .glCapture {
            // a record of an earlier version (no rows noted): the whole file, as before (glCapture writes no settings.tsv rows)
            if let s = undo.settingsText {
                ok = (try? s.write(to: settings, atomically: true, encoding: .utf8)) != nil
            } else {
                ok = removed(settings)
            }
        }
        if undo.glCaptureCreated, !removed(glCaptureMarker(titleID)) { ok = false }
        guard ok else {
            RunJournal.app("diagnostic (\(titleID)) : retour au profil d'origine non écrit, à refaire")
            return (failed, false)
        }
        try? FileManager.default.removeItem(at: url)
        RunJournal.app("diagnostic (\(titleID)) : retour au profil d'origine (\(undo.action.rawValue))")
        return (String(localized: "Le profil d'origine de ce jeu est revenu."), true)
    }
}
