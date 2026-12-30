import Foundation

/// A scene event while a game runs, numbered as the engine's own iOS front end numbers them (`front_ios_focus_event(ev)`, called by
/// its SceneDelegate in `dm/ios/Sources/main.m`): 0 resign active, 1 enter background, 2 return to the foreground, 3 become active.
enum GameSceneEvent: Int, CaseIterable {
    case resignActive = 0, background = 1, foreground = 2, active = 3
}

/// One call on the running host (`host-prebuilt.dylib`), or on the app for the screen's idle timer.
enum HostLifecycleCall: Equatable {
    case movieActive(Int32)      // dm_movie_active: the movie decoder's recovery waits for activation
    case gamepadInactive         // dm_gamepad_inactive: releases everything held, pauses Switch 2 input
    case gamepadActive           // dm_gamepad_active
    case focus(Int32)            // dm_focus_set: 1 in focus, 2 out of focus, 3 in the background (what the game is told)
    case audioSession            // the app's audio session set again (GameAudioSession.configure, front_ios_audio_session)
    case audioSuspend(Int32)     // dm_audio_suspend
    case audioReset              // dm_audio_reset: the outputs made again after iOS restarted its audio service
    case clockFreeze(Int32)      // guest_clock_freeze_for(1, on): the guest's clock does not run while the app is away
    case saveFlush               // save_sync_flush: what the game committed goes out before iOS suspends the app
    case gfxSuspend(Int32)       // dm_gfx_suspend: 1 closes GPU submission and drains it (iOS kills an app that uses the GPU in the background)
    case idleTimer(disabled: Bool)
}

/// What a game needs on each scene event: the engine's `front_ios_focus_event`, call for call and in its order.
///
/// The host the app loads is built WITHOUT the engine's iOS front end (`front_ios.m`: its UI stack is not linked; the
/// `front_ios_focus_event` it exports is a stand-in that only logs, `load/glue_front_standin.m`), so nothing told a running game the
/// app had left: its GPU kept submitting in the background, its sound and its clock kept running. The app makes the same calls on the
/// functions the host does export (`GameLifecycle`). Pure: in the Swift gate.
///
/// Left out, with the reason: the quit prompt's close (`quit_close`, the engine's own launcher UI, not in this host) and
/// `dm_prewarm_upload_schedule` (front_ios's own scheduling, not exported by the shipped host).
enum GameLifecycleLogic {
    /// Bounded wait (ms) for probing iCloud save conflicts right after a background flush, in case the app is swiped away without Quit.
    static let backgroundConflictWaitMs: Int32 = 800

    static func shouldRecordConflictAfterBackgroundFlush(tornDown: Bool, hasTitleToProbe: Bool) -> Bool {
        !tornDown && hasTitleToProbe
    }

    static func calls(for event: GameSceneEvent) -> [HostLifecycleCall] {
        switch event {
        case .resignActive:
            return [.movieActive(0), .gamepadInactive, .focus(2)]
        case .background:
            // the GPU last: the save goes out and the sound stops first, then submission is closed and drained
            return [.idleTimer(disabled: false), .focus(3), .audioSuspend(1), .clockFreeze(1), .saveFlush, .gfxSuspend(1)]
        case .foreground:
            // the GPU first: everything after it may draw
            return [.gfxSuspend(0), .clockFreeze(0), .audioSession, .audioSuspend(0), .focus(2)]
        case .active:
            return [.idleTimer(disabled: true), .audioSuspend(0), .gamepadActive, .focus(1), .movieActive(1)]
        }
    }
}

/// What stops the sound of a running game: the app in the background, and another app's sound over ours (an alarm, a timer, a call refused in its banner), during which the app
/// stays active. Each has its own end, so each is kept on its own: the sound comes back when neither holds it (`front_ios.m`, `g_audio_bg` and `g_audio_intr`).
struct GameAudioHold: Equatable {
    /// `taken`: another app has the audio. `toTakeBack`: it is done with it, ours is not active again yet (the outputs would start on a session iOS refuses).
    enum Session: Equatable { case ours, taken, toTakeBack }

    private(set) var backgrounded = false
    private(set) var session = Session.ours
    /// iOS refused the last activation
    private var sessionOff = false
    private var resetPending = false

    var suspended: Bool { backgrounded || session != .ours }
    /// The session is to be set again now; in the background it waits for the return to the app, during an interruption for its end.
    var wantsSession: Bool { !backgrounded && session != .taken && (session == .toTakeBack || sessionOff || resetPending) }

    mutating func scene(_ event: GameSceneEvent) {
        if event == .background { backgrounded = true }
        if event == .foreground || event == .active { backgrounded = false }
        // active again: an interruption whose end was never told is over too (iOS does not always tell it)
        if event == .active, session == .taken { session = .toTakeBack }
    }

    mutating func interruption(began: Bool) { session = began ? .taken : .toTakeBack }

    /// The session was set again: given, it is ours whatever was told of an interruption; `active` false: iOS refused it (a call still under way).
    mutating func sessionSet(active: Bool) {
        sessionOff = !active
        if active { session = .ours }
    }

    /// iOS restarted its audio service: every output is dead, and can only be made again on an active session.
    mutating func servicesReset() { resetPending = true }

    /// Whether the outputs are to be made again now, once: asked right after `sessionSet`, before the sound is resumed.
    mutating func takeReset() -> Bool {
        guard resetPending, !suspended, !sessionOff else { return false }
        resetPending = false
        return true
    }
}

/// How long the player's Quit may take in the app (`Engine.quitGame`).
enum GameQuitLogic {
    /// Past it the app closes itself. Room for the host's saves to go out (5 s), the iCloud comparison (3 s), the save some games write only when they are asked to leave
    /// (`dm_oe_request_exit`, 15 s in sys/boot.rs), the host's saves again (5 s), then the engine's teardown (a few seconds: the GPU drained, the game's threads ended).
    static let inAppLimit = 45
    /// What one wait of `asked` seconds adds to the time the app really ran: a wait that came back much later is iOS having suspended the app meanwhile, and nothing in it ran.
    static func ranSeconds(asked: Double, elapsed: Double) -> Double { elapsed > asked + 9 ? asked : max(asked, elapsed) }
    /// Seconds after which the curtain says that the game is saving.
    static let savingNotice = 2
}
