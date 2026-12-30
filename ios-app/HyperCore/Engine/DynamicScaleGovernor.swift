import CoreGraphics
import Foundation
#if canImport(UIKit)
import UIKit
#endif

extension Notification.Name {
    static let coolBoostStateChanged = Notification.Name("CoolBoostStateChanged")
}

/// 3-stage thermal governor (« CoolBoost ») and 120 Hz ProMotion policy.
/// Main thread only (`PerfMeter`'s timer and the game screen's observer are both on the main run loop).
final class DynamicScaleGovernor {
    enum ThermalStage: Int {
        case nominal = 0
        case preventive = 1
        case hot = 2
    }

    static let shared = DynamicScaleGovernor()

    /// Current external display refresh rate (Hz) while the game is shown on a TV/monitor, else nil.
    static var externalScreenMaxHz: Int?

    /// Effective maximum refresh rate for the screen showing the game:
    /// caps to 60 Hz in Low Power Mode and prefers the external display rate when attached (matching `front_pad.m` / `hle_nvn.c`).
    static func effectiveMaxHz(deviceMaxHz: Int, externalMaxHz: Int?, lowPowerMode: Bool) -> Int {
        guard !lowPowerMode else { return 60 }
        if let ext = externalMaxHz, ext > 0 { return ext }
        return deviceMaxHz > 0 ? deviceMaxHz : 60
    }

    static var screenMaxHzForGame: Int { screenMaxHz() }

    #if canImport(UIKit)
    static let willResignNotification = UIApplication.willResignActiveNotification
    static let didBecomeNotification = UIApplication.didBecomeActiveNotification
    private static func screenMaxHz() -> Int {
        effectiveMaxHz(
            deviceMaxHz: UIScreen.main.maximumFramesPerSecond,
            externalMaxHz: externalScreenMaxHz,
            lowPowerMode: ProcessInfo.processInfo.isLowPowerModeEnabled
        )
    }
    #else
    static let willResignNotification = Notification.Name("HyperCoreTestWillResignActive")
    static let didBecomeNotification = Notification.Name("HyperCoreTestDidBecomeActive")
    static var testMaxScreenHz = 120
    static var testLowPowerMode = false
    private static func screenMaxHz() -> Int {
        effectiveMaxHz(
            deviceMaxHz: testMaxScreenHz,
            externalMaxHz: externalScreenMaxHz,
            lowPowerMode: testLowPowerMode
        )
    }
    #endif

    private static func procAvailableMemory() -> Int {
        #if os(iOS)
        return os_proc_available_memory()
        #else
        return ibuilder_test_available_memory()
        #endif
    }

    private static func procPhysicalMemory() -> UInt64 {
        #if os(iOS)
        return ProcessInfo.processInfo.physicalMemory
        #else
        return ibuilder_test_physical_memory()
        #endif
    }

    static func wants120Hz() -> Bool {
        let maxHz = screenMaxHz()
        guard maxHz >= 120, !ProcessInfo.processInfo.isLowPowerModeEnabled else { return false }
        if let link = getenv("DM_PRESENT_LINK").map({ String(cString: $0) }), link == "0" || link == "1" {
            return false
        }
        let target = getenv("DM_FPS_TARGET").map { String(cString: $0) }
        return target == "60" || target == "120"
    }

    static func nominalFpsCap() -> Int {
        let maxHz = max(screenMaxHz(), 60)
        return wants120Hz() ? min(maxHz, 120) : 60
    }

    /// « Auto » for the running game (`auto_tune` row): the session the governor's tick feeds (`AutoTuneLogic`), nil when off.
    private(set) var autoTune: AutoTuneLogic.Session?
    /// Whether « Auto » may choose 40 for the running game (set by the app: the build's own 40, or a game whose table presents at the display's rate).
    var autoTuneAllows40 = false

    private(set) var stage: ThermalStage = .nominal
    private(set) var isGPUBound = false
    private var coolBoostEnabled = false
    private var coolTicks = 0
    private var nominalHoldTicks = 0
    private var recoveryBackoffIndex = 0
    private var gpuBudgetMs = 25.5
    private var lastWarmPause: Bool?
    private var thermalWarmPaused = false
    private var isBackgrounded = false
    private var cachedThermalWarmPause: (@convention(c) (Int32) -> Void)?
    private var cachedWarmPause: (@convention(c) (Int32) -> Void)?
    private var cachedMemTrim: (@convention(c) () -> Void)?

    private static let backoffTicks = [60, 120, 240, 300] // 60 s -> 120 s -> 240 s -> 300 s at 1 s/tick

