import Foundation

/// The identifiers of the app's `BGContinuedProcessingTask`s (`BackgroundBuild`, `ShaderPrepBackground`, `BackgroundTransfer`), taken from
/// Info.plist's `BGTaskSchedulerPermittedIdentifiers` and not computed from the bundle id: SideStore / AltStore install the app under
/// `dev.ibuilder.app.<TEAMID>` on another person's free account, and do not rewrite that list (`dev.ibuilder.app.build.*`, ...), so
/// `<bundle id>.build.<n>` was refused by the scheduler there.  The wildcard entry of a family whose prefix is the running bundle id is preferred
/// (scripts/usb-install.sh adds `<its bundle id>.build.*` and the others to its copy), then the first one declared; the bundle id only when the list
/// has none.
enum BackgroundTaskIDs {
    /// `<prefix>.<family>.` for the family's wildcard entry (`family` is `build`, `prepare` or `transfer`).
    static func prefix(family: String, permitted: [String], bundleID: String?) -> String {
        let tail = ".\(family).*"
        let declared = permitted.filter { $0.hasSuffix(tail) && $0.count > tail.count }.map { String($0.dropLast()) }
        if let bundleID, let own = declared.first(where: { $0 == bundleID + ".\(family)." }) { return own }
        if let first = declared.first { return first }
        return (bundleID ?? "dev.ibuilder.app") + ".\(family)."
    }

    /// The same, from this app's own Info.plist.
    static func prefix(family: String) -> String {
        prefix(family: family,
               permitted: Bundle.main.object(forInfoDictionaryKey: "BGTaskSchedulerPermittedIdentifiers") as? [String] ?? [],
               bundleID: Bundle.main.bundleIdentifier)
    }
}

/// Pure lifecycle state machine for `BackgroundBuild` (tested directly on macOS without UIKit / BackgroundTasks).
///
/// Keeps `buildRunning` (the Rust chain is alive or unwinding) distinct from `currentTaskID` (a `BGContinuedProcessingTask`
/// is pending or active), so:
///  * an expiration arriving while the app is already in the foreground (`inForeground == true`) never pauses the build;
///  * an expiration in the background during shaders requests a clean pause and defers `setTaskCompleted(success: false)` until
///    `end()` (bounded by a short safety deadline in `BackgroundBuild`) instead of letting iOS suspend the process mid-unwind;
///  * a fallback `beginBackgroundTask` expiration (`BuildSession`) enters the same `pausedByExpiry` -> auto-resume path even
///    when no `BGContinuedProcessingTask` was active (`currentTaskID == nil`);
///  * `cameBack()` checks `buildRunning` (not `currentTaskID`), so returning while unwinding sets `autoResumeOnEnd` instead of
///    invoking `onResume` prematurely while `ChainRunner.running` is still true.
struct BackgroundBuildState: Equatable {
    /// Minimum interval between foreground re-submission attempts after iOS expires a task in foreground.
    static let foregroundResubmitInterval: TimeInterval = 60

    enum BeginAction: Equatable {
        case submitNew
        case reuseActiveTask
    }

    enum ExpiryAction: Equatable {
        case ignore
        case continueInForegroundCompleteNow
        case pauseInBackgroundDeferCompletion
        case continueUnpausableCompleteNow
    }

    enum AssertionExpiryAction: Equatable {
        case ignore
        case pauseAndAutoResume
    }

    enum ComeBackAction: Equatable {
        case none
        case deferResumeUntilEnd
        case resumeNow
    }

    enum EndAction: Equatable {
        case none
        case resumeNow
        case handoffToQueue
    }

    private(set) var buildRunning = false
    private(set) var currentTaskID: String?
    private(set) var taskActive = false
    private(set) var pausedByExpiry = false
    private(set) var autoResumeOnEnd = false
    private(set) var needsForegroundResubmit = false
    private(set) var lastTaskAttemptAt: TimeInterval?

    mutating func begin() {
        _ = beginForBuild()
    }

    mutating func beginForBuild() -> BeginAction {
        buildRunning = true
        pausedByExpiry = false
        autoResumeOnEnd = false
        needsForegroundResubmit = false
        if taskActive, currentTaskID != nil {
            return .reuseActiveTask
        }
        return .submitNew
    }

