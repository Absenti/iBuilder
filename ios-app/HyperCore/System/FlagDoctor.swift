import Foundation

/// « Médecin automatique » — the app half (System/FlagDoctorLogic.swift has the pure half and the design; Library/FlagDoctorCard.swift the card).
///
/// * Only a failed « Jouer » of a built game is read, never a build: the chain coming back with a failure code in this process
///   (`ChainRunner.lastRunWasPlay`), or the launch's verdict on a boot that took the process down (`RunJournal.previousRun()`, a
///   `bootonly=1` marker, the game Documents boots: `BuildSlots.owner()`).
/// * The candidates are the experimental settings that really change something for that game now: a wired flag whose switches no row,
///   profile or env.txt decides (`Engine.acceleratorEnvForRun`, the run's own rule), and an explicit experimental row (`ExperimentalRow`).
/// * Every write goes through the existing writers: `Engine.setFlags` (`ibuilder_flags_save`) and
///   `GameSettingsFile.set` (each value checked with `GameSettingsFile.accepts`).
/// * Files, in Application Support/FlagDoctor/: `session.json` (the search under way, `FlagDoctorSession`) and `known-fixes.tsv`
///   (`KnownFlagFixes`, format in FlagDoctorLogic.swift).
@MainActor
final class FlagDoctor: ObservableObject {
    static let shared = FlagDoctor()

    @Published private(set) var session: FlagDoctorSession?
    /// Moves whenever what the card shows changed (a result recorded, a fix applied, an offer dismissed).
    @Published private(set) var revision = 0
    /// The library whose `GameEntry.flags` « Jouer » boots with: told about every flag word written here.
    weak var library: LibraryStore?

    /// A failed play run, as the search needs it.
    struct CrashReport: Equatable {
        let titleID: String
        let signature: CrashSignature
        let end: FlagDoctorLogic.RunEnd
        let survivedSeconds: Int?
        let plausible: Bool
    }

    /// What the card proposes after a crash.
    struct Offer: Equatable {
        /// the game's id as the library names its folder (Documents/games/<id>/): every read and write uses it
        let titleID: String
        let report: CrashReport
        let candidates: [FlagCandidate]
        /// the known fix of this signature, restricted to the candidates active here (empty: none applies)
        let known: [FlagCandidate]
    }

    /// The play run the previous process died in (this launch's verdict), for the game it booted.
    private(set) var launchCrash: CrashReport?
    private var dismissed: Set<String> = []
    private var launchHandled = false

    private init() {
        session = Self.loadSession()
    }

    // MARK: Files

