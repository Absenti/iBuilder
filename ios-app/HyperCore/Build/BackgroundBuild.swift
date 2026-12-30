import BackgroundTasks
import Foundation
import UIKit

/// A build keeps running when the user leaves the app: iOS 26's `BGContinuedProcessingTask` (`GameAppBackground.cs` of the reference app).
///
/// The build asks the system, from the foreground (the person just tapped), for a continued-processing task; the system lets the process run
/// on after the app goes to the background and shows its own progress UI (title, subtitle, a bar from the task's `Progress`) on the lock screen
/// and in the Dynamic Island.  That UI is the system's: no ActivityKit extension, hence no second App ID on a free sideloading account.
///
/// Why the rules are what they are (all from the reference app's field reports, 0085):
///  * the request is `.fail`: a build that cannot start NOW is not queued behind an unknown load; the build simply runs as before, foreground only
///    (`BuildSession`'s `beginBackgroundTask` stays under it as the fallback).  Resources stay default (CPU): the GPU variant needs an entitlement a
///    sideloading profile cannot carry;
///  * the identifier is `<prefix>.build.<n>`, the prefix of Info.plist's `….build.*` (`BackgroundTaskIDs`: not the bundle id, which SideStore suffixes) and `UIBackgroundModes` has `processing`.  A handler is
///    registered once per identifier, just before its submit (a second registration of an identifier kills the app, hence the counter);
///  * the task must report progress or the scheduler expires it as stalled.  Stage 1 can read a 26 GB package without a number that moves, so the
///    units follow the build's fraction, never go back, and gain one unit every 3 s without news, never past the end of the stage in progress;
///  * on expiration the system ends the TASK, not the process.  During the shader translation the build is asked to pause (it stops after the shader in
///    hand, nothing is thrown away); elsewhere nothing can stop mid-step and the build goes on while iOS lets the process live.  A pause iOS asked
///    for that has not taken effect is withdrawn when the person comes back.
/// Where it is not available (before iOS 26, a simulator that refuses it, the system saying no) the build says so in its log and runs as it always did.
@MainActor
final class BackgroundBuild {
    static let shared = BackgroundBuild()

    /// What the task is told about the build: the fraction 0...1, the step, and whether the shaders are being translated.
    struct Snapshot {
        var fraction: Double
        var stageIndex: Int
        var stageCount: Int
        var text: String
    }

    private static let units: Int64 = 10_000
    /// Maximum seconds we hold an expired `BGContinuedProcessingTask` while stage 3 unwinds its in-flight shader before calling `setTaskCompleted(success: false)`.
    private static let expiryGraceSeconds: TimeInterval = 4
    /// Safety cap for keeping an active `BGContinuedProcessingTask` alive between two queued games if no next build claims it.
    private static let queueHandoffTimeoutSeconds: TimeInterval = 10
    private var counter = 0
    private var state = BackgroundBuildState()
    private var heartbeat: Timer?
    private var expiryDeadline: Timer?
    private var handoffDeadline: Timer?
    private var provider: (() -> Snapshot)?
    /// Set by `BuildQueue`: true when `autostart` is on and another game is queued behind the one finishing now.
    var shouldKeepTaskForQueue: (() -> Bool)?
    /// Set by `BuildQueue`: called when an automatic resume after an iOS background pause (`rc == 131`) cannot restart.
    var onAutoResumeFailed: ((_ container: String?, _ note: String) -> Void)?
    private var lastUnits: Int64 = 0
    private var lastAdvance = Date()
    private var lastSubtitle = ""
    private var currentTitle = ""
    private var submittedAt = Date()
    private var cpuAtSubmit: Double = 0
    private var resumeHandler: (() -> Void)?
    private var observer: NSObjectProtocol?
    private var resignObserver: NSObjectProtocol?
    /// Held as `Any`: `BGContinuedProcessingTask` exists from iOS 26 only.
    private var task: Any?
    /// An expired `BGContinuedProcessingTask` kept briefly while stage 3 finishes its shader in hand and flushes its cache (`end()` completes it immediately; `expiryDeadline` caps the wait).
    private var pendingExpiredTask: Any?

    /// A state the UI and the journal can say: why the background task is or is not there.
    private(set) var status = String(localized: "pas encore demandée")

