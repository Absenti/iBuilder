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