    nonisolated static var directory: URL {
        let base = (try? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true))
            ?? Engine.documents.appendingPathComponent(".diag", isDirectory: true)
        return base.appendingPathComponent("FlagDoctor", isDirectory: true)
    }
    nonisolated static var sessionURL: URL { directory.appendingPathComponent("session.json") }
    nonisolated static var knowledgeURL: URL { directory.appendingPathComponent("known-fixes.tsv") }
    nonisolated static var configURL: URL { Engine.documents.appendingPathComponent("gameapp.config") }

    private static func loadSession() -> FlagDoctorSession? {
        guard let data = try? Data(contentsOf: sessionURL) else { return nil }
        guard let s = FlagDoctorSession.decode(data) else {
            RunJournal.app("médecin automatique : session.json illisible, ignorée")
            return nil
        }
        return s
    }

    /// Writes (or removes) the session first, then publishes it.  Returns whether the file is on disk: a test boot is never armed without it.
    @discardableResult
    private func persist(_ s: FlagDoctorSession?) -> Bool {
        session = s
        revision += 1
        let fm = FileManager.default
        guard let s else {
            try? fm.removeItem(at: Self.sessionURL)
            return true
        }
        guard let data = FlagDoctorSession.encode(s) else { return false }
        do {
            try fm.createDirectory(at: Self.directory, withIntermediateDirectories: true)
            try data.write(to: Self.sessionURL, options: .atomic)
            return true
        } catch {
            RunJournal.app("médecin automatique : session.json n'a pas pu être écrit (\(error.localizedDescription))")
            return false
        }
    }

    func knownFixes() -> [KnownFlagFix] {
        guard let text = try? String(contentsOf: Self.knowledgeURL, encoding: .utf8) else { return [] }
        return KnownFlagFixes.parse(text)
    }

    private func remember(signature: CrashSignature, turnOff: [FlagCandidate], titleID: String) {
        guard !turnOff.isEmpty else { return }
        let fix = KnownFlagFix(key: signature.key, turnOff: turnOff.map(\.id), titleID: titleID.uppercased(),
                               date: Date(timeIntervalSince1970: Date().timeIntervalSince1970.rounded(.down)), signature: signature.text)
        let all = KnownFlagFixes.upsert(knownFixes(), fix)
        do {
            try FileManager.default.createDirectory(at: Self.directory, withIntermediateDirectories: true)
            try KnownFlagFixes.serialize(all).write(to: Self.knowledgeURL, atomically: true, encoding: .utf8)
        } catch {
            RunJournal.app("médecin automatique : known-fixes.tsv n'a pas pu être écrit (\(error.localizedDescription))")
        }
    }

    // MARK: The game's settings

    /// The settings of one game through the app's own writers.
    struct GameStore: FlagDoctorSettingsStore {
        let titleID: String
        func flagWord() -> UInt32 { Engine.flags(titleId: titleID) }
        func writeFlagWord(_ word: UInt32) -> Bool { Engine.setFlags(titleId: titleID, word: word) == 0 }
        func row(_ key: String) -> String? { GameSettingsFile.value(titleID, key) }
        func writeRow(_ key: String, _ value: String) -> Bool {
            guard GameSettingsFile.accepts(key: key, value: value) else { return false }
            return GameSettingsFile.set(titleID, key, value)
        }
    }

    /// The experimental settings that change something for this game right now, in a fixed order (flags in catalogue order, then rows).
    func activeCandidates(_ titleID: String) -> [FlagCandidate] {
        var out: [FlagCandidate] = []
        let word = Engine.flags(titleId: titleID)
        for t in Engine.flagsCatalogue where t.state == .wired && word & t.bit != 0 {
            // the run's own rule: a switch a row, the profile or env.txt decides is not the flag's, and toggling the flag changes nothing
            guard !Engine.acceleratorEnvForRun(word: t.bit, gameID: titleID, journal: false).env.isEmpty else { continue }
            out.append(FlagCandidate(kind: .flag, name: t.name, bit: t.bit, onValue: "", offValue: "", label: t.title))
        }
        for r in ExperimentalRow.all {
            guard let v = GameSettingsFile.value(titleID, r.key), r.isOn(v), GameSettingsFile.accepts(key: r.key, value: r.offValue) else { continue }
            out.append(FlagCandidate(kind: .row, name: r.key, bit: 0, onValue: v, offValue: r.offValue, label: Self.rowLabel(r.key)))
        }
        return Array(out.prefix(FlagDoctorLogic.maxCandidates))
    }

    /// The row's title in the game sheet's settings (the same keys: no new translation).
    private static func rowLabel(_ key: String) -> String {
        switch key {
        case "memless": return String(localized: "Mémoire GPU économisée (expérimental)")
        case "mip_skip": return String(localized: "Textures réduites")
        case "upscaler": return String(localized: "Upscaling MetalFX")
        case "framegen": return String(localized: "Frame generation")
        case "pso_mtl4": return String(localized: "Pipelines Metal 4 (expérimental)")
        case "present_direct": return String(localized: "Affichage direct (expérimental)")
        default: return key
        }
    }

    /// Writes one mask, then tells the library.
    @discardableResult
    private func write(mask: UInt32, _ s: FlagDoctorSession) -> Bool {
        let ok = FlagDoctorLogic.apply(mask: mask, candidates: s.candidates, to: GameStore(titleID: s.titleID))
        library?.reloadFlags(of: s.titleID)
        return ok
    }

    private nonisolated static func patchConfig(seconds: Int) -> Bool {
        let url = configURL
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return !FileManager.default.fileExists(atPath: url.path) }
        let out = FlagDoctorLogic.patchBootSeconds(text, seconds: seconds)
        guard out != text else { return true }
        do {
            try out.write(to: url, atomically: true, encoding: .utf8)
            return true
        } catch {
            return false
        }
    }

    /// Puts the player's settings (and the config's time limit) back; clears the flags only once it worked, so a failure is retried at the
    /// next launch.
    private func restore(_ s: inout FlagDoctorSession) {
        if s.settingsDirty {
            if write(mask: FlagDoctorLogic.fullMask(s.candidates.count), s) {
                s.settingsDirty = false
                RunJournal.app("médecin automatique : réglages d'origine remis (\(s.titleID))")
            } else {
                RunJournal.app("médecin automatique : les réglages d'origine n'ont pas pu être remis (\(s.titleID)), nouvel essai au prochain lancement")
            }
        }
        if s.configPatched, Self.patchConfig(seconds: s.configOriginalBootSeconds) {
            s.configPatched = false
        }
    }

    // MARK: Launch

    /// HyperCoreApp.init, before the library reads anything: a search the app was killed in the middle of gets the player's settings back.
    func restoreAtLaunch() {
        guard var s = session, s.settingsDirty || s.configPatched else { return }
        restore(&s)
        persist(s)
    }

    /// After `RunJournal.previousRun()` (LibraryView): the result of a test boot that ended with the process, or the crash a play run left.
    /// Returns a line for the library's notice when a test boot was judged.  Once per launch.
    func afterLaunch(verdict: RunJournal.Verdict?, library: LibraryStore) async -> String? {
        self.library = library
        guard !launchHandled else { return nil }
        launchHandled = true
        guard !ExportedGame.isPlayer else { return nil }

        // a test boot was armed but never started: nothing to judge (the restore already ran)
        if var s = session, let p = s.pending, !p.started {
            s.pending = nil
            restore(&s)
            persist(s)
        }

        let markerText = verdict == nil ? "" : ((try? String(contentsOf: Engine.documents.appendingPathComponent("gameapp.running.last"), encoding: .utf8)) ?? "")
        let isPlay = verdict != nil && FlagDoctorLogic.markerIsBootOnly(markerText)
        let start = FlagDoctorLogic.markerStart(markerText)
        let pid = FlagDoctorLogic.markerPID(markerText)
        let owner = await Task.detached(priority: .utility) { BuildSlots.owner() }.value
        let facts = await Self.readFacts(pid: pid, since: start)

        if var s = session, let p = s.pending, p.started {
            // the verdict is this test's only when it is a boot of this game that started with it
            var end: FlagDoctorLogic.RunEnd = .noRun
            if let v = verdict, isPlay, owner.map({ $0.caseInsensitiveCompare(s.titleID) == .orderedSame }) ?? true,
               start.map({ st in p.startedAt.map { st >= $0.addingTimeInterval(-60) } ?? true }) ?? true {
                end = FlagDoctorLogic.runEnd(verdictCode: v.code, chainText: facts.chainBoot, guestHasCrash: facts.guestHasCrash)
            }
            let outcome = judge(end: end, facts: facts, session: s)
            record(outcome, seconds: facts.survived, in: &s)
            restore(&s)
            persist(s)
            return String(localized: "Médecin automatique : l'essai \(s.trials.count) de « \(s.gameName) » est terminé (\(Self.outcomeText(outcome, seconds: facts.survived, target: s.targetSeconds))). Ouvre la fiche du jeu pour la suite.")
        }

        guard let v = verdict, isPlay, let owner, !owner.isEmpty else { return nil }
        // another program of a collection crashed: a test boots the launcher, which did not
        guard RunJournal.markerProgram(markerText) == 0 else { return nil }
        let end = FlagDoctorLogic.runEnd(verdictCode: v.code, chainText: facts.chainBoot, guestHasCrash: facts.guestHasCrash)
        guard end == .fault || end == .killed else { return nil }
        let kind = FlagDoctorLogic.signatureKind(end: end, guestHasCrash: facts.guestHasCrash)
        launchCrash = CrashReport(
            titleID: owner.uppercased(),
            signature: CrashSignature.make(kind: kind, guestText: facts.guest, chainText: facts.chainBoot, titleID: owner),
            end: end,
            survivedSeconds: facts.survived,
            plausible: Self.plausible(end: end, facts: facts))
        revision += 1
        return nil
    }

    /// `isPlausiblyFlagRelated`, except the engine's stop at nn::jit: iOS runs no code generated during the game, whatever the settings.
    nonisolated private static func plausible(end: FlagDoctorLogic.RunEnd, facts: RunFacts) -> Bool {
        if facts.guest?.contains("FATAL jit::CreateJitEnvironment") == true { return false }
        return FlagDoctorLogic.isPlausiblyFlagRelated(end: end, logText: (facts.guest ?? "") + "\n" + facts.chainBoot)
    }

    /// What the logs say about one boot, read off the main thread.
    struct RunFacts: Sendable {
        /// the chain log from this boot on
        let chainBoot: String
        /// this boot's guest output (nil: none of this process)
        let guest: String?
        let guestHasCrash: Bool
        /// from the marker's start to the guest log's last write
        let survived: Int?
    }

    nonisolated static func readFacts(pid: Int32?, since: Date?) async -> RunFacts {
        await Task.detached(priority: .utility) {
            let chainText = RunJournal.tailText(RunJournal.chainLog)
            let guestText = RunJournal.tailText(RunJournal.guestLog)
            let guest = CrashSignature.guestSection(guestText, pid: pid)
            var survived: Int?
            if let since {
                let attrs = (try? FileManager.default.attributesOfItem(atPath: RunJournal.guestLog.path)) ?? [:]
                if let m = attrs[.modificationDate] as? Date, m >= since { survived = Int(m.timeIntervalSince(since)) }
            }
            return RunFacts(chainBoot: CrashSignature.bootSection(chainText), guest: guest,
                            guestHasCrash: !(guest.map(CrashSignature.crashLines) ?? []).isEmpty, survived: survived)
        }.value
    }

    private func judge(end: FlagDoctorLogic.RunEnd, facts: RunFacts, session s: FlagDoctorSession) -> FlagBisect.Outcome {
        let kind = FlagDoctorLogic.signatureKind(end: end, guestHasCrash: facts.guestHasCrash)
        let sig = CrashSignature.make(kind: kind, guestText: facts.guest, chainText: facts.chainBoot, titleID: s.titleID)
        return FlagDoctorLogic.evaluate(end: end, survivedSeconds: facts.survived, targetSeconds: s.targetSeconds, signature: sig, original: s.signature)
    }

    private func record(_ outcome: FlagBisect.Outcome, seconds: Int?, in s: inout FlagDoctorSession) {
        guard let p = s.pending else { return }
        s.trials.append(FlagTrialRecord(mask: p.mask, outcome: outcome, seconds: seconds))
        s.pending = nil
        if case .finished(let c) = s.step { s.conclusion = c }
        RunJournal.app("médecin automatique : essai \(s.trials.count) (\(Self.maskText(p.mask, s))) -> \(outcome.rawValue)\(s.conclusion.map { " · fin : \($0)" } ?? "")")
    }

    // MARK: ChainRunner's hooks

    /// `ChainRunner.bootNow`, just before the chain boots: an armed test of this game becomes a started one (counted, its time limit in the
    /// config).  The session is written before the config.
    func bootWillStart(gameID: String?, configURL: URL) {
        guard var s = session else { return }
        // a test boot is one whose settings were written (`armTrial`), for its own game
        if var p = s.pending, !p.started, s.settingsDirty, let gid = gameID, gid.caseInsensitiveCompare(s.titleID) == .orderedSame {
            let text = (try? String(contentsOf: configURL, encoding: .utf8)) ?? ""
            if !s.configPatched { s.configOriginalBootSeconds = FlagDoctorLogic.bootSeconds(in: text) ?? 0 }
            s.configPatched = true
            p.started = true
            p.startedAt = Date()
            p.pid = ProcessInfo.processInfo.processIdentifier
            s.pending = p
            s.runsUsed += 1
            persist(s)
            if !Self.patchConfig(seconds: s.targetSeconds) {
                RunJournal.app("médecin automatique : la limite de temps n'a pas pu être écrite dans gameapp.config")
            }
            RunJournal.app("médecin automatique : essai \(s.runsUsed)/\(s.maxRuns) de \(s.titleID) (\(Self.maskText(p.mask, s))), limite \(s.targetSeconds) s")
        } else if s.configPatched {
            // a limit left by a test that is not this boot's: never on a normal play (the settings are left as they are)
            if Self.patchConfig(seconds: s.configOriginalBootSeconds) { s.configPatched = false }
            persist(s)
        }
    }

    /// `ChainRunner.bootNow`, when the chain came back in this process (the boot failed, or ended without taking the process along).
    func bootReturned(gameID: String?, rc: Int32, playerQuit: Bool = false, reloadRefused: Bool = false) {
        guard let s0 = session, let p = s0.pending, p.started, let gid = gameID, gid.caseInsensitiveCompare(s0.titleID) == .orderedSame else { return }
        // the player's Quit that tore the host down in this process brings the chain back with 0: a quit, judged as one
        let end = FlagDoctorLogic.returnedEnd(rc: rc, playerQuit: playerQuit, reloadRefused: reloadRefused)
        if end == .noRun {
            // the core refused the boot before the game ran, or a collection switched programs: not a test, so neither a result nor one of the search's runs (C2-G-5.1)
            guard var s = session, s.pending == p else { return }
            s.withdrawUnrunTrial()
            restore(&s)
            persist(s)
            RunJournal.app("médecin automatique : démarrage refusé ou changement de programme avant l'essai, l'essai n'est pas compté (\(s.titleID))")
            return
        }
        Task { @MainActor in
            let facts = await Self.readFacts(pid: ProcessInfo.processInfo.processIdentifier, since: p.startedAt)
            guard var s = self.session, s.pending == p else { return }
            let outcome = self.judge(end: end, facts: facts, session: s)
            self.record(outcome, seconds: facts.survived, in: &s)
            self.restore(&s)
            self.persist(s)
        }
    }

    // MARK: The card's questions

    private func dismissKey(_ r: CrashReport) -> String { r.titleID.uppercased() + "|" + r.signature.key }

    /// The proposal for this game after its failed play run, nil when there is none (no plausible crash, no active experimental setting,
    /// a search already under way, the player said no).
    func offer(for titleID: String, chain: ChainRunner) async -> Offer? {
        // a search left by a game that is gone (deleted from Fichiers, or by an earlier app) refused every other game's offer, with no card left to stop it on
        if let s = session, !Self.gameIsThere(s.titleID) { gameDeleted(s.titleID) }
        guard !ExportedGame.isPlayer, session == nil, !titleID.isEmpty else { return nil }
        var report: CrashReport?
        if chain.lastRunWasPlay, chain.lastRunProgram == 0, !chain.running, let rc = chain.lastRC, FlagDoctorLogic.isFailureCode(rc),
           let g = chain.lastRunGameID, g.caseInsensitiveCompare(titleID) == .orderedSame {
            let facts = await Self.readFacts(pid: ProcessInfo.processInfo.processIdentifier, since: nil)
            let end = FlagDoctorLogic.RunEnd.returned(rc: rc)
            report = CrashReport(
                titleID: titleID.uppercased(),
                signature: CrashSignature.make(kind: FlagDoctorLogic.signatureKind(end: end, guestHasCrash: facts.guestHasCrash),
                                               guestText: facts.guest, chainText: facts.chainBoot, titleID: titleID),
                end: end, survivedSeconds: 0,
                plausible: Self.plausible(end: end, facts: facts))
        } else if let lc = launchCrash, lc.titleID.caseInsensitiveCompare(titleID) == .orderedSame {
            report = lc
        }
        guard let report, report.plausible, !dismissed.contains(dismissKey(report)), session == nil else { return nil }
        let candidates = activeCandidates(titleID)
        guard !candidates.isEmpty else { return nil }
        let known = KnownFlagFixes.lookup(knownFixes(), key: report.signature.key).map { KnownFlagFixes.applicable($0, to: candidates) } ?? []
        return Offer(titleID: titleID, report: report, candidates: candidates, known: known)
    }

    func dismiss(_ offer: Offer) {
        dismissed.insert(dismissKey(offer.report))
        revision += 1
    }

    /// What keeps a search (or its next boot) from starting now; nil when nothing does.
    func blockText(titleID: String, built: Bool, chain: ChainRunner, shelf: Shelf) -> String? {
        let block = FlagDoctorLogic.block(
            built: built, chainRunning: chain.running, batchRunning: BatchReassembleRunner.shared.running,
            shaderPrepActive: ShaderPrep.shared.current != nil, bootPreparing: BootRefill.shared.isBusy || shelf.preparing != nil,
            sessionGame: session?.titleID, sessionGameName: session?.gameName, titleID: titleID)
        guard let block else { return DeviceCompat.blockReason }
        switch block {
        case .notBuilt: return String(localized: "Ce jeu n'est pas construit : construis-le d'abord.")
        case .buildRunning: return String(localized: "Attends la fin du build ou de la partie en cours.")
        case .batchReassembly: return String(localized: "Attends la fin du réassemblage des jeux.")
        case .shaderPrep: return String(localized: "Attends la fin de la préparation des shaders.")
        case .bootPreparing: return String(localized: "Attends que le jeu ait fini de se préparer.")
        case .otherGame(let name): return String(localized: "Une recherche est déjà en cours pour « \(name) ».")
        }
    }

    /// Starts a search (the player said yes).  Nothing is written to the game's settings yet: the first boot does that.
    func start(_ offer: Offer, gameName: String) {
        guard session == nil, !offer.candidates.isEmpty else { return }
        let r = offer.report
        let previous: Int? = { if case .returned = r.end { return 0 } else { return r.survivedSeconds } }()
        let s = FlagDoctorSession(titleID: offer.titleID, gameName: gameName, candidates: offer.candidates, signature: r.signature,
                                  targetSeconds: FlagDoctorLogic.targetSeconds(previousSurvival: previous),
                                  maxRuns: FlagDoctorLogic.maxRuns, createdAt: Date())
        dismissed.insert(dismissKey(r))
        if launchCrash == r { launchCrash = nil }
        persist(s)
        RunJournal.app("médecin automatique : recherche commencée pour \(r.titleID) — \(offer.candidates.map(\.id).joined(separator: ", ")) — signature \(r.signature.key) (\(r.signature.text))")
    }

    /// Writes the next test's settings (the session first).  false: nothing to test, or the settings could not be written (then put back).
    func armTrial() -> Bool {
        guard var s = session, s.conclusion == nil, s.pending == nil else { return false }
        switch s.step {
        case .finished(let c):
            s.conclusion = c
            persist(s)
            return false
        case .test(let mask):
            s.pending = PendingTrial(mask: mask)
            s.settingsDirty = true
            guard persist(s) else {
                s.pending = nil
                s.settingsDirty = false
                persist(s)
                return false
            }
            if write(mask: mask, s) {
                trialPlayAsked = true
                return true
            }
            s.pending = nil
            restore(&s)
            persist(s)
            return false
        }
    }

    /// The sheet is back and the armed test never booted (« Jouer » was refused, or the player turned away): the settings go back.
    func disarmIfIdle(chain: ChainRunner, shelf: Shelf) {
        guard !chain.running, shelf.playing == nil, shelf.preparing == nil, !BootRefill.shared.isBusy else { return }
        withdrawUnstarted()
    }

    /// Set by « Lancer l'essai »: the next « Jouer » is the test's.
    private var trialPlayAsked = false

    /// `Shelf.play`, first thing.  A test whose own « Jouer » went nowhere (refused, « Annuler » on the heat question, « Préparer d'abord ») is still armed when
    /// the player taps « Jouer » elsewhere: that game must run with the player's settings, not as the test.  True: a test was withdrawn, the flags changed.
    func playAsked() -> Bool {
        if trialPlayAsked { trialPlayAsked = false; return false }
        guard let p = session?.pending, !p.started else { return false }
        withdrawUnstarted()
        return true
    }

    /// The armed test will not boot (the launch was cancelled or refused before the chain): the settings go back at once, and the next « Jouer », from
    /// wherever it is tapped, is a normal one.  A test that started is judged by `bootReturned`.
    func withdrawUnstarted() {
        guard var s = session, let p = s.pending, !p.started else { return }
        s.pending = nil
        restore(&s)
        persist(s)
    }

    /// « Arrêter »: the player's settings back, the search forgotten.
    func stop() -> String {
        guard var s = session else { return "" }
        s.pending = nil
        restore(&s)
        guard !s.settingsDirty else {
            persist(s)
            return String(localized: "Les réglages d'origine n'ont pas pu être remis : ils le seront au prochain lancement.")
        }
        persist(nil)
        RunJournal.app("médecin automatique : recherche arrêtée (\(s.titleID))")
        return String(localized: "Recherche arrêtée : tes réglages d'origine sont remis.")
    }

    /// « Appliquer » on a result: the passing combination written through the usual writers, and remembered for this crash.
    func applyConclusion() -> (text: String, ok: Bool) {
        guard var s = session, case .fixed(let keep, _)? = s.conclusion else { return ("", false) }
        restore(&s)
        guard write(mask: keep, s) else {
            restore(&s)
            persist(s)
            return (String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé."), false)
        }
        let off = FlagDoctorLogic.members(FlagDoctorLogic.fullMask(s.candidates.count) & ~keep, of: s.candidates)
        remember(signature: s.signature, turnOff: off, titleID: s.titleID)
        persist(nil)
        RunJournal.app("médecin automatique : correctif appliqué à \(s.titleID) — désactivé : \(off.map(\.id).joined(separator: ", "))")
        return (String(localized: "Réglage appliqué : ce jeu tourne désormais sans \(Self.list(off)). Si ce plantage revient, ce correctif sera proposé tout de suite."), true)
    }

    /// « Ne rien changer » / « Fermer »: the search is over and forgotten (the settings are the player's already).
    func closeSession() {
        guard var s = session else { return }
        s.pending = nil
        restore(&s)
        if s.settingsDirty { persist(s) } else { persist(nil) }
    }

    /// `games/<id>` is there (any case: a hand-copied folder may not be in capitals).
    private static func gameIsThere(_ titleID: String) -> Bool {
        if FileManager.default.fileExists(atPath: Engine.gameDir(titleID).path) { return true }
        let names = (try? FileManager.default.contentsOfDirectory(atPath: Engine.gamesDir.path)) ?? []
        return names.contains { $0.caseInsensitiveCompare(titleID) == .orderedSame }
    }

    /// The game was deleted: its search ends.  With its folder gone there are no settings to put back (writing them would make the folder again, and the library
    /// would show it as a game); only the test's time limit leaves the config.  A folder that could not be deleted gets the player's settings back.
    func gameDeleted(_ titleID: String) {
        if launchCrash?.titleID.caseInsensitiveCompare(titleID) == .orderedSame { launchCrash = nil }
        guard var s = session, s.titleID.caseInsensitiveCompare(titleID) == .orderedSame else { return }
        guard !Self.gameIsThere(s.titleID) else { closeSession(); return }
        if s.configPatched { _ = Self.patchConfig(seconds: s.configOriginalBootSeconds) }
        persist(nil)
        RunJournal.app("médecin automatique : le jeu est supprimé, sa recherche est fermée (\(s.titleID))")
    }

    /// « Appliquer » on a known fix: its candidates turned off, the rest kept.
    func applyKnown(_ offer: Offer) -> (text: String, ok: Bool) {
        guard !offer.known.isEmpty else { return ("", false) }
        let ids = Set(offer.known.map(\.id))
        var mask: UInt32 = 0
        for (i, c) in offer.candidates.enumerated() where !ids.contains(c.id) { mask |= UInt32(1) << UInt32(i) }
        let titleID = offer.titleID
        guard FlagDoctorLogic.apply(mask: mask, candidates: offer.candidates, to: GameStore(titleID: titleID)) else {
            library?.reloadFlags(of: titleID)
            return (String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé."), false)
        }
        library?.reloadFlags(of: titleID)
        remember(signature: offer.report.signature, turnOff: offer.known, titleID: titleID)
        dismissed.insert(dismissKey(offer.report))
        revision += 1
        RunJournal.app("médecin automatique : correctif connu appliqué à \(titleID) — désactivé : \(offer.known.map(\.id).joined(separator: ", "))")
        return (String(localized: "Correctif appliqué : ce jeu tourne désormais sans \(Self.list(offer.known))."), true)
    }

    // MARK: Words

    static func list(_ cs: [FlagCandidate]) -> String {
        cs.map { "« \($0.label) »" }.joined(separator: ", ")
    }

    /// What one test boot runs with, for the journal (ids, not shown to the player).
    private static func maskText(_ mask: UInt32, _ s: FlagDoctorSession) -> String {
        let on = FlagDoctorLogic.members(mask, of: s.candidates).map(\.id)
        return on.isEmpty ? "aucun" : on.joined(separator: ", ")
    }

    /// What one test boot runs with, for the player.
    static func trialText(_ mask: UInt32, _ s: FlagDoctorSession) -> String {
        let on = FlagDoctorLogic.members(mask, of: s.candidates)
        let off = FlagDoctorLogic.members(FlagDoctorLogic.fullMask(s.candidates.count) & ~mask, of: s.candidates)
        if on.isEmpty { return String(localized: "sans aucun réglage expérimental") }
        if off.isEmpty { return String(localized: "avec tous les réglages expérimentaux") }
        return String(localized: "avec \(list(on)), sans \(list(off))")
    }

    static func outcomeText(_ o: FlagBisect.Outcome, seconds: Int?, target: Int) -> String {
        switch o {
        case .pass: return String(localized: "le jeu a tenu \(target) s")
        case .fail: return String(localized: "même plantage")
        case .otherFailure: return String(localized: "autre problème")
        case .unresolved: return String(localized: "non concluant, à refaire")
        }
    }
}
