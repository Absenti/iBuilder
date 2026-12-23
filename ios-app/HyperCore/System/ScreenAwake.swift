import UIKit

/// The one owner of `UIApplication.isIdleTimerDisabled`.  A build, a shader preparation, the transfers and a game on screen each want the screen on for their own
/// time; each holds it under its own reason and the screen may sleep again only when no reason is left (a holder that ends never turns the screen
/// off under another one that still runs, nor leaves it on after them).
@MainActor
enum ScreenAwake {
    private static var reasons = Set<String>()

    static func hold(_ reason: String) {
        reasons.insert(reason)
        apply()
    }

    static func release(_ reason: String) {
        reasons.remove(reason)
        apply()
    }

    static var isHeld: Bool { !reasons.isEmpty }

    private static func apply() {
        let on = !reasons.isEmpty
        if UIApplication.shared.isIdleTimerDisabled != on { UIApplication.shared.isIdleTimerDisabled = on }
    }
}

/// A long job the player started and waits for (an IPA export, a shader pack): the screen stays on, or iOS would lock it, suspend the app and often end it before the
/// file is whole (Pokopia's pack, 2026-12-21: only a `.part` left), and the app keeps iOS's short grace once it is left. Past that grace iOS suspends it: the job goes on
/// when the app comes back.
@MainActor
final class LongJob {
    private let reason: String
    private var task: UIBackgroundTaskIdentifier = .invalid
    private var over = false

    init(_ name: String) {
        reason = "\(name)-\(UUID().uuidString)"
        ScreenAwake.hold(reason)
        task = UIApplication.shared.beginBackgroundTask(withName: "ibuilder.\(name)") { [weak self] in
            MainActor.assumeIsolated { self?.endGrace() }
        }
    }

    private func endGrace() {
        guard task != .invalid else { return }
        UIApplication.shared.endBackgroundTask(task)
        task = .invalid
    }

    func end() {
        guard !over else { return }
        over = true
        ScreenAwake.release(reason)
        endGrace()
    }
}
