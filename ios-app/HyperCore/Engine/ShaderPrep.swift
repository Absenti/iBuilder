import BackgroundTasks
import Foundation
import SwiftUI

/// « Préparer les shaders »: the app's side of the preparation of a built game's Metal libraries (docs/SHADERS-PREPARE.md).
///
/// The Rust core does the work (`ibuilder_prepare_*`: the plan, the order, the workers, the resume in `Documents/games/<ID>/prepare.tsv`); this class keeps the QUEUE of games (persisted in
/// `Documents/gameapp.prepare-queue.json`), starts them one after the other, polls the state once a second, hands the core the phone's heat every three seconds, and keeps out of the way of a
/// build and of a game: it never starts while one runs and it pauses a run under way when one starts. Pipelines are not prepared (the engine builds them while the game runs).
@MainActor
final class ShaderPrep: ObservableObject {
    static let shared = ShaderPrep()

    struct QueueItem: Codable, Identifiable, Hashable {
        let id: String      // the title id
        var name: String
        /// `Scope.rawValue`; nil (a queue saved before the scope existed) is the whole plan, as it always was
        var scope: String? = nil
    }

    /// What a run prepares. `start`: « Début du jeu », the `played` and `seen` groups only (what this device played plus `shader_seen.tsv`); `all`: the whole plan.
    typealias Scope = ShaderPrepScope

    /// « Début du jeu » when the plan has a `seen` group (the playtests' list of what the first minutes need), else the whole plan. When « Début du jeu » is already prepared and the whole
    /// preparation is not, « Tout »: the sheet must not open on a disabled « Début du jeu prêt » button when there is more to do.
    func defaultScope(_ plan: Plan?) -> Scope {
        ShaderPrepPolicy.defaultScope(plan?.policyState, sourceCapMiB: sourceCapMiB)
    }

    /// `ibuilder_prepare_plan`, decoded.
    struct Plan: Equatable {
        var total = 0
        var airCount = 0
        var played = 0, seen = 0, seed = 0, learned = 0, rest = 0
        var pipelines = 0
        var prepared = 0
        var doneCapMiB: Int? = nil
        /// libraries of the `played` + `seen` groups: « Début du jeu »
        var startTotal = 0
        /// a « Début du jeu » run finished and covered them all: the cap in MiB it finished under (0: no cap hit), else nil
        var startDoneCapMiB: Int? = nil
        /// libraries over 1 MiB that no list names: left out of `total`, never compiled
        var hugeSkipped = 0
        var nothing: String?

        var policyState: ShaderPrepPlanState {
            ShaderPrepPlanState(
                total: total,
                prepared: prepared,
                doneCapMiB: doneCapMiB,
                startTotal: startTotal,
                startDoneCapMiB: startDoneCapMiB,
                seen: seen,
                nothing: nothing
            )
        }
    }

    /// `ibuilder_prepare_state`, decoded.
    struct Live: Equatable {
        var state = "idle"
        var title = ""
        var total = 0, done = 0, compiled = 0, hit = 0, skipped = 0, failed = 0
        var ms = 0.0, elapsed = 0.0
        var pipelines = 0
        var workers = 0
        var message = ""
        var compiler = ""
        var log: [String] = []
        var logSeq = 0
        /// The run compiles the least important libraries first and the start of the game LAST: the start set is `[startBegin, startEnd)` in `done`'s units, `startEnd == total` (both 0: none;
        /// `startBegin == 0` for a « Début du jeu » run, whose whole bar is the start)
        var startBegin = 0
        var startEnd = 0
        var hugeSkipped = 0

        var fraction: Double { total > 0 ? min(1, Double(done) / Double(total)) : 0 }
    }

    @Published private(set) var queue: [QueueItem] = []
    /// the game under way (the head of the queue once started)
    @Published private(set) var current: String?
    @Published private(set) var live = Live()
    @Published private(set) var plans: [String: Plan] = [:]
    /// the player paused it (the build and the play pause it by themselves, without this)
    @Published private(set) var userPaused = false
    /// a build or a game is running: nothing starts, a run under way waits
    @Published private(set) var busyElsewhere = false
    /// a storage « Vider » or trash deletes off the main thread (`Storage.removeOffMain`): the delete buttons stay off and the preparation waits until it
    /// is done.  The item was renamed to a `.trash-*` sibling on the main actor first (`Storage.moveToTrash`), so a build or a game need not wait
    @Published private(set) var clearing = false
    /// the queue stopped (a cancel, or it was loaded at launch): « Reprendre la file » starts it
    @Published private(set) var stopped = true
    /// `started(rc: -2)` retries left: the run in the way ends without a `setBusy(false)` when Swift never knew of it
    private var busyRetries = 12
    @Published private(set) var notice: String?
    @Published private(set) var thermal = 0

    private var timer: Timer?
    private var tick = 0
    private var autoPaused = false
    private var starting = false
    private var dequeuedCurrent = false
    /// Games of the queue under way that are finished (for the continued task's bar: reset when the queue is empty)
    private var batchDone = 0
    /// The game whose run is stopped to start again later (`quiesceRun`, a cache clear): `finish` puts it back at the head of the queue, unless the player took it out meanwhile
    private var reinsertAfterFinish: QueueItem?
    /// The boot refill (`BootRefill`) is under way: no queued run starts until `endRefill`.
    private var refillHold = false
    /// « Refaire » under way: the run it stops ends (`finish` -> `pump`) before the game's rows are forgotten, and no other run may start in between.
    private var resetting = 0
    /// The game whose run the player had paused when a build, a game or a refill stopped it (`quiesceRun`): it starts again paused.
    private var heldPause: String?
    private var seenLogSeq = 0
    private let io = DispatchQueue(label: "shader-prep", qos: .utility)

    // MARK: Launch

    static let overnightTaskID = "dev.ibuilder.app.shaderprep"

