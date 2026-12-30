import Foundation
import UIKit

/// The run journal: the marker a run writes before it starts, the verdict on the previous one, and
/// the heartbeat that makes a truncation readable.
///
/// The chain dies in ways that leave no line of its own — the kernel kills the process (Jetsam), the
/// app is suspended and torn down, the OS watchdog fires.  The reference app answered that with
/// `gameapp.running` plus `ibuilder_classify_previous_run_exit`; this is the same, in Swift, so the
/// next launch can say *why* the log stops.
enum RunJournal {
    static let fm = FileManager.default
    static var docs: URL { Engine.documents }
    static var marker: URL { docs.appendingPathComponent("gameapp.running") }
    static var stageFile: URL { docs.appendingPathComponent("gameapp.stage") }
    static var chainLog: URL { docs.appendingPathComponent("gameapp.chain.log") }
    /// What each stage of a build says (`ibuilder_pipeline::layout::STAGES_LOG`)
    static var stagesLog: URL { docs.appendingPathComponent("pipeline.stages.log") }
    static var guestLog: URL { docs.appendingPathComponent("gameapp.guest.log") }
    static var eventsLog: URL { docs.appendingPathComponent("gameapp.events.ndjson") }

    /// Structured lifecycle event written by `session_events.c` when `DM_EVENTS` is set.
    struct SessionEvent: Equatable {
        let ev: String
        let titleId: String
        let outcome: String
        let timestamp: TimeInterval
        /// the `exit_code` of an end line that has one: 87 is the engine's stop for want of disk, not a crash of the game
        var exitCode: Int? = nil

        var outcomeLabel: String {
            switch outcome {
            case "quit": return String(localized: "Sortie propre")
            case "crash": return exitCode == 87 ? String(localized: "Plus de place") : String(localized: "Plantage")
            case "gpu_lost": return String(localized: "GPU perdu")
            case "boot_failed": return String(localized: "Échec au démarrage")
            default: return ev == "start" ? String(localized: "Session interrompue") : outcome
            }
        }

        var summaryLine: String {
            let tid = titleId.isEmpty ? "-" : titleId
            return "\(outcomeLabel) (\(tid))"
        }
    }

