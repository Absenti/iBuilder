import AVFoundation
import UIKit

/// Tells the running game that the app left or came back (`GameLifecycleLogic`: the engine's own `front_ios_focus_event`, which the
/// host the app loads does not carry). Installed by the game screen for its lifetime; it acts only once the boot has loaded the host.
///
/// Every symbol is resolved through `ibuilder_host_symbol` (the host is `RTLD_LOCAL`), each one optional: a host that does not export a
/// function (`dm_gamepad_inactive` is only in the next host) skips that call, and the others still run.
@MainActor
final class GameLifecycle {
    private var observers: [NSObjectProtocol] = []
    private var audio = GameAudioHold()
    /// whose audio settings the session takes when it is set again
    private let gameID: String?
    /// The player's Quit has started (`Engine.quitGame`): no event reaches the host any more. Its saves are being flushed (up to 5 s) and its teardown
    /// follows; a `save_sync_flush(20000)` started by leaving the app in that window would run into it. Never reset: a process quits one game (another
    /// one needs the app opened again, `Engine.engineSpentInProcess`), and a Quit that cannot tear down in the app closes it.
    static var quitInProgress = false

    init(gameID: String? = nil) {
        self.gameID = gameID
        audio.sessionSet(active: !GameAudioSession.activationFailed)   // as the game screen just left it
        let nc = NotificationCenter.default
        let events: [(Notification.Name, GameSceneEvent)] = [
            (UIApplication.willResignActiveNotification, .resignActive),
            (UIApplication.didEnterBackgroundNotification, .background),
            (UIApplication.willEnterForegroundNotification, .foreground),
            (UIApplication.didBecomeActiveNotification, .active),
        ]
        for (name, event) in events {
            observers.append(nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.handle(event) }
            })
        }
        // An alarm, a timer or a call refused in its banner leaves the app active: no scene event says that the sound may come back
        observers.append(nc.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: .main) { [weak self] note in
            guard let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt, let type = AVAudioSession.InterruptionType(rawValue: raw) else { return }
            // 1, « the app was suspended »: told on the way back from the background, with no end to wait for (old iOS)
            if note.userInfo?[AVAudioSessionInterruptionReasonKey] as? UInt == 1 { return }
            MainActor.assumeIsolated { self?.interruption(began: type == .began) }
        })
        observers.append(nc.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.mediaServicesReset() }
        })
    }

    /// The game screen goes away: no more events, and the screen may lock again. A game left suspended (the screen closed while
    /// the app was away) is not resumed: the quit that closed it ends the host's process side of it.
    func stop() {
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers.removeAll()
        ScreenAwake.release("game")
    }

    /// The game is on screen and the host may be loaded: the screen stays on, as the engine keeps it while a game is active.
    func gameShown() {
        if !audio.backgrounded { ScreenAwake.hold("game") }
    }

    private func handle(_ event: GameSceneEvent) {
        guard !Self.quitInProgress else { return }
        audio.scene(event)
        if event == .active { takeSessionBack() }
        // Before the boot has loaded the host there is no game to tell (`dm_host_probe_boot` is in every host).
        guard Self.sym("dm_host_probe_boot") != nil else {
            if event == .foreground { perform(.audioSession) }   // the host opens its sound on it when it is there
            return
        }
        RunJournal.app("cycle de vie du jeu : \(Self.label(event))")
        for call in GameLifecycleLogic.calls(for: event) { perform(call) }
    }

    private func interruption(began: Bool) {
        guard !Self.quitInProgress else { return }
        audio.interruption(began: began)
        RunJournal.app(began ? "son du jeu : coupé par une autre app (alarme, appel)" : "son du jeu : la coupure est finie")
        if began { perform(.audioSuspend(1)) } else { takeSessionBack() }
    }

    /// The session set again when it is due (an interruption over, iOS's audio service restarted, a refusal on the way back), and the sound with it once iOS gives it: right
    /// after a call it may still refuse, and an app that never left gets no other event to try again on.
    private func takeSessionBack(retries: Int = 3) {
        guard !Self.quitInProgress, !observers.isEmpty, audio.wantsSession else { return }
        perform(.audioSession)
        perform(.audioSuspend(0))
        if audio.wantsSession, retries > 0 {
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in self?.takeSessionBack(retries: retries - 1) }
        }
    }

    /// iOS restarted its audio service: the session and every output of the game are to be made again, when the game may be heard.
    private func mediaServicesReset() {
        guard !Self.quitInProgress else { return }
        RunJournal.app("son du jeu : iOS a relancé son service audio, les sorties sont à refaire")
        audio.servicesReset()
        takeSessionBack()
    }

    private func perform(_ call: HostLifecycleCall) {
        typealias IntFn = @convention(c) (Int32) -> Void
        typealias VoidFn = @convention(c) () -> Void
        func int(_ name: String, _ v: Int32) { if let p = Self.sym(name) { unsafeBitCast(p, to: IntFn.self)(v) } }
        func void(_ name: String) { if let p = Self.sym(name) { unsafeBitCast(p, to: VoidFn.self)() } }
        switch call {
        case .movieActive(let v): int("dm_movie_active", v)
        case .gamepadInactive: void("dm_gamepad_inactive")
        case .gamepadActive: void("dm_gamepad_active")
        case .focus(let v): int("dm_focus_set", v)
        case .audioSession:
            GameAudioSession.configure(gameID: gameID)
            audio.sessionSet(active: !GameAudioSession.activationFailed)
            if audio.takeReset() { perform(.audioReset) }   // on an active session, and before `dm_audio_suspend(0)` starts the outputs
        case .audioSuspend(let v):
            int("dm_audio_suspend", v != 0 || audio.suspended ? 1 : 0)   // 0: unless the background or an interruption still holds it
            // iOS does not always tell the end of an interruption: the engine's vibrations wait for it alone (DM_HAPTICS_INTERRUPTED, 2) and stayed off
            // for the rest of the game. They come back with the sound
            if v == 0, !audio.suspended, let p = Self.sym("dm_haptics_suspend") { unsafeBitCast(p, to: (@convention(c) (UInt32, Int32) -> Void).self)(2, 0) }
        case .audioReset: void("dm_audio_reset")
        case .clockFreeze(let v):
            if let p = Self.sym("guest_clock_freeze_for") {
                unsafeBitCast(p, to: (@convention(c) (Int32, Int32) -> Void).self)(1, v)
            }
        case .saveFlush: Self.flushSavesInBackground()
        case .gfxSuspend(let v): int("dm_gfx_suspend", v)
        case .idleTimer(let disabled): if disabled { ScreenAwake.hold("game") } else { ScreenAwake.release("game") }
        }
    }

    /// `save_sync_flush(20000)` off the main thread, inside a background task (iOS gives one about half a minute), as the engine does.
    /// It returns at once when the host's cloud saves are off.
    private static func flushSavesInBackground() {
        guard let p = sym("save_sync_flush") else { return }
        let flush = unsafeBitCast(p, to: (@convention(c) (Int32) -> Int32).self)
        let app = UIApplication.shared
        var task = UIBackgroundTaskIdentifier.invalid
        let end = { if task != .invalid { app.endBackgroundTask(task); task = .invalid } }
        task = app.beginBackgroundTask(withName: "game save", expirationHandler: end)
        DispatchQueue.global(qos: .utility).async {
            // a Quit may have torn the host down since the block was queued: its pointer is not called any more
            if ibuilder_host_torn_down() == 0 {
                if flush(20_000) == 0 { RunJournal.app("cycle de vie du jeu : la sauvegarde n'est pas partie avant la suspension") }
                // record conflicts across all accounts before iOS may kill the app on swipe-close (Quit would never run)
                if GameLifecycleLogic.shouldRecordConflictAfterBackgroundFlush(
                    tornDown: ibuilder_host_torn_down() != 0,
                    hasTitleToProbe: CloudSavesBookmark.titleToProbe != nil
                ) {
                    CloudSavesBookmark.recordConflictBeforeTeardown(waitMs: GameLifecycleLogic.backgroundConflictWaitMs)
                }
            }
            DispatchQueue.main.async(execute: end)
        }
    }

    private static func sym(_ name: String) -> UnsafeMutableRawPointer? {
        name.withCString { ibuilder_host_symbol($0) }
    }

    private static func label(_ e: GameSceneEvent) -> String {
        switch e {
        case .resignActive: return "inactif"
        case .background: return "arrière-plan (GPU suspendu)"
        case .foreground: return "retour au premier plan (GPU repris)"
        case .active: return "actif"
        }
    }
}

/// Asks iOS to let the app run while a game quits (its saves, then the engine's teardown), when the player leaves the app right after « Quitter ».
@MainActor
final class QuitAssertion {
    private var task = UIBackgroundTaskIdentifier.invalid

    init() { task = UIApplication.shared.beginBackgroundTask(withName: "ibuildernx.quit") { [weak self] in self?.end() } }

    func end() {
        guard task != .invalid else { return }
        UIApplication.shared.endBackgroundTask(task)
        task = .invalid
    }
}
