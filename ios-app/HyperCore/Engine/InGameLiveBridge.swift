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
    private static var touchFeedbackOverride: Bool?

    private static func key(for gameID: String?) -> String { gameID ?? "" }

    private static func hostSym<T>(_ name: String, as type: T.Type) -> T? {
        guard let sym = name.withCString({ ibuilder_host_symbol($0) }) else { return nil }
        return unsafeBitCast(sym, to: type)
    }

    // MARK: - Counter mode (Off | FPS | HUD)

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
        if let env = getenv("DM_SHOW_FPS"), String(cString: env) == "0" {
            return .off
        }
        let defaults = UserDefaults.standard
        if defaults.object(forKey: "DMShowFPS") != nil {
            return defaults.bool(forKey: "DMShowFPS") ? .fps : .off
        }
        return .fps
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
        NotificationCenter.default.post(name: .hyperCoreCounterModeChanged, object: nil)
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
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "low_latency", on ? "on" : "off")
        }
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

    static func liveShaders(gameID: String?) -> String {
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
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "DM_LIVE_SHADERS", normalized)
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
        if let gid = gameID, !gid.isEmpty, let v = GameSettingsFile.effective(gid, "phone_haptics")?.value {
            return v != "0"
        }
        return true
    }

    static func setGameRumble(_ on: Bool, gameID: String?) {
        hostSym("dm_haptics_set_enabled", as: (@convention(c) (Int32) -> Void).self)?(on ? 1 : 0)
        stateLock.lock()
        gameRumbles[key(for: gameID)] = on
        stateLock.unlock()
        if let gid = gameID, !gid.isEmpty {
            _ = GameSettingsFile.set(gid, "phone_haptics", on ? "1" : "0")
        }
    }

    static func touchFeedback() -> Bool {
        stateLock.lock()
        let override = touchFeedbackOverride
        stateLock.unlock()
        if let override { return override }
        if let env = getenv("DM_TOUCH_HAPTICS") {
            return (Int(String(cString: env)) ?? 1) != 0
        }
        return true
    }

    static func setTouchFeedback(_ on: Bool) {
        hostSym("dm_gamepad_touch_feedback", as: (@convention(c) (Bool) -> Void).self)?(on)
        stateLock.lock()
        touchFeedbackOverride = on
        stateLock.unlock()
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

    static func setPadLayout(_ layout: Int) {
        hostSym("dm_pad_layout_set", as: (@convention(c) (Int32) -> Void).self)?(Int32(layout))
    }
}
