import Foundation

/// Unified on-screen performance counter mode controlled from Overlay C (`Off | FPS | HUD`).
enum ScreenCounterMode: String, CaseIterable, Identifiable {
    case off = "off"
    case fps = "fps"
    case hud = "hud"
    var id: String { rawValue }
}

extension Notification.Name {
    static let hyperCoreCounterModeChanged = Notification.Name("HyperCoreCounterModeChanged")
}

/// Live bridge between the SwiftUI in-game Overlay C and the running engine (`host-prebuilt.dylib`).
/// Every `dm_*` / `mtl_*` symbol is resolved via `ibuilder_host_symbol(...)` (`RTLD_LOCAL`-safe).
/// Changes apply immediately in-game (via host C symbols, atomic pipeline FFI, and in-memory state —
/// never `setenv`, which is UB while guest/pipeline threads call `getenv`) AND persist to
/// `Documents/games/<id>/settings.tsv` for the next launch.
enum InGameLiveBridge {
    private static let stateLock = NSLock()
    private static var counterModes: [String: ScreenCounterMode] = [:]
    private static var consoleModes: [String: Int] = [:]
    private static var pictureModes: [String: PictureMode] = [:]
    private static var lowLatencies: [String: Bool] = [:]
    private static var sharpnessMillis: [String: Int] = [:]
    private static var liveShaderModes: [String: String] = [:]
    private static var gameRumbles: [String: Bool] = [:]
    private static var touchFeedbacks: [String: Bool] = [:]

    private static func key(for gameID: String?) -> String { gameID ?? "" }

    private static func hostSym<T>(_ name: String, as type: T.Type) -> T? {
        guard let sym = name.withCString({ ibuilder_host_symbol($0) }) else { return nil }
        return unsafeBitCast(sym, to: type)
    }

    // MARK: - The steps before the first picture (`BootOverlay`)

    /// Whether this engine can cut them short (engine 0995).
    static var canSkipPreparation: Bool { hostSym("mtl_prepare_skip", as: (@convention(c) () -> Int32).self) != nil }

    /// The game starts within a few seconds, what is left is built behind it. false: no step was under way any more.
    static func skipPreparation() -> Bool {
        guard ibuilder_host_torn_down() == 0, let skip = hostSym("mtl_prepare_skip", as: (@convention(c) () -> Int32).self) else { return false }
        return skip() == 1
    }

    // MARK: - Counter mode (Off | FPS | HUD)

    /// Single shared reader for the global "show FPS" toggle, falling back to legacy `UserDefaults["DMShowFPS"]` when `play_show_fps` is absent.
    static func effectiveGlobalShowFps(globalVal: Bool?, legacyUserDefault: Bool?) -> Bool {
        globalVal ?? legacyUserDefault ?? true
    }

    static func effectiveGlobalShowFps() -> Bool {
        let defaults = UserDefaults.standard
        let legacy: Bool? = defaults.object(forKey: "DMShowFPS") != nil ? defaults.bool(forKey: "DMShowFPS") : nil
        return effectiveGlobalShowFps(
            globalVal: GlobalPlayPrefsLogic.showFps(global: AppSettings.string),
            legacyUserDefault: legacy
        )
    }

    /// Resolves `DM_SHOW_FPS` over global `play_show_fps` and legacy `UserDefaults["DMShowFPS"]`.
    static func resolveCounterMode(envVal: String?, globalVal: Bool?, legacyUserDefault: Bool?) -> ScreenCounterMode {
        if let envVal {
            if envVal == "0" { return .off }
            if envVal == "1" { return .fps }
        }
        return effectiveGlobalShowFps(globalVal: globalVal, legacyUserDefault: legacyUserDefault) ? .fps : .off
    }