    static func latestSessionEvent(from text: String) -> SessionEvent? {
        for raw in text.split(whereSeparator: \.isNewline).reversed() {
            let line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !line.isEmpty,
                  let data = line.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let ev = obj["ev"] as? String else { continue }
            // the engine names the game on the `start` line only: an `end` line is that of the start with the same pid
            let tid = (obj["title_id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? (obj["pid"] as? Int).flatMap { FlagDoctorLogic.sessionTitle(pid: $0, in: text) } ?? ""
            let outcome = (obj["outcome"] as? String) ?? ""
            let ts = (obj["t"] as? Double) ?? Double((obj["t"] as? Int64) ?? 0)
            return SessionEvent(ev: ev, titleId: tid, outcome: outcome, timestamp: ts, exitCode: obj["exit_code"] as? Int)
        }
        return nil
    }

    static func latestSessionEvent() -> SessionEvent? {
        latestSessionEvent(from: tailText(eventsLog))
    }

    static var running: Bool { fm.fileExists(atPath: marker.path) }

    // MARK: - Around a run

    /// `bootOnly`: a game's boot (Play), not a build: the marker says `bootonly=1`, so a kill during play is judged as the game's end (the
    /// flag doctor, the engine host on trial) and never offered as a build to resume.
    /// `program`: the program of a collection this boot starts, written as `program=` when it is not the launcher (0).
    static func begin(game: String?, bootOnly: Bool = false, content: String? = nil, program: Int = 0) {
        let rc = ibuilder_begin_run(docs.path, game ?? "", bootOnly ? 1 : 0)
        if rc != 0 { app("le marqueur de run n'a pas pu être écrit (code \(rc))") }
        var extra: [String] = []
        if let content, !content.isEmpty { extra.append("content=\(content)") }
        if program > 0 { extra.append("program=\(program)") }
        if !extra.isEmpty, let existing = try? String(contentsOf: marker, encoding: .utf8) {
            let suffix = (existing.hasSuffix("\n") ? "" : "\n") + extra.joined(separator: "\n") + "\n"
            try? (existing + suffix).write(to: marker, atomically: true, encoding: .utf8)
        }
        app("run commencé (pid \(ProcessInfo.processInfo.processIdentifier))")
    }

    /// The program a run marker says it booted (`begin`), 0 when it says none.
    static func markerProgram(_ markerText: String) -> Int {
        markerText.split(separator: "\n").lazy.compactMap { $0.hasPrefix("program=") ? Int($0.dropFirst("program=".count)) : nil }.first ?? 0
    }

    static func finish() {
        ibuilder_finish_run(docs.path)
        app("run terminé proprement")
    }

    /// One line the app itself adds to the chain log: the only trace a later launch can trust when
    /// the library had no chance to write its own.
    static func app(_ text: String) { append("[app] \(text)", to: chainLog) }

    /// Called from many queues (and the library writes the same files): `O_APPEND` makes
    /// each write land at the end as one piece, where a seek then a write from two writers put both lines at the same offset.
    private static func append(_ line: String, to file: URL) {
        let data = Data((line + "\n").utf8)
        let fd = open(file.path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0o644)
        guard fd >= 0 else { return }
        defer { close(fd) }
        data.withUnsafeBytes { buf in
            guard var p = buf.baseAddress else { return }
            var left = buf.count
            while left > 0 {
                let n = write(fd, p, left)
                if n < 0 { if errno == EINTR { continue }; return }
                p += n
                left -= n
            }
        }
    }

    private static let isoFormatter = ISO8601DateFormatter()

    static func beat(_ extra: String) {
        let mem = Engine.memoryLine
        app("vivant \(isoFormatter.string(from: Date())) · \(mem) · chaleur \(thermalWord(ProcessInfo.processInfo.thermalState)) · \(extra)")
    }

    /// The thermal state in the heartbeat: a build that slows down mid-way (« 300 shaders a second, then 110 ») says whether iOS throttled it.
    static func thermalWord(_ s: ProcessInfo.ThermalState) -> String {
        switch s {
        case .nominal: return "normale"
        case .fair: return "tiède"
        case .serious: return "élevée (ralenti)"
        case .critical: return "critique (ralenti)"
        @unknown default: return "inconnue"
        }
    }

    static func rotateLogs() {
        let now = Int64(Date().timeIntervalSince1970)
        _ = docs.path.withCString { d in
            _ = ibuilder_logs_mark(d, now)
            _ = "pipeline.stages.log".withCString { ibuilder_log_trim(d, $0, now) }
            _ = "gameapp.chain.log".withCString { ibuilder_log_trim(d, $0, now) }
        }
    }

    // MARK: - The verdict on the run that did not finish

    /// The guest log's last `[dm] received <cause>: graceful exit` line (empty when it holds none):
    /// what tells a game that ended itself (`svcExitProcess`) from a kill. The library reads the log
    /// from its end (`state::last_exit_cause_of`), so both sides apply one rule.
    static func lastExitCause() -> String {
        var buf = [CChar](repeating: 0, count: 512)
        let rc = guestLog.path.withCString { p in
            ibuilder_last_exit_cause(p, &buf, Int32(buf.count))
        }
        return rc == 1 ? String(cString: buf) : ""
    }

    /// The chain log's last line that belongs to the previous run (empty when it holds none). The app
    /// writes its own `[app]` lines there at launch, before the verdict: the raw last line would be one
    /// of them, and every quit or crash would read as a kill (`state::last_run_line_of` skips them).
    static func lastRunLine() -> String {
        var buf = [CChar](repeating: 0, count: 1024)
        let rc = chainLog.path.withCString { p in
            ibuilder_last_run_line(p, &buf, Int32(buf.count))
        }
        return rc == 1 ? String(cString: buf) : ""
    }

    struct Verdict {
        /// the container file the killed run was building (`game=` of its marker), empty for a run that named none
        var game = ""
        let code: Int32
        let kind: String
        var summary: String { DecisionJournalLogic.runEnd(kind) }

        /// The run ended the way it was meant to (its time limit, the player's Quit, the game's own exit): nothing to announce.
        var endedCleanly: Bool { code == 0 || code == 1 || code == 5 }
        /// The game itself crashed (IBUILDER_PREV_FAULT_IN_GUEST): iOS did not end it.
        var gameCrashed: Bool { code == 3 }
        /// The engine stopped the game: the device had no room left for its memory files.
        var diskFull = false
        /// what the engine's stop line said (`diskFull` only), nil when the guest log has none
        var stop: DiskRoomLogic.StopFigures? = nil

        /// The line the library shows about it.
        var notice: String {
            if diskFull { return String(localized: "Le jeu a été arrêté : plus de place sur l'appareil. Voir le log.") }
            return gameCrashed ? String(localized: "Le jeu a planté au dernier lancement — voir le log")
                               : String(localized: "iOS a mis fin au dernier run (\(kindText)) — voir le log")
        }

        /// `kind` for the screen: `kind` itself stays French, it is what the journal and `.diag` carry.
        var kindText: String {
            switch kind {
            case "fin conçue": String(localized: "fin conçue")
            case "fin joueur": String(localized: "fin joueur")
            case "fin sans sortie propre": String(localized: "fin sans sortie propre")
            case "faute dans l'invité": String(localized: "faute dans l'invité")
            case "sortie du jeu": String(localized: "sortie du jeu")
            case "tué ou inconnu": String(localized: "tué ou inconnu")
            case "plus de place": String(localized: "plus de place")
            default: kind
            }
        }
    }

    /// Reads `gameapp.running` (written by `begin`), classifies the run that left it, then keeps the
    /// marker as `gameapp.running.last` so the verdict is shown once and the evidence stays.
    ///
    /// Once per process: a later call (a library shown again, a sheet's state) would read the marker of this process's own build or game and
    /// judge it killed.  A marker this process wrote is never judged either.
    static func previousRun() -> Verdict? {
        guard !launchChecked else { return nil }
        launchChecked = true
        let shortRuns = UserDefaults.standard.integer(forKey: shortRestartsKey)
        UserDefaults.standard.removeObject(forKey: shortRestartsKey)   // in a row: any other end starts again from zero
        guard running,
              FlagDoctorLogic.markerPID((try? String(contentsOf: marker, encoding: .utf8)) ?? "") != ProcessInfo.processInfo.processIdentifier else {
            HostStore.reconcileAtLaunch(code: -1) // no run left a marker: a boot that returned still says so in boot.marker
            return nil
        }
        let markerText = (try? String(contentsOf: marker, encoding: .utf8)) ?? ""
        let game = markerText.split(separator: "\n").compactMap { l -> String? in
            guard l.hasPrefix("game=") else { return nil }
            return String(l.dropFirst("game=".count)).trimmingCharacters(in: .whitespaces)
        }.first ?? ""
        // Multi-program collection handoff: `hle_oe.c` writes `program.bin` and exits the process via `_exit(0)`
        // before `RunJournal.finish()` can run. That is an intentional program switch, not a crash.
        if let handoff = ProgramSwitch.pendingHandoff(documentsDir: docs),
           !game.isEmpty,
           handoff.titleID.caseInsensitiveCompare(game) == .orderedSame,
           !RelaunchGuardStore.hasPendingMarker(documentsDir: docs),   // « Appliquer et quitter » wrote it: that quit is judged like any other
           ProgramSwitch.recordWrittenAfter(marker: marker, documentsDir: docs) {
            lastRunWasProgramHandoff = true
            HostStore.reconcileAtLaunch(code: 0)
            retireMarker()
            app("run précédent : bascule de programme en attente (programme \(handoff.programIndex)) pour \(handoff.titleID)")
            return nil
        }
        // the cause the guest itself logged: without it, a game that ended itself and then let the
        // host write more lines is read as a kill, and the OTA host on trial is counted an
        // abnormal start for it (`Store::reconcile`)
        let cause = lastExitCause()
        // a game of one program that restarted itself: neither a crash nor an end, `RootView` boots it again as it does a program switch
        if FlagDoctorLogic.markerIsBootOnly(markerText), !game.isEmpty, RelaunchGuardLogic.restartedItself(exitCause: cause),
           let started = modified(marker), let ended = modified(guestLog),
           case let restart = RelaunchGuardLogic.selfRestart(startedAt: started, endedAt: ended, now: Date().timeIntervalSince1970, shortRuns: shortRuns), restart.isThisRun {
            UserDefaults.standard.set(restart.shortRuns, forKey: shortRestartsKey)
            if restart.relaunch { lastRunRestartedGame = game.uppercased() }
            HostStore.reconcileAtLaunch(code: 5)   // the game's own exit
            retireMarker()
            app("run précédent : le jeu a demandé son redémarrage (\(cause)) : \(game)\(restart.relaunch ? "" : " ; pas de relance directe (trop ancien, ou plusieurs redémarrages à la suite)")")
            return nil
        }
        let stageLine = tail(stageFile)
        let chainLast = lastRunLine()
        let guestLast = tail(guestLog)
        var code = ibuilder_classify_previous_run_exit(
            stageLine.isEmpty ? nil : stageLine,
            chainLast.isEmpty ? nil : chainLast,
            guestLast.isEmpty ? nil : guestLast,
            cause.isEmpty ? nil : cause)
        // The engine leaves the process itself after an abort of the game or with no disk left, and writes no line of it: that read as a kill by
        // iOS.  An abort is the game's fault; a full disk is neither a fault nor a failed start of the engine host (2: nothing concluded of it).
        var diskFull = false
        var stop: DiskRoomLogic.StopFigures?
        if code == 4, let pid = FlagDoctorLogic.markerPID(markerText), let started = FlagDoctorLogic.markerStart(markerText) {
            switch CrashDoctorLogic.selfStop(events: tailText(eventsLog), pid: pid, since: started.timeIntervalSince1970) {
            case .abort: code = 3
            case .diskFull: (code, diskFull) = (2, true)
                stop = DiskRoomLogic.stopFigures(guestLogURL: guestLog, pid: pid)
            case nil: break
            }
        }
        // the engine host's own verdict (OTA): the boot marker + this classification confirm the host on trial or count a failed start
        HostStore.reconcileAtLaunch(code: code)

        let kind: String
        switch code {
        case 0: kind = "fin conçue"
        case 1: kind = "fin joueur"
        case 2: kind = diskFull ? "plus de place" : "fin sans sortie propre"
        case 3: kind = "faute dans l'invité"
        case 5: kind = "sortie du jeu"
        default: kind = "tué ou inconnu"
        }
        // « Pourquoi ? » (one line a launch: the core's own line of the launch keeps the file within its bound)
        append("\(Int(Date().timeIntervalSince1970))\texit\trun=\(kind)\tstage=\(stageLine)", to: docs.appendingPathComponent(DecisionJournalLogic.fileName))

        // A BUILD that did not finish (not a boot, not a clean end): the note the Library's « Reprendre » reads (System/ResumeBuild.swift).
        if code != 0, code != 1, code != 5 {
            ResumeBuild.record(markerText: markerText, stageLine: stageLine, signal: ResumeBuild.signalName(from: chainLast))
        }

        retireMarker()
        app("run précédent : \(kind) (code \(code)) — marqueur gardé dans gameapp.running.last")
        let verdict = Verdict(game: game, code: code, kind: kind, diskFull: diskFull, stop: stop)
        lastVerdict = verdict
        return verdict
    }

    /// Keep the evidence, drop the marker so the verdict is not repeated forever.
    private static func retireMarker() {
        let kept = docs.appendingPathComponent("gameapp.running.last")
        try? fm.removeItem(at: kept)
        try? fm.moveItem(at: marker, to: kept)
    }

    private nonisolated(unsafe) static var launchChecked = false

    /// How many runs in a row ended by the game's own restart within a minute (`RelaunchGuardLogic.selfRestart`).
    private static let shortRestartsKey = "self_restart_short_runs"

    private static func modified(_ url: URL) -> TimeInterval? {
        ((try? fm.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date)?.timeIntervalSince1970
    }

    /// Whether `previousRun()` found that the last run ended in an in-game program switch (`program.bin` written during that run): the only
    /// case `RootView` boots the chosen program by itself. A `program.bin` left from an earlier run (the process died before the boot read it)
    /// is not one, so a game that dies early is not booted again on every app open.
    private(set) nonisolated(unsafe) static var lastRunWasProgramHandoff = false

    /// The title id of the game whose last run ended because it asked for its own restart (`RelaunchGuardLogic.restartedItself`), as `previousRun()` found it.
    private(set) nonisolated(unsafe) static var lastRunRestartedGame: String?

    /// The verdict of this launch's `previousRun()`, kept for the Crash Doctor (the marker itself is consumed once).
    private(set) nonisolated(unsafe) static var lastVerdict: Verdict?

    /// The last `bytes` bytes of a file as text (the logs are megabytes), with the partial first line dropped.
    nonisolated static func tailText(_ url: URL, bytes: Int = 64 * 1024) -> String {
        guard let h = try? FileHandle(forReadingFrom: url) else { return "" }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        let from = size > UInt64(bytes) ? size - UInt64(bytes) : 0
        try? h.seek(toOffset: from)
        let data = (try? h.readToEnd()) ?? Data()
        var text = String(decoding: data, as: UTF8.self)
        if from > 0, let nl = text.firstIndex(of: "\n") { text = String(text[text.index(after: nl)...]) }
        return text
    }

    /// The last non-empty line of a file, reading its tail only (the logs are megabytes).
    static func tail(_ url: URL, bytes: Int = 16 * 1024) -> String {
        guard let h = try? FileHandle(forReadingFrom: url) else { return "" }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        let from = size > UInt64(bytes) ? size - UInt64(bytes) : 0
        try? h.seek(toOffset: from)
        let data = (try? h.readToEnd()) ?? Data()
        let text = String(decoding: data, as: UTF8.self)
        return text.split(separator: "\n").last.map(String.init) ?? ""
    }
}

/// Keeps the screen on and an assertion alive while a build runs, and records why it ended if iOS
/// takes the time back: a build that is suspended and then killed leaves *that* line.
@MainActor
final class BuildSession {
    private var assertion: UIBackgroundTaskIdentifier = .invalid
    private var holding = false
    private var activeObserver: NSObjectProtocol?

    func hold(_ why: String) {
        holding = true
        ScreenAwake.hold("build")
        if activeObserver == nil {
            activeObserver = NotificationCenter.default.addObserver(
                forName: UIApplication.didBecomeActiveNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.reacquireIfNeeded() }
            }
        }
        RunJournal.app("écran maintenu allumé ; assertion d'arrière-plan demandée (\(why))")
        acquireAssertion()
    }

    private func reacquireIfNeeded() {
        guard holding, assertion == .invalid else { return }
        acquireAssertion()
    }

    private func acquireAssertion() {
        endAssertion()
        assertion = UIApplication.shared.beginBackgroundTask(withName: "ibuildernx.build") { [weak self] in
            MainActor.assumeIsolated {
                guard let self else { return }
                if BackgroundBuild.shared.isActive {
                    RunJournal.app("l'assertion d'arrière-plan a expiré ; la tâche iOS 26 continue le build")
                    self.endAssertion()
                } else {
                    let paused = BackgroundBuild.shared.noteBackgroundAssertionExpired()
                    let inForeground = UIApplication.shared.applicationState == .active
                    if BackgroundBuildState.fallbackPauseOnAssertionExpiry(pausedByState: paused, inForeground: inForeground,
                                                                           stopAlreadyRequested: ibuilder_stop_requested() != Int32(IBUILDER_STOP_NONE)) {
                        ChainRunner.requestSystemPause()
                    }
                    RunJournal.app(paused || !inForeground
                                   ? "l'assertion d'arrière-plan a expiré : pause demandée, iOS va suspendre l'app"
                                   : "l'assertion d'arrière-plan a expiré alors que l'app est au premier plan : le build continue")
                    self.endAssertion()
                    // still in the foreground: a fresh assertion covers the next trip to the background (didBecomeActive will not come)
                    if !paused, inForeground { DispatchQueue.main.async { [weak self] in self?.reacquireIfNeeded() } }
                }
            }
        }
    }

    private func endAssertion() {
        guard assertion != .invalid else { return }
        UIApplication.shared.endBackgroundTask(assertion)
        assertion = .invalid
    }

    func release() {
        holding = false
        if let activeObserver {
            NotificationCenter.default.removeObserver(activeObserver)
            self.activeObserver = nil
        }
        ScreenAwake.release("build")
        endAssertion()
    }
}
