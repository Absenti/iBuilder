import BackgroundTasks
import Foundation
import UIKit

/// « Continuer quand je quitte l'app » (`prepare_continue`; independent of the Mode doux and of the priority): a preparation under way keeps running when the person leaves the app, through iOS 26's `BGContinuedProcessingTask` (the same mechanism as `BackgroundBuild`, which
/// documents the field reports behind its rules; this class repeats them):
///  * the request is `.fail` (a run that cannot continue NOW is not queued behind an unknown load: it simply stays a foreground run), resources default (CPU);
///  * the identifier is `<prefix>.prepare.<n>`, permitted by the wildcard `<prefix>.prepare.*` of Info.plist (`BGTaskSchedulerPermittedIdentifiers`, read by `BackgroundTaskIDs`; `UIBackgroundModes` already has
///    `processing`); a handler is registered once per identifier, just before its submit (a second registration of an identifier kills the app, hence the counter);
///  * the system wants a request made from the foreground: `ShaderPrep` asks when a run STARTS (the person just tapped, as `BackgroundBuild` does), once for the whole queue, and ends the task when
///    the queue has nothing left. It does not ask on `willResignActive`: Control Center and Face ID resign too and would cost a request each (that is only the fallback when no task is held);
///  * the task must report progress or the scheduler expires it as stalled: the units follow the run's fraction, never go back, and gain one unit every 3 s without news (a run stopped by
///    the phone's heat for minutes is not a stalled task);
///  * on expiration the system ends the TASK, not the process: the run is paused as `ShaderPrep.backgroundExpired()` does for the overnight task (`onExpire`), and goes on when the app is in front.
/// Where it is unavailable (before iOS 26, a simulator that refuses it, the system saying no) the run goes on as it always did: foreground only.
@MainActor
final class ShaderPrepBackground {
    static let shared = ShaderPrepBackground()

    private static let units: Int64 = 10_000
    private var counter = 0
    private var currentID: String?
    private var lastUnits: Int64 = 0
    private var lastAdvance = Date()
    private var lastSubtitle = ""
    private var lastTitle = ""
    private var submittedAt = Date()
    /// Held as `Any`: `BGContinuedProcessingTask` exists from iOS 26 only.
    private var task: Any?
    /// What to do when the system takes the time back (`ShaderPrep` pauses the run).
    var onExpire: (() -> Void)?

    /// Why the task is or is not there (the journal's French line; the UI does not show it).
    private(set) var status = "pas encore demandée"

    var isActive: Bool { currentID != nil }

    static var available: Bool {
        if #available(iOS 26.0, *) { return true }
        return false
    }

    static var prefix: String { BackgroundTaskIDs.prefix(family: "prepare") }

    private func note(_ line: String) {
        status = line
        RunJournal.app("préparation des shaders, arrière-plan : \(line)")
    }

    /// Asks the system to keep the run going in the background.  Never throws, never blocks the run.
    func begin(title: String) {
        guard #available(iOS 26.0, *) else {
            note("indisponible avant iOS 26 : la préparation continue tant qu'iOS garde l'app")
            return
        }
        guard currentID == nil else { return }
        lastUnits = 0
        lastAdvance = Date()
        lastSubtitle = ""
        lastTitle = title
        counter += 1
        let id = Self.prefix + String(counter)
        let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: id, using: nil) { [weak self] t in
            guard let continued = t as? BGContinuedProcessingTask else { t.setTaskCompleted(success: false); return }
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.started(continued, id: id) } }
        }
        guard registered else {
            note("le système a refusé l'enregistrement de la tâche (identifiant absent d'Info.plist ?)")
            return
        }
        let request = BGContinuedProcessingTaskRequest(identifier: id, title: title, subtitle: String(localized: "Démarrage"))
        request.strategy = .fail
        currentID = id
        submittedAt = Date()
        note("tâche \(id) demandée")
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            if currentID == id { currentID = nil }
            note("la préparation ne tourne que si l'app reste ouverte (\((error as NSError).code) : \(error.localizedDescription))")
        }
    }

    @available(iOS 26.0, *)
    private func started(_ continued: BGContinuedProcessingTask, id: String) {
        guard currentID == id else { continued.setTaskCompleted(success: true); return }   // the run ended (or the app came back) before the system got here
        task = continued
        continued.progress.totalUnitCount = Self.units
        continued.progress.completedUnitCount = lastUnits
        continued.expirationHandler = { [weak self] in
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.expired(id: id) } }
        }
        note("tâche \(id) acceptée par iOS \(Int(Date().timeIntervalSince(submittedAt))) s après sa demande")
    }

    /// Feeds the system's progress UI; called once a second by `ShaderPrep.poll` while a run is under way.
    /// `title` follows the game under way (a queue keeps one task).
    func update(fraction: Double, title: String, subtitle: String) {
        guard #available(iOS 26.0, *), let continued = task as? BGContinuedProcessingTask else { return }
        let real = Int64(max(0, min(1, fraction)) * Double(Self.units))
        var next = max(lastUnits, real)
        if next == lastUnits, Date().timeIntervalSince(lastAdvance) >= 3, lastUnits + 1 < Self.units { next = lastUnits + 1 }
        if next != lastUnits { lastUnits = next; lastAdvance = Date(); continued.progress.completedUnitCount = next }
        let step = subtitle.count > 80 ? String(subtitle.prefix(80)) : subtitle
        if step != lastSubtitle || title != lastTitle {
            lastSubtitle = step
            lastTitle = title
            continued.updateTitle(title, subtitle: step)
        }
    }

    @available(iOS 26.0, *)
    private func expired(id: String) {
        guard currentID == id else { return }
        note("iOS a terminé la tâche \(Int(Date().timeIntervalSince(submittedAt))) s après sa demande")
        // the pause is asked for first, then the task completed (as the system asks on expiration): completed first, iOS could suspend the process
        // before the workers were told to pause
        onExpire?()
        end(success: false)
    }

    /// The run ended, or the app is in front again: the task is completed (a request the system never started is withdrawn).
    func end(success: Bool) {
        let id = currentID
        currentID = nil
        if #available(iOS 26.0, *) {
            if let continued = task as? BGContinuedProcessingTask {
                if success { continued.progress.completedUnitCount = Self.units }
                continued.expirationHandler = nil
                continued.setTaskCompleted(success: success)
            } else if let id {
                BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: id)
            }
        }
        task = nil
    }
}