    /// Sets the on-screen `status` (localized) and journals the French line (logs stay French).
    private func note(_ ui: String, log: String) {
        status = ui
        RunJournal.app("arrière-plan : \(log)")
    }

    static var available: Bool {
        if #available(iOS 26.0, *) { return true }
        return false
    }

    /// True while iOS 26's `BGContinuedProcessingTask` is actively keeping the build alive.
    var isActive: Bool { task != nil }

    static var prefix: String { BackgroundTaskIDs.prefix(family: "build") }

    // MARK: The build's start and end

    /// Asks the system to keep this build running in the background.  Never throws, never blocks the build.
    func begin(title: String, provider: @escaping () -> Snapshot, onResume: (() -> Void)? = nil) {
        self.provider = provider
        self.resumeHandler = onResume
        self.currentTitle = title
        handoffDeadline?.invalidate(); handoffDeadline = nil
        completePendingExpiredTask()
        if let observer { NotificationCenter.default.removeObserver(observer); self.observer = nil }
        if let resignObserver { NotificationCenter.default.removeObserver(resignObserver); self.resignObserver = nil }
        let beginAction = state.beginForBuild()
        observer = NotificationCenter.default.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.cameBack() }
        }
        resignObserver = NotificationCenter.default.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.appWillResign() }
        }
        lastUnits = 0
        lastAdvance = Date()
        lastSubtitle = ""
        ProgressNotification.shared.requestPermissionIfNotDetermined()
        heartbeat?.invalidate()
        heartbeat = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        guard #available(iOS 26.0, *) else {
            note(String(localized: "indisponible avant iOS 26 : le build continue tant qu'iOS garde l'app"),
                 log: "indisponible avant iOS 26 : le build continue tant qu'iOS garde l'app")
            return
        }
        if beginAction == .reuseActiveTask, let continued = task as? BGContinuedProcessingTask, let id = state.currentTaskID {
            continued.progress.completedUnitCount = 0
            continued.updateTitle(String(localized: "Build de \(title)"), subtitle: String(localized: "Démarrage"))
            status = String(localized: "acceptée par iOS : la progression est sur l'écran verrouillé")
            RunJournal.app("arrière-plan : tâche \(id) réutilisée pour \(title)")
            tick()
            return
        }
        submitTask(title: title, now: Date().timeIntervalSinceReferenceDate, retryOnFailure: true)
    }

    @available(iOS 26.0, *)
    private func submitTask(title: String, now: TimeInterval, retryOnFailure: Bool) {
        guard state.currentTaskID == nil else { return }
        counter += 1
        let id = Self.prefix + String(counter)
        // each submitted identifier is registered once, itself (the wildcard string is refused by the system as « not advertised »)
        let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: id, using: nil) { [weak self] t in
            guard let continued = t as? BGContinuedProcessingTask else { t.setTaskCompleted(success: false); return }
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.started(continued, id: id) } }
        }
        guard registered else {
            note(String(localized: "le système a refusé l'enregistrement de la tâche (identifiant absent d'Info.plist ?)"),
                 log: "le système a refusé l'enregistrement de la tâche (identifiant absent d'Info.plist ?)")
            return
        }
        let request = BGContinuedProcessingTaskRequest(identifier: id, title: String(localized: "Build de \(title)"), subtitle: String(localized: "Démarrage"))
        request.strategy = .fail
        state.submitted(id: id, now: now)
        submittedAt = Date()
        cpuAtSubmit = Self.cpuSeconds()
        status = String(localized: "demandée au système")
        RunJournal.app("arrière-plan : tâche \(id) demandée")
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            state.submitFailed(id: id, keepRetrying: retryOnFailure, now: now)
            let code = (error as NSError).code
            note(String(localized: "le build ne tourne que si l'app reste ouverte (\(code) : \(error.localizedDescription))"),
                 log: "le build ne tourne que si l'app reste ouverte (\(code) : \(error.localizedDescription))")
        }
    }

    @available(iOS 26.0, *)
    private func started(_ continued: BGContinuedProcessingTask, id: String) {
        guard state.started(id: id) else { continued.setTaskCompleted(success: true); return }   // the build ended before the system got here
        task = continued
        continued.progress.totalUnitCount = Self.units
        continued.progress.completedUnitCount = lastUnits
        continued.expirationHandler = { [weak self] in
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.expired(id: id) } }
        }
        let s = Int(Date().timeIntervalSince(submittedAt))
        status = String(localized: "acceptée par iOS : la progression est sur l'écran verrouillé")
        RunJournal.app("arrière-plan : tâche \(id) acceptée et démarrée par iOS \(s) s après sa demande")
        heartbeat?.invalidate()
        heartbeat = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        tick()
    }

    /// Feeds the system's progress UI and notification bar.  Called each second while the build runs.
    private func tick() {
        guard let snap = provider?() else { return }
        let pct = Int(max(0, min(1, snap.fraction)) * 100)
        let heat = BuildHeat.shortLabel(BuildHeat.state)
        let rawStage = snap.text.isEmpty ? String(localized: "Démarrage") : StageTextLogic.shown(snap.text)
        let base = snap.stageCount > 0 ? "\(snap.stageIndex)/\(snap.stageCount) · \(rawStage)" : rawStage

        ProgressNotification.shared.update(
            .build,
            title: String(localized: "Build de \(currentTitle) · \(pct) %"),
            body: "\(base) · \(heat)",
            pct: pct,
            fraction: snap.fraction
        )

        guard #available(iOS 26.0, *) else { return }
        guard let continued = task as? BGContinuedProcessingTask else {
            let now = Date().timeIntervalSinceReferenceDate
            if state.shouldResubmitInForeground(inForeground: UIApplication.shared.applicationState == .active, now: now) {
                submitTask(title: currentTitle, now: now, retryOnFailure: true)
            }
            return
        }
        let real = Int64(max(0, min(1, snap.fraction)) * Double(Self.units))
        let end = Self.stageEndUnits(index: snap.stageIndex, count: snap.stageCount)
        var next = max(lastUnits, real)
        if next == lastUnits, Date().timeIntervalSince(lastAdvance) >= 3, lastUnits + 1 < end { next = lastUnits + 1 }
        if next != lastUnits { lastUnits = next; lastAdvance = Date(); continued.progress.completedUnitCount = next }
        var step = "\(pct) % · \(base) · \(heat)"
        if step.count > 80 { step = String(step.prefix(80)) }
        if step != lastSubtitle {
            lastSubtitle = step
            continued.updateTitle(continued.title, subtitle: step)
        }
    }

    /// The processor time of this process so far, in seconds.
    private static func cpuSeconds() -> Double {
        var u = rusage()
        guard getrusage(RUSAGE_SELF, &u) == 0 else { return 0 }
        return Double(u.ru_utime.tv_sec + u.ru_stime.tv_sec) + Double(u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1_000_000
    }

    /// iOS does not say why it takes a task back: what it may have looked at, for the journal.
    private static func conditions(since cpu: Double, seconds: Int) -> String {
        let used = seconds > 0 ? Int((cpuSeconds() - cpu) / Double(seconds) * 100) : 0
        let low = ProcessInfo.processInfo.isLowPowerModeEnabled ? "oui" : "non"
        return "processeur \(used) % d'un cœur en moyenne, \(BuildHeat.shortLabel(BuildHeat.state)), économie d'énergie : \(low)"
    }

    /// Where the stage in progress ends, in units (the cap of the heartbeat).
    static func stageEndUnits(index: Int, count: Int) -> Int64 {
        guard count > 0, index >= 1 else { return units / 50 }
        if index >= count { return units }
        var p = ibuilder_stage()
        guard ibuilder_parse_stage("stage \(index + 1)/\(count): x", &p) != 0 else { return units }
        return Int64(p.fraction * Double(units))
    }

    @available(iOS 26.0, *)
    private func expired(id: String) {
        let expiredTask = task as? BGContinuedProcessingTask
        let snap = provider?()
        let inShaders = (snap?.text.contains("shaders)") ?? false)
            || (snap?.text.contains("reading the game's shaders") ?? false)
            || (snap?.text.contains("shader post-rewrites") ?? false)
        let after = Int(Date().timeIntervalSince(submittedAt))
        let inForeground = UIApplication.shared.applicationState == .active
        let stopAlready = ibuilder_stop_requested() != Int32(IBUILDER_STOP_NONE)
        let action = state.expired(id: id, inForeground: inForeground, inShaders: inShaders, stopAlreadyRequested: stopAlready, now: Date().timeIntervalSinceReferenceDate)
        guard action != .ignore else { return }
        handoffDeadline?.invalidate(); handoffDeadline = nil
        task = nil
        switch action {
        case .ignore:
            return
        case .pauseInBackgroundDeferCompletion:
            // the translation stops after the shader in hand and keeps everything; hold the expired task briefly so Rust can flush and unwind before iOS suspends us
            heartbeat?.invalidate(); heartbeat = nil
            ChainRunner.requestSystemPause()
            status = String(localized: "iOS a terminé la tâche : le build se met en pause après le shader en cours")
            RunJournal.app("arrière-plan : iOS a expiré la tâche \(id) \(after) s après sa demande (\(snap?.text ?? "")) : pause demandée, rien n'est jeté ; \(Self.conditions(since: cpuAtSubmit, seconds: after))")
            BuildQueue.postPausedBySystem(name: currentTitle)
            if let expiredTask {
                expiredTask.expirationHandler = nil
                pendingExpiredTask = expiredTask
                expiryDeadline?.invalidate()
                expiryDeadline = Timer.scheduledTimer(withTimeInterval: Self.expiryGraceSeconds, repeats: false) { [weak self] _ in
                    MainActor.assumeIsolated { self?.completePendingExpiredTask() }
                }
            }
        case .continueInForegroundCompleteNow:
            // app is already open in foreground: iOS ends only the background task, never pause a foreground build (and keep heartbeat for live notifications)
            status = String(localized: "iOS a terminé la tâche : le build continue tant qu'iOS garde l'app")
            RunJournal.app("arrière-plan : iOS a expiré la tâche \(id) \(after) s après sa demande (\(snap?.text ?? "")) alors que l'app est au premier plan : le build continue")
            expiredTask?.expirationHandler = nil
            expiredTask?.setTaskCompleted(success: false)
        case .continueUnpausableCompleteNow:
            heartbeat?.invalidate(); heartbeat = nil
            status = String(localized: "iOS a terminé la tâche : le build continue tant qu'iOS garde l'app")
            RunJournal.app("arrière-plan : iOS a expiré la tâche \(id) \(after) s après sa demande (\(snap?.text ?? "")) : cette étape ne peut pas s'arrêter, le build continue")
            expiredTask?.expirationHandler = nil
            expiredTask?.setTaskCompleted(success: false)
        }
    }

    /// Called by `BuildSession` when the fallback `beginBackgroundTask` assertion expires without an active `BGContinuedProcessingTask`.
    /// Returns true if a pause + foreground auto-resume was requested for the active build.
    @discardableResult
    func noteBackgroundAssertionExpired() -> Bool {
        let inForeground = UIApplication.shared.applicationState == .active
        let stopAlready = ibuilder_stop_requested() != Int32(IBUILDER_STOP_NONE)
        guard state.backgroundAssertionExpired(inForeground: inForeground, stopAlreadyRequested: stopAlready) == .pauseAndAutoResume else {
            return false
        }
        ChainRunner.requestSystemPause()
        BuildQueue.postPausedBySystem(name: currentTitle)
        status = String(localized: "iOS a terminé la tâche : le build se met en pause après le shader en cours")
        return true
    }

    /// « Pause » or « Annuler » from the player (`ChainRunner.stop`).
    func playerStopped() { state.playerStopped() }

    private func completePendingExpiredTask() {
        expiryDeadline?.invalidate()
        expiryDeadline = nil
        if #available(iOS 26.0, *), let expiredTask = pendingExpiredTask as? BGContinuedProcessingTask {
            pendingExpiredTask = nil
            expiredTask.expirationHandler = nil
            expiredTask.setTaskCompleted(success: false)
        } else {
            pendingExpiredTask = nil
        }
    }

    /// One last attempt to obtain a continued-processing task right before leaving the app when a transfer or earlier refusal left the build without one.
    private func appWillResign() {
        guard #available(iOS 26.0, *), task == nil, state.shouldResubmitOnResign else { return }
        submitTask(title: currentTitle, now: Date().timeIntervalSinceReferenceDate, retryOnFailure: true)
    }

    private func removeObservers() {
        if let observer { NotificationCenter.default.removeObserver(observer); self.observer = nil }
        if let resignObserver { NotificationCenter.default.removeObserver(resignObserver); self.resignObserver = nil }
    }

    /// Back in the app: once `expired()` has asked the Rust workers to pause, do NOT clear the stop flag
    /// while they are unwinding with `"cancelled"`, or `shaders.rs` would mistake it for a failure.
    private func cameBack() {
        BuildQueue.clearPausedBySystem()
        switch state.cameBack() {
        case .none:
            return
        case .deferResumeUntilEnd:
            RunJournal.app("arrière-plan : de retour dans l'app pendant la pause demandée par iOS : reprise automatique dès l'arrêt propre")
            status = String(localized: "de retour dans l'app : reprise automatique…")
        case .resumeNow:
            removeObservers()
            let resume = resumeHandler
            resumeHandler = nil
            RunJournal.app("arrière-plan : de retour dans l'app après pause iOS : reprise automatique")
            status = String(localized: "de retour dans l'app : reprise automatique")
            resume?()
        }
    }

    /// Completes a `BGContinuedProcessingTask` that was kept alive for the next queued game when the queue stops or has no next build.
    func releaseQueuedTask() {
        handoffDeadline?.invalidate(); handoffDeadline = nil
        guard state.releaseQueuedTask() else { return }
        if #available(iOS 26.0, *), let continued = task as? BGContinuedProcessingTask {
            continued.progress.completedUnitCount = Self.units
            continued.expirationHandler = nil
            continued.setTaskCompleted(success: true)
        }
        task = nil
        if !state.needsForegroundObserver {
            removeObservers()
            resumeHandler = nil
        }
    }

    /// Keeps a handed-off queue task alive while `HeatGate` waits for cooldown, releasing it once no waiter remains.
    private func tickQueueHandoff() {
        guard !HeatGate.shared.waiters.isEmpty else {
            releaseQueuedTask()
            return
        }
        guard #available(iOS 26.0, *), let continued = task as? BGContinuedProcessingTask else { return }
        if lastUnits + 1 < Self.units {
            lastUnits += 1
            continued.progress.completedUnitCount = lastUnits
        }
        let heat = BuildHeat.shortLabel(BuildHeat.state)
        if heat != lastSubtitle {
            lastSubtitle = heat
            continued.updateTitle(continued.title, subtitle: heat)
        }
    }

    /// The build ended (any way).  True when the run resumes by itself (now, or when the person comes back to the app after a pause iOS imposed):
    /// the build queue keeps its item running then (`BuildQueueEndLogic`).
    @discardableResult
    func end(success: Bool) -> Bool {
        heartbeat?.invalidate(); heartbeat = nil
        ProgressNotification.shared.clear(.build)
        let pendingID = state.currentTaskID
        provider = nil
        let keepForQueue = success && (shouldKeepTaskForQueue?() ?? false)
        let endAction = state.end(success: success, inForeground: UIApplication.shared.applicationState == .active, keepTaskForQueue: keepForQueue)
        if endAction == .handoffToQueue {
            handoffDeadline?.invalidate()
            handoffDeadline = Timer.scheduledTimer(withTimeInterval: Self.queueHandoffTimeoutSeconds, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.tickQueueHandoff() }
            }
            return false
        }
        handoffDeadline?.invalidate(); handoffDeadline = nil
        if #available(iOS 26.0, *) {
            if let continued = task as? BGContinuedProcessingTask {
                if success { continued.progress.completedUnitCount = Self.units }
                continued.expirationHandler = nil
                continued.setTaskCompleted(success: success)
            } else if let pendingID {
                BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: pendingID)   // never started: do not let it start for a finished build
            }
        }
        task = nil
        completePendingExpiredTask()
        if !state.needsForegroundObserver {
            removeObservers()
        }
        switch endAction {
        case .resumeNow:
            let resume = resumeHandler
            resumeHandler = nil
            if let resume {
                DispatchQueue.main.async { resume() }
                return true
            }
            return false
        case .none, .handoffToQueue:
            if !state.needsForegroundObserver {
                resumeHandler = nil
            }
            return !success && state.pausedByExpiry && resumeHandler != nil
        }
    }
}