    /// The processing task iOS handed us while the phone charges, held until the queue is empty or iOS takes the time back.
    private var backgroundTask: BGProcessingTask?
    /// The run was paused because iOS ended the background time (not by the player): it goes on when the app is in front again.
    private var pausedByExpiry = false

    /// Once at launch (HyperCoreApp): the compile function, the queue of the last session. The queue does not start by itself: it was left on purpose, the card offers « Reprendre la file ».
    func launch() {
        ShaderPrepCompile.register()
        Self.migrateSettings()
        loadQueue()
        stopped = true
        // an exported player prepares nothing: no task is registered, none is ever scheduled
        guard !ExportedGame.isPlayer else { return }
        BGTaskScheduler.shared.register(forTaskWithIdentifier: Self.overnightTaskID, using: nil) { task in
            guard let task = task as? BGProcessingTask else { task.setTaskCompleted(success: false); return }
            Task { @MainActor in ShaderPrep.shared.beginBackgroundWarmup(task) }
        }
        NotificationCenter.default.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { _ in
            Task { @MainActor in ShaderPrep.shared.appBecameActive() }
        }
        NotificationCenter.default.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { _ in
            Task { @MainActor in ShaderPrep.shared.appWillResign() }
        }
        ShaderPrepBackground.shared.onExpire = {
            // called on the main actor by ShaderPrepBackground.expired, before it completes the task: the pause is asked for at once
            MainActor.assumeIsolated { ShaderPrep.shared.continuedTaskExpired() }
        }
    }

    /// « Continuer quand je quitte l'app » (`prepare_continue`) used to be the side effect of « Refroidissement » (`prepare_cooling`): a person who had that on (it was on by default) keeps the
    /// continuation on, one who had turned it off keeps it off. Written once, the first launch that has the new key.
    private static func migrateSettings() {
        guard AppSettings.string("prepare_continue") == nil else { return }
        AppSettings.set("prepare_continue", bool: AppSettings.bool("prepare_cooling", default: true))
    }

    /// Asks iOS to run the queue while the phone charges (at its own time).  False when the request was refused or there is nothing to ask for.
    @discardableResult
    func scheduleOvernightWarmup() -> Bool {
        guard !ExportedGame.isPlayer else { return false }
        let req = BGProcessingTaskRequest(identifier: Self.overnightTaskID)
        req.requiresExternalPower = true
        req.requiresNetworkConnectivity = false
        req.earliestBeginDate = Date(timeIntervalSinceNow: 60 * 15)
        do {
            try BGTaskScheduler.shared.submit(req)
            return true
        } catch {
            log("planification refusée : \(error.localizedDescription)")
            notice = String(localized: "iOS n'a pas accepté la planification de la préparation (Réglages › Général › Actualiser en arrière-plan).")
            return false
        }
    }

    /// The system's background run: it is over when the queue is empty (success) or when iOS takes the time back (the run under way is paused, by the system, not as a
    /// player's pause, and the next night is asked for again).
    private func beginBackgroundWarmup(_ task: BGProcessingTask) {
        endBackground(success: false, reschedule: false)   // an older task still held is released first
        let waiting = overnightWaiting
        guard !ExportedGame.isPlayer, !queue.isEmpty || !waiting.isEmpty else { task.setTaskCompleted(success: true); return }
        guard ShaderPrepPolicy.overnightMayStart(thermalRaw: ProcessInfo.processInfo.thermalState.rawValue) else {
            log("appareil trop chaud : pré-chauffe nocturne reportée")
            task.setTaskCompleted(success: false)
            scheduleOvernightWarmup()
            return
        }
        if !waiting.isEmpty {
            overnight = waiting.filter { $0.id == current }   // the run of its start goes on: the rest another time
            queue.removeAll { q in q.id != current && waiting.contains { $0.id == q.id } }
            queue += waiting.filter { $0.id != current }
            tonight = Set(waiting.map(\.id))
            saveQueue()
        }
        backgroundTask = task
        task.expirationHandler = {
            Task { @MainActor in ShaderPrep.shared.backgroundExpired() }
        }
        // the run a former night paused when its time was over is still here (the app was suspended, not killed): it goes on, `pump` starts nothing
        if current != nil, pausedByExpiry, autoPaused, !userPaused, !busyElsewhere {
            pausedByExpiry = false
            autoPaused = false
            ibuilder_prepare_pause(0)
        }
        resumeQueue()
        // nothing could start (a game runs, the first start failed) or the run has to stay paused: say so instead of holding the task for nothing
        if current == nil ? !starting : (userPaused || autoPaused) { endBackground(success: false, reschedule: true) }
    }

    private func backgroundExpired() {
        guard backgroundTask != nil else { return }
        // the app is in front (the person opened it meanwhile): the run needs no background time, and no return to the app would resume it
        if current != nil, UIApplication.shared.applicationState == .active {
            log("temps d'arrière-plan terminé alors que l'app est au premier plan : la préparation continue")
            endBackground(success: false, reschedule: true)
            return
        }
        if current != nil {
            ibuilder_prepare_pause(1)
            autoPaused = true
            pausedByExpiry = true
        }
        log("temps d'arrière-plan terminé : préparation mise en pause par le système")
        endBackground(success: false, reschedule: true)
    }

    /// Called when the queue went empty or a run finished: the task is completed once nothing is left to do.
    private func backgroundMayEnd(lastState: String) {
        guard backgroundTask != nil, current == nil, !starting else { return }
        if queue.isEmpty || stopped { endBackground(success: lastState == "done", reschedule: !stopped) }
    }