    mutating func submitted(id: String, now: TimeInterval = 0) {
        currentTaskID = id
        taskActive = false
        needsForegroundResubmit = false
        lastTaskAttemptAt = now
    }

    mutating func submitFailed(id: String, keepRetrying: Bool = false, now: TimeInterval = 0) {
        if currentTaskID == id { currentTaskID = nil }
        taskActive = false
        if keepRetrying {
            needsForegroundResubmit = true
            lastTaskAttemptAt = now
        }
    }

    mutating func started(id: String) -> Bool {
        guard currentTaskID == id else { return false }
        taskActive = true
        needsForegroundResubmit = false
        return true
    }

    mutating func expired(id: String, inForeground: Bool, inShaders: Bool, stopAlreadyRequested: Bool, now: TimeInterval = 0) -> ExpiryAction {
        guard currentTaskID == id else { return .ignore }
        currentTaskID = nil
        taskActive = false
        guard buildRunning else {
            needsForegroundResubmit = false
            return .continueUnpausableCompleteNow
        }
        if inForeground {
            needsForegroundResubmit = true
            lastTaskAttemptAt = now
            return .continueInForegroundCompleteNow
        }
        if inShaders, !pausedByExpiry, !stopAlreadyRequested {
            pausedByExpiry = true
            return .pauseInBackgroundDeferCompletion
        }
        return .continueUnpausableCompleteNow
    }

    /// True when leaving the app while a build runs with no `BGContinuedProcessingTask` granted yet: one last attempt before iOS suspends the process.
    var shouldResubmitOnResign: Bool {
        buildRunning && currentTaskID == nil && !taskActive && !pausedByExpiry
    }

    func shouldResubmitInForeground(inForeground: Bool, now: TimeInterval) -> Bool {
        guard buildRunning, inForeground, needsForegroundResubmit, currentTaskID == nil, !taskActive, !pausedByExpiry else {
            return false
        }
        if let last = lastTaskAttemptAt, now - last < Self.foregroundResubmitInterval {
            return false
        }
        return true
    }

    mutating func backgroundAssertionExpired(inForeground: Bool, stopAlreadyRequested: Bool) -> AssertionExpiryAction {
        guard buildRunning, !inForeground, !pausedByExpiry, !stopAlreadyRequested else { return .ignore }
        pausedByExpiry = true
        return .pauseAndAutoResume
    }

    /// The player asked for a pause (or a cancel) while the one iOS had asked for was still ending: the build stays paused, it does not start again by itself.
    mutating func playerStopped() {
        pausedByExpiry = false
        autoResumeOnEnd = false
    }

    mutating func cameBack() -> ComeBackAction {
        guard pausedByExpiry else { return .none }
        pausedByExpiry = false
        if buildRunning {
            autoResumeOnEnd = true
            return .deferResumeUntilEnd
        }
        return .resumeNow
    }

    mutating func end(success: Bool, inForeground: Bool, keepTaskForQueue: Bool = false) -> EndAction {
        buildRunning = false
        needsForegroundResubmit = false
        if success, keepTaskForQueue, taskActive, currentTaskID != nil {
            pausedByExpiry = false
            autoResumeOnEnd = false
            return .handoffToQueue
        }
        currentTaskID = nil
        taskActive = false
        if success {
            pausedByExpiry = false
            autoResumeOnEnd = false
            return .none
        }
        if autoResumeOnEnd || (pausedByExpiry && inForeground) {
            pausedByExpiry = false
            autoResumeOnEnd = false
            return .resumeNow
        }
        return .none
    }

    /// `BuildSession`'s fallback assertion expired and `backgroundAssertionExpired` asked for no pause (no build running, e.g. a reassembly, or the app
    /// is active): the run is paused only when the app is really in the background.  An assertion that expires as the app comes back to the
    /// foreground leaves a visible build running (it used to be paused with no resume).
    static func fallbackPauseOnAssertionExpiry(pausedByState: Bool, inForeground: Bool, stopAlreadyRequested: Bool) -> Bool {
        !pausedByState && !inForeground && !stopAlreadyRequested
    }

    /// Releases a `BGContinuedProcessingTask` that was kept alive for the next queued game when the queue stops or has no next build.
    mutating func releaseQueuedTask() -> Bool {
        guard !buildRunning, taskActive || currentTaskID != nil else { return false }
        currentTaskID = nil
        taskActive = false
        needsForegroundResubmit = false
        return true
    }

