import AVFoundation
import UIKit

/// The audio session of a game, as the engine's own iOS front end sets it (`front_ios_audio_session`, and
/// iBuilderRust's `GameAppAudio.cs`): category Playback (the ring / silent switch does not mute a game),
/// 48 kHz, and an I/O buffer of 5 ms.
///
/// WHY.  The frames RemoteIO asks for in each callback follow the session's I/O buffer duration, about 21 ms by
/// default (1024 frames at 48 kHz).  The guest keeps only 4 blocks of 240 frames in flight (4 × 5 ms), so every
/// callback came up 64 frames short and was zero-filled: about 47 gaps a second, an audible crackle (device log
/// of 2026-11-19, iBuilderRust: « 2002 underruns in 2000 callbacks »).  Asked for 5 ms, the system picks the
/// nearest size it supports (about 256 frames).
///
/// WHO ELSE.  Nobody.  Checked in the engine tree (`front_ios.m` is the only caller of
/// `setPreferredIOBufferDuration`) and in the shipped host: the loadable host exports `front_ios_audio_session`
/// but it is a bare `ret`, and `hle_audio.c` only creates the Core Audio session by the first
/// `AudioOutputUnitStart` (with whatever buffer the system chose).  The app therefore sets it, BEFORE the boot:
/// `RootView` calls `configure()` when the player comes up, ahead of `ChainRunner.play`, and
/// `GameLifecycle` again when the app comes back while a game is on screen, when an interruption ends, and when iOS restarted its
/// audio service.
///
/// `DM_AUDIO_MIX=1` (Documents/env.txt) opts into `mixWithOthers`, as the host's own policy header does
/// (`audio_session_policy.h`: Playback, mix only when the switch is truthy).
/// `DM_AUDIO_CHANNELS` (`ios_audio_channels.h`): default `2` (stereo, clamped on mono routes);
/// `6`, `0`, or `auto` requests 6 channels (5.1) when `maximumOutputNumberOfChannels >= 6`.
enum GameAudioSession {
    struct ChannelPlan: Equatable {
        let want: Int
        let setPreferred: Bool
        let capped: Bool
        let fromEnv: Bool
        let invalidEnv: Bool
    }

    struct RouteSnapshot: Equatable {
        let channels: Int
        let maxChannels: Int
        let ports: [String]
    }

    static func channelPlan(routeMax: Int, current: Int, preferred: Int, env: String?) -> ChannelPlan {
        var allowSurround = false
        var fromEnv = false
        var invalidEnv = false
        if let raw = env, !raw.isEmpty {
            if raw == "2" {
                fromEnv = true
            } else if raw == "6" || raw == "0" || raw == "auto" {
                allowSurround = true
                fromEnv = true
            } else {
                invalidEnv = true
            }
        }
        guard routeMax > 0 else {
            return ChannelPlan(want: 0, setPreferred: false, capped: false, fromEnv: fromEnv, invalidEnv: invalidEnv)
        }
        let want: Int
        let capped: Bool
        if allowSurround && routeMax >= 6 {
            want = 6
            capped = false
        } else {
            want = min(routeMax, 2)
            capped = routeMax >= 6
        }
        let setPreferred = current != want || (routeMax > 2 && preferred != want)
        return ChannelPlan(want: want, setPreferred: setPreferred, capped: capped, fromEnv: fromEnv, invalidEnv: invalidEnv)
    }

    /// Short retry backoff when `setActive(false)` races the host's async `AudioOutputUnitStop` (`AVAudioSession.ErrorCode.isBusy`).
    static let deactivateRetryDelays: [TimeInterval] = [0.15, 0.50]

    static func isSessionBusyError(_ error: NSError) -> Bool {
        error.code == AVAudioSession.ErrorCode.isBusy.rawValue
            && (error.domain == NSOSStatusErrorDomain || error.domain == AVFoundationErrorDomain)
    }

    static func nextDeactivateRetryDelay(attempt: Int, isBusy: Bool) -> TimeInterval? {
        guard isBusy, attempt >= 0, attempt < deactivateRetryDelays.count else { return nil }
        return deactivateRetryDelays[attempt]
    }

    static func shouldLogRouteChange(plan: ChannelPlan, problem: String, previous: RouteSnapshot?, current: RouteSnapshot) -> Bool {
        plan.setPreferred || !problem.isEmpty || previous != current
    }