    private func endBackground(success: Bool, reschedule: Bool) {
        guard let t = backgroundTask else { return }
        backgroundTask = nil
        t.expirationHandler = nil
        // the games of the charger that did not start in this time wait for another one: left in the queue they would run in front of the player, on battery
        let left = queue.filter { tonight.contains($0.id) && $0.id != current }
        tonight = []
        if !left.isEmpty {
            queue.removeAll { q in left.contains { $0.id == q.id } }
            saveQueue()
            overnight = overnight.filter { o in !left.contains { $0.id == o.id } } + left
        }
        t.setTaskCompleted(success: success)
        if reschedule, hasGamesWaiting { scheduleOvernightWarmup() }
    }

    /// The app leaves the front (Control Center, Face ID, the Home gesture all say so) with a run under way and « Continuer quand je quitte l'app » on: only when no task is held yet, ask for one. The normal
    /// request is made when the run STARTS, from the foreground, as a build does (`ensureContinuedTask`); this one only covers a task the system took back or refused earlier. A task held
    /// is never ended by the app coming back (a transient interruption must not cost a request and its cancel), so repeated resigns ask nothing.
    private func appWillResign() {
        guard continueInBackground, current != nil || starting, !userPaused else { return }
        ensureContinuedTask()
    }

    /// The continued-processing task for the queue under way, requested from the foreground (the person just started the run), once for the whole queue: the next game reuses it, with its own title.
    private func ensureContinuedTask() {
        guard continueInBackground, !ExportedGame.isPlayer, !ShaderPrepBackground.shared.isActive else { return }
        ShaderPrepBackground.shared.begin(title: continuedTitle())
    }

    private func continuedTitle() -> String {
        let name = queue.first { $0.id == current }?.name ?? queue.first?.name ?? live.title
        return String(localized: "Préparation des shaders de \(name)")
    }

    /// How far the whole queue under way is, for the system's progress bar: the games already done plus the fraction of the one running, over all of them (the bar of a queue of several games
    /// does not sit at 99 % from the first game on).
    private var queueFraction: Double {
        let games = batchDone + max(1, queue.count)
        return min(1, (Double(batchDone) + live.fraction) / Double(games))
    }

    private func continuedSubtitle(_ l: Live) -> String {
        let pct = Int((queueFraction * 100).rounded())
        let heat = BuildHeat.shortLabel(BuildHeat.state)
        let games = batchDone + max(1, queue.count)
        if games > 1 {
            return String(localized: "\(pct) % · jeu \(batchDone + 1)/\(games) · \(grouped(l.done))/\(grouped(l.total)) · \(heat)")
        }
        return String(localized: "\(pct) % · \(grouped(l.done))/\(grouped(l.total)) shaders · \(heat)")
    }

    /// iOS took the continued-processing time back: the run is paused by the system (not a player's pause) and goes on when the app is in front again, as for the overnight task.
    private func continuedTaskExpired() {
        guard current != nil else { return }
        // the app is in front: iOS took back only the background task; pausing here would leave a run stopped behind a « Pause » button, with no
        // return to the app to resume it (the next leave asks for a new task, appWillResign)
        guard UIApplication.shared.applicationState != .active else {
            log("temps d'arrière-plan terminé alors que l'app est au premier plan : la préparation continue")
            return
        }
        ibuilder_prepare_pause(1)
        autoPaused = true
        pausedByExpiry = true
        log("temps d'arrière-plan terminé : préparation mise en pause par le système")
    }

    /// The app is in front again: a run that the system paused goes on (a pause the player asked for stays).
    private func appBecameActive() {
        guard pausedByExpiry else { return }
        pausedByExpiry = false
        if current != nil, autoPaused, !userPaused, !busyElsewhere {
            autoPaused = false
            ibuilder_prepare_pause(0)
        }
        // the system took the task back: the next leave asks for a new one
        if continueInBackground, current != nil, !ShaderPrepBackground.shared.isActive { ensureContinuedTask() }
    }

    // MARK: Settings (gameapp.settings.tsv)

    var workers: Int {
        get { min(4, max(1, Int(AppSettings.string("prepare_workers") ?? "") ?? 2)) }
        set { AppSettings.set("prepare_workers", string: String(min(4, max(1, newValue)))); ibuilder_prepare_set_workers(Int32(effectiveWorkers)); objectWillChange.send() }
    }

    /// The QoS of the workers: `background` (default; shown as « Basse »: the efficiency cores, nothing taken from the UI or a build) or `utility` (« Normale »). It says NOTHING about running
    /// when the app is left: that is `continueInBackground`.
    var priority: String {
        get { AppSettings.string("prepare_qos") == "utility" ? "utility" : "background" }
        set { AppSettings.set("prepare_qos", string: newValue == "utility" ? "utility" : "background"); objectWillChange.send() }
    }

    /// MiB of library source at most per game (0: no limit). Metal's compile cache is a ring of about 1 GiB per app and an entry is about as big as its source (iOS kept about 5,500-5,800 of
    /// Ocarina's libraries between two sessions, engine-patches/0415): past that the oldest are the first to go. 700 is the default, not 900: the game compiles libraries of its own during play and
    /// they need room in the same ring. The run keeps the most important libraries that fit and compiles them last, so what a long run could push out is the least useful. A value saved before
    /// (400, 900, 1800, Tout) is kept.
    var sourceCapMiB: Int {
        get { let v = Int(AppSettings.string("prepare_cap_mib") ?? "") ?? 700; return [400, 700, 900, 1800, 0].contains(v) ? v : 700 }
        set { AppSettings.set("prepare_cap_mib", string: String(newValue)); objectWillChange.send() }
    }

    /// « Mode doux » (`prepare_cooling`, on by default; the key keeps its old name so nobody's choice is lost): one task at the `background` priority whatever the two settings above say. It
    /// is only that: it neither keeps the run going in the background (`continueInBackground`) nor decides about heat (`heatPause`). The worker count and the priority reach the core at once.
    var cooling: Bool {
        get { AppSettings.bool("prepare_cooling", default: true) }
        set {
            AppSettings.set("prepare_cooling", bool: newValue)
            ibuilder_prepare_set_cooling(newValue ? 1 : 0)
            ibuilder_prepare_set_workers(Int32(effectiveWorkers))
            objectWillChange.send()
        }
    }

