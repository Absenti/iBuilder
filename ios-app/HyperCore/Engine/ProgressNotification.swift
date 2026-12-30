import Foundation
import UserNotifications

/// Posts and updates a single silent replacing notification (`ibuilder.live.progress`) so build and shader
/// preparation and transfer progress (game name, percentage, stage, thermal state, time left) appears in the notification bar and
/// lock screen alongside iOS 26's Dynamic Island continued-processing task.
@MainActor
final class ProgressNotification {
    static let shared = ProgressNotification()
    private static let identifier = "ibuilder.live.progress"

    /// One replacing notification per activity (they may run together: a NAS download during a shader preparation), grouped in one thread.
    enum Activity: String, CaseIterable { case build, shaderPrep = "shader-prep", transfers }

    private struct Throttle { var lastPostedAt: Date?; var lastPct = -1; var lastBody = ""; var eta = ProgressEta() }
    private var state: [Activity: Throttle] = [:]
    /// Bumped by `clear`: an `update` whose permission check comes back after it must not post its stale percentage again.
    private var generation: [Activity: Int] = [:]
    private var permissionAsked = false

    private static func identifier(_ a: Activity) -> String { a == .build ? identifier : identifier + "." + a.rawValue }

    func requestPermissionIfNotDetermined() {
        guard !permissionAsked else { return }
        UNUserNotificationCenter.current().getNotificationSettings { settings in
            guard settings.authorizationStatus == .notDetermined else { return }
            Task { @MainActor in
                guard !self.permissionAsked else { return }
                self.permissionAsked = true
                UNUserNotificationCenter.current().requestAuthorization(options: [.alert]) { _, _ in }
            }
        }
    }

    /// `fraction` (0…1) feeds the time-left estimate said after the body (« · ~4 min »); `pct` alone is used when it is nil.
    func update(_ activity: Activity = .build, title: String, body: String, pct: Int, fraction: Double? = nil, force: Bool = false) {
        let now = Date()
        var t = state[activity] ?? Throttle()
        t.eta.add(time: now.timeIntervalSinceReferenceDate, fraction: fraction ?? Double(pct) / 100)
        let elapsed = t.lastPostedAt.map { now.timeIntervalSince($0) } ?? .infinity
        let pctStep = abs(pct - t.lastPct) >= 5
        let bodyChanged = body != t.lastBody && elapsed >= 3
        let periodic = elapsed >= 8
        guard force || pctStep || bodyChanged || periodic else { state[activity] = t; return }

        t.lastPostedAt = now
        t.lastPct = pct
        t.lastBody = body
        state[activity] = t
        let shown = t.eta.remaining.map { body + " · " + ProgressEta.label(seconds: $0) } ?? body
        let id = Self.identifier(activity)
        let posted = generation[activity, default: 0]

        UNUserNotificationCenter.current().getNotificationSettings { settings in
            guard settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional else { return }
            Task { @MainActor in
                // cleared while the settings were read (the activity ended): « … · 97 % » would stay in the notification bar
                guard self.generation[activity, default: 0] == posted else { return }
                let content = UNMutableNotificationContent()
                content.title = title
                content.body = shown
                content.sound = nil
                content.interruptionLevel = .passive
                content.relevanceScore = 0.8
                content.threadIdentifier = "ibuilder.activity"
                UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: id, content: content, trigger: nil))
            }
        }
    }

    func clear(_ activity: Activity = .build) {
        state[activity] = nil
        generation[activity, default: 0] += 1
        let id = Self.identifier(activity)
        let center = UNUserNotificationCenter.current()
        center.removePendingNotificationRequests(withIdentifiers: [id])
        center.removeDeliveredNotifications(withIdentifiers: [id])
    }

    func clearAllProgressNotifications() {
        for activity in Activity.allCases {
            clear(activity)
        }
    }
}