    private init() {
        NotificationCenter.default.addObserver(forName: Self.willResignNotification, object: nil, queue: .main) { [weak self] _ in
            self?.isBackgrounded = true
        }
        NotificationCenter.default.addObserver(forName: Self.didBecomeNotification, object: nil, queue: .main) { [weak self] _ in
            guard let self else { return }
            self.isBackgrounded = false
            // Older hosts without `mtl_warm_thermal_pause` share one pause flag with `dm_gfx_suspend(0)`, so
            // returning to foreground clears it and needs re-assertion while critical heat still holds.
            if self.cachedThermalWarmPause == nil {
                self.lastWarmPause = nil
                if self.coolBoostEnabled && self.thermalWarmPaused {
                    self.setWarmPause(true)
                }
            }
        }
    }

    var stageLabel: String {
        guard coolBoostEnabled else { return "" }
        switch stage {
        case .nominal: return "CB"
        case .preventive: return "CB-Éco"
        case .hot: return "CB-Chaud"
        }
    }

    func configure(gameID: String?) {
        coolTicks = 0
        nominalHoldTicks = 0
        recoveryBackoffIndex = 0
        isGPUBound = false
        isBackgrounded = false
        stage = .nominal
        lastWarmPause = nil
        thermalWarmPaused = false
        cachedThermalWarmPause = nil
        cachedWarmPause = nil
        cachedMemTrim = nil
        autoTune = nil
        guard let gid = gameID, !gid.isEmpty else {
            coolBoostEnabled = false
            return
        }
        if GameSettingsFile.effective(gid, "auto_tune")?.value == "1" { autoTune = AutoTuneLogic.Session() }
        let cbSetting = GameSettingsFile.effective(gid, "coolboost")?.value
        coolBoostEnabled = cbSetting == "balanced" || cbSetting == "1" || cbSetting == "max" || cbSetting == "qos"

        let fpsTarget = GameSettingsFile.effective(gid, "fps")?.value ?? "30"
        switch fpsTarget {
        case "120": gpuBudgetMs = 7.0
        case "60":  gpuBudgetMs = 13.5
        case "40":  gpuBudgetMs = 20.0
        default:    gpuBudgetMs = 25.5
        }
    }

    /// Reads the game's CoolBoost setting before boot.  It sets NO environment variable: the core applies `DM_QOS_*` / `DM_SPIN_POLL` and the rest from the
    /// presets and the `coolboost` settings row before the guest starts (`setenv` while other threads call `getenv` is undefined behaviour).
    func prepareBootEnvironment(gameID: String?) {
        configure(gameID: gameID)
    }

    func stop() {
        coolBoostEnabled = false
        stage = .nominal
        coolTicks = 0
        nominalHoldTicks = 0
        recoveryBackoffIndex = 0
        isGPUBound = false
        thermalWarmPaused = false
        if lastWarmPause == true {
            setWarmPause(false)
        }
    }

    /// The cap of the first ~60 s, once per session, as soon as it is known (the app writes the row for the next launch).
    func takeAutoTuneCap() -> Int? {
        autoTune?.takeCap(screenMaxHz: Self.screenMaxHz(), allows40: autoTuneAllows40)
    }

    /// Ends the « Auto » session and hands it back (the app turns it into rows for the next launch).
    func takeAutoTuneSession() -> AutoTuneLogic.Session? {
        defer { autoTune = nil }
        return autoTune
    }