    /// « Continuer quand je quitte l'app » (`prepare_continue`, on by default; migrated from `prepare_cooling`): the run goes on when the person leaves the app, through iOS 26's continued
    /// processing task (`ShaderPrepBackground`). Independent of the Mode doux and of the priority. The task follows the switch at once.
    var continueInBackground: Bool {
        get { AppSettings.bool("prepare_continue", default: true) }
        set {
            AppSettings.set("prepare_continue", bool: newValue)
            if newValue {
                if current != nil, UIApplication.shared.applicationState == .active { ensureContinuedTask() }
            } else {
                ShaderPrepBackground.shared.end(success: false)
            }
            objectWillChange.send()
        }
    }

    /// « Pause quand l'iPhone chauffe » (`prepare_heat_pause`, OFF by default: « c'est à l'utilisateur de choisir »). Off, the run never pauses nor drops a task for the phone's heat, at any
    /// thermal state, and keeps the person's task count and priority. On: thermal « tiède » keeps one task, « chaud » pauses, and it goes on when the phone is back to « tiède » or cold (with the
    /// Mode doux: one task at « tiède » too, a pause from « chaud »). « Basse performance » is another rule and does not depend on this.
    var heatPause: Bool {
        get { AppSettings.bool("prepare_heat_pause", default: false) }
        set {
            AppSettings.set("prepare_heat_pause", bool: newValue)
            ibuilder_prepare_set_heat_pause(newValue ? 1 : 0)
            objectWillChange.send()
        }
    }

    /// The tasks a run uses: the setting, or one in the Mode doux.
    private var effectiveWorkers: Int { cooling ? 1 : workers }
    private var effectivePriority: String { cooling ? "background" : priority }

    private var lowPerformance: Bool { AppSettings.bool("low_performance", default: false) || ProcessInfo.processInfo.isLowPowerModeEnabled }

    // MARK: Queue

    func isQueued(_ id: String) -> Bool {
        let key = id.uppercased()
        return queue.contains { $0.id.uppercased() == key }
    }
    func isCurrent(_ id: String) -> Bool {
        guard let current else { return false }
        return current.caseInsensitiveCompare(id) == .orderedSame
    }

    /// `scope` nil: « Début du jeu » when the game has a list of what the first minutes need, else everything (the plan is read first when it was not).
    /// `refused` gets the reason, for the user, when nothing is queued (possibly later, once the plan is read).
    func enqueue(_ id: String, name: String, scope: Scope? = nil, refused: ((String) -> Void)? = nil) {
        let key = id.uppercased()
        guard !isQueued(key) else {
            if ShaderPrepPolicy.resumesQueued(stopped: stopped, underWay: current != nil || starting) {
                resumeQueue()
            } else {
                refused?(String(localized: "Ce jeu est déjà dans la file de shaders."))
            }
            return
        }
        let resolvedScope: Scope
        if let scope {
            if let cached = plans[key], let why = refusal(cached) { refused?(why); return }
            resolvedScope = scope
        } else if let cached = plans[key] {
            if let why = refusal(cached) { refused?(why); return }
            resolvedScope = defaultScope(cached)
        } else {
            Task { @MainActor in
                let p = await self.planNow(key)
                if let why = self.refusal(p) { refused?(why); return }
                self.enqueue(key, name: name, scope: self.defaultScope(p), refused: refused)
            }
            return
        }
        queue.append(QueueItem(id: key, name: name, scope: resolvedScope.rawValue))
        saveQueue()
        stopped = false
        pump()
    }

    /// Why a plan gives nothing to queue, or nil when there is work to do.
    private func refusal(_ p: Plan) -> String? {
        if let nothing = p.nothing.map({ StageTextLogic.nothingToPrepare($0) }) { return String(localized: "Rien à préparer pour ce jeu : \(nothing)") }
        if p.total <= 0 { return String(localized: "Ce jeu n'a aucun shader à préparer.") }
        if isComplete(p) { return String(localized: "Les shaders de ce jeu sont déjà tous préparés.") }
        return nil
    }

    /// Games whose whole plan waits for the charger.  After a build the automatic preparation (`auto_shader_prep`) queues the start of the game alone, and that run is long over when iOS
    /// hands the task: without this the night found an empty queue.
    private var overnight: [QueueItem] {
        get { UserDefaults.standard.data(forKey: Self.overnightKey).flatMap { try? JSONDecoder().decode([QueueItem].self, from: $0) } ?? [] }
        set { UserDefaults.standard.set(newValue.isEmpty ? nil : try? JSONEncoder().encode(newValue), forKey: Self.overnightKey) }
    }
    private static let overnightKey = "shaderPrepOvernight"
    private var overnightWaiting: [QueueItem] { AppSettings.bool("auto_overnight_prep", default: false) ? overnight : [] }
    /// Something for the task of the charger to do.
    var hasGamesWaiting: Bool { !queue.isEmpty || !overnightWaiting.isEmpty }
    /// Those the task held now put in the queue.
    private var tonight: Set<String> = []

    /// Leaves what a freshly built game still has to prepare for the charger, when « Pré-chauffe nocturne sur chargeur » is on.  Never in the queue, which runs now.
    func scheduleColdChargerIfEnabled(gameID: String, name: String) {
        let key = gameID.uppercased()
        guard !ExportedGame.isPlayer,
              !key.isEmpty,
              AppSettings.bool("auto_overnight_prep", default: false)
        else { return }
        Task { @MainActor in
            let plan = await self.planNow(key)
            let remaining = max(0, plan.total - plan.prepared)
            guard !self.isComplete(plan), remaining > 25 else { return }
            // nothing to leave when the queue already holds the whole of it
            if !self.queue.contains(where: { $0.id.uppercased() == key && $0.scope != Scope.start.rawValue }) {
                self.overnight = self.overnight.filter { $0.id != key } + [QueueItem(id: key, name: name)]
            }
            _ = self.scheduleOvernightWarmup()
        }
    }