    static func currentCounterMode(gameID: String?) -> ScreenCounterMode {
        stateLock.lock()
        let override = counterModes[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if AppSettings.bool("game_hud", default: false) {
            return .hud
        }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.value(gid, "show_fps") {
            return v == "1" ? .fps : .off
        }
        let envVal = getenv("DM_SHOW_FPS").map { String(cString: $0) }
        let defaults = UserDefaults.standard
        let legacy: Bool? = defaults.object(forKey: "DMShowFPS") != nil ? defaults.bool(forKey: "DMShowFPS") : nil
        return resolveCounterMode(
            envVal: envVal,
            globalVal: GlobalPlayPrefsLogic.showFps(global: AppSettings.string),
            legacyUserDefault: legacy
        )
    }

    static func setCounterMode(_ mode: ScreenCounterMode, gameID: String?) {
        let hudOn = (mode == .hud)
        let fpsOn = (mode == .fps)
        stateLock.lock()
        counterModes[key(for: gameID)] = mode
        stateLock.unlock()
        AppSettings.set("game_hud", bool: hudOn)
        UserDefaults.standard.set(fpsOn, forKey: "DMShowFPS")
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "show_fps", fpsOn ? "1" : "0")
        }
        tellHostCounter(gameID: gameID)
        NotificationCenter.default.post(name: .hyperCoreCounterModeChanged, object: nil)
    }

    /// The gear's « Afficher les fps » shows the state of this counter, and the host draws none of its own.  Main thread.
    static func tellHostCounter(gameID: String?) {
        hostSym("dm_front_show_fps_set", as: (@convention(c) (Int32) -> Void).self)?(currentCounterMode(gameID: gameID) == .fps ? 1 : 0)
    }

    // MARK: - Console mode (0 = Handheld, 1 = Docked)

    static func consoleMode(gameID: String?) -> Int {
        if let fn = hostSym("dm_opmode", as: (@convention(c) () -> Int32).self) {
            return Int(fn())
        }
        stateLock.lock()
        let override = consoleModes[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "mode")?.value {
            return v == "docked" ? 1 : 0
        }
        if let env = getenv("DM_OPMODE") {
            return Int(String(cString: env)) ?? 0
        }
        return 0
    }

    static func setConsoleMode(_ mode: Int, gameID: String?) {
        let m: Int32 = mode != 0 ? 1 : 0
        hostSym("dm_set_opmode", as: (@convention(c) (Int32) -> Void).self)?(m)
        hostSym("dm_gamepad_opmode_changed", as: (@convention(c) () -> Void).self)?()
        stateLock.lock()
        consoleModes[key(for: gameID)] = Int(m)
        stateLock.unlock()
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "mode", m != 0 ? "docked" : "handheld")
        }
    }

    // MARK: - Heat gearbox (engine-patches-next/0711)

    static var isHeatGearsSupported: Bool {
        hostSym("dm_heat_gears_set", as: (@convention(c) (Int32) -> Void).self) != nil && hostSym("dm_heat_gears_on", as: (@convention(c) () -> Int32).self) != nil
    }

    static func heatGears(gameID: String?) -> Bool {
        if let on = hostSym("dm_heat_gears_on", as: (@convention(c) () -> Int32).self) { return on() != 0 }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "heat_gears")?.value { return v != "0" }
        return true
    }

    /// Turned off while the device is hot, the game gets its docked picture back at once (and the frame rate cap answers the heat, as before).
    static func setHeatGears(_ on: Bool, gameID: String?) {
        hostSym("dm_heat_gears_set", as: (@convention(c) (Int32) -> Void).self)?(on ? 1 : 0)
        if let gid = gameID, !gid.isEmpty { _ = GameSettingsFile.set(gid, "heat_gears", on ? "1" : "0") }
    }

    /// Where the gearbox stands (`HeatGearLogic`); nil with an engine that has none.
    static func heatGear() -> Int? {
        hostSym("dm_heat_gear", as: (@convention(c) () -> Int32).self).map { Int($0()) }
    }

    /// The game's picture goes to a TV, or comes back from it.  Told before the host's own docked mode for the TV (`dm_front_tv_attached`), and after it is gone: that mode is not one the
    /// player picked, and the picture on a TV stays the docked one however hot the phone is.
    static func heatOnTV(_ on: Bool) {
        hostSym("dm_heat_tv", as: (@convention(c) (Int32) -> Void).self)?(on ? 1 : 0)
    }

    // MARK: - Picture fit / fill / stretch

    static func pictureMode(gameID: String?) -> PictureMode {
        // the engine's own state first: the gear's menu changes it too
        if hostSym("dm_front_set_layer", as: UnsafeRawPointer.self) != nil,
           let get = hostSym("dm_front_picture_mode_get", as: (@convention(c) () -> Int32).self), let m = PictureMode(rawValue: get()) {
            return m
        }
        stateLock.lock()
        let override = pictureModes[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let env = getenv("DM_PICTURE_FIT") {
            return PictureMode(row: String(cString: env)) ?? .fit
        }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "picture")?.value {
            return PictureMode(row: v) ?? .fit
        }
        return .fit
    }

    /// The framing the app does itself, by sizing the game's layer (`PictureFitFallback`).  Fit before an engine is loaded (nothing to size) and
    /// whenever the engine does it (`dm_front_set_picture_fit`).
    static func appPictureMode(gameID: String?) -> PictureMode {
        guard hostSym("dm_front_set_layer", as: UnsafeRawPointer.self) != nil else { return .fit }
        guard hostSym("dm_front_set_picture_fit", as: UnsafeRawPointer.self) == nil else { return .fit }
        return pictureMode(gameID: gameID)
    }

    /// The shape (width / height) of the image the game presents now: 16:9 unless the game draws another one (« Forme de l'image »).
    static func pictureAspect() -> CGFloat {
        guard let a = hostSym("dm_front_picture_aspect", as: (@convention(c) () -> Double).self)?(), a.isFinite, a > 0.3, a < 5 else {
            return PictureFitFallback.defaultAspect
        }
        return CGFloat(a)
    }

    /// « Format large »: the shape of the screen that shows the game now (0: 16:9), for a game built to draw a wider picture; false: this one is not, or not started yet.
    static func setWideAspect(_ aspect: Double) -> Bool {
        (hostSym("dm_wide_aspect_set", as: (@convention(c) (Double) -> Int32).self)?(aspect) ?? 0) > 0
    }

    /// Where that picture goes across the phone's screen (`ScreenShapeLogic.wideShift`), for the touches and the layer alike; NaN: no place of the app's own.
    static func setWideFrame(_ x: Double) {
        hostSym("dm_wide_frame_set", as: (@convention(c) (Double) -> Void).self)?(x)
    }

    /// How a setting changes with the engine running now (or the one last examined): the label of the in-game menu and of the game's sheet.
    static func availability(_ setting: HostCapabilities.Setting) -> HostCapabilities.Availability {
        HostCapabilities.availability(setting, exported: HostSurfaceProbe.exportedForLabels())
    }

    static func setPictureMode(_ mode: PictureMode, gameID: String?) {
        stateLock.lock()
        pictureModes[key(for: gameID)] = mode
        stateLock.unlock()
        hostSym("dm_front_picture_mode_set", as: (@convention(c) (Int32) -> Void).self)?(mode.rawValue)   // the touches follow the picture
        hostSym("dm_front_set_picture_fit", as: (@convention(c) (Int32) -> Void).self)?(mode == .fill ? 1 : 0)
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "picture", mode.row)
            GameSettingsFile.notePictureChosen(gid, true)
        }
        NotificationCenter.default.post(name: Notification.Name("DmFrontPictureShape"), object: nil)
    }

    // MARK: - Low latency

    static var isLowLatencySupported: Bool {
        hostSym("mtl_low_latency_set", as: (@convention(c) (Int32) -> Void).self) != nil
            && hostSym("mtl_low_latency_on", as: (@convention(c) () -> Int32).self) != nil
    }

    static func lowLatency(gameID: String?) -> Bool {
        if let fn = hostSym("mtl_low_latency_on", as: (@convention(c) () -> Int32).self) {
            return fn() != 0
        }
        stateLock.lock()
        let override = lowLatencies[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "low_latency")?.value {
            return v == "on" || v == "min"
        }
        return false
    }

    static func setLowLatency(_ on: Bool, gameID: String?) {
        hostSym("mtl_low_latency_set", as: (@convention(c) (Int32) -> Void).self)?(on ? 1 : 0)
        stateLock.lock()
        lowLatencies[key(for: gameID)] = on
        stateLock.unlock()
        guard let gid = gameID, !gid.isEmpty else { return }
        if on { _ = GameSettingsFile.set(gid, "low_latency", "on"); return }
        // back to what the game had before: no row at all.  A « 0 » would also take away the draining an iPhone starts with, for every later launch (« Non » on the sheet asks for that)
        _ = GameSettingsFile.remove(gid, keys: ["low_latency", "DM_PRESENT_DRAIN", "DM_PRESENT_LATCH"])
    }

    // MARK: - RCAS Sharpness

    static var isSharpnessSupported: Bool {
        hostSym("mtl_present_sharp_milli_set", as: (@convention(c) (Int32) -> Void).self) != nil
            && hostSym("mtl_present_sharp_milli_get", as: (@convention(c) () -> Int32).self) != nil
    }

    static func sharpnessMilli(gameID: String?) -> Int {
        if let fn = hostSym("mtl_present_sharp_milli_get", as: (@convention(c) () -> Int32).self) {
            return Int(fn())
        }
        stateLock.lock()
        let override = sharpnessMillis[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "present_sharp")?.value, let d = Double(v) {
            return Int((d * 1000.0).rounded())
        }
        return 0
    }

    static func setSharpnessMilli(_ milli: Int, gameID: String?) {
        let clamped = max(0, min(1000, milli))
        hostSym("mtl_present_sharp_milli_set", as: (@convention(c) (Int32) -> Void).self)?(Int32(clamped))
        stateLock.lock()
        sharpnessMillis[key(for: gameID)] = clamped
        stateLock.unlock()
        let str: String
        switch clamped {
        case 0: str = "0"
        case 250: str = "0.25"
        case 500: str = "0.5"
        case 750: str = "0.75"
        default: str = "1.0"
        }
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "present_sharp", str)
        }
    }

    // MARK: - Live shaders ("pause" | "skip" | "off")

    /// The gear's menu (front_pad.m) changes it too: the host holds the one state both menus show.
    static func liveShaders(gameID: String?) -> String {
        if let get = hostSym("dm_front_live_shaders_get", as: (@convention(c) () -> Int32).self) {
            switch get() {
            case IBUILDER_LIVE_SHADERS_OFF: return "off"
            case IBUILDER_LIVE_SHADERS_SKIP: return "skip"
            default: return "pause"
            }
        }
        stateLock.lock()
        let override = liveShaderModes[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let env = getenv("DM_LIVE_SHADERS") {
            let s = String(cString: env)
            if s == "pause" || s == "skip" || s == "off" { return s }
        }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "DM_LIVE_SHADERS")?.value {
            return v
        }
        return "pause"
    }

    static func setLiveShaders(_ mode: String, gameID: String?) {
        let normalized = (mode == "off" || mode == "skip" || mode == "pause") ? mode : "pause"
        stateLock.lock()
        liveShaderModes[key(for: gameID)] = normalized
        stateLock.unlock()
        let code: Int32
        switch normalized {
        case "off": code = IBUILDER_LIVE_SHADERS_OFF
        case "skip": code = IBUILDER_LIVE_SHADERS_SKIP
        default: code = IBUILDER_LIVE_SHADERS_PAUSE
        }
        ibuilder_set_live_shaders_mode(code)
        hostSym("dm_front_live_shaders_set", as: (@convention(c) (Int32) -> Void).self)?(code)
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "DM_LIVE_SHADERS", normalized)
        }
    }

    /// `DmFrontSettingChanged`: a choice made in the gear's menu.  The core's translation queue follows `ibuilder_set_live_shaders_mode`, not the environment.
    static func frontSettingChanged(_ info: [AnyHashable: Any]?, gameID: String?) {
        guard let name = info?["key"] as? String, let value = info?["value"] as? String else { return }
        switch name {
        case "DM_LIVE_SHADERS": setLiveShaders(value, gameID: gameID)
        case "DM_SHOW_FPS": setCounterMode(value != "0" ? .fps : .off, gameID: gameID)
        case "DM_TOUCH_HAPTICS":
            stateLock.lock()
            touchFeedbacks[key(for: gameID)] = value != "0"
            stateLock.unlock()
        default: break
        }
    }

    // MARK: - Haptics & Touch Pad

    static func gameRumble(gameID: String?) -> Bool {
        if let fn = hostSym("dm_haptics_enabled", as: (@convention(c) () -> Int32).self) {
            return fn() != 0
        }
        stateLock.lock()
        let override = gameRumbles[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "DM_RUMBLE")?.value {
            return v != "0"
        }
        return true
    }

    /// The game's vibrations (`DM_RUMBLE`, as the gear's menu writes it): `phone_haptics` is another setting, the phone's own.
    static func setGameRumble(_ on: Bool, gameID: String?) {
        hostSym("dm_haptics_set_enabled", as: (@convention(c) (Int32) -> Void).self)?(on ? 1 : 0)
        stateLock.lock()
        gameRumbles[key(for: gameID)] = on
        stateLock.unlock()
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "DM_RUMBLE", on ? "1" : "0")
        }
    }

    static func touchFeedback(gameID: String?) -> Bool {
        if let on = hostSym("dm_gamepad_touch_feedback_on", as: (@convention(c) () -> Bool).self) { return on() }
        stateLock.lock()
        let override = touchFeedbacks[key(for: gameID)]
        stateLock.unlock()
        if let override { return override }
        if let env = getenv("DM_TOUCH_HAPTICS") {
            return (Int(String(cString: env)) ?? 1) != 0
        }
        if let globalHaptics = GlobalPlayPrefsLogic.touchHaptics(global: AppSettings.string) {
            return globalHaptics
        }
        return true
    }

    static func setTouchFeedback(_ on: Bool, gameID: String?) {
        hostSym("dm_gamepad_touch_feedback", as: (@convention(c) (Bool) -> Void).self)?(on)
        stateLock.lock()
        touchFeedbacks[key(for: gameID)] = on
        stateLock.unlock()
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "DM_TOUCH_HAPTICS", on ? "1" : "0")
        }
    }

    static func offeredPadLayouts() -> [Int] {
        guard let fn = hostSym("dm_pad_layout_offered", as: (@convention(c) (Int32) -> Bool).self) else {
            return []
        }
        return [0, 1, 2].filter { fn(Int32($0)) }
    }

    static func padLayout() -> Int {
        guard let fn = hostSym("dm_pad_layout", as: (@convention(c) () -> Int32).self) else {
            return 0
        }
        return Int(fn())
    }

    /// The host keeps the pick in the game's own settings (`pad_layout_preset`).
    static func setPadLayout(_ layout: Int) {
        hostSym("dm_pad_layout_set", as: (@convention(c) (Int32) -> Void).self)?(Int32(layout))
    }
}