    func step(p95Ms: Double?, thermal: ProcessInfo.ThermalState) {
        if autoTune != nil, !isBackgrounded {
            autoTune?.tick(p95Ms: p95Ms, thermal: thermal.rawValue)
        }
        guard coolBoostEnabled, !isBackgrounded else { return }

        let prevStage = stage
        let gpuMs = p95Ms ?? 0
        let gpuBound = gpuMs > gpuBudgetMs * 0.85
        isGPUBound = gpuBound
        let nextStage: ThermalStage
        if thermal.rawValue >= ProcessInfo.ThermalState.serious.rawValue {
            nextStage = .hot
            coolTicks = 0
            nominalHoldTicks = 0
        } else if thermal == .fair || gpuBound {
            nextStage = .preventive
            coolTicks = 0
            nominalHoldTicks = 0
        } else {
            // Only advance thermal recovery when GPU is not saturated, preventing 30 <-> 60 yo-yo on CPU-bound vs GPU-bound scenes.
            if !gpuBound {
                coolTicks += 1
            } else {
                coolTicks = 0
            }
            let requiredTicks = Self.backoffTicks[min(max(0, recoveryBackoffIndex - 1), Self.backoffTicks.count - 1)]
            if stage != .nominal && coolTicks < requiredTicks {
                nextStage = stage
            } else {
                nextStage = .nominal
            }
        }
        stage = nextStage

        if nextStage.rawValue > prevStage.rawValue {
            recoveryBackoffIndex = min(recoveryBackoffIndex + 1, Self.backoffTicks.count)
            nominalHoldTicks = 0
        } else if nextStage == .nominal {
            nominalHoldTicks += 1
            if nominalHoldTicks >= 60 {
                recoveryBackoffIndex = 0
            }
        }

        // Prewarm tail thermal guard: let the engine's own `th >= 2` rule run this device's seen rows
        // (pso_user.tsv) at fair/serious heat, and engage CoolBoost's hard pause only at critical heat
        // (released once back to fair/nominal to avoid serious <-> critical yo-yo).
        let wantThermalPause: Bool
        if thermal.rawValue >= ProcessInfo.ThermalState.critical.rawValue {
            wantThermalPause = true
        } else if thermal.rawValue <= ProcessInfo.ThermalState.fair.rawValue {
            wantThermalPause = false
        } else {
            wantThermalPause = thermalWarmPaused
        }
        if wantThermalPause != thermalWarmPaused {
            thermalWarmPaused = wantThermalPause
            setWarmPause(wantThermalPause)
        }

        if nextStage != prevStage {
            let padAlpha: CGFloat = nextStage == .hot ? 0.50 : (nextStage == .preventive ? 0.70 : 1.0)
            // No real frame cap is applied here: the engine paces its own display link (the game view is paused, so
            // `preferredFramesPerSecond` does not drive it) and has no runtime 40 Hz switch; its own thermal cap
            // (DM_THERMAL_CAP) holds 30 fps.  The nominal value is kept, and the HUD label claims no frequency.
            let fpsCap = Self.nominalFpsCap()
            NotificationCenter.default.post(
                name: .coolBoostStateChanged,
                object: nil,
                userInfo: ["fpsCap": fpsCap, "padAlpha": padAlpha]
            )
            if nextStage != .nominal && Self.procPhysicalMemory() < 10 * 1024 * 1024 * 1024 {
                let avail = Self.procAvailableMemory()
                if avail > 0 && avail < 900 * 1024 * 1024 {
                    if cachedMemTrim == nil, let sym = "dm_gfx_memtrim".withCString({ ibuilder_host_symbol($0) }) {
                        cachedMemTrim = unsafeBitCast(sym, to: (@convention(c) () -> Void).self)
                    }
                    let memTrim = ibuilder_host_torn_down() == 0 ? cachedMemTrim : nil
                    DispatchQueue.global(qos: .utility).async {
                        _ = ibuilder_direct_trim_cache(32)
                        // checked again just before the call: a Quit may have torn the host down since the block was queued
                        if ibuilder_host_torn_down() == 0 { memTrim?() }
                    }
                }
            }
        }
    }

    private func setWarmPause(_ pause: Bool) {
        // the host torn down by an in-process quit: its cached pointers are not called any more
        guard ibuilder_host_torn_down() == 0 else { return }
        if cachedThermalWarmPause == nil,
           let sym = "mtl_warm_thermal_pause".withCString({ ibuilder_host_symbol($0) }) {
            cachedThermalWarmPause = unsafeBitCast(sym, to: (@convention(c) (Int32) -> Void).self)
        }
        if let fn = cachedThermalWarmPause {
            lastWarmPause = pause
            fn(pause ? 1 : 0)
            return
        }
        if cachedWarmPause == nil {
            guard let sym = "mtl_warm_pause".withCString({ ibuilder_host_symbol($0) }) else { return }
            cachedWarmPause = unsafeBitCast(sym, to: (@convention(c) (Int32) -> Void).self)
        }
        guard let fn = cachedWarmPause else { return }
        lastWarmPause = pause
        fn(pause ? 1 : 0)
    }
}

/// « Auto » (`auto_tune` row of settings.tsv, app-only: the core has no switch for it). The engine has no live setter for the frame cap or the render size, so the
/// decisions are rows for the NEXT launch: the first ~60 s of play choose the cap from the GPU p95, and the thermal state steps the 3D size down before it reaches
/// « serious » (and back up after a cool session), only for a build whose render-scale stub honours `DM_RENDER_SCALE`. Pure logic: the app feeds it and writes the rows.
enum AutoTuneLogic {
    /// Seconds of measured play (one p95 a second) before the cap is chosen.
    static let windowSeconds = 60
    /// The sizes the thermal step walks (the sheet's values): 100 % → 75 % → 67 % → 50 %.
    static let scaleLadder: [Double] = [1.0, 0.75, 0.67, 0.5]
    /// A session spent at `nominal` for this long lets the size step back up one notch.
    static let coolSecondsToStepUp = 300
    /// Under this many seconds of pictures a session says nothing about the game's heat.
    static let minRunSecondsToScale = 60