    func dequeue(_ id: String) {
        let key = id.uppercased()
        if heldPause == key { heldPause = nil }
        if isCurrent(key) { dequeuedCurrent = true; reinsertAfterFinish = nil; ibuilder_prepare_cancel() }
        overnight.removeAll { $0.id == key }
        queue.removeAll { $0.id.uppercased() == key }
        saveQueue()
    }

    func clearQueue() {
        if current != nil { ibuilder_prepare_cancel() }
        heldPause = nil
        reinsertAfterFinish = nil
        overnight = []
        queue.removeAll()
        saveQueue()
    }

    /// « Reprendre la file »: a queue loaded at launch, or stopped by a cancel.
    func resumeQueue() {
        stopped = false
        busyRetries = 12
        notice = nil
        pump()
    }

    func pause() {
        userPaused = true
        ibuilder_prepare_pause(1)
        ScreenAwake.release("shader-prep")   // nothing runs: the screen may lock
    }

    func resume() {
        userPaused = false
        if !busyElsewhere { ibuilder_prepare_pause(0) }
        if current != nil {
            ScreenAwake.hold("shader-prep")
            // a run that started paused asked for no background time
            if UIApplication.shared.applicationState == .active { ensureContinuedTask() }
        }
        pump()
    }

    /// A cancel ends the game's run (what is done is kept) and stops the queue; the game leaves the queue.
    func cancel() {
        ibuilder_prepare_cancel()
        stopped = true
    }

    /// « Refaire »: forget the game's rows (the Metal cache is the system's: the libraries are compiled again, and are a cache hit if the system still has them).
    /// The game's run under way ends first (its last rows are written when it ends: a reset before that would see `prepare.tsv` come back),
    /// as for an environment change: the other games' queue is not stopped, and the game goes back to the head of the queue.
    func reset(_ id: String) {
        let key = id.uppercased()
        let docsPath = Engine.documents.path
        if heldPause == key { heldPause = nil }   // « Refaire » asks for the work: a pause kept across a game or a build does not outlive it
        resetting += 1
        Task { [weak self] in
            guard let self else { return }
            defer { self.resetting -= 1; self.pump() }
            // (`starting`: its run is about to be the current one)
            if self.current == key || (self.starting && self.queue.first?.id == key) {
                self.userPaused = false   // « Refaire » asks for the work: the pause does not outlive it
                guard await self.quiesceRun() else {
                    self.log("« Refaire » : la préparation en cours n'a pas pu être arrêtée, rien n'est effacé")
                    return
                }
            }
            await Task.detached(priority: .userInitiated) {
                _ = docsPath.withCString { d in key.withCString { ibuilder_prepare_reset(d, $0) } }
            }.value
            self.refreshPlan(key, force: true)
        }
    }

    // MARK: Build and play

    /// Called when a build or a game starts or ends (RootView): nothing starts meanwhile, a run under way waits.
    func setBusy(_ busy: Bool) {
        guard busy != busyElsewhere else { return }
        busyElsewhere = busy
        if busy {
            if current != nil { ibuilder_prepare_pause(1); autoPaused = true }
        } else {
            if autoPaused, !userPaused { ibuilder_prepare_pause(0) }
            autoPaused = false
            pump()
        }
    }

    /// Stops the run for real before the app writes the process environment (`setenv` while a worker calls `getenv` is undefined behaviour): the run is cancelled and its
    /// workers joined (`finish` -> `ibuilder_prepare_clear`), not merely paused, because a pause lets the library under way finish.  The game stays first in the queue and
    /// nothing starts meanwhile (`busyElsewhere`, which RootView sets the same way a moment later); it goes on when the build or game is over.
    ///
    /// Returns `false` when the workers are STILL running after two minutes (a compile that does not end): the caller must not write the environment then, and says so instead.
    /// The cancelled game then goes back to the head of the queue when its run does end.
    func quiesceForEnvironmentChange() async -> Bool {
        busyElsewhere = true
        guard await quiesceRun() else { return false }
        if BootRefill.shared.isBusy {
            BootRefill.shared.cancelForQuiesce()
            var waited = 0
            while BootRefill.shared.isBusy, waited < 1200 {
                try? await Task.sleep(nanoseconds: 100_000_000)
                waited += 1
            }
            if BootRefill.shared.isBusy {
                log("la vérification des shaders du démarrage n'a pas pu être arrêtée en 2 minutes : l'environnement du moteur n'est pas modifié")
                return false
            }
        }
        return true
    }

    private func quiesceRun() async -> Bool {
        var waitedStart = 0
        while starting, waitedStart < 1200 { try? await Task.sleep(nanoseconds: 100_000_000); waitedStart += 1 }
        if starting { return false }
        guard let id = current else { return true }
        reinsertAfterFinish = queue.first { $0.id == id }
        dequeuedCurrent = true   // `finish`: no « annulée » notice, and the queue is not stopped
        if userPaused { heldPause = id }   // `finish` forgets the pause, and the run would go on by itself after the game or the build
        ibuilder_prepare_cancel()
        var waited = 0
        while current != nil, waited < 1200 {   // 2 minutes at most: the library under way ends
            poll()
            if current == nil { break }
            try? await Task.sleep(nanoseconds: 100_000_000)
            waited += 1
        }
        if current != nil {
            log("la préparation n'a pas pu être arrêtée en 2 minutes : l'environnement du moteur n'est pas modifié")
            return false
        }
        return true
    }

