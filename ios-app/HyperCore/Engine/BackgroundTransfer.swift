import BackgroundTasks
import Foundation
import UIKit

/// Keeps active NAS / LAN / Files transfers (downloads and uploads alike) running in the background: a `beginBackgroundTask` on every iOS
/// version, and on iOS 26+ a `BGContinuedProcessingTask` showing live system progress.
///
/// When that system task is stopped (by the user from the system progress UI, or by iOS) with the app out of sight, the downloads are paused
/// (`SourceStore.cancelAllTransfers`), the uploads cancelled, and no new task is submitted until every transfer has ended.  With the app in
/// front the transfers go on, and a new task is asked for when the app is left.  The task ends with the real outcome: success only
/// when no transfer of the session failed.
@MainActor
final class BackgroundTransfer {
    static let shared = BackgroundTransfer()

    struct Snapshot {
        var title: String
        var fraction: Double
        var text: String
    }

    private static let units: Int64 = 10_000
    private var counter = 0
    private var currentID: String?
    private var heartbeat: Timer?
    private var provider: (() -> Snapshot)?
    private var lastUnits: Int64 = 0
    private var lastSubtitle = ""
    private var task: Any?
    private var bgTask: UIBackgroundTaskIdentifier = .invalid
    /// A transfer of this session failed (the system task then ends with `success: false`).
    private var hadFailure = false
    /// At least one transfer of this session finished cleanly (prevents "Tous les fichiers sont arrivés" when all were paused/cancelled).
    private var hadSuccess = false
    /// A transfer of this session was paused (a pause from an earlier session, kept across relaunches, does not count).
    private var hadPause = false
    /// The system task was stopped: the transfers were cancelled, nothing is resubmitted until they all ended.
    private var stopped = false
    /// iOS took the system task back while the app was in front: asked for again when the app is left.
    private var takenBack = false