    /// Whether the session's heat may move the 3D size: a launch that showed no picture (cancelled, refused) on a warm phone stepped the next one down.
    /// `playedSeconds` come from the frame counter (`SessionHistory.playedSeconds`), `presentedSeconds` from the presents (all an OpenGL / Vulkan game has).
    static func ranLongEnoughToScale(playedSeconds: Int, presentedSeconds: Int) -> Bool {
        max(playedSeconds, presentedSeconds) >= minRunSecondsToScale
    }

    /// The 95th percentile of the per-second GPU p95 values (nil when empty).
    static func p95(_ samples: [Double]) -> Double? {
        let v = samples.filter { $0.isFinite && $0 > 0 }.sorted()
        guard !v.isEmpty else { return nil }
        let idx = min(v.count - 1, Int((Double(v.count) * 0.95).rounded(.up)) - 1)
        return v[max(0, idx)]
    }

    /// The cap for the next launch: 60 if the GPU p95 is under 15 ms, 40 on a 120 Hz screen under 22 ms when 40 is allowed for the game, else 30.
    /// nil before `windowSeconds` samples.
    static func capDecision(p95Samples: [Double], screenMaxHz: Int, allows40: Bool) -> Int? {
        guard p95Samples.count >= windowSeconds, let p = p95(p95Samples) else { return nil }
        if p < 15 { return 60 }
        if screenMaxHz >= 120, allows40, p < 22 { return 40 }
        return 30
    }

    /// The ladder's notch for a size (the nearest at or below it); `nil`/auto is 100 %.
    static func notch(for scale: Double?) -> Int {
        guard let scale else { return 0 }
        return scaleLadder.firstIndex(where: { $0 <= scale + 0.001 }) ?? scaleLadder.count - 1
    }

    /// The 3D size for the next launch, or nil to leave it: one notch down when the session reached `fair` (before `serious`) or worse; one notch up after
    /// `coolSecondsToStepUp` seconds at `nominal` with no warm moment. `honoured` false (no render-scale stub): never.
    /// `thermalPeak` / ProcessInfo.ThermalState raw values: 0 nominal, 1 fair, 2 serious, 3 critical.
    static func scaleDecision(current: Double?, thermalPeak: Int, nominalSeconds: Int, honoured: Bool) -> Double? {
        guard honoured else { return nil }
        // under the ladder (40 %, 33 %): only the player sets such a size, so it is never raised, and there is no notch below to step to
        if let c = current, let floor = scaleLadder.last, c < floor - 0.001 { return nil }
        let n = notch(for: current)
        if thermalPeak >= 1 {
            if let c = current, c > scaleLadder[n] + 0.001 {
                return scaleLadder[n]
            }
            return n + 1 < scaleLadder.count ? scaleLadder[n + 1] : nil
        }
        if nominalSeconds >= coolSecondsToStepUp, current != nil, n > 0 {
            return scaleLadder[n - 1]
        }
        return nil
    }

    /// The settings.tsv value of a size: `auto` at 100 % (the game's own size), else the sheet's value.
    static func scaleRowValue(_ scale: Double) -> String {
        switch scale {
        case 1.0: return "auto"
        case 0.75: return "0.75"
        case 0.67: return "0.67"
        default: return "0.5"
        }
    }

    /// Accumulates one session's seconds (the governor's tick): per-second p95 for the first window, the thermal peak and the nominal seconds.
    struct Session {
        private(set) var p95Samples: [Double] = []
        private(set) var thermalPeak = 0
        private(set) var nominalSeconds = 0
        private(set) var capDecided = false

        mutating func tick(p95Ms: Double?, thermal: Int) {
            if let p95Ms, p95Ms > 0, p95Samples.count < AutoTuneLogic.windowSeconds { p95Samples.append(p95Ms) }
            thermalPeak = max(thermalPeak, thermal)
            if thermal == 0 { nominalSeconds += 1 }
        }

        /// The cap, once per session, as soon as the window is full.
        mutating func takeCap(screenMaxHz: Int, allows40: Bool) -> Int? {
            guard !capDecided, let c = AutoTuneLogic.capDecision(p95Samples: p95Samples, screenMaxHz: screenMaxHz, allows40: allows40) else { return nil }
            capDecided = true
            return c
        }
    }
}