    /// The line that was logged last, for the diagnostics.
    private(set) static var lastLine = "session audio : pas encore configurée"

    /// Configures and activates the shared session; returns the line it logged.  Main thread.  Safe to call again.
    @discardableResult
    static func configure(gameID: String? = nil) -> String {
        generation &+= 1
        let session = AVAudioSession.sharedInstance()
        var problems = ""
        let mix = Self.mixWanted(gameID: gameID) || Self.muteWanted(gameID: gameID) || Self.hostAudioMuted()
        do {
            try session.setCategory(.playback, mode: .default, options: mix ? [.mixWithOthers] : [])
        } catch { problems += " [ROUGE] catégorie : \(error.localizedDescription)" }
        try? session.setPreferredSampleRate(48_000)
        do { try session.setPreferredIOBufferDuration(0.005) }
        catch { problems += " [ROUGE] durée du tampon E/S : \(error.localizedDescription)" }
        do { try session.setActive(true); active = true; activationFailed = false }
        catch { problems += " [ROUGE] activation : \(error.localizedDescription)"; activationFailed = true }
        // after the activation: a preferred channel count needs an active session (its route's maximum is only known then)
        let (plan, channelProblem) = applyChannels(session: session, gameID: gameID)
        problems += channelProblem
        lastRouteSnapshot = currentRouteSnapshot(session: session)
        let line = String(format: "session audio : %.0f Hz, tampon E/S %.2f ms (demandé : 5 ms), %ld canal(aux) de sortie (max %ld, demandé %ld), mélange %@%@",
                          session.sampleRate, session.ioBufferDuration * 1000, session.outputNumberOfChannels,
                          session.maximumOutputNumberOfChannels, plan.want, mix ? "oui" : "non", problems)
        lastLine = line
        NSLog("[audio] %@", line)
        RunJournal.app(line)
        return line
    }

    /// Whether `configure` activated the session (AVAudioSession does not say).
    private(set) static var active = false
    /// The last `configure` could not activate it (a call is still under way).
    private(set) static var activationFailed = false

    /// Monotonic counter bumped on `configure` and `deactivate` so stale deactivation retries never touch a newer session.
    private static var generation: UInt64 = 0

    /// Last observed output route, used to log real route changes without spamming duplicate notifications.
    private static var lastRouteSnapshot: RouteSnapshot?

    /// Deactivates the shared audio session when the game screen tears down so background audio from other apps can resume.
    /// Retries up to twice on `AVAudioSession.ErrorCode.isBusy` to absorb the host's async `AudioOutputUnitStop`.  Main thread.
    static func deactivate() {
        guard active else { return }
        active = false
        lastRouteSnapshot = nil
        generation &+= 1
        let token = generation
        attemptDeactivate(attempt: 0, token: token)
    }