    /// Before « Jouer » compiles the boot head again (`BootRefill`): the run under way is stopped as for an environment change and nothing starts until `endRefill`.
    /// Never overwrites `busyElsewhere`: if a build or game started while waiting, `beginRefill` clears `refillHold` and returns false.
    func beginRefill() async -> Bool {
        guard !busyElsewhere else { return false }
        refillHold = true
        let ok = await quiesceRun()
        if !ok || busyElsewhere {
            refillHold = false
            return false
        }
        return true
    }

    func endRefill() {
        refillHold = false
        // Play abandoned after the refill (heat question, draw-nothing check, the player backed out): no game sets `busyElsewhere`, so the queue would wait for a trigger
        // that never comes. A moment later, a game that did start has set it and `pump` does nothing; otherwise the queue goes on.
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in self?.pump() }
    }

    // MARK: Plans

    func plan(_ id: String) -> Plan? { plans[id.uppercased()] }

    func invalidatePlans() {
        plans.removeAll()
    }

    /// The plan of a game, read off the main thread (it lists the library image's index) and kept.
    func refreshPlan(_ id: String, force: Bool = false) {
        let key = id.uppercased()
        guard !key.isEmpty else { return }
        if plans[key] != nil, !force { return }
        let (docs, root, chain, stamp, size) = inputs(for: key)
        io.async { [weak self] in
            let json = Engine.text { b, n in
                docs.withCString { d in root.withCString { r in key.withCString { t in chain.withCString { c in stamp.withCString { s in
                    ibuilder_prepare_plan(d, r, t, c, s, size, b, n) } } } } }
            }
            let plan = Self.decodePlan(json)
            Task { @MainActor in self?.plans[key] = plan }
        }
    }

    /// The plan of a game, read now (off the main thread) and kept: what « Jouer » asks before it starts a game.
    func planNow(_ id: String) async -> Plan {
        let key = id.uppercased()
        let (docs, root, chain, stamp, size) = inputs(for: key)
        let plan: Plan = await withCheckedContinuation { cont in
            io.async {
                let json = Engine.text { b, n in
                    docs.withCString { d in root.withCString { r in key.withCString { t in chain.withCString { c in stamp.withCString { s in
                        ibuilder_prepare_plan(d, r, t, c, s, size, b, n) } } } } }
                }
                cont.resume(returning: Self.decodePlan(json))
            }
        }
        plans[key] = plan
        return plan
    }

    /// Whether the game's libraries are all prepared (either all libraries or up to the active MiB cap, read from `prepare.tsv`); a game with nothing to prepare counts as ready.
    func isComplete(_ plan: Plan) -> Bool {
        ShaderPrepPolicy.isComplete(plan.policyState, sourceCapMiB: sourceCapMiB)
    }

    /// Whether « Début du jeu » is prepared: a whole preparation covers it, else a run of that scope that finished (read from `prepare.start.done`, up to the active MiB cap like `isComplete`).
    func isStartReady(_ plan: Plan) -> Bool {
        ShaderPrepPolicy.isStartReady(plan.policyState, sourceCapMiB: sourceCapMiB)
    }

    func shouldPromptBeforePlay(_ plan: Plan) -> Bool {
        ShaderPrepPolicy.shouldPromptBeforePlay(plan.policyState, sourceCapMiB: sourceCapMiB)
    }

    func primaryAction(_ plan: Plan?, scope: Scope) -> ShaderPrepPrimaryAction {
        ShaderPrepPolicy.primaryAction(plan?.policyState, scope: scope, sourceCapMiB: sourceCapMiB)
    }

    func showReset(_ plan: Plan?) -> Bool {
        ShaderPrepPolicy.showReset(plan?.policyState, sourceCapMiB: sourceCapMiB)
    }

    nonisolated private static func decodePlan(_ json: String) -> Plan {
        guard let data = json.data(using: .utf8), let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return Plan(nothing: String(localized: "le plan de la préparation est illisible"))
        }
        let g = o["groups"] as? [String: Any] ?? [:]
        let start = o["start"] as? [String: Any] ?? [:]
        func n(_ d: [String: Any], _ k: String) -> Int { (d[k] as? NSNumber)?.intValue ?? 0 }
        return Plan(total: n(o, "total"), airCount: n(o, "air_count"), played: n(g, "played"), seen: n(g, "seen"), seed: n(g, "seed"), learned: n(g, "learned"), rest: n(g, "rest"),
                    pipelines: n(o, "pipelines"), prepared: n(o, "prepared"), doneCapMiB: (o["done_cap_mib"] as? NSNumber)?.intValue,
                    startTotal: n(start, "total"), startDoneCapMiB: (start["done_cap_mib"] as? NSNumber)?.intValue,
                    hugeSkipped: n(o, "huge_skipped"), nothing: o["nothing"] as? String)
    }

    // MARK: Running

    /// The revision of the compile options of `ShaderPrepCompile` (and of the engine's `src_compile` they repeat): bump it by hand when an option changes, so the rows of an older run are not
    /// trusted. It stands where the app build number used to be: that changed with every IPA and restarted a whole preparation for nothing (see `prepare::stamp` in the core).
    nonisolated static let compileOptionsRevision: UInt32 = 1

    /// The stamp the core keeps in `prepare.tsv`: iOS version (the Metal compiler, iOS's own purge on an update), engine and compile-options revision; no app build, no path.
    static func stamp(framework: String) -> String {
        let os = UIDevice.current.systemVersion
        let text = Engine.text { b, n in
            os.withCString { o in framework.withCString { f in ibuilder_prepare_stamp(o, f, compileOptionsRevision, b, n) } }
        }
        return text.isEmpty ? "iOS \(os) fw \(framework) opts \(compileOptionsRevision)" : text
    }

    func inputs(for id: String) -> (docs: String, root: String, chain: String, stamp: String, size: Int32) {
        let flags = Engine.flags(titleId: id)
        let root = Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: flags)).path
        // the engine the game boots with: this app's, or the one its framework holds for a game of a previous engine
        let engine = FrameworkCheck.bootEngine(titleID: id, flags: flags)
        let stamp = Self.stamp(framework: engine.frameworkId)
        return (Engine.documents.path, root, engine.chain, stamp, ShaderPrepCompile.sizeLevelFromEnvironment() ? 1 : 0)
    }

    private var clearingCount = 0

    func setClearing(_ on: Bool) {
        clearingCount = on ? clearingCount + 1 : max(0, clearingCount - 1)
        let active = clearingCount > 0
        guard active != clearing else { return }
        clearing = active
        if !active { pump() }
    }

    /// Starts the head of the queue when nothing runs and nothing is in the way.
    private func pump() {
        guard current == nil, !starting, !stopped, !busyElsewhere, !refillHold, resetting == 0, !clearing, let head = queue.first else { return }
        let (docs, root, chain, stamp, _) = inputs(for: head.id)
        var flags = ShaderPrepCompile.flags
        if head.scope == Scope.start.rawValue { flags |= 16 }   // IBUILDER flags bit 4: « Début du jeu » (played + seen)
        if cooling { flags |= 32 }                              // bit 5: « Mode doux »
        if heatPause { flags |= 64 }                            // bit 6: « Pause quand l'iPhone chauffe »
        let (w, q) = (Int32(effectiveWorkers), effectivePriority == "utility" ? Int32(1) : Int32(0))
        let capMiB: Int32 = sourceCapMiB == 0 ? Int32.max : Int32(sourceCapMiB)
        starting = true
        let id = head.id
        io.async { [weak self] in
            let rc = docs.withCString { d in root.withCString { r in id.withCString { t in chain.withCString { c in stamp.withCString { s in
                ibuilder_prepare_start(d, r, t, c, s, 0, capMiB, w, q, flags) } } } } }
            let why = rc == 0 ? "" : Engine.lastError()
            Task { @MainActor in self?.started(id: id, rc: rc, why: why) }
        }
    }

    private func started(id: String, rc: Int32, why: String) {
        starting = false
        switch rc {
        case 0:
            busyRetries = 12
            if stopped || !isQueued(id) {
                current = id
                dequeuedCurrent = true
                ibuilder_prepare_cancel()
                startTimer()
                return
            }
            if clearing || refillHold {
                // a cache clear or a refill began while it started: stop it quietly and keep the game at the head,
                // `pump` resumes once `clearing` / `refillHold` end
                current = id
                dequeuedCurrent = true
                reinsertAfterFinish = queue.first { $0.id == id }
                ibuilder_prepare_cancel()
                startTimer()
                return
            }
            current = id
            userPaused = heldPause == id   // paused by the player before a game or a build stopped it: it waits for « Reprendre »
            heldPause = nil
            autoPaused = busyElsewhere
            if userPaused || autoPaused { ibuilder_prepare_pause(1) }
            seenLogSeq = 0
            live = Live(state: "running", title: id)
            if !userPaused { ScreenAwake.hold("shader-prep") }   // the screen stays on: iOS suspends the app (and its compiles) when it locks
            ibuilder_prepare_set_heat(Int32(BuildHeat.state), lowPerformance ? 1 : 0)
            ibuilder_prepare_set_cooling(cooling ? 1 : 0)
            ibuilder_prepare_set_heat_pause(heatPause ? 1 : 0)
            startTimer()
            ProgressNotification.shared.requestPermissionIfNotDetermined()
            // the continued task is asked for here, from the foreground, as a build does at its start; a queue of several games keeps the one task (its title follows the game in `poll`)
            if UIApplication.shared.applicationState == .active, !userPaused { ensureContinuedTask() }
        case -2:
            // a game runs in this process, or a run is already under way. busyElsewhere stays owned by setBusy(_:) / quiesceForEnvironmentChange()
            // (setting it here could outlive the setBusy(false) that already came). When RootView knows of the game, its setBusy(false) pumps again;
            // otherwise try again every 5 s, a minute at most, then stop (« Reprendre la file »)
            notice = why.isEmpty ? String(localized: "Une partie est en cours : la préparation attend.") : why
            if busyRetries > 0 {
                busyRetries -= 1
                DispatchQueue.main.asyncAfter(deadline: .now() + 5) { [weak self] in self?.pump() }
            } else {
                stopped = true
                // iOS's background time is not held for a queue that will not start in it; it stopped by itself, not the player: another charge is asked for
                endBackground(success: false, reschedule: true)
            }
            endContinuedTaskIfIdle(success: false)
        default:
            log("\(id) : \(why.isEmpty ? "la préparation n'a pas démarré (code \(rc))" : why)")
            // in the chain log too (the one the diagnostic bundle carries): a game deleted from the library leaves the queue here (`prepare.rs` `load`)
            RunJournal.app("préparation des shaders (\(id)) retirée de la file : \(why.isEmpty ? "code \(rc)" : why)")
            notice = String(localized: "Préparation impossible : \(StageTextLogic.nothingToPrepare(why))")
            queue.removeAll { $0.id == id }
            saveQueue()
            plans[id] = nil
            refreshPlan(id)
            pump()
            endContinuedTaskIfIdle(success: false)
            backgroundMayEnd(lastState: "failed")
        }
    }

    private func startTimer() {
        timer?.invalidate()
        tick = 0
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in Task { @MainActor in self?.poll() } }
    }

    private func poll() {
        tick += 1
        let s = BuildHeat.state
        if thermal != s { thermal = s }   // a @Published write re-renders every observer, even with the same value
        // the heat is read every second while it can pause the run (it resumes as soon as the phone is back to « tiède »); otherwise every three seconds, for Low performance and the chip
        if heatPause || tick % 3 == 1 { ibuilder_prepare_set_heat(Int32(thermal), lowPerformance ? 1 : 0) }
        ibuilder_prepare_set_cooling(cooling ? 1 : 0)
        ibuilder_prepare_set_heat_pause(heatPause ? 1 : 0)
        ibuilder_prepare_set_workers(Int32(effectiveWorkers))
        let json = Engine.text { ibuilder_prepare_state($0, $1) }
        guard let data = json.data(using: .utf8), let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
        func n(_ k: String) -> Int { (o[k] as? NSNumber)?.intValue ?? 0 }
        func d(_ k: String) -> Double { (o[k] as? NSNumber)?.doubleValue ?? 0 }
        let l = Live(state: o["state"] as? String ?? "idle", title: o["title"] as? String ?? "", total: n("total"), done: n("done"), compiled: n("compiled"), hit: n("hit"),
                     skipped: n("skipped"), failed: n("failed"), ms: d("ms"), elapsed: d("elapsed"), pipelines: n("pipelines"), workers: n("workers"),
                     message: o["message"] as? String ?? "", compiler: o["compiler"] as? String ?? "", log: o["log"] as? [String] ?? [], logSeq: n("log_seq"), startBegin: n("start_begin"), startEnd: n("start_end"),
                     hugeSkipped: n("huge_skipped"))
        // the core keeps the last 60 lines with a monotonic log_seq: emit every unseen line even past line 60
        if l.logSeq < seenLogSeq { seenLogSeq = 0 }
        let unread = max(0, l.logSeq - seenLogSeq)
        for line in l.log.suffix(min(unread, l.log.count)) { log(line) }
        seenLogSeq = l.logSeq
        if l != live { live = l }
        let pct = Int((queueFraction * 100).rounded())
        let sub = continuedSubtitle(l)
        ProgressNotification.shared.update(.shaderPrep, title: "\(continuedTitle()) · \(pct) %", body: sub, pct: pct, fraction: queueFraction)
        if ShaderPrepBackground.shared.isActive {
            ShaderPrepBackground.shared.update(fraction: queueFraction, title: continuedTitle(), subtitle: sub)
        }
        guard let id = current, ["done", "cancelled", "failed"].contains(l.state) else { return }
        finish(id: id, state: l.state)
    }

    private func finish(id: String, state: String) {
        timer?.invalidate(); timer = nil
        let wasDequeued = dequeuedCurrent
        dequeuedCurrent = false
        _ = ibuilder_prepare_clear()
        current = nil
        userPaused = false
        queue.removeAll { $0.id == id }
        if let item = reinsertAfterFinish, item.id == id {
            reinsertAfterFinish = nil
            queue.insert(item, at: 0)
        } else if !wasDequeued {
            batchDone += 1
        }
        saveQueue()
        switch state {
        case "cancelled" where wasDequeued:
            notice = nil
        case "cancelled":
            stopped = true
            notice = String(localized: "Préparation annulée : ce qui est fait est gardé.")
        case "failed":
            notice = String(localized: "La préparation de ce jeu s'est arrêtée : voir le log.")
        default:
            notice = nil
        }
        refreshPlan(id, force: true)
        let finishedGames = batchDone
        pump()
        if current == nil, starting == false {
            // the queue is over (pump started nothing): said when it ended out of sight (« Prévenez-moi »); a cancel needs no word
            if UIPrefs.notifyOnBuildEnd, UIApplication.shared.applicationState != .active {
                switch state {
                case "done":
                    BuildQueue.post(title: String(localized: "Shaders prêts"),
                                    body: finishedGames > 1 ? String(localized: "\(finishedGames) jeux sont préparés.")
                                                            : String(localized: "Le jeu est préparé : il démarrera sans saccades de compilation."))
                case "failed":
                    BuildQueue.post(title: String(localized: "Préparation arrêtée"),
                                    body: String(localized: "La préparation des shaders s'est arrêtée : ouvre iBuilderNX pour voir pourquoi."))
                default: break
                }
            }
        }
        // the continued task is held across the games of a queue (pump has set `starting` for the next one): it ends when nothing is left to run
        endContinuedTaskIfIdle(success: state == "done")
        backgroundMayEnd(lastState: state)
    }

    /// Ends the continued task and the queue's progress count when no run is under way and none is starting.
    private func endContinuedTaskIfIdle(success: Bool) {
        guard current == nil, !starting else { return }
        // here and not in `finish`: a next game that does not start ends the queue without going through it
        ScreenAwake.release("shader-prep")
        batchDone = 0
        ProgressNotification.shared.clear(.shaderPrep)
        ShaderPrepBackground.shared.end(success: success)
    }

    // MARK: Persistence and log

    private var queueURL: URL { Engine.documents.appendingPathComponent("gameapp.prepare-queue.json") }

    private func loadQueue() {
        guard let data = try? Data(contentsOf: queueURL), let q = try? JSONDecoder().decode([QueueItem].self, from: data) else { return }
        queue = q.map { QueueItem(id: $0.id.uppercased(), name: $0.name, scope: $0.scope) }
    }

    private func saveQueue() {
        if queue.isEmpty { try? FileManager.default.removeItem(at: queueURL); return }
        if let data = try? JSONEncoder().encode(queue) { try? data.write(to: queueURL, options: .atomic) }
    }

    private nonisolated static let logIso = ISO8601DateFormatter()

    /// `Documents/gameapp.prepare.log`: the preparation's own journal (the Réglages › Journaux pane can show it: `LogPane.Source.file`).
    private func log(_ line: String) {
        let url = Engine.documents.appendingPathComponent("gameapp.prepare.log")
        let now = Date()
        io.async {
            let stamp = Self.logIso.string(from: now)
            let text = "\(stamp) \(line)\n"
            guard let data = text.data(using: .utf8) else { return }
            if let h = try? FileHandle(forWritingTo: url) {
                _ = try? h.seekToEnd()
                try? h.write(contentsOf: data)
                try? h.close()
            } else {
                try? data.write(to: url)
            }
        }
    }
}