    /// True while the `didBecomeActiveNotification` observer must remain installed (build running or awaiting foreground auto-resume).
    var needsForegroundObserver: Bool { buildRunning || pausedByExpiry }
}

/// A paused build keeps what it read of its game in `extract/`, and there is one `extract/`: another game's build takes its place (`BuildQueue.add`).  Whether the player is told first.
enum PausedBuildLogic {
    /// `paused`: the file of the paused build (`ChainRunner.pausedContainer`), or its title; `asked`: the one the player asks to build.  The same file goes on from where it was, nothing is lost.
    static func asks(paused: String?, asked: String?) -> Bool {
        guard let paused, let asked else { return false }
        return paused.caseInsensitiveCompare(asked) != .orderedSame   // as `ChainRunner.sameContainer`
    }

    struct Question: Equatable {
        /// the paused build: its file, or its title id when only the disk knows it (`fromDisk`)
        var paused: String
        var fromDisk: Bool
    }

    /// Whether this start asks, and about which build.  `paused` / `asked`: the files, known while the app that paused is still open.  Opened again since, only the files on disk
    /// know the pause, by title (`diskOwner`, read only then), and the game asked for is compared by its title: none known, no question.  `running`: a build runs, and its own
    /// files on disk look like a pause.
    static func question(paused: String?, asked: String?, title: String?, running: Bool, diskOwner: () -> String?) -> Question? {
        if let paused { return asks(paused: paused, asked: asked) ? Question(paused: paused, fromDisk: false) : nil }
        guard !running, let title, let owner = diskOwner()?.uppercased(), asks(paused: owner, asked: title) else { return nil }
        return Question(paused: owner, fromDisk: true)
    }
}

/// What the build queue does when a run ends (`BuildQueue.chainEnded`): pure, tested on macOS.
///
/// A pause iOS imposed (`BGContinuedProcessingTask` expired, or the fallback assertion) is resumed by `BackgroundBuild` by itself, straight through
/// `ChainRunner`, not through the queue: its item stays running and the queue keeps its autostart, so that the game after it starts once it is built.
/// A pause the player asked for (rc 131 with no resume coming) stops the queue as before.
enum BuildQueueEndLogic {
    enum ItemAction: Equatable {
        case remove              // built (rc 0) or cancelled (rc 130)
        case paused              // stopped, the player resumes it
        case autoResuming        // paused by iOS: resumed by itself, still running
        case failed
    }

    enum Notice: Equatable {
        case none
        case ended               // the usual « Build terminé / en pause / arrêté »
        case autoResumeOnReturn  // paused by iOS while away: it goes on when the app is opened again
    }

    struct Decision: Equatable {
        var item: ItemAction
        var stopAutostart: Bool
        var notice: Notice
    }

    /// A pause the player asked for (or the stop after step 2) holds a queue that was going on: resuming that build lets it go on.
    /// A cancel or a failure ends it: the player starts it again.
    static func holds(_ d: Decision, autostart: Bool, hasQueued: Bool) -> Bool {
        d.item == .paused && autostart && hasQueued
    }

    /// Whether what the app said about a waiting game still holds: the game still waits, and the queue still is (or is not) going on, as when it was said.
    static func noticeHolds(stillQueued: Bool, autostartThen: Bool, autostartNow: Bool) -> Bool {
        stillQueued && autostartThen == autostartNow
    }

    /// `autoResumes`: `BackgroundBuild.end` resumed the run or will on the way back to the app; `inForeground`: the app is active now.
    static func decide(rc: Int32?, autoResumes: Bool, inForeground: Bool) -> Decision {
        switch rc {
        case 0: return Decision(item: .remove, stopAutostart: false, notice: .ended)
        case 75: return Decision(item: .paused, stopAutostart: true, notice: .ended)
        case 131 where autoResumes:
            return Decision(item: .autoResuming, stopAutostart: false, notice: inForeground ? .none : .autoResumeOnReturn)
        case 131: return Decision(item: .paused, stopAutostart: true, notice: .ended)
        case 130: return Decision(item: .remove, stopAutostart: true, notice: .ended)
        default: return Decision(item: .failed, stopAutostart: true, notice: .ended)
        }
    }
}