    private static func attemptDeactivate(attempt: Int, token: UInt64) {
        guard !active, token == generation else { return }
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setActive(false, options: .notifyOthersOnDeactivation)
            let suffix = attempt > 0 ? " (après essai \(attempt + 1))" : ""
            let line = "session audio : désactivée\(suffix)"
            lastLine = line
            NSLog("[audio] %@", line)
            RunJournal.app(line)
        } catch let error as NSError {
            if let delay = nextDeactivateRetryDelay(attempt: attempt, isBusy: isSessionBusyError(error)) {
                let nextAttempt = attempt + 1
                let line = String(format: "session audio : occupée à la désactivation, nouvel essai dans %.2f s (%ld/%ld)",
                                  delay, nextAttempt, deactivateRetryDelays.count)
                lastLine = line
                NSLog("[audio] %@", line)
                RunJournal.app(line)
                DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
                    guard !Self.active, Self.generation == token else { return }
                    Self.attemptDeactivate(attempt: nextAttempt, token: token)
                }
            } else {
                let line = "session audio : désactivation échouée [ROUGE] \(error.localizedDescription) (code \(error.code))"
                lastLine = line
                NSLog("[audio] %@", line)
                RunJournal.app(line)
            }
        }
    }

    /// Asks the route for the channel count of `DM_AUDIO_CHANNELS`; returns the plan and a problem text ("" when none).
    private static func applyChannels(session: AVAudioSession, gameID: String?) -> (ChannelPlan, String) {
        let plan = channelPlan(
            routeMax: session.maximumOutputNumberOfChannels,
            current: session.outputNumberOfChannels,
            preferred: session.preferredOutputNumberOfChannels,
            env: Self.channelsSetting(gameID: gameID)
        )
        guard plan.setPreferred && plan.want > 0 else { return (plan, "") }
        do { try session.setPreferredOutputNumberOfChannels(plan.want) }
        catch { return (plan, " [ROUGE] canaux (\(plan.want)) : \(error.localizedDescription)") }
        return (plan, "")
    }

    /// A new audio route (headphones, AirPlay, an HDMI receiver) has its own channel maximum: the preference is set again
    /// and the running host is notified (`dm_audio_route_changed`) even when iOS already dropped channels (e.g. unplugging
    /// a 5.1 TV) or switched outputs at the same channel count.
    /// Does nothing while the session is not active.  Main thread.
    static func routeChanged(gameID: String?) {
        guard active else { return }
        let session = AVAudioSession.sharedInstance()
        let (plan, problem) = applyChannels(session: session, gameID: gameID)
        let notifiedHost = notifyHostRouteChanged()
        let snapshot = currentRouteSnapshot(session: session)
        let shouldLog = shouldLogRouteChange(plan: plan, problem: problem, previous: lastRouteSnapshot, current: snapshot)
        lastRouteSnapshot = snapshot
        guard shouldLog else { return }
        let hostNote = notifiedHost ? ", hôte notifié" : ""
        let line = "session audio : nouvelle sortie, \(snapshot.channels) canal(aux) (max \(snapshot.maxChannels), demandé \(plan.want))\(hostNote)\(problem)"
        lastLine = line
        NSLog("[audio] %@", line)
        RunJournal.app(line)
    }

    private static func currentRouteSnapshot(session: AVAudioSession) -> RouteSnapshot {
        RouteSnapshot(
            channels: session.outputNumberOfChannels,
            maxChannels: session.maximumOutputNumberOfChannels,
            ports: session.currentRoute.outputs.map { "\($0.portType.rawValue):\($0.uid)" }
        )
    }

    private static func notifyHostRouteChanged() -> Bool {
        guard ibuilder_host_torn_down() == 0,
              let p = sym("dm_audio_route_changed") else { return false }
        unsafeBitCast(p, to: (@convention(c) () -> Void).self)()
        return true
    }

    private static func sym(_ name: String) -> UnsafeMutableRawPointer? {
        name.withCString { ibuilder_host_symbol($0) }
    }

    /// Resolves a boolean audio flag in boot order: environment override, per-game row, then global preference.
    static func resolveAudioFlag(env: String?, perGame: String?, global: Bool) -> Bool {
        if let env { return atoi(env) != 0 }
        if let perGame { return perGame == "1" }
        return global
    }

    private static func mixWanted(gameID: String?) -> Bool {
        resolveAudioFlag(
            env: getenv("DM_AUDIO_MIX").map { String(cString: $0) },
            perGame: gameID.flatMap { $0.isEmpty ? nil : GameSettingsFile.effective($0, "audio_mix")?.value },
            global: GlobalPlayPrefsLogic.audioMix(global: AppSettings.string)
        )
    }

    private static func muteWanted(gameID: String?) -> Bool {
        resolveAudioFlag(
            env: getenv("DM_AUDIO_MUTE").map { String(cString: $0) },
            perGame: gameID.flatMap { $0.isEmpty ? nil : GameSettingsFile.effective($0, "audio_mute")?.value },
            global: AppSettings.string(GlobalPlayPrefsLogic.audioMuteKey) == "1"
        )
    }

    private static func hostAudioMuted() -> Bool {
        guard ibuilder_host_torn_down() == 0,
              let p = sym("dm_audio_muted") else { return false }
        return unsafeBitCast(p, to: (@convention(c) () -> Int32).self)() != 0
    }

    private static func channelsSetting(gameID: String?) -> String? {
        if let p = getenv("DM_AUDIO_CHANNELS") {
            let s = String(cString: p)
            if !s.isEmpty { return s }
        }
        if let gid = gameID, !gid.isEmpty,
           let v = GameSettingsFile.effective(gid, "audio_channels")?.value, !v.isEmpty {
            return v
        }
        return GlobalPlayPrefsLogic.audioChannels(global: AppSettings.string)
    }
}
