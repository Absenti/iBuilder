import UIKit

/// The one owner of `UIApplication.isIdleTimerDisabled`.  A build, a shader preparation and the transfers each want the screen on for their own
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