    private init() {
        NotificationCenter.default.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { BackgroundTransfer.shared.appWillResign() }
        }
    }

    /// Every protection is asked for again each time the app is left: the system task iOS took back, and the `beginBackgroundTask` that ran out
    /// during an earlier absence (`keepAlive` holds one at most, `begin` too).
    private func appWillResign() {
        takenBack = false
        let downloads = SourceStore.shared.downloads
        let uploads = UploadStore.shared.jobs
        sync(downloads: downloads, uploads: uploads)
        // no system task yet: taken back, or refused when it was asked for (a build held the only one iOS gives): this is the last chance before the app is suspended
        if currentID == nil, task == nil, heartbeat != nil, !stopped, !(downloads.isEmpty && uploads.isEmpty) {
            submitContinuedTask(title: Self.title(downloads: Array(downloads.values), uploads: Array(uploads.values)))
        }
    }

    static var prefix: String { BackgroundTaskIDs.prefix(family: "transfer") }

    var isActive: Bool { task != nil || currentID != nil }

    /// Tells the session how a transfer ended (called before the `sync` that follows its removal).
    func notePaused() { hadPause = true }

    func noteOutcome(ok: Bool, cancelled: Bool = false) {
        if ok {
            hadSuccess = true
        } else if !cancelled {
            hadFailure = true
        }
    }

    func sync(downloads: [String: DownloadState], uploads: [String: UploadJob]) {
        let totalCount = downloads.count + uploads.count
        keepAlive(totalCount > 0)
        if totalCount == 0 {
            if isActive || heartbeat != nil {
                ProgressNotification.shared.clear(.transfers)
                // said when it ended out of sight (« Prévenez-moi »); a transfer the user stopped or paused needs no false completion word
                if !stopped, UIPrefs.notifyOnBuildEnd, UIApplication.shared.applicationState != .active {
                    if hadFailure {
                        BuildQueue.post(title: String(localized: "Transfert interrompu"),
                                        body: String(localized: "Un transfert ne s'est pas terminé : ouvre iBuilderNX pour le relancer."))
                    } else if hadSuccess && !hadPause {
                        BuildQueue.post(title: String(localized: "Transferts terminés"), body: String(localized: "Tous les fichiers sont arrivés."))
                    }
                }
                end(success: hadSuccess && !hadFailure && !stopped)
            }
            hadFailure = false
            hadSuccess = false
            hadPause = false
            stopped = false
            takenBack = false
            return
        }
        if stopped || takenBack { return }
        // The same title at the submission and on every tick (the tick used to replace it with a generic one within a second)
        begin(title: Self.title(downloads: Array(downloads.values), uploads: Array(uploads.values))) {
            let dls = Array(SourceStore.shared.downloads.values)
            let ups = Array(UploadStore.shared.jobs.values)
            let sum = TransferProgressMath.aggregate(dls.map { ($0.done, $0.total) } + ups.map { ($0.state.done, $0.state.total) })
            let done = sum.done, total = sum.total, frac = sum.fraction
            let pct = Int((frac * 100).rounded())
            return Snapshot(title: Self.title(downloads: dls, uploads: ups), fraction: frac,
                            text: "\(pct) % · \(DownloadMetricsFormatter.formatTransferred(done: done, total: total))")
        }
    }

    /// One transfer: what it is (the game's name for a download, the upload's own title); several: how many.
    private static func title(downloads: [DownloadState], uploads: [UploadJob]) -> String {
        TransferTitle.make(downloadNames: downloads.map(\.name), uploadTitles: uploads.map(\.title))
    }

    func begin(title: String, provider: @escaping () -> Snapshot) {
        self.provider = provider
        if currentID != nil || task != nil || heartbeat != nil { return }
        lastUnits = 0
        lastSubtitle = ""
        heartbeat?.invalidate()
        heartbeat = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        submitContinuedTask(title: title)
    }

    private func submitContinuedTask(title: String) {
        guard #available(iOS 26.0, *) else { return }
        counter += 1
        let id = Self.prefix + String(counter)
        let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: id, using: nil) { [weak self] t in
            guard let continued = t as? BGContinuedProcessingTask else {
                t.setTaskCompleted(success: false)
                return
            }
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.started(continued, id: id) } }
        }
        guard registered else { return }
        let request = BGContinuedProcessingTaskRequest(
            identifier: id,
            title: title,
            subtitle: String(localized: "Transfert en cours")
        )
        request.strategy = .fail
        currentID = id
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            if currentID == id { currentID = nil }
        }
    }

    @available(iOS 26.0, *)
    private func started(_ continued: BGContinuedProcessingTask, id: String) {
        guard currentID == id else {
            continued.setTaskCompleted(success: true)
            return
        }
        continued.progress.totalUnitCount = Self.units
        continued.progress.completedUnitCount = lastUnits
        continued.expirationHandler = { [weak self] in
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    // the task is held strongly here (a weak reference could already be gone); the handler is dropped, which breaks the
                    // task -> handler -> task cycle.  It is completed only if it is still ours: `end()` may have completed it meanwhile.
                    continued.expirationHandler = nil
                    guard let self else { continued.setTaskCompleted(success: false); return }
                    guard self.currentID == id, (self.task as AnyObject?) === continued else { return }
                    self.task = nil
                    self.currentID = nil
                    if UIApplication.shared.applicationState == .active {
                        // the app is in front: only the background task is gone, the transfers need nothing from it
                        self.takenBack = true
                        RunJournal.app("transferts : tâche système arrêtée, l'app est au premier plan, les transferts continuent")
                        continued.setTaskCompleted(success: false)
                        return
                    }
                    self.heartbeat?.invalidate()
                    self.heartbeat = nil
                    self.provider = nil
                    self.stopped = true
                    ProgressNotification.shared.clear(.transfers)
                    RunJournal.app("transferts : tâche système arrêtée, téléchargements mis en pause")
                    SourceStore.shared.cancelAllTransfers()
                    UploadStore.shared.cancelAll()
                    if UIPrefs.notifyOnBuildEnd {
                        BuildQueue.post(title: String(localized: "Transfert interrompu"),
                                        body: String(localized: "Un transfert ne s'est pas terminé : ouvre iBuilderNX pour le relancer."))
                    }
                    continued.setTaskCompleted(success: false)
                }
            }
        }
        task = continued
        lastSubtitle = ""
        tick()
    }

    private func tick() {
        guard let snap = provider?() else { return }
        let targetUnits = TransferProgressMath.nextUnits(fraction: snap.fraction, last: lastUnits, units: Self.units)
        lastUnits = targetUnits
        if !stopped {
            ProgressNotification.shared.update(.transfers, title: snap.title, body: snap.text,
                                               pct: Int((snap.fraction * 100).rounded()), fraction: snap.fraction)
        }
        guard #available(iOS 26.0, *), let continued = task as? BGContinuedProcessingTask else { return }
        continued.progress.completedUnitCount = targetUnits
        if snap.text != lastSubtitle || continued.title != snap.title {
            lastSubtitle = snap.text
            continued.updateTitle(snap.title, subtitle: snap.text)
        }
    }

    /// A `beginBackgroundTask` and the screen kept on while any transfer runs (downloads and uploads: an auto-save upload started on the way back to
    /// the foreground must not stop as soon as the app leaves it again).
    private func keepAlive(_ active: Bool) {
        if active {
            ScreenAwake.hold("transfers")
            if bgTask == .invalid {
                // the expiration handler runs on the main thread, synchronously: the task is ended right there, before iOS suspends the app
                bgTask = UIApplication.shared.beginBackgroundTask(withName: "ibuilder.transfer") { [weak self] in
                    MainActor.assumeIsolated {
                        guard let self, self.bgTask != .invalid else { return }
                        UIApplication.shared.endBackgroundTask(self.bgTask)
                        self.bgTask = .invalid
                    }
                }
            }
        } else {
            ScreenAwake.release("transfers")
            if bgTask != .invalid {
                UIApplication.shared.endBackgroundTask(bgTask)
                bgTask = .invalid
            }
        }
    }

    func end(success: Bool) {
        heartbeat?.invalidate()
        heartbeat = nil
        provider = nil
        let pendingId = currentID
        currentID = nil
        if #available(iOS 26.0, *), let continued = task as? BGContinuedProcessingTask {
            continued.progress.completedUnitCount = success ? Self.units : lastUnits
            continued.expirationHandler = nil
            continued.setTaskCompleted(success: success)
        } else if #available(iOS 26.0, *), let pendingId {
            BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: pendingId)
        }
        task = nil
    }
}
