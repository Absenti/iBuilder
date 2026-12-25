import SwiftUI

/// `Documents/games/<id>/settings.tsv`: the player's choices for one game, read by the chain before the boot
/// (`ibuilder_pipeline::settings::apply_game_settings` and `apply_preset`).
///
/// `accepted` is the one list of the rows and values the core understands (mirrors `settings.rs`: `game_setting`, `apply_game_settings`, `PRESET_*`).  Every screen that writes
/// a row goes through it (`accepts`), and a row of the game sheet is hidden when the core no longer accepts its values: the sheet can never offer a choice that does nothing.
enum GameSettingsFile {
    static func url(_ id: String) -> URL { Engine.gameDir(id).appendingPathComponent("settings.tsv") }

    /// key of settings.tsv -> the values the core accepts for it (`auto` is « leave it to the game or the profile »: the core ignores it).
    static let accepted: [String: [String]] = [
        "DM_PRESET": ["standard", "memory", "performance_8gb", "quality_40", "turbo_fps", "coolboost"],
        "mode": ["auto", "handheld", "docked"],
        "fps": ["auto", "30", "40", "60", "120"],
        "picture": ["fit", "fill", "stretch"],
        "show_fps": ["0", "1"],
        // `metalfx_game`: MetalFX's spatial scaler IN PLACE OF the game's own upscaler (not temporal: the old
        // `metalfx_temporal` key means the same and stays readable, the sheet no longer writes it)
        "upscaler": ["off", "metalfx_quality", "metalfx_balanced", "metalfx_performance", "metalfx_auto", "metalfx_game", "metalfx_temporal"],
        // 1.25 / 1.5 / 2.0: above the game's size (experimental), with DM_RENDER_SCALE_MAX_SUPER=1 (settings.rs); offered for `supersampleGames` only
        "render_scale": ["auto", "1.0", "0.75", "0.67", "0.65", "0.59", "0.5", "0.4", "0.33", "1.25", "1.5", "2.0"],
        "framegen": ["off", "on", "perf", "ultra", "eco"],
        "pso_nowait": ["0", "1"],
        "pso_nowait_ms": ["auto", "0", "16", "33", "50", "100"],
        "res_trickle": ["auto", "0", "1", "2", "4"],
        "coolboost": ["off", "balanced", "max", "qos"],
        "qos_map": ["0", "1"],
        // levels of the largest mips skipped (`DM_NVN_TEX_MIP_SKIP`); `512`/`256` are the old pixel names of 1/2
        "mip_skip": ["off", "0", "1", "2", "3", "512", "256"],
        "lod_bias": ["auto", "0", "0.5", "1.0", "1.5", "2.0"],
        "memless": ["0", "1"],
        "DM_LIVE_SHADERS": ["pause", "skip", "off"],
        "prewarm": ["auto", "off", "user", "low", "fast"],
        "pso_head": ["auto", "5", "8"],
        "pso_mtl4": ["auto", "bases", "full", "off"],
        "skip_retired": ["0", "1"],
        "skip_shadows": ["0", "rate2", "rate3", "1"],
        "no_trilinear": ["0", "1"],
        "aniso_cap": ["auto", "2", "1"],
        "skip_tess": ["0", "1"],
        "skip_geo": ["0", "1"],
        "skip_bloom": ["0", "1"],
        "skip_cubemap": ["0", "1"],
        "nvn_barrier": ["full", "game"],
        "pass_split": ["256", "0"],
        "gfx_scale": ["0", "1", "2"],
        "fps_hold": ["0", "1"],
        "fps_payback": ["on", "off"],
        "present_snap": ["0", "1"],
        "low_latency": ["auto", "on", "min", "off"],
        "aniso": ["auto", "4", "8", "16"],
        "shader_prefetch": ["auto", "1", "0"],
        "ue_tex_pool": ["auto", "0", "512", "768", "1024"],
        "ue_view_distance": ["auto", "0.4", "0.6", "0.8", "1.0"],
        "ue_lod_bias": ["auto", "0", "1", "2"],
        "low_memory": ["auto", "1", "0"],
        "pso_warm_max": ["auto", "3000", "6000", "12000", "20000", "30000", "0"],
        "thermal_cap": ["auto", "1", "0"],
        "heat_gears": ["auto", "1", "0"],
        "present_sharp": ["0", "0.25", "0.5", "0.75", "1.0"],
        "widescreen_aspect": ["off", "16:10", "19.5:9", "21:9"],
        "phone_haptics": ["1", "0"],
        // local multiplayer: DM_NETWORK=lan (sockets on the Wi-Fi, players found by Bonjour, LDN rooms), `0` writes DM_NETWORK=off
        "lan_play": ["0", "1"],
        // multi-account slot (DM_USER, 1..8)
        "user": LanPeersLogic.userSlots,
        "air_emit": ["auto", "1", "0"],
        // the touch controls (DM_TOUCH_SIZE / DM_TOUCH_STICK + portrait overrides, read by the host's DmGamepad.m at the start): the game sheet's « Commandes » screen
        "touch_size": ["auto", "small", "medium", "large"],
        "touch_stick": ["auto", "corner", "higher", "inward"],
        "touch_size_portrait": ["auto", "small", "medium", "large"],
        "touch_stick_portrait": ["auto", "corner", "higher", "inward"],
        // NX2Apple engine switches in base-next + app pre-launch memory purge
        "audio_mute": ["0", "1"],
        "audio_mix": ["0", "1"],
        "rotation": ["auto", "landscape", "portrait"],
        "stick_deadzone_l": ["default", "0", "5", "10", "15", "20", "25", "30", "40", "50"],
        "stick_deadzone_r": ["default", "0", "5", "10", "15", "20", "25", "30", "40", "50"],
        "sw2_controllers": ["0", "1"],
        // the Switch 2 controllers' motion (pad_switch2_apple.m), several controllers as player 1, the right stick as a gyro, the shake threshold (G: 0.5 to 5)
        "sw2_motion": ["1", "0"],
        "sw2_motion_side": ["R", "L"],
        "pad_merge": ["0", "1"],
        "stick_motion": ["0", "1"],
        "shake_g": ["1.0", "1.5", "2.5"],
        // the touch layout of this game (DM_PROF_PAD_LAYOUT): the pad or Tap. The gear's menu keeps its pick in this same row (front_pad.m `dm_pad_layout_keep`)
        "pad_layout_preset": ["auto", "2d", "tap"],
        // the output's channels (App/GameAudioSession.swift): 0 is the route's own
        "audio_channels": ["2", "auto", "6", "0"],
        // the landscape picture's size and place (External/GameScreen.swift): the core takes 0.60 to 1.00 and -1.00 to 1.00, the sheet offers these
        "viewport_custom": ["0", "1"],
        "viewport_scale": ["0.60", "0.75", "0.85", "0.95", "1.00"],
        "viewport_x": ["-1.00", "-0.50", "0", "0.50", "1.00"],
        "viewport_y": ["-1.00", "-0.50", "0", "0.50", "1.00"],
        // motion / gyro sensors (DM_MOTION, DM_PHONE_MOTION, hle_hid.c & DmGamepad.m)
        "motion": ["1", "0"],
        "phone_motion": ["auto", "1", "0"],
        "metal_hud": ["0", "1"],
        "virtual_nmouse": ["1", "0"],
        "no_bc_astc": ["auto", "all", "bc1", "0"],
        "mem_purge_mb": ["0", "2048", "4096"],
        // HDR output (DM_HDR, passed through as a switch the game's launcher.json offers): 0 off, 1 SDR shown as HDR (BT.2446), 2 the game's own HDR
        "DM_HDR": ["0", "1", "2"],
        // engine switches passed through when the game's launcher.json offers them (apply_game_settings): the « Commandes » and display rows
        "DM_RUMBLE": ["1", "0"],
        "DM_RUMBLE_GAIN": ["0.5", "1.0", "1.5", "2.0", "3.0"],
        "DM_RUMBLE_MIN": ["0", "0.2", "0.35", "0.45", "0.6"],
        "DM_TOUCH_HAPTICS": ["1", "0"],
        "DM_PAD_PRESS_TO_JOIN": ["1", "0"],
        // nxnative 12809b7: a controller that is not Nintendo's presses by letter (Xbox A is A) instead of by place
        "DM_PAD_LETTERS": ["1", "0"],
        "DM_MENU_BUTTON": ["dim", "fade", "off"],
        "DM_DISPLAY_RES": ["auto", "720", "1080", "1440", "2160"],
        "DM_SCREEN_ASPECT": ["auto", "portrait-full", "1.43", "0"],
        "DM_VARIABLE_STEP": ["1", "0"],
        // the Switch 2 controllers' back buttons GL/GR (DM_PAD_MAP source-only, nxnative 12809b7): what they press, `auto` nothing
        "pad_back": ["auto", "zlzr", "lr", "l3r3"],
        // the present's filters (engine 0606-0608): FXAA 3.11 (DM_PRESENT_AA), the SDR colour look (DM_PRESENT_COLOR; `neutral` expands limited 16-235 to full range),
        // the 2D filter (DM_PRESENT_FILTER: turns MetalFX, the AA and the sharpening off while on)
        "present_aa": ["0", "1"],
        "present_color": ["off", "neutral", "vivid", "cinema"],
        "present_filter": ["off", "integer", "lcd", "crt"],
        // experimental engine switches, off unless chosen (settings.rs `game_setting`)
        "mfx_temporal": ["0", "1"],
        "mfx_interp": ["0", "1"],
        "pass_trim": ["0", "audit", "1"],
        "tex_lossy": ["0", "1"],
        "lod_bias_auto": ["0", "1"],
        "present_dither": ["0", "1"],
        "tex_adaptive": ["0", "1"],
        // « Auto » (app-only, the core ignores the row): the first ~60 s of play choose the cap, the heat the 3D size, for the next launch (`AutoTuneLogic`)
        "auto_tune": ["0", "1"],
    ]

    static func accepts(key: String, value: String) -> Bool {
        if key == "widescreen_aspect", ScreenShapeLogic.isScreenRatio(value) { return true }   // « Écran »: this device's own ratio
        if key == LanPeersLogic.key { return LanPeersLogic.normalize(value) != nil }
        return accepted[key]?.contains(value) ?? false
    }

    /// The games whose profile starts at « Mémoire » (`PRESET_MEMORY_GAMES` of settings.rs: Ocarina of Time, killed for its memory on an iPhone 15 Pro).
    private static let memoryProfileGames: Set<String> = ["0400486024DEC000"]

    /// The games whose engine build has its own 40 (a `FRAME_STEP_120` build: Ocarina of Time; `FPS40_STEP_GAMES` of settings.rs).
    static let fps40Games: Set<String> = ["0400486024DEC000"]
    /// The screen goes to 120 Hz (ProMotion): 40 images/s are one image every 3 refreshes there.
    static var screenIs120Hz: Bool { UIScreen.main.maximumFramesPerSecond >= 120 }
    /// Whether « 40 » is offered for this game: its build has the 1/120 s step, or the screen is 120 Hz and the core asks for the engine's generic 40
    /// (`DM_FPS40_GENERIC=1` beside `DM_FPS_TARGET=40`, settings.rs `apply_preset`). The generic 40 is honoured only by the NVN games that present at the display's rate
    /// without an engine limiter; any other game keeps its own rate (the engine says so in its log), which the sheet says (`fps40IsGeneric`).
    static func supports40(_ id: String) -> Bool { natively40(id) || screenIs120Hz }
    /// The build's own 40 (`fps40Games`): sure to apply.
    static func natively40(_ id: String) -> Bool { fps40Games.contains(id.uppercased()) }
    /// « 40 » is the engine's generic one here: it works on some games only.
    static func fps40IsGeneric(_ id: String) -> Bool { !natively40(id) }

    /// The build has a render-scale stub (`# RENDER_SCALE` in its fixups header): `DM_RENDER_SCALE` is honoured. nil before the first build.
    static func honoursRenderScale(_ id: String) -> Bool? {
        guard let header = UnrealGameDetector.fixupsHeader(titleID: id, documentsDir: Engine.documents) else { return nil }
        return UnrealGameDetector.fixupsRenderScaleMax(header) != nil
    }

    /// The game's table lets the host pace at the display's rate (`present_interval display`): the engine's generic 40 can apply.
    static func presentsAtDisplayRate(_ id: String) -> Bool {
        UnrealGameDetector.gameTsvText(titleID: id, documentsDir: Engine.documents, bundleDir: Bundle.main.bundleURL)
            .map(UnrealGameDetector.gameTsvPresentsAtDisplayRate) ?? false
    }

    /// « 120 » is offered on a 120 Hz screen to a game checked at that speed (its table says `fps_max 120`); the engine runs any other at 60.
    static func supports120(_ id: String) -> Bool {
        screenIs120Hz && (UnrealGameDetector.gameTsvText(titleID: id, documentsDir: Engine.documents, bundleDir: Bundle.main.bundleURL)
            .map(UnrealGameDetector.gameTsvChecked120) ?? false)
    }

    /// « Auto » may choose 40: the build's own 40, or a 120 Hz screen and a game that presents at the display's rate (the generic 40's condition).
    static func autoTuneAllows40(_ id: String) -> Bool { natively40(id) || (screenIs120Hz && presentsAtDisplayRate(id)) }

    /// « Auto »: the cap chosen from the first ~60 s, written for the next launch (the engine has no live cap switch).
    static func autoTuneWriteCap(_ id: String, _ cap: Int) {
        let v = String(cap)
        guard accepts(key: "fps", value: v), value(id, "fps") != v else { return }
        set(id, "fps", v)
        RunJournal.app("auto : cadence \(v) i/s au prochain lancement (p95 GPU des 60 premières secondes)")
    }

    /// « Auto »: the session's heat moves the 3D size one notch for the next launch, only where the build honours the render scale.
    static func autoTuneWriteScale(_ id: String, _ session: AutoTuneLogic.Session) {
        let honoured = honoursRenderScale(id) == true
        // the size the game runs at now: the explicit row, else the profile's or the upscaler mode's (review C-4: a Turbo FPS 0.5 read as 100 % stepped « down » to 0.75)
        let current = effectiveRenderScale(id)
        guard let next = AutoTuneLogic.scaleDecision(current: current, thermalPeak: session.thermalPeak,
                                                     nominalSeconds: session.nominalSeconds, honoured: honoured) else { return }
        let v = AutoTuneLogic.scaleRowValue(next)
        if v == "auto" { remove(id, keys: ["render_scale"]) } else { set(id, "render_scale", v) }
        RunJournal.app("auto : taille 3D \(v) au prochain lancement (pic thermique \(session.thermalPeak), \(session.nominalSeconds) s au frais)")
    }

    /// The builds whose render-scale stub takes a size above 100 % (`SUPERSAMPLE_GAMES` of settings.rs, engine 0606-0608): Tears of the Kingdom, Breath of the Wild 1.9.0,
    /// Hades II. Elsewhere the host keeps the game's size, so 125 / 150 / 200 % are not offered.
    static let supersampleGames: Set<String> = ["0100F2C0115B6000", "01007EF00011E000", "0100A00019DE0000"]
    static func supportsSupersample(_ id: String) -> Bool { supersampleGames.contains(id.uppercased()) }

    /// Whether this game is an Unreal Engine 4/5 title whose console variables (`r.Streaming.PoolSize`, `r.ViewDistanceScale`, `r.MipMapLODBias`) the host can patch.
    static func supportsUnreal(_ id: String) -> Bool {
        UnrealGameDetector.isUnreal(titleID: id, documentsDir: Engine.documents, bundleDir: Bundle.main.bundleURL)
    }

    /// GPU features observed or statically detected for this title (`gfx_features.txt` + `shader_map.tsv` / `pso_manifest.tsv`).
    static func gfxFeatures(_ id: String) -> GameGfxFeatures {
        GameGfxFeatureDetector.detect(titleID: id, documentsDir: Engine.documents, bundleDir: Bundle.main.bundleURL)
    }

    /// Whether this title is a Switch 2 build (`04...`), where `DM_GFX_SCALE` (`nn::oe::GetCurrentGraphicsScale`) applies.
    static func supportsSwitch2(_ id: String) -> Bool { id.uppercased().hasPrefix("04") }

    /// The profile a game starts with when nothing was chosen (`preset_default`).
    static func defaultPreset(for id: String) -> String { memoryProfileGames.contains(id.uppercased()) ? "memory" : "standard" }

    /// An older name of a row: still read (the core still reads it), removed when the row is written under its current name (the first one found wins in the core).
    /// `DM_USER` is the engine's own name of `user`: the core and `Saves.activeUser` read both, so the card does too (R10-17).
    private static let legacyKeys = ["DM_LIVE_SHADERS": "live_shaders", "user": "DM_USER"]

    private static let cacheLock = NSLock()
    private static var rowsCache: [String: (mtime: Date?, size: Int64, rows: [(String, String)])] = [:]

    private static func invalidateRowsCache(_ id: String) {
        let path = url(id).path
        cacheLock.lock()
        rowsCache.removeValue(forKey: path)
        cacheLock.unlock()
    }

    private static func rows(_ id: String) -> [(String, String)] { readRows(id) ?? [] }

    /// The rows of settings.tsv; nil when the file is there but cannot be read: a writer must then leave it alone, or every other row would be lost.
    private static func readRows(_ id: String) -> [(String, String)]? {
        let u = url(id)
        let path = u.path
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: path),
              let sz = (attrs[.size] as? NSNumber)?.int64Value,
              sz >= 0 && sz <= 1_048_576 else {
            cacheLock.lock()
            rowsCache.removeValue(forKey: path)
            cacheLock.unlock()
            return FileManager.default.fileExists(atPath: path) ? nil : []
        }
        let mtime = attrs[.modificationDate] as? Date
        cacheLock.lock()
        if let hit = rowsCache[path], hit.size == sz, hit.mtime == mtime {
            let r = hit.rows
            cacheLock.unlock()
            return r
        }
        cacheLock.unlock()
        // read as the Rust chain reads it: a stray non-UTF-8 byte (a file edited on a PC) must not hide the other rows
        guard let data = Engine.readCappedData(at: u, maxBytes: 1_048_576) else { return nil }
        let text = String(decoding: data, as: UTF8.self)
        // `isNewline`: "\r\n" (a file edited on a PC) is ONE Character, which a split on "\n" does not see
        var out: [(String, String)] = []
        for line in text.split(whereSeparator: \.isNewline) where !line.hasPrefix("#") {
            let f = line.split(separator: "\t", maxSplits: 1).map { $0.trimmingCharacters(in: .whitespaces) }
            if f.count == 2 { out.append((f[0], f[1])) }
        }
        out = foldGearRows(out)
        cacheLock.lock()
        rowsCache[path] = (mtime: mtime, size: sz, rows: out)
        cacheLock.unlock()
        return out
    }

    /// The in-game gear keeps its choice under the engine's names, at the end of the file (`front_pad.m`, `setting_keep`): that row is newer than the sheet's own one and takes
    /// its place, so the sheet shows what the game was left with and writes one row again.  Mirrors `fold_gear_rows` (settings.rs).
    private static func foldGearRows(_ all: [(String, String)]) -> [(String, String)] {
        var out = all
        for (env, sheet) in [("DM_OPMODE", "mode"), ("DM_SHOW_FPS", "show_fps"), ("DM_PRESENT_DRAIN", "low_latency")] {
            guard let gear = out.last(where: { $0.0 == env })?.1 else { continue }
            let was = out.first(where: { $0.0 == sheet })?.1
            let value: String
            switch (env, gear) {
            case ("DM_OPMODE", "0"): value = "handheld"
            case ("DM_OPMODE", "1"): value = "docked"
            case ("DM_SHOW_FPS", "0"), ("DM_SHOW_FPS", "1"): value = gear
            case ("DM_PRESENT_DRAIN", "0"): value = "off"
            case ("DM_PRESENT_DRAIN", "1"): value = was == "min" ? "min" : "on"
            default: continue
            }
            out.removeAll { $0.0 == env || (env == "DM_PRESENT_DRAIN" && $0.0 == "DM_PRESENT_LATCH" && $0.1 == gear) }
            if let i = out.firstIndex(where: { $0.0 == sheet }) { out[i].1 = value } else { out.append((sheet, value)) }
        }
        return out
    }

    static func value(_ id: String, _ key: String) -> String? {
        let all = rows(id)
        if let v = all.first(where: { $0.0 == key })?.1 { return v }
        if let old = legacyKeys[key] { return all.first(where: { $0.0 == old })?.1 }
        return nil
    }

    /// The profile a game runs under: the row if the player chose one, else the game's default.
    static func preset(_ id: String) -> String { value(id, "DM_PRESET") ?? defaultPreset(for: id) }

    private static var presetRowsCache: [String: [String: String]] = [:]

    /// The rows a profile sets for this game, from the core (`ibuilder_preset_rows`: the one table of the profiles, no copy in Swift).  Empty for « standard ».
    static func presetRows(_ preset: String, for id: String) -> [String: String] {
        let key = preset + "|" + id.uppercased()
        cacheLock.lock()
        if let c = presetRowsCache[key] {
            cacheLock.unlock()
            return c
        }
        cacheLock.unlock()
        let text = Engine.text { buf, cap in preset.withCString { p in id.uppercased().withCString { t in ibuilder_preset_rows(p, t, buf, cap) } } }
        var out: [String: String] = [:]
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", maxSplits: 1).map { $0.trimmingCharacters(in: .whitespaces) }
            if f.count == 2, !f[0].isEmpty { out[f[0]] = f[1] }
        }
        cacheLock.lock()
        presetRowsCache[key] = out
        cacheLock.unlock()
        return out
    }

    /// The render scale each MetalFX mode asks for (mirrors `game_setting_extras("upscaler", …)` of settings.rs: Apple's presets 1/1.5, 1/1.7, 1/2 of the output).
    /// `metalfx_auto` has none on purpose: a fixed scale would turn the game's dynamic resolution off.
    static let modeScale: [String: Double] = [
        "metalfx_quality": 0.67, "metalfx_balanced": 0.59, "metalfx_performance": 0.5,
    ]

    /// The games whose build has a dynamic resolution the engine can switch on (`DYNAMIC_RESOLUTION_GAMES` of settings.rs): the only place « Auto » does anything.
    static let dynamicResolutionGames: Set<String> = ["0100B8E016F76000", "010056B015FE8000", "0400486024DEC000"]
    static func supportsDynamicResolution(_ id: String) -> Bool { dynamicResolutionGames.contains(id.uppercased()) }

    /// MetalFX is on with no `upscaler` row and no profile value for it: frame generation 2× « Perf. » / « Ultra » turns the present's MetalFX scaler on as part of what it is
    /// (`game_setting_extras("framegen", …)`: `DM_PRESENT_UPSCALE=metalfx`).  The row used to read « Aucun » there while the engine logged MetalFX on.
    static func metalFXImpliedByFramegen(_ id: String) -> Bool {
        guard effective(id, "upscaler") == nil, let fg = effective(id, "framegen")?.value else { return false }
        return fg == "perf" || fg == "ultra"
    }

    /// The render scale the game will ask for, as a number: a `render_scale` row or profile value first (it wins over a mode in the core), else the mode's.
    static func effectiveRenderScale(_ id: String) -> Double? {
        if let v = effective(id, "render_scale")?.value, let d = Double(v) { return d }
        if let m = effective(id, "upscaler")?.value { return modeScale[m] }
        return nil
    }

    /// What a row shows: the explicit row, else the profile's value (and `true`), else nothing.
    /// Legacy `coolboost\tqos` maps seamlessly to `qos_map = "1"` and `coolboost = "balanced"`.
    static func effective(_ id: String, _ key: String) -> (value: String, fromProfile: Bool)? {
        if key == "qos_map" {
            if let v = value(id, "qos_map") { return (v, false) }
            if value(id, "coolboost") == "qos" { return ("1", false) }
            if let v = presetRows(preset(id), for: id)["qos_map"] { return (v, true) }
            return nil
        }
        if key == GameHDRLogic.key {
            // a mode the game no longer offers (or a hand-edited value) shows as the default: what the boot then does (`playDefaults`)
            guard let v = value(id, key) else { return nil }
            return (GameHDRLogic.effective(chosen: v, modes: hdrModes(id)), false)
        }
        if key == "coolboost", value(id, "coolboost") == "qos" {
            return ("balanced", false)
        }
        // an explicit MetalFX choice (« Aucun » included) owns the 3D size in the core (`setting_owned_envs`): the profile's is not applied, and is not shown
        if key == "render_scale", value(id, key) == nil, value(id, "upscaler") != nil { return nil }
        // the old 3D layout is the same pad
        if key == "pad_layout_preset", value(id, key) == "3d" { return ("2d", false) }
        if let v = value(id, key) { return (v, false) }
        if let v = presetRows(preset(id), for: id)[key] { return (v, true) }
        return nil
    }

    /// Removes rows from settings.tsv (a profile that covers them takes over), legacy names included.
    @discardableResult
    static func remove(_ id: String, keys: [String]) -> Bool {
        let gone = Set(keys + keys.compactMap { legacyKeys[$0] })
        guard let all = readRows(id) else { return false }
        let kept = all.filter { !gone.contains($0.0) }
        guard kept.count != all.count else { return true }
        do {
            try kept.map { "\($0.0)\t\($0.1)" }.joined(separator: "\n").appending(kept.isEmpty ? "" : "\n").write(to: url(id), atomically: true, encoding: .utf8)
            invalidateRowsCache(id)
            return true
        } catch {
            return false
        }
    }

    @discardableResult
    static func set(_ id: String, _ key: String, _ value: String) -> Bool {
        guard var all = readRows(id) else { return false }
        if let old = legacyKeys[key] { all.removeAll { $0.0 == old } }
        if key == "qos_map", let ci = all.firstIndex(where: { $0.0 == "coolboost" && $0.1 == "qos" }) {
            all[ci].1 = "balanced"
        }
        if let i = all.firstIndex(where: { $0.0 == key }) { all[i].1 = value } else { all.append((key, value)) }
        do {
            try FileManager.default.createDirectory(at: Engine.gameDir(id), withIntermediateDirectories: true)
            try all.map { "\($0.0)\t\($0.1)" }.joined(separator: "\n").appending("\n").write(to: url(id), atomically: true, encoding: .utf8)
            invalidateRowsCache(id)
            return true
        } catch {
            return false
        }
    }

    /// Rows no profile covers nor clears (`replaceAll`).
    static let keptAcrossProfiles = [GameLanguageLogic.key, GameHDRLogic.key, "touch_size", "touch_stick", "touch_size_portrait", "touch_stick_portrait", "audio_mute",
                                     "audio_mix", "rotation", "stick_deadzone_l", "stick_deadzone_r", "sw2_controllers", "motion", "phone_motion", "metal_hud",
                                     "virtual_nmouse", "no_bc_astc", "mem_purge_mb",
                                     "DM_RUMBLE", "DM_RUMBLE_GAIN", "DM_RUMBLE_MIN", "DM_TOUCH_HAPTICS", "DM_PAD_PRESS_TO_JOIN", "DM_MENU_BUTTON",
                                     "DM_SCREEN_ASPECT", "DM_PAD_LETTERS", "pad_back",
                                     "sw2_motion", "sw2_motion_side", "pad_merge", "stick_motion", "shake_g", "pad_layout_preset", "audio_channels",
                                     "viewport_custom", "viewport_scale", "viewport_x", "viewport_y", "lan_play", "lan_peers", "user", "air_emit", "auto_tune"]
                                    + SessionHistory.cosmeticKeys.sorted()

    private static func launcherJSON(_ id: String) -> Data? {
        Engine.readCappedData(at: Engine.gameDir(id).appendingPathComponent("launcher.json"), maxBytes: 4 * 1024 * 1024)
    }

    /// The rows of the game's launcher.json by switch (`LauncherRowLogic`): the engine settings this game offers on this device; none before the first build.
    static func launcherRows(_ id: String) -> [String: LauncherRow] {
        LauncherRowLogic.rows(launcherJSON: launcherJSON(id))
    }

    /// The game's `DM_LANG` row of its launcher.json (the languages it lists), or nil.
    static func languageRow(_ id: String) -> GameLanguageLogic.Row? {
        GameLanguageLogic.row(launcherJSON: launcherJSON(id))
    }

    /// Whether the game's language can be chosen yet, and why not.
    static func languageAvailability(_ id: String) -> GameLanguageLogic.Availability {
        GameLanguageLogic.availability(launcherJSON: launcherJSON(id))
    }

    /// The HDR modes this game offers (`GameHDRLogic.modes`): « du jeu » only when its launcher.json lists it.
    static func hdrModes(_ id: String) -> [String] {
        GameHDRLogic.modes(launcherJSON: launcherJSON(id))
    }

    /// The HDR mode and the picture's shape this game boots with, as the engine's switches: the player's rows, else what the sheet shows as the default (HDR on, the screen's
    /// shape).  The caller drops those `env.txt` names.
    static func playDefaults(_ id: String, window: CGSize) -> [(String, String)] {
        var out = [(GameHDRLogic.key, effective(id, GameHDRLogic.key)?.value ?? GameHDRLogic.defaultMode(modes: hdrModes(id)))]
        let row = LauncherRowLogic.rows(launcherJSON: launcherJSON(id))[ScreenShapeLogic.key]
        if let shape = ScreenShapeLogic.engineValue(chosen: effective(id, ScreenShapeLogic.key)?.value, row: row, window: window) {
            out.append((ScreenShapeLogic.key, shape))
        }
        return out
    }

    /// The screen shows HDR (EDR headroom above 1): elsewhere the engine keeps the SDR present, so the row is not offered.
    static var screenSupportsHDR: Bool {
        GameHDRLogic.screenSupportsHDR(potentialHeadroom: Double(UIScreen.main.potentialEDRHeadroom))
    }

    static var customProfilesURL: URL {
        Engine.documents.appendingPathComponent(ExportInstallLogic.profilesFile)
    }

    static func allExplicitRows(_ id: String) -> [String: String] {
        ExplicitRowsLogic.rows(rows(id), legacyKeys: legacyKeys, kept: keptAcrossProfiles)
    }

    static func allEffectiveRows(_ id: String) -> [String: String] {
        var out = presetRows(preset(id), for: id)
        let explicit = allExplicitRows(id)
        // as in `effective`: an explicit MetalFX choice owns the 3D size, the profile's is not applied
        if explicit["upscaler"] != nil { out["render_scale"] = nil }
        for (k, v) in explicit {
            out[k] = v
        }
        return out
    }

    @discardableResult
    static func replaceAll(_ id: String, basePreset: String, rows: [String: String]) -> Bool {
        guard readRows(id) != nil else { return false }  // the rows kept across profiles would be lost
        var lines = ["DM_PRESET\t\(basePreset)"]
        var rows = rows
        // the game's language and its touch controls are the player's, not a profile's: a profile applied keeps them
        for k in keptAcrossProfiles where rows[k] == nil {
            if let v = value(id, k) { rows[k] = v }
        }
        for k in rows.keys.sorted() where k != "DM_PRESET" {
            if let v = rows[k] {
                lines.append("\(k)\t\(v)")
            }
        }
        do {
            try FileManager.default.createDirectory(at: Engine.gameDir(id), withIntermediateDirectories: true)
            try (lines.joined(separator: "\n") + "\n").write(to: url(id), atomically: true, encoding: .utf8)
            invalidateRowsCache(id)
            return true
        } catch {
            return false
        }
    }

    @discardableResult
    static func applyCustomProfile(_ profile: CustomProfile, to id: String) -> Bool {
        let filtered = CustomProfilesStore.applicableRows(
            for: profile,
            supports40: supports40(id),
            supportsSwitch2: supportsSwitch2(id),
            supportsUnreal: supportsUnreal(id),
            supportsDynRes: supportsDynamicResolution(id),
            gfxFeatures: gfxFeatures(id),
            supportsSupersample: supportsSupersample(id),
            supports120: supports120(id),
            accepted: accepted,
            accepts: accepts(key:value:)
        )
        return replaceAll(id, basePreset: profile.basePreset, rows: filtered)
    }

    @discardableResult
    static func applyBuiltInPreset(_ preset: String, to id: String) -> Bool {
        let old = self.preset(id)
        var clearKeys = Set(presetRows(old, for: id).keys)
            .union(presetRows(preset, for: id).keys)
        // « Standard » is the game's settings as they are, and sets no row of its own: the ones a custom profile or a hand left would stay behind « appliqué »
        if preset == "standard" { clearKeys.formUnion(allExplicitRows(id).keys) }
        _ = remove(id, keys: Array(clearKeys))
        return set(id, "DM_PRESET", preset)
    }

    static func presetDisplayName(_ key: String) -> String {
        switch key {
        case "memory": return String(localized: "Mémoire")
        case "performance_8gb": return String(localized: "Éco 8 Go")
        case "quality_40": return String(localized: "Fluide 40")
        case "coolboost": return "CoolBoost"
        case "turbo_fps": return "Turbo FPS"
        default: return "Standard"
        }
    }
}

/// A segmented choice, in the app's own look: written to the game's settings.tsv (`id`, `key`), or bound to any value (`selection`).
struct Segmented: View {
    let label: LocalizedStringKey
    var caption: LocalizedStringKey?
    /// (stored value, shown label): the value is what is written to settings.tsv and never changes; the label is a key.
    let options: [(String, LocalizedStringKey)]
    private let read: () -> (String, Bool)
    private let write: (String) -> Void
    /// run after a choice was written (a row that implies another one clears it; the card reads its captions again)
    private let after: (() -> Void)?
    /// the effective value is not a row nor a profile's but something else turned it on: says so instead of showing a value that is not true
    private let implied: (() -> Bool)?
    private let binding: Binding<String>?
    @State private var value = ""
    @State private var isImplied = false
    /// the shown value comes from the game's profile, not from a row the player set
    @State private var fromProfile = false
    @Environment(\.gameAccent) private var gameAccent
    @Environment(\.gameOnAccent) private var gameOnAccent

    init(label: LocalizedStringKey, caption: LocalizedStringKey? = nil, options: [(String, LocalizedStringKey)], id: String, key: String, fallback: String,
         implied: (() -> Bool)? = nil, after: (() -> Void)? = nil) {
        self.label = label
        self.caption = caption
        self.options = options
        self.implied = implied
        self.after = after
        self.binding = nil
        // `""` matches no option: nothing is highlighted when the value is implied by something else
        self.read = {
            if let e = GameSettingsFile.effective(id, key) { return (e.value, e.fromProfile) }
            return (implied?() == true ? "" : fallback, false)
        }
        self.write = { GameSettingsFile.set(id, key, $0) }
    }

    init(label: LocalizedStringKey, caption: LocalizedStringKey? = nil, options: [(String, LocalizedStringKey)], selection: Binding<String>) {
        self.label = label
        self.caption = caption
        self.options = options
        self.implied = nil
        self.after = nil
        self.binding = selection
        self.read = { (selection.wrappedValue, false) }
        self.write = { selection.wrappedValue = $0 }
    }

    var body: some View {
        let active = binding?.wrappedValue ?? value
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(label).font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                if let caption {
                    InfoHintButton(title: label, message: caption)
                }
                if fromProfile {
                    Text("profil").font(Theme.body(10, .semibold)).foregroundStyle(gameAccent)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Capsule().fill(gameAccent.opacity(0.14)))
                }
                if isImplied {
                    Text("via 2×").font(Theme.body(10, .semibold)).foregroundStyle(gameAccent)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Capsule().fill(gameAccent.opacity(0.14)))
                }
            }
            HStack(spacing: 0) {
                ForEach(options, id: \.0) { opt in
                    Button {
                        value = opt.0
                        fromProfile = false
                        isImplied = false
                        write(opt.0)
                        after?()
                    } label: {
                        Text(opt.1).font(Theme.body(12, .semibold))
                            .lineLimit(1).minimumScaleFactor(0.7)
                            .foregroundStyle(active == opt.0 ? gameOnAccent : Color.white.opacity(0.75))
                            .padding(.horizontal, 2)
                            .frame(maxWidth: .infinity).frame(height: 36)
                            .background(active == opt.0 ? gameAccent : Color.clear)
                    }
                    .buttonStyle(.plain)
                }
            }
            .background(Theme.ground)
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .onAppear { (value, fromProfile) = read(); isImplied = value.isEmpty && implied?() == true }
    }
}

/// « Langue du jeu »: the languages the game lists (its launcher.json `DM_LANG` row), written as settings.tsv's `DM_LANG` (the core passes it to the engine:
/// `apply_game_settings`).  With nothing to choose (no launcher.json before the first build, or a one-language game) the row still shows and says why.
struct GameLanguagePicker: View {
    let id: String
    @State private var row: GameLanguageLogic.Row?
    @State private var availability: GameLanguageLogic.Availability = .notBuilt
    @State private var chosen: String?
    @Environment(\.gameAccent) private var gameAccent

    private var locale: Locale { Locale(identifier: Bundle.main.preferredLocalizations.first ?? "en") }

    var body: some View {
        Group {
            if let row {
                let current = GameLanguageLogic.effective(row: row, chosen: chosen)
                let suggested = GameLanguageLogic.suggestion(row: row, preferred: Bundle.main.preferredLocalizations + Locale.preferredLanguages)
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Text("Langue du jeu").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                        InfoHintButton(title: "Langue du jeu",
                                       message: "La langue de la console que le jeu voit au lancement : menus, textes et, dans la plupart des jeux, voix et sous-titres. Certains jeux ont en plus leurs propres options de voix ou de sous-titres dans leur menu.")
                    }
                    Menu {
                        Button { pick(nil) } label: {
                            let def = String(localized: "Par défaut (\(GameLanguageLogic.name(row.defaultCode, row: row, in: locale)))")
                            if chosen == nil { Label(def, systemImage: "checkmark") } else { Text(verbatim: def) }
                        }
                        Divider()
                        ForEach(row.codes, id: \.self) { code in
                            Button { pick(code) } label: {
                                let n = GameLanguageLogic.name(code, row: row, in: locale)
                                if chosen == code { Label(n, systemImage: "checkmark") } else { Text(verbatim: n) }
                            }
                        }
                    } label: {
                        HStack {
                            Text(verbatim: GameLanguageLogic.name(current, row: row, in: locale))
                                .font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                            Spacer(minLength: 8)
                            Image(systemName: "chevron.up.chevron.down").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.dim)
                        }
                        .padding(.horizontal, 12).frame(height: 36)
                        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.ground))
                    }
                    .accessibilityIdentifier("game-language")
                    if chosen == nil, let suggested, suggested != current {
                        Button { pick(suggested) } label: {
                            Text("Passer en \(GameLanguageLogic.name(suggested, row: row, in: locale))")
                                .font(Theme.body(12, .semibold)).foregroundStyle(gameAccent)
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("game-language-suggested")
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Langue du jeu").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                    Group {
                        if availability == .single {
                            Text("Ce jeu n'existe qu'en une seule langue : il n'y a rien à choisir.")
                        } else {
                            Text("Le choix apparaît après la construction du jeu : la liste des langues est lue dans ses fichiers.")
                        }
                    }
                    .font(Theme.body(12)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
                }
                .accessibilityIdentifier("game-language-unavailable")
            }
        }
        .onAppear {
            availability = GameSettingsFile.languageAvailability(id)
            if case .choice(let r) = availability { row = r } else { row = nil }
            chosen = GameSettingsFile.value(id, GameLanguageLogic.key).flatMap { c in row?.codes.contains(c) == true ? c : nil }
        }
    }

    private func pick(_ code: String?) {
        if let code, GameLanguageLogic.valid(code) {
            GameSettingsFile.set(id, GameLanguageLogic.key, code)
        } else {
            GameSettingsFile.remove(id, keys: [GameLanguageLogic.key])
        }
        chosen = code
    }
}

/// « Pairs LAN » (`DM_LAN_PEERS`): optional comma-separated IPv4 addresses of other players on the same network.
struct UserNicknameField: View {
    let id: String
    let slot: Int
    @State private var text = ""
    @State private var invalid = false
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text("Nom du profil").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                InfoHintButton(
                    title: "Nom du profil",
                    message: "Nom enregistré dans save.users pour ce profil (32 octets UTF-8 max). Laisse vide pour le nom par défaut."
                )
            }
            HStack(spacing: 8) {
                TextField(AccountUsersLogic.defaultNickname(for: slot), text: $text)
                    .font(Theme.body(13)).foregroundStyle(Theme.text)
                    .autocorrectionDisabled()
                    .submitLabel(.done)
                    .focused($focused)
                    .onSubmit { commit() }
                    .onChange(of: focused) { _, isFocused in if !isFocused { commit() } }
                    .accessibilityIdentifier("game-user-nickname")
                if !text.isEmpty {
                    Button {
                        text = ""
                        invalid = false
                        _ = AccountUsersLogic.setNickname(nil, for: slot, in: Engine.gameDir(id))
                    } label: {
                        Image(systemName: "xmark.circle.fill").font(.system(size: 14)).foregroundStyle(Theme.dim)
                            .frame(width: 28, height: 28).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Text("Effacer le nom du profil"))
                    .accessibilityIdentifier("game-user-nickname-clear")
                }
            }
            .padding(.horizontal, 12).frame(height: 36)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.ground)
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(invalid ? Theme.warn : Theme.line))
            )
            if invalid {
                Text("Nom invalide (32 octets UTF-8 max, sans espace au début ou à la fin).")
                    .font(Theme.body(11)).foregroundStyle(Theme.warn)
            }
        }
        .onAppear { reload() }
        .onChange(of: slot) { _, _ in reload() }
    }

    private func reload() {
        let reg = AccountUsersLogic.readRegistry(gameDir: Engine.gameDir(id)) ?? .defaultSingle
        text = reg.nicknames[slot] ?? ""
        invalid = false
    }

    private func commit() {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            invalid = false
            text = ""
            _ = AccountUsersLogic.setNickname(nil, for: slot, in: Engine.gameDir(id))
            return
        }
        guard AccountUsersLogic.isValidNickname(trimmed) else {
            invalid = true
            return
        }
        invalid = false
        text = trimmed
        _ = AccountUsersLogic.setNickname(trimmed, for: slot, in: Engine.gameDir(id))
    }
}

struct LanPeersField: View {
    let id: String
    @State private var text = ""
    @State private var invalid = false
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text("Pairs LAN").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                InfoHintButton(
                    title: "Pairs LAN",
                    message: "Adresses IPv4 d'autres joueurs sur le même réseau (séparées par des virgules), si la découverte automatique ne suffit pas."
                )
            }
            HStack(spacing: 8) {
                TextField("192.168.1.10, 192.168.1.11", text: $text)
                    .font(Theme.body(13)).foregroundStyle(Theme.text)
                    .keyboardType(.numbersAndPunctuation)
                    .autocorrectionDisabled().textInputAutocapitalization(.never)
                    .submitLabel(.done)
                    .focused($focused)
                    .onSubmit { commit() }
                    .onChange(of: focused) { _, isFocused in if !isFocused { commit() } }
                    .accessibilityIdentifier("game-lan-peers")
                if !text.isEmpty {
                    Button {
                        text = ""
                        invalid = false
                        GameSettingsFile.remove(id, keys: [LanPeersLogic.key])
                    } label: {
                        Image(systemName: "xmark.circle.fill").font(.system(size: 14)).foregroundStyle(Theme.dim)
                            .frame(width: 28, height: 28).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Text("Effacer la liste des adresses"))
                    .accessibilityIdentifier("game-lan-peers-clear")
                }
            }
            .padding(.horizontal, 12).frame(height: 36)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.ground)
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(invalid ? Theme.warn : Theme.line))
            )
            if invalid {
                Text("Adresse IPv4 invalide (ex. 192.168.1.10, 192.168.1.11).")
                    .font(Theme.body(11)).foregroundStyle(Theme.warn)
            }
        }
        .onAppear {
            text = GameSettingsFile.value(id, LanPeersLogic.key) ?? ""
            invalid = false
        }
    }

    private func commit() {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            text = ""
            invalid = false
            GameSettingsFile.remove(id, keys: [LanPeersLogic.key])
        } else if let normalized = LanPeersLogic.normalize(trimmed) {
            text = normalized
            invalid = false
            GameSettingsFile.set(id, LanPeersLogic.key, normalized)
        } else {
            invalid = true
        }
    }
}

/// « Profil rapide »: core built-in presets plus player-saved custom profiles.
struct ProfilePicker: View {
    let id: String
    /// bumped after a choice: the rows of the card read their effective value again
    @Binding var refresh: Int
    @State private var value = ""
    @State private var customProfiles: [CustomProfile] = []
    /// What the game supports, read from its shader lists off the main thread (megabytes): never while the view is drawn.
    @State private var support: (id: String, unreal: Bool, gfx: GameGfxFeatures)?
    @State private var creatingProfile = false
    @State private var newProfileName = ""
    @State private var renamingProfile: CustomProfile?
    @State private var renameText = ""
    @Environment(\.gameAccent) private var gameAccent

    fileprivate struct Profile { let key: String; let title: LocalizedStringKey; let line: LocalizedStringKey }
    private static let coreProfiles: [Profile] = [
        .init(key: "standard", title: "Standard", line: "Les réglages du jeu tels quels"),
        .init(key: "memory", title: "Mémoire", line: "30 images/s, 3D à moitié taille, préparation des shaders douce"),
        .init(key: "performance_8gb", title: "Éco 8 Go", line: "30 images/s, 3D réduite, MetalFX équilibré, préparation des shaders douce"),
        .init(key: "quality_40", title: "Fluide 40", line: "40 images/s, MetalFX qualité"),
    ]
    fileprivate static let experimentalProfiles: [Profile] = [
        .init(key: "turbo_fps", title: "Turbo ×2", line: "FrameGen 2×, MetalFX 50 % (expérimental, gain non mesuré)"),
        .init(key: "coolboost", title: "CoolBoost Éco", line: "Sans FrameGen, 3D à moitié taille, attente réduite, anti-chauffe (expérimental)"),
    ]

    private var profiles: [Profile] { Self.coreProfiles.filter { GameSettingsFile.accepts(key: "DM_PRESET", value: $0.key) } }

    private var activeCustomID: String? {
        guard !customProfiles.isEmpty, let support, support.id == id else { return nil }
        let base = GameSettingsFile.preset(id)
        let eff = GameSettingsFile.allEffectiveRows(id)
        let s40 = GameSettingsFile.supports40(id)
        let s2 = GameSettingsFile.supportsSwitch2(id)
        let sdyn = GameSettingsFile.supportsDynamicResolution(id)
        return customProfiles.first {
            CustomProfilesStore.matches(
                profile: $0,
                basePreset: base,
                effectiveRows: eff,
                supports40: s40,
                supportsSwitch2: s2,
                supportsUnreal: support.unreal,
                supportsDynRes: sdyn,
                gfxFeatures: support.gfx,
                supportsSupersample: GameSettingsFile.supportsSupersample(id),
                supports120: GameSettingsFile.supports120(id),
                accepted: GameSettingsFile.accepted,
                accepts: GameSettingsFile.accepts(key:value:)
            )
        }?.id
    }

    var body: some View {
        let cols = [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)]
        let matchedCustom = activeCustomID
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Profil rapide").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                if matchedCustom == nil && (value == "turbo_fps" || value == "coolboost") {
                    Text("expérimental actif").font(Theme.body(10, .semibold)).foregroundStyle(Theme.warn)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Capsule().fill(Theme.warn.opacity(0.16)))
                }
            }
            LazyVGrid(columns: cols, spacing: 8) {
                ForEach(profiles, id: \.key) { p in
                    let on = matchedCustom == nil && value == p.key
                    Button {
                        applyBuiltIn(p.key)
                    } label: {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(p.title).font(Theme.body(14, .semibold)).foregroundStyle(on ? gameAccent : Theme.text)
                            Text(p.key == "quality_40" && GameSettingsFile.fps40IsGeneric(id) ? "MetalFX qualité ; 40 images/s pour les seuls jeux qui le gèrent" : p.line)
                                .font(Theme.body(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                        }
                        .frame(maxWidth: .infinity, minHeight: 52, alignment: .leading)
                        .padding(.horizontal, 12).padding(.vertical, 8)
                        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(on ? gameAccent.opacity(0.14) : Theme.ground))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(on ? gameAccent.opacity(0.7) : Theme.line))
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("profile-\(p.key)")
                }
            }

            HStack {
                Text("Profils personnalisés").font(Theme.body(13, .medium)).foregroundStyle(Theme.muted)
                Spacer()
                Button {
                    newProfileName = ""
                    creatingProfile = true
                } label: {
                    Label("Enregistrer", systemImage: "plus.circle.fill")
                        .font(Theme.body(12, .semibold)).foregroundStyle(gameAccent)
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("profile-custom-add")
            }
            .padding(.top, 2)

            if customProfiles.isEmpty {
                Text("Enregistre les réglages actuels de ce jeu pour les réappliquer en un tap sur n'importe quel jeu.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            } else {
                LazyVGrid(columns: cols, spacing: 8) {
                    ForEach(customProfiles) { cp in
                        customCard(cp, on: matchedCustom == cp.id)
                    }
                }
            }

            Text("Plusieurs réglages d'un coup, au prochain lancement ; chacun reste modifiable ci-dessous.")
                .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
        }
        .onAppear { reloadState() }
        .onChange(of: refresh) { _, _ in reloadState() }
        .task(id: "\(id)|\(customProfiles.isEmpty)") {
            guard !customProfiles.isEmpty, support?.id != id else { return }
            let (game, docs, bundle) = (id, Engine.documents, Bundle.main.bundleURL)
            let read = await Task.detached(priority: .userInitiated) {
                (UnrealGameDetector.isUnreal(titleID: game, documentsDir: docs, bundleDir: bundle),
                 GameGfxFeatureDetector.detect(titleID: game, documentsDir: docs, bundleDir: bundle))
            }.value
            if !Task.isCancelled { support = (game, read.0, read.1) }
        }
        .alert("Nouveau profil personnalisé", isPresented: $creatingProfile) {
            TextField("Nom du profil (ex. Zelda 33 %)", text: $newProfileName)
            Button("Enregistrer") {
                let explicit = GameSettingsFile.allExplicitRows(id)
                let rowsToSave = explicit.isEmpty ? GameSettingsFile.allEffectiveRows(id) : explicit
                let base = GameSettingsFile.preset(id)
                if CustomProfilesStore.create(name: newProfileName, basePreset: base, rows: rowsToSave, in: GameSettingsFile.customProfilesURL) != nil {
                    customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
                }
            }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text("Sauvegarde la configuration actuelle de ce jeu dans un profil réutilisable.")
        }
        .alert("Renommer le profil", isPresented: Binding(get: { renamingProfile != nil }, set: { if !$0 { renamingProfile = nil } })) {
            TextField("Nom du profil", text: $renameText)
            Button("Renommer") {
                if let target = renamingProfile {
                    _ = CustomProfilesStore.rename(id: target.id, to: renameText, in: GameSettingsFile.customProfilesURL)
                    customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
                }
                renamingProfile = nil
            }
            Button("Annuler", role: .cancel) { renamingProfile = nil }
        }
    }

    private func customCard(_ cp: CustomProfile, on: Bool) -> some View {
        let chips = CustomProfilesStore.summaryChips(for: cp)
        return VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                Text(verbatim: cp.name).font(Theme.body(13, .semibold)).foregroundStyle(on ? gameAccent : Theme.text).lineLimit(1)
                Spacer(minLength: 2)
                Menu {
                    Button {
                        renameText = cp.name
                        renamingProfile = cp
                    } label: { Label("Renommer", systemImage: "pencil") }
                    Button(role: .destructive) {
                        _ = CustomProfilesStore.delete(id: cp.id, in: GameSettingsFile.customProfilesURL)
                        customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
                    } label: { Label("Supprimer", systemImage: "trash") }
                } label: {
                    Image(systemName: "ellipsis.circle").font(.system(size: 13)).foregroundStyle(Theme.muted)
                }
            }
            Text(verbatim: chips.isEmpty ? cp.basePreset : chips.joined(separator: " · "))
                .font(Theme.body(10)).foregroundStyle(Theme.muted).lineLimit(2)
        }
        .frame(maxWidth: .infinity, minHeight: 52, alignment: .leading)
        .padding(.horizontal, 10).padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(on ? gameAccent.opacity(0.14) : Theme.ground))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(on ? gameAccent.opacity(0.7) : Theme.line))
        .contentShape(Rectangle())
        .onTapGesture {
            _ = GameSettingsFile.applyCustomProfile(cp, to: id)
            value = cp.basePreset
            refresh += 1
        }
    }

    private func applyBuiltIn(_ key: String) {
        _ = GameSettingsFile.applyBuiltInPreset(key, to: id)
        value = key
        refresh += 1
    }

    private func reloadState() {
        value = GameSettingsFile.value(id, "DM_PRESET") ?? GameSettingsFile.defaultPreset(for: id)
        customProfiles = CustomProfilesStore.load(from: GameSettingsFile.customProfilesURL)
    }
}

@MainActor
private final class GameSettingsViewModel: ObservableObject {
    @Published var supportsUnreal = false
    @Published var gfxFeatures = GameGfxFeatures(
        hasRuntimeFile: false,
        shadows: true, trilinear: true, aniso: true,
        tess: false, geo: false, bloom: false, cubemap: false
    )
    private var loadedID: String?

    func loadIfNeeded(id: String) {
        guard loadedID != id else { return }
        loadedID = id
        let docs = Engine.documents
        let bundle = Bundle.main.bundleURL
        Task.detached(priority: .userInitiated) {
            let ue = UnrealGameDetector.isUnreal(titleID: id, documentsDir: docs, bundleDir: bundle)
            let gfx = GameGfxFeatureDetector.detect(titleID: id, documentsDir: docs, bundleDir: bundle)
            await MainActor.run {
                self.supportsUnreal = ue
                self.gfxFeatures = gfx
            }
        }
    }
}

/// « Réglages de ce jeu »: Essentiel, then Avancé (grouped & merged), then Expérimental (collapsed), then advice.
struct GameSettingsCard: View {
    let id: String
    @StateObject private var vm = GameSettingsViewModel()
    @State private var advancedOpen = false
    @State private var controlsOpen = false
    @State private var experimentalOpen = false
    @State private var pickingGlslcPlay = false
    @State private var glslcNote = ""
    @State private var pickingVkCapture = false
    @State private var vkCaptureNote = ""
    @State private var pickingPsoBundle = false
    @State private var psoBundleNote = ""
    @State private var prewarmShareNote = ""
    @State private var prewarmUploading = false
    /// what is typed in the search field: the rows of every section that match, in one list
    @State private var query = ""
    @State private var matchCount = 0
    /// bumped when something wrote rows behind the segments' back (the advice, the diagnostic): they read their value again
    @Binding var refresh: Int
    @State private var advice: (QualityAdvisor.Advice)?
    @State private var feedback: (text: String, ok: Bool)?
    /// bumped when the engine's report arrives: the « Pendant une partie » captions read it (no `.id` reset of the rows)
    @State private var capsProbe = 0
    /// the game's measured sessions (`SessionHistory`): the comparison card and the battery line
    @State private var history: [SessionSummary] = []
    @State private var answered: SessionHistory.Answer?
    @Environment(\.gameAccent) private var gameAccent

    private func row(_ label: LocalizedStringKey, caption: LocalizedStringKey? = nil, key: String, fallback: String,
                     implied: (() -> Bool)? = nil, after: (() -> Void)? = nil, _ options: [(String, LocalizedStringKey)]) -> AnyView {
        let usable = options.filter { GameSettingsFile.accepts(key: key, value: $0.0) }
        guard usable.count >= 2 else { return AnyView(EmptyView()) }
        let onDone = after ?? { refresh += 1 }
        return AnyView(found(label, caption, options: usable, key: key) {
            Segmented(label: label, caption: caption, options: usable, id: id, key: key, fallback: fallback, implied: implied, after: onDone)
        })
    }

    private var searching: Bool { !SettingsSearchLogic.words(query).isEmpty }

    /// A setting of the card: always there without a search, else only when its title, its explanation, its choices or its key match.
    @ViewBuilder private func found<V: View>(_ label: LocalizedStringKey, _ caption: LocalizedStringKey? = nil,
                                             options: [(String, LocalizedStringKey)] = [], key: String = "", @ViewBuilder _ content: () -> V) -> some View {
        if !searching {
            content()
        } else if SettingsSearchLogic.matches(query, texts: label.searchTexts + (caption?.searchTexts ?? []) + [key]
            // « Oui », « Non » and « Auto » are on nearly every row: they would find everything
            + options.filter { !["0", "1", "on", "off", "auto"].contains($0.0) }.flatMap { $0.1.searchTexts }) {
            content().preference(key: SettingsMatchCount.self, value: 1)
        }
    }

    /// A « Segmented » bound to several rows at once, searchable like the others.
    private func boundRow(_ label: LocalizedStringKey, caption: LocalizedStringKey, options: [(String, LocalizedStringKey)], selection: Binding<String>) -> some View {
        found(label, caption, options: options) { Segmented(label: label, caption: caption, options: options, selection: selection) }
    }

    /// A row on one of the engine's own switches: shown only when the game's launcher.json offers it on this device (the engine keeps the row for the
    /// games that read it: `vi-res`, `fixups:…`, `platform:ios`), with only the values it lists. Before the first build there is no row. The setting
    /// is in settings.tsv, so an exported game takes it along (its launcher.json too).
    private func engineRow(_ label: LocalizedStringKey, caption: LocalizedStringKey? = nil, env: String, rows: [String: LauncherRow],
                           fallback: String? = nil, _ options: [(String, LocalizedStringKey)]) -> AnyView {
        let listed = Set(LauncherRowLogic.usable(options.map(\.0), row: rows[env]))
        let usable = options.filter { listed.contains($0.0) }
        return row(label, caption: caption, key: env, fallback: fallback ?? rows[env]?.defaultValue ?? usable.first?.0 ?? "", usable)
    }

    /// « Commandes » : the game's rumble, the touch controls' feedback and menu button, the controllers joining, the letters and the Switch 2 back buttons.
    @ViewBuilder private func controlsRows(_ lr: [String: LauncherRow]) -> some View {
        // CoolBoost « Max Éco » turns the touch feedback off and raises the rumble cutoff unless a row says otherwise: the rows show that
        let coolMax = GameSettingsFile.effective(id, "coolboost")?.value == "max"
        let rumble = lr["DM_RUMBLE"]
        let rumbleOn = rumble != nil && (GameSettingsFile.effective(id, "DM_RUMBLE")?.value ?? rumble?.defaultValue) != rumble?.values.last
        if lr.isEmpty, !searching {
            Text("Les autres réglages de commandes apparaissent une fois le jeu construit : seuls ceux que le jeu et cet appareil gèrent sont proposés.")
                .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
        }
        engineRow("Vibrations du jeu", caption: "Les vibrations que le jeu envoie, sur une manette connectée ou sur le téléphone. « Vibrations (Haptics) » ne règle que le téléphone.",
                  env: "DM_RUMBLE", rows: lr, [("1", "Activées"), ("0", "Coupées")])
        if rumbleOn {
            engineRow("Force des vibrations", caption: "×1 : la force voulue par le jeu.",
                      env: "DM_RUMBLE_GAIN", rows: lr, [("0.5", "×0,5"), ("1.0", "×1"), ("1.5", "×1,5"), ("2.0", "×2"), ("3.0", "×3")])
            engineRow("Seuil des vibrations", caption: "Ignore les vibrations plus faibles que ce niveau, utile si une manette bourdonne sans arrêt (Mario Kart 8 Deluxe : 0,45). Sans effet sur le téléphone.",
                      env: "DM_RUMBLE_MIN", rows: lr, fallback: coolMax ? "0.35" : nil,
                      [("0", "Aucun"), ("0.2", "0,2"), ("0.35", "0,35"), ("0.45", "0,45"), ("0.6", "0,6")])
        }
        engineRow("Retour tactile", caption: "Un léger tap quand tu appuies sur un bouton à l'écran.",
                  env: "DM_TOUCH_HAPTICS", rows: lr, fallback: coolMax ? "0" : nil, [("1", "Activé"), ("0", "Coupé")])
        engineRow("Appuyer pour rejoindre", caption: "Avec plusieurs manettes : une manette devient un joueur quand tu appuies sur un de ses boutons. « Non » : chaque manette reçoit un numéro de joueur dès sa connexion.",
                  env: "DM_PAD_PRESS_TO_JOIN", rows: lr, [("0", "Non"), ("1", "Oui")])
        engineRow("Boutons par lettre", caption: "Manette non Nintendo : ses boutons font ce que dit leur lettre (le A d'une manette Xbox fait A). « Non » : ils gardent leur place (le bouton du bas fait B).",
                  env: "DM_PAD_LETTERS", rows: lr, [("0", "Non"), ("1", "Oui")])
        // the back buttons need an engine that knows GL/GR: the same build offers « Buttons by letter »
        if lr["DM_PAD_LETTERS"] != nil {
            row("Boutons arrière GL / GR", caption: "Manettes Switch 2 : ce que font les deux boutons à l'arrière.",
                key: "pad_back", fallback: "auto",
                [("auto", "Aucun"), ("zlzr", "ZL / ZR"), ("lr", "L / R"), ("l3r3", "L3 / R3")])
        }
        row("Manettes Switch 2", caption: "Active les Joy-Con 2 et la Pro Controller 2 en Bluetooth (DM_SW2). Maintiens Sync pendant le jeu pour jumeler.",
            key: "sw2_controllers", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Mouvement Switch 2", caption: "Transmet le gyroscope des manettes Switch 2 (DM_SW2_MOTION).",
            key: "sw2_motion", fallback: "1", [("1", "Oui"), ("0", "Non")])
        row("Côté mouvement Joy-Con 2", caption: "Joy-Con 2 utilisé pour le capteur de mouvement d'une paire (DM_SW2_MOTION_SIDE).",
            key: "sw2_motion_side", fallback: "R", [("R", "Droit"), ("L", "Gauche")])
        row("Fusionner les manettes en J1", caption: "Toutes les manettes contrôlent le joueur 1 (DM_PAD_MERGE).",
            key: "pad_merge", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Mouvement au stick droit", caption: "Utilise le stick droit du joueur 1 pour piloter le gyroscope virtuel (DM_STICK_MOTION).",
            key: "stick_motion", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Sensibilité secousse", caption: "Seuil d'accélération pour secouer le capteur 6 axes en secouant le téléphone (DM_SHAKE_G).",
            key: "shake_g", fallback: "1.5", [("1.0", "1,0 G"), ("1.5", "1,5 G"), ("2.5", "2,5 G")])
        row("Disposition tactile", caption: "Au lancement de ce jeu. « Manette » : les boutons à l'écran. « Tactile » : pas de boutons, tu touches l'image du jeu (mode portable seulement). « Auto » : ce qui est prévu pour ce jeu. Le menu en jeu la change aussi, pour ce jeu seulement.",
            key: "pad_layout_preset", fallback: "auto", [("auto", "Auto"), ("2d", "Manette"), ("tap", "Tactile")])
        let motionOn = GameSettingsFile.effective(id, "motion")?.value != "0"
        row("Capteurs de mouvement", caption: "Active le gyroscope et l'accéléromètre de la manette et du téléphone (DM_MOTION).",
            key: "motion", fallback: "1", after: { refresh += 1 }, [("1", "Activé"), ("0", "Coupé")])
        if searching || motionOn {
            row("Gyroscope du téléphone", caption: "Auto : utilise le gyroscope du téléphone quand aucune manette n'envoie de données de mouvement. Toujours : force le téléphone. Coupé : manette uniquement (DM_PHONE_MOTION).",
                key: "phone_motion", fallback: "auto", [("auto", "Auto"), ("1", "Toujours"), ("0", "Coupé")])
        }
        row("Zone morte stick gauche", caption: "Remplace la zone morte du stick gauche sur manette physique (DM_STICK_DEADZONE_L).",
            key: "stick_deadzone_l", fallback: "default",
            [("default", "Auto"), ("0", "0 %"), ("5", "5 %"), ("10", "10 %"), ("15", "15 %"), ("20", "20 %"), ("25", "25 %"), ("30", "30 %"), ("40", "40 %"), ("50", "50 %")])
        row("Zone morte stick droit", caption: "Remplace la zone morte du stick droit sur manette physique (DM_STICK_DEADZONE_R).",
            key: "stick_deadzone_r", fallback: "default",
            [("default", "Auto"), ("0", "0 %"), ("5", "5 %"), ("10", "10 %"), ("15", "15 %"), ("20", "20 %"), ("25", "25 %"), ("30", "30 %"), ("40", "40 %"), ("50", "50 %")])
        // « Bouton menu en jeu » (DM_MENU_BUTTON) is gone: the engine's gear is always off, the app's own ⚙︎ opens these settings (PlayerView)
    }

    /// « HDR »'s choices: « Du jeu » only for a game that renders HDR itself (its launcher.json lists `2`).
    private var hdrOptions: [(String, LocalizedStringKey)] {
        var out: [(String, LocalizedStringKey)] = [(GameHDRLogic.off, "Non"), (GameHDRLogic.toneMap, "Auto")]
        if GameSettingsFile.hdrModes(id).contains(GameHDRLogic.game) { out.append((GameHDRLogic.game, "Du jeu")) }
        return out
    }

    /// The line under the MetalFX row: what the mode does and the render scale it ends up with (the effective one: a custom size row or a profile wins over the mode's).
    private func upscalerCaption() -> LocalizedStringKey {
        let mode = GameSettingsFile.effective(id, "upscaler")?.value
        let scale = GameSettingsFile.effectiveRenderScale(id)
        func pct(_ d: Double) -> Int { Int((d * 100).rounded()) }
        var lines: [String] = []
        if GameSettingsFile.metalFXImpliedByFramegen(id) {
            lines.append(String(localized: "MetalFX est actif parce que la frame generation 2× l'allume ; choisis un mode pour fixer la taille de la 3D."))
        } else if mode == "metalfx_auto" {
            lines.append(String(localized: "Auto : la résolution suit la charge, dans les bornes du jeu. Seuls Ocarina of Time et NieR:Automata savent le faire ; ailleurs, MetalFX agrandit sans changer la taille de la 3D."))
        } else if mode == "metalfx_game" {
            lines.append(String(localized: "« Du jeu » remplace l'upscaler interne du jeu par MetalFX en une seule passe et coupe la seconde passe de présentation (~3 ms GPU gagnés)."))
        } else {
            lines.append(String(localized: "Dessine en plus petit puis agrandit : plus fluide, un peu moins net."))
        }
        if mode == "metalfx_auto", scale == nil {
            // no fixed size: nothing to print
        } else if let scale, mode != nil, mode != "off" {
            let size = pct(scale)
            lines.append(String(localized: "3D rendue à \(size) % de la taille du jeu, pour les jeux qui acceptent une taille de rendu."))
        }
        return LocalizedStringKey(lines.joined(separator: "\n"))
    }

    /// A MetalFX mode with a fixed scale (`qualité`, `équilibré`, `perf.`) drops any prior custom `render_scale`;
    /// `metalfx_game`, `metalfx_auto`, and `off` keep the user's custom 3D render scale.
    private func modeChosen() {
        if let chosen = GameSettingsFile.value(id, "upscaler"),
           GameSettingsFile.modeScale[chosen] != nil {
            GameSettingsFile.remove(id, keys: ["render_scale"])
        }
        refresh += 1
    }

    /// « Format large »: the listed formats and, on an iPad, the screen's own, unless the game follows the screen by itself (« Forme de l'image »).
    private var widescreenOptions: [(String, LocalizedStringKey)] {
        var out: [(String, LocalizedStringKey)] = [("off", "Non")]
        if GameSettingsFile.launcherRows(id)[ScreenShapeLogic.key] == nil,
           let ratio = ScreenShapeLogic.widescreenValue(screen: UIScreen.main.nativeBounds.size) {
            out.append((ratio, "Écran"))
        }
        out += [("16:10", "16:10"), ("19.5:9", "19.5:9"), ("21:9", "21:9")]
        return out
    }

    /// The game still draws in a 16:9 image: its proportions are right once that image is stretched to the screen; without the wider format the stretch goes.
    private func widescreenChosen() {
        if let v = GameSettingsFile.value(id, "widescreen_aspect"), v != "off" {
            GameSettingsFile.set(id, "picture", "stretch")
        } else if GameSettingsFile.value(id, "picture") == "stretch" {
            GameSettingsFile.remove(id, keys: ["picture"])
        }
        refresh += 1
    }

    /// The rows shown first, without opening anything.
    @ViewBuilder private func essentialRows(_ lr: [String: LauncherRow]) -> some View {
        found("Langue du jeu", key: GameLanguageLogic.key) { GameLanguagePicker(id: id) }
        // « Lancer au démarrage de l'app » (AutoLaunch): one game at most, this row turns it off for the game that had it
        boundRow("Lancer au démarrage de l'app",
                 caption: "Ce jeu démarre tout seul quand tu ouvres l'app. Un seul jeu à la fois : l'activer ici le désactive pour l'autre jeu.",
                 options: [("0", "Non"), ("1", "Oui")],
                 selection: Binding(get: { AutoLaunch.isOn(id) ? "1" : "0" },
                                    set: { AutoLaunch.set(id, on: $0 == "1"); refresh += 1 }))
            .accessibilityIdentifier("game-settings-auto-launch")
        row("Mode Auto", caption: "Mesure le GPU pendant la première minute de jeu puis choisit la cadence (60, 40 ou 30) ; baisse la taille de la 3D avant la surchauffe et la remonte au frais (jeux qui acceptent une taille de rendu). S'applique au lancement suivant.",
            key: "auto_tune", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Images par seconde", caption: fpsCaption, key: "fps", fallback: "auto",
            [("auto", "Du jeu"), ("30", "30")] + (GameSettingsFile.supports40(id) ? [("40", "40")] : []) + [("60", "60")]
                + (GameSettingsFile.supports120(id) ? [("120", "120")] : []))
        // DM_VARIABLE_STEP needs DM_FPS_TARGET=60 (the catalogue's `needs`): the row is there only at 60
        if LauncherRowLogic.fpsTarget(fps: GameSettingsFile.effective(id, "fps")?.value, rows: lr) == "60" {
            engineRow("Cadence variable", caption: "Le jeu avance selon le temps pris par chaque image : une scène lourde tourne entre 30 et 60 images/s au lieu de ralentir.",
                      env: "DM_VARIABLE_STEP", rows: lr, [("0", "Non"), ("1", "Oui")])
        }
        row("Upscaling MetalFX", caption: upscalerCaption(), key: "upscaler", fallback: "off",
            implied: { GameSettingsFile.metalFXImpliedByFramegen(id) }, after: modeChosen,
            [("off", "Aucun"), ("metalfx_quality", "Qualité"), ("metalfx_balanced", "Équil."), ("metalfx_performance", "Perf."), ("metalfx_game", "Du jeu")]
                + (GameSettingsFile.supportsDynamicResolution(id) ? [("metalfx_auto", "Auto")] : []))
        row("Mode de la console", caption: inGame(.consoleMode), key: "mode", fallback: "auto", [("auto", "Auto"), ("handheld", "Portable"), ("docked", "Dock")])
        // DM_DISPLAY_RES needs DM_OPMODE=1: the TV resolution counts only docked
        if LauncherRowLogic.docked(mode: GameSettingsFile.effective(id, "mode")?.value, rows: lr) {
            engineRow("Résolution TV", caption: "La résolution de télé que le jeu croit avoir en mode Dock. Plus haut : plus de pixels, plus lent et plus chaud.",
                      env: "DM_DISPLAY_RES", rows: lr, [("auto", "Auto"), ("720", "720p"), ("1080", "1080p"), ("1440", "1440p"), ("2160", "4K")])
        }
        if GameSettingsFile.screenSupportsHDR {
            row("HDR", caption: "Image plus lumineuse sur un écran HDR. Activé par défaut. « Auto » convertit l'image du jeu en HDR ; « Du jeu » utilise le HDR que le jeu dessine lui-même (seulement les jeux qui le gèrent). Consomme un peu plus de batterie. S'applique au prochain lancement.",
                key: GameHDRLogic.key, fallback: GameHDRLogic.defaultMode(modes: GameSettingsFile.hdrModes(id)),
                hdrOptions)
        }
        row("Cadrage de l'image", caption: "« Ajustée » : toute l'image, avec des bandes noires si l'écran n'a pas sa forme. « Remplie » : tout l'écran, les bords de l'image sont coupés. « Étirée » : toute l'image sur tout l'écran, un peu déformée. Se change aussi pendant la partie.",
            key: "picture", fallback: "fit", [("fit", "Ajustée"), ("fill", "Remplie"), ("stretch", "Étirée")])
        row("Orientation de l'écran", caption: "Verrouille l'orientation du jeu en paysage ou en portrait, ou suit l'appareil (DM_ROTATION).",
            key: "rotation", fallback: "auto", [("auto", "Auto"), ("landscape", "Paysage"), ("portrait", "Portrait")])
        engineRow("Forme de l'image", caption: "Le jeu dessine une image à la forme de l'écran au lieu du 16:9. Plus haute : plus de pixels, un peu plus de GPU et de chaleur. « Portrait plein » étend l'image en portrait jusqu'en haut de l'écran.",
                  env: "DM_SCREEN_ASPECT", rows: lr,
                  [("auto", "Écran"), ("portrait-full", "Portrait plein"), ("1.43", "1,43:1"), ("0", "16:9")])
        row("Afficher les images par seconde", key: "show_fps", fallback: "1", [("0", "Non"), ("1", "Oui")])
        row("Vibrations (Haptics)", caption: inGame(.rumble),
            key: "phone_haptics", fallback: "1",
            [("1", "Activées"), ("0", "Coupées")])
        row("Profil utilisateur", caption: "Emplacement de compte local (1 à 8) présélectionné au lancement du jeu. Chaque profil garde ses propres sauvegardes.",
            key: "user", fallback: "1", after: {
                let chosen = Int(GameSettingsFile.effective(id, "user")?.value ?? "1") ?? 1
                if chosen > 1, !AccountUsersLogic.registerSlot(chosen, in: Engine.gameDir(id)) {
                    GameSettingsFile.remove(id, keys: ["user"])
                }
                refresh += 1
            },
            [("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("6", "6"), ("7", "7"), ("8", "8")])
        let activeUserSlot = Int(GameSettingsFile.effective(id, "user")?.value ?? "1") ?? 1
        found("Nom du profil", "Nom enregistré dans save.users pour ce profil (32 octets UTF-8 max). Laisse vide pour le nom par défaut.", key: "user") {
            UserNicknameField(id: id, slot: activeUserSlot)
        }
        row("Multijoueur local", caption: "Joue avec d'autres appareils sur le même Wi-Fi (modes LAN et sans fil local du jeu). iOS demande l'accès au réseau local au lancement du jeu.",
            key: "lan_play", fallback: "0", after: { refresh += 1 },
            [("0", "Non"), ("1", "Oui")])
        if searching || GameSettingsFile.effective(id, "lan_play")?.value == "1" {
            found("Pairs LAN", "Adresses IPv4 d'autres joueurs sur le même réseau (séparées par des virgules), si la découverte automatique ne suffit pas.", key: LanPeersLogic.key) {
                LanPeersField(id: id)
            }
        }
    }

    /// The card without a search: the essential rows, then the collapsed sections.
    @ViewBuilder private func sections(_ lr: [String: LauncherRow]) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            ProfilePicker(id: id, refresh: $refresh)
            essentialRows(lr)
        }
        .padding(16)
        Hairline()
        Button { withAnimation(.easeInOut(duration: 0.2)) { controlsOpen.toggle() } } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Commandes").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                    Text("Vibrations, retour tactile, bouton menu, manettes").font(Theme.body(12)).foregroundStyle(Theme.muted)
                }
                Spacer(minLength: 8)
                Image(systemName: controlsOpen ? "chevron.up" : "chevron.down").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.dim)
            }
            .padding(.horizontal, 16).padding(.vertical, 13).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("game-settings-controls")
        if controlsOpen {
            Hairline()
            VStack(alignment: .leading, spacing: 16) { controlsRows(lr) }.padding(16)
        }
        Hairline()
        Button { withAnimation(.easeInOut(duration: 0.2)) { advancedOpen.toggle() } } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Avancé").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                    Text("Qualité 3D, shaders, mémoire et cadence").font(Theme.body(12)).foregroundStyle(Theme.muted)
                }
                Spacer(minLength: 8)
                Image(systemName: advancedOpen ? "chevron.up" : "chevron.down").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.dim)
            }
            .padding(.horizontal, 16).padding(.vertical, 13).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("game-settings-advanced")
        if advancedOpen {
            Hairline()
            VStack(alignment: .leading, spacing: 16) { advancedRows }.padding(16)
        }
        Hairline()
        Button { withAnimation(.easeInOut(duration: 0.2)) { experimentalOpen.toggle() } } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Expérimental").font(Theme.display(16, .medium)).foregroundStyle(Theme.warn)
                    Text(ExportedGame.isPlayer ? "Profils Turbo/CoolBoost, FrameGen, Metal 4" : "Profils Turbo/CoolBoost, FrameGen, Metal 4, format large").font(Theme.body(12)).foregroundStyle(Theme.muted)
                }
                Spacer(minLength: 8)
                Image(systemName: experimentalOpen ? "chevron.up" : "chevron.down").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.dim)
            }
            .padding(.horizontal, 16).padding(.vertical, 13).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("game-settings-experimental")
        if experimentalOpen {
            Hairline()
            VStack(alignment: .leading, spacing: 16) { experimentalRows }.padding(16)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel(title: "Réglages de ce jeu")
            if id.isEmpty {
                Text("Ce fichier n'a pas d'identifiant de titre : ses réglages ne peuvent pas être enregistrés.").font(Theme.body(12)).foregroundStyle(Theme.warn)
            } else {
                let lr = GameSettingsFile.launcherRows(id)
                SettingsSearchField(query: $query)
                GroupCard {
                    if searching {
                        VStack(alignment: .leading, spacing: 16) {
                            found("Profil rapide") { ProfilePicker(id: id, refresh: $refresh) }
                            essentialRows(lr)
                            controlsRows(lr)
                            advancedRows
                            experimentalRows
                            if matchCount == 0 {
                                Text("Aucun réglage trouvé.").font(Theme.body(13)).foregroundStyle(Theme.muted)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .accessibilityIdentifier("settings-search-none")
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(16)
                        .onPreferenceChange(SettingsMatchCount.self) { matchCount = $0 }
                    } else {
                        sections(lr)
                    }
                }
                .id(refresh)
                comparisonBlock
                adviceBlock
                Text("Les réglages s'appliquent au prochain lancement du jeu.").font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
        .onAppear {
            vm.loadIfNeeded(id: id)
            advice = QualityAdvisor.recommend(for: id)
            // which engine entry points exist: the captions say « en direct », « au prochain lancement » or « non exporté par ce moteur »
            HostSurfaceProbe.refresh { _, _ in capsProbe += 1 }
            loadHistory()
        }
        .onChange(of: refresh) { _, _ in advice = QualityAdvisor.recommend(for: id) }
    }

    /// How the setting changes during a game with the engine examined (`HostCapabilities`): never « ça marche », only what is known.
    private func inGameText(_ s: HostCapabilities.Setting) -> String {
        _ = capsProbe
        return String(localized: "Pendant une partie : \(InGameLiveBridge.availability(s).label)")
    }

    // MARK: Réglages mesurés

    private func loadHistory() {
        let tid = id
        let docs = Engine.documents
        Task.detached(priority: .utility) {
            let h = SessionHistory.load(titleID: tid, documents: docs)
            let a = SessionHistory.answered(titleID: tid, documents: docs)
            await MainActor.run { history = h; answered = a }
        }
    }

    private static func settingText(_ v: String?) -> String { v ?? String(localized: "profil") }

    private static func thermalText(_ raw: Int) -> String {
        switch raw {
        case 0: return String(localized: "Nominal")
        case 1: return String(localized: "Correct")
        case 2: return String(localized: "Sérieux")
        default: return String(localized: "Critique")
        }
    }

    private static func signed(_ v: Double) -> String { (v >= 0 ? "+" : "−") + String(format: "%.1f", abs(v)) }

    /// « Garder / Revenir »: the last session against the one before the change, measured, refused when the comparison would not be the
    /// settings' (`SessionHistory.compare`); and the battery drain measured per frame cap.  Nothing is written without a tap.
    @ViewBuilder private var comparisonBlock: some View {
        let result = SessionHistory.compare(history)
        let battery = SessionHistory.batteryByFps(history)
        VStack(alignment: .leading, spacing: 8) {
            switch result {
            case .success(let c) where !SessionHistory.isAnswered(c, by: answered):
                Text(c.after.trial != nil ? String(localized: "Essai mesuré : \(c.after.trial ?? "")") : String(localized: "Depuis ton changement"))
                    .font(Theme.body(15, .semibold)).foregroundStyle(Theme.text)
                ForEach(c.changes, id: \.key) { ch in
                    Text(verbatim: "\(ch.key) : \(Self.settingText(ch.from)) → \(Self.settingText(ch.to))").font(Theme.body(12, .medium)).foregroundStyle(Theme.muted)
                }
                Text(String(localized: "Images par seconde : \(String(format: "%.1f", c.before.avgFps)) → \(String(format: "%.1f", c.after.avgFps)) (\(Self.signed(c.fpsDelta)))"))
                    .font(Theme.body(12)).foregroundStyle(Theme.muted)
                if let g = c.gpuDelta, let b = c.before.avgGpuMs, let a = c.after.avgGpuMs {
                    Text(String(localized: "GPU : \(String(format: "%.1f", b)) → \(String(format: "%.1f", a)) ms (\(Self.signed(g)))")).font(Theme.body(12)).foregroundStyle(Theme.muted)
                }
                Text(String(localized: "Chaleur max : \(Self.thermalText(c.before.peakThermalRaw)) → \(Self.thermalText(c.after.peakThermalRaw))"))
                    .font(Theme.body(12)).foregroundStyle(Theme.muted)
                if let bd = c.batteryDelta, let a = SessionHistory.batteryPerHour(c.after), let b = SessionHistory.batteryPerHour(c.before) {
                    Text(String(localized: "Batterie : \(String(format: "%.0f", b)) → \(String(format: "%.0f", a)) %/h (\(Self.signed(bd)))")).font(Theme.body(12)).foregroundStyle(Theme.muted)
                } else {
                    Text("Batterie : non mesurée (il faut deux parties d'au moins 15 min sur batterie).").font(Theme.body(11)).foregroundStyle(Theme.dim)
                }
                Text("Deux parties seulement : la scène jouée compte autant que le réglage.").font(Theme.body(11)).foregroundStyle(Theme.dim)
                HStack(spacing: 10) {
                    CapsuleButton(title: "Garder", symbol: "checkmark", kind: .secondary, height: 40, font: 14) { answer(c, revert: false) }
                    CapsuleButton(title: "Revenir", symbol: "arrow.uturn.backward", kind: .secondary, height: 40, font: 14) { answer(c, revert: true) }
                }
            case .failure(.tooShort):
                Text("Comparaison en attente : il faut une partie d'au moins 90 s avant et après le changement.").font(Theme.body(11)).foregroundStyle(Theme.dim)
            case .failure(.otherBuild):
                Text("Pas de comparaison : le jeu a été reconstruit entre les deux parties (mise à jour ou autre moteur).").font(Theme.body(11)).foregroundStyle(Theme.dim)
            case .failure(.otherMods):
                Text("Pas de comparaison : les mods ont changé entre les deux parties.").font(Theme.body(11)).foregroundStyle(Theme.dim)
            default:
                EmptyView()
            }
            if !battery.isEmpty {
                let parts = battery.map { b in
                    let cap = b.fps == "auto" ? String(localized: "fps du jeu") : String(localized: "\(b.fps) i/s")
                    return String(localized: "\(cap) ≈ \(String(format: "%.0f", b.perHour)) %/h (n = \(b.sessions))")
                }
                Text(String(localized: "Batterie mesurée sur tes parties : \(parts.joined(separator: " · "))")).font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
    }

    private func answer(_ c: SessionHistory.Comparison, revert: Bool) {
        if revert {
            // the « before » session's configuration as it was, profile included; the rows kept across profiles (cosmetic ones included) stay as they are now
            var rows = SessionHistory.comparableSettings(c.before.settings)
            for k in GameSettingsFile.keptAcrossProfiles { rows[k] = nil }
            let ok = GameSettingsFile.replaceAll(id, basePreset: rows["DM_PRESET"] ?? GameSettingsFile.preset(id), rows: rows)
            feedback = ok ? (String(localized: "Réglages d'avant remis : ils s'appliquent au prochain lancement."), true)
                          : (String(localized: "Les réglages d'avant n'ont pas pu être écrits."), false)
            refresh += 1
        } else {
            feedback = (String(localized: "Réglages gardés."), true)
        }
        SessionHistory.setAnswered(c, titleID: id, documents: Engine.documents)
        answered = SessionHistory.Answer(c)
    }

    private func inGame(_ s: HostCapabilities.Setting) -> LocalizedStringKey {
        LocalizedStringKey(inGameText(s))
    }

    @ViewBuilder private func subHeader(_ title: LocalizedStringKey) -> some View {
        if !searching {
            Text(title)
                .font(Theme.body(11, .semibold))
                .foregroundStyle(gameAccent)
                .textCase(.uppercase)
                .padding(.top, 4)
        }
    }

    private var psoNoWaitSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.PsoNoWaitMode.read(
                    psoNoWait: GameSettingsFile.effective(id, "pso_nowait")?.value,
                    psoNoWaitMs: GameSettingsFile.effective(id, "pso_nowait_ms")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.PsoNoWaitMode(rawValue: raw) else { return }
                let plan = MergedSettings.PsoNoWaitMode.write(mode)
                if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                refresh += 1
            }
        )
    }

    private var presentLatencySelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.PresentLatencyMode.read(
                    presentSnap: GameSettingsFile.effective(id, "present_snap")?.value,
                    lowLatency: GameSettingsFile.effective(id, "low_latency")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.PresentLatencyMode(rawValue: raw) else { return }
                let plan = MergedSettings.PresentLatencyMode.write(mode)
                if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                refresh += 1
            }
        )
    }

    private var coolBoostSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.CoolBoostMode.read(
                    coolboost: GameSettingsFile.effective(id, "coolboost")?.value,
                    qosMap: GameSettingsFile.effective(id, "qos_map")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.CoolBoostMode(rawValue: raw) else { return }
                let plan = MergedSettings.CoolBoostMode.write(mode)
                if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
                for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
                refresh += 1
            }
        )
    }

    /// The frame rate row's caption: with a generic 40 on offer, say it works on some games only.
    private var fpsCaption: LocalizedStringKey {
        guard GameSettingsFile.supports40(id), GameSettingsFile.fps40IsGeneric(id) else { return inGame(.fpsCap) }
        return LocalizedStringKey(inGameText(.fpsCap) + "\n" + String(localized: "40 sur écran 120 Hz : seulement certains jeux le prennent (les autres gardent leur cadence) ; un jeu dont la logique est calée sur 30/60 peut tourner plus lentement."))
    }

    @ViewBuilder private var advancedRows: some View {
        subHeader("Qualité & 3D")
        row("Taille de la 3D", caption: "Fixe la taille du rendu 3D, avec ou sans MetalFX (un mode MetalFX la fixe déjà, et ce réglage l'emporte s'il est posé après). Pour les jeux qui acceptent une taille de rendu.",
            key: "render_scale", fallback: "auto", after: { refresh += 1 },
            [("auto", "Auto"), ("1.0", "100 %"), ("0.75", "75 %"), ("0.67", "67 %"), ("0.5", "50 %"), ("0.4", "40 %"), ("0.33", "33 %")])
        if GameSettingsFile.supportsSwitch2(id) {
            row("Échelle graphique Switch 2", caption: "Réduit le budget GPU natif des jeux Switch 2 (80 % ou Éco) : moins de bande passante mémoire et de chauffe.",
                key: "gfx_scale", fallback: "0", [("0", "100 %"), ("1", "80 %"), ("2", "Éco")])
        }
        row("Textures réduites", caption: "Saute les plus grandes versions des textures (un à trois niveaux) : moins de mémoire, moins de netteté.",
            key: "mip_skip", fallback: "off", [("off", "Non"), ("1", "1 niveau"), ("2", "2 niveaux"), ("3", "3 niveaux")])
        row("Détail des textures (LOD)", caption: "Décale les textures 3D vers des niveaux plus légers : moins de bande passante GPU et de chauffe.",
            key: "lod_bias", fallback: "auto", [("auto", "Auto"), ("0", "Normal"), ("0.5", "+0,5"), ("1.0", "+1"), ("2.0", "+2")])
        row("Filtrage anisotrope", caption: "Rend les sols et textures en angle rasant beaucoup plus nets pour un coût GPU quasi nul sur Apple Silicon (ignore le pixel art et les ombres).",
            key: "aniso", fallback: "auto", after: {
                if let v = GameSettingsFile.value(id, "aniso"), v != "auto" {
                    GameSettingsFile.remove(id, keys: ["aniso_cap"])
                }
                refresh += 1
            }, [("auto", "Auto"), ("4", "4×"), ("8", "8×"), ("16", "16×")])
        row("Lissage des bords (FXAA)", caption: "Adoucit les bords en escalier de l'image finale (FXAA), pour un petit coût GPU ; l'image peut être un peu plus douce.",
            key: "present_aa", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Couleurs", caption: "« Plage complète » corrige les jeux délavés (plage 16–235 étendue à 0–255). « Vif » sature pour les écrans OLED, « Cinéma » adoucit. Sans effet en HDR, qui est activé par défaut : mets d'abord « HDR » sur « Non ».",
            key: "present_color", fallback: "off", [("off", "Non"), ("neutral", "Plage complète (jeux délavés)"), ("vivid", "Vif (OLED)"), ("cinema", "Cinéma (doux)")])
        row("Filtre 2D", caption: "Pour jeux 2D/rétro : pixels nets (agrandissement entier, souvent 1× pour un jeu 720p sur iPhone), grille LCD ou écran CRT. Coupe MetalFX, le lissage et la netteté tant qu'il est actif.",
            key: "present_filter", fallback: "off", [("off", "Non"), ("integer", "Pixels nets"), ("lcd", "LCD"), ("crt", "CRT")])
        row("Netteté (RCAS)", caption: LocalizedStringKey(String(localized: "Accentue les détails de l'image finale (filtre RCAS 5 taps, compatible MetalFX) sans flou sur les zones plates.") + "\n" + inGameText(.sharpness)),
            key: "present_sharp", fallback: "0", [("0", "Non"), ("0.25", "Légère"), ("0.5", "Moyenne"), ("0.75", "Forte"), ("1.0", "Max")])
        if vm.supportsUnreal {
            row("Pool textures Unreal Engine", caption: "Uniquement pour les jeux Unreal Engine (sans effet ailleurs) : agrandit r.Streaming.PoolSize pour éviter les textures floues. Prudence au-delà de 512–768 Mo sur iPhone 8 Go.",
                key: "ue_tex_pool", fallback: "auto", [("auto", "Auto"), ("0", "Jeu"), ("512", "512 Mo"), ("768", "768 Mo"), ("1024", "1 Go")])
            row("Distance d'affichage (Unreal)", caption: "Uniquement pour les jeux Unreal Engine : réduit la distance de vue, le feuillage et les ombres (sans effet ailleurs).",
                key: "ue_view_distance", fallback: "auto", [("auto", "Auto"), ("0.4", "40 %"), ("0.6", "60 %"), ("0.8", "80 %"), ("1.0", "100 %")])
            row("Textures distantes (Unreal)", caption: "Uniquement pour les jeux Unreal Engine : règle r.MipMapLODBias pour alléger les textures.",
                key: "ue_lod_bias", fallback: "auto", [("auto", "Auto"), ("0", "Jeu"), ("1", "+1"), ("2", "+2")])
        }

        subHeader("Shaders & Mémoire")
        if ExportedGame.translates {
            row("Shaders manquants en partie", caption: "Quand un shader n'a pas été préparé : attendre sa traduction, continuer sans lui, ou ne rien traduire.",
                key: "DM_LIVE_SHADERS", fallback: "pause", [("pause", "Attendre"), ("skip", "Continuer"), ("off", "Aucun")])
        }
        row("Préparation pendant la partie", caption: "Prépare en arrière-plan les shaders qui vont servir. « Vus » ne prépare que ceux de cet \(DeviceCompat.deviceWord).",
            key: "prewarm", fallback: "auto", [("auto", "Auto"), ("off", "Aucune"), ("user", "Vus"), ("low", "Douce"), ("fast", "Rapide")])
        row("Pré-chargement des shaders", caption: "Activé : charge les bibliothèques en arrière-plan dès qu'une scène se crée. Coupé : économise CPU et RAM au lancement (utile sur les gros jeux).",
            key: "shader_prefetch", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Coupé")])
        row("Pré-compilation au lancement", caption: "Part des pipelines compilés avant la première image (écran de progression). « 5 % » ou « 8 % » évite le figeage écran noir sur les vidéos d'intro des gros jeux comme Ocarina of Time.",
            key: "pso_head", fallback: "auto", [("auto", "Auto"), ("5", "5 %"), ("8", "8 %")])
        boundRow(
            "Compilation sans blocage",
            caption: "Auto : l'app choisit pour ce jeu (elle attend les pipelines, sauf pour les très grosses listes de shaders). 16 / 33 / 50 ms : l'image continue sans figer pendant qu'un pipeline compile, avec ce budget par image ; un dessin peut manquer le temps de la compilation.",
            options: [("off", "Non"), ("auto", "Auto"), ("16", "16 ms"), ("33", "33 ms"), ("50", "50 ms")],
            selection: psoNoWaitSelection
        )
        row("Mode mémoire GPU basse (anti-Jetsam)", caption: "Réduit les buffers d'upload (8/16 Mo), libère les cibles inutilisées au bout d'1 s et limite à 2 allocators. Très recommandé si tu actives Metal 4 ou si un gros jeu ferme par manque de RAM.",
            key: "low_memory", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Non")])
        row("Limite de préchauffage des pipelines", caption: "Plafonne le nombre de pipelines préparés au lancement (DM_PSO_WARM_MAX). Une limite basse économise la RAM GPU et accélère le démarrage, au prix de quelques compilations pendant la partie. N'agit que si « Pipelines Metal 4 » est sur « Non ».",
            key: "pso_warm_max", fallback: "auto", [("auto", "Auto"), ("3000", "3 000"), ("6000", "6 000"), ("12000", "12 000"), ("20000", "20 000"), ("30000", "30 000"), ("0", "Illimité")])
        row("Mémoire GPU par petits lots", caption: "Confie les nouvelles textures au GPU par lots de cette taille au plus, au lieu de toutes en une fois. Peut éviter un à-coup quand le jeu charge beaucoup ; gain non mesuré (DM_NVN_RES_TRICKLE_MB).",
            key: "res_trickle", fallback: "auto", [("auto", "Non"), ("4", "4 Mo"), ("2", "2 Mo"), ("1", "1 Mo")])

        subHeader("Cadence & Latence")
        row("Rattrapage de cadence (Payback)", caption: "Coupé : après une frame lente, le jeu n'accélère pas brutalement pour rattraper le retard (supprime les micro-saccades à 30 images/s sur Ocarina of Time).",
            key: "fps_payback", fallback: "on", [("on", "Activé"), ("off", "Coupé")])
        boundRow(
            "Présentation & latence",
            caption: "Fluide (3×) lisse les mouvements (+1 frame de latence). Basse / Min 1f réduit le délai commandes → écran (~16 ms à 60 i/s) ; Min 1f est la basse latence à 2 images.",
            options: [("auto", "Auto"), ("smooth", "Fluide (3×)"), ("low", "Basse"), ("min", "Min 1f")],
            selection: presentLatencySelection
        )
        row("Bridage thermique 30 FPS", caption: "Quand l'\(DeviceCompat.deviceWord) chauffe, le moteur allège d'abord l'image si le jeu le permet, puis limite à 30 FPS une minute après. « Coupé » lève ce bridage pour garder 40/60 FPS si tu joues avec un ventilateur MagSafe.",
            key: "thermal_cap", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Coupé")])
        row("Image allégée quand ça chauffe", caption: "Quand l'\(DeviceCompat.deviceWord) chauffe (état sérieux), le jeu en mode Dock passe seul en image portable (souvent 720p au lieu de 1080p) avant toute limite d'images par seconde, puis revient quand c'est refroidi. Se change aussi en jeu. Sans effet sur une TV ou en mode Portable.",
            key: "heat_gears", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Coupé")])
    }

    @ViewBuilder private var experimentalRows: some View {
        let currentPreset = GameSettingsFile.value(id, "DM_PRESET") ?? GameSettingsFile.defaultPreset(for: id)
        let cols = [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)]
        if !searching {
        Label("Options expérimentales ou à gain non mesuré : peuvent provoquer des artefacts, ralentir le jeu ou augmenter la chauffe.",
              systemImage: "exclamationmark.triangle.fill")
            .font(Theme.body(11, .medium))
            .foregroundStyle(Theme.warn)
            .fixedSize(horizontal: false, vertical: true)
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.warn.opacity(0.12)))

        LazyVGrid(columns: cols, spacing: 8) {
            ForEach(ProfilePicker.experimentalProfiles, id: \.key) { p in
                let on = currentPreset == p.key
                Button {
                    let clearKeys = Set(GameSettingsFile.presetRows(currentPreset, for: id).keys)
                        .union(GameSettingsFile.presetRows(p.key, for: id).keys)
                    GameSettingsFile.remove(id, keys: Array(clearKeys))
                    GameSettingsFile.set(id, "DM_PRESET", p.key)
                    refresh += 1
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(p.title).font(Theme.body(13, .semibold)).foregroundStyle(on ? Theme.warn : Theme.text)
                        Text(p.line).font(Theme.body(10)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    }
                    .frame(maxWidth: .infinity, minHeight: 52, alignment: .leading)
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(on ? Theme.warn.opacity(0.14) : Theme.ground))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(on ? Theme.warn.opacity(0.7) : Theme.line))
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("profile-\(p.key)")
            }
        }
        }

        // « Éco » only where the device can find the motion off its GPU (FrameGenSupport), or when it is already chosen (an imported profile)
        if FrameGenSupport.offGPU || GameSettingsFile.effective(id, "framegen")?.value == "eco" {
            row("Frame generation", caption: "Ajoute une image entre deux quand le jeu tourne à 30 images/s : l'écran en montre 60. « Éco » cherche le mouvement avec le moteur vidéo ou le Neural Engine : beaucoup moins de travail pour le GPU, un peu plus de délai (expérimental).",
                key: "framegen", fallback: "off", [("off", "Aucune"), ("eco", "2× Éco"), ("on", "2× Qualité"), ("perf", "2× Perf."), ("ultra", "2× Ultra")])
        } else {
            row("Frame generation", caption: "Ajoute une image entre deux quand le jeu tourne à 30 images/s : l'écran en montre 60.",
                key: "framegen", fallback: "off", [("off", "Aucune"), ("on", "2× Qualité"), ("perf", "2× Perf."), ("ultra", "2× Ultra")])
        }
        if !ExportedGame.isPlayer {
            row("Format large (Widescreen)",
                caption: "Le jeu montre plus de décor, à la forme choisie, au lieu du 16:9 (expérimental, selon le jeu). « Écran » prend la forme de cet iPad. Règle aussi le cadrage sur « Étirée » pour garder les bonnes proportions. Nécessite de reconstruire le jeu (étape 2).",
                key: "widescreen_aspect", fallback: "off", after: widescreenChosen,
                widescreenOptions)
        }
        row("Pipelines Metal 4 (expérimental)", caption: "« Auto » et « Complet » : pipelines Metal 4 avec shaders hybrides anti-stutter. « Bases » : sans les hybrides. « Non » : l'ancien système. Empreinte RAM plus élevée avec Metal 4 : risque d'arrêt Jetsam sur les gros jeux.",
            key: "pso_mtl4", fallback: "auto", [("auto", "Auto"), ("bases", "Bases"), ("full", "Complet"), ("off", "Non")])
        row("Mémoire GPU économisée (expérimental)", caption: "Garde certaines cibles de rendu hors de la mémoire. Peut abîmer l'image : à n'essayer qu'en cas de manque de mémoire.",
            key: "memless", fallback: "0", [("0", "Non"), ("1", "Oui")])
        boundRow(
            "CoolBoost & cœurs éco",
            caption: "Réduit l'attente active des threads. « Cœurs éco » (DM_QOS_MAP) peut ralentir le jeu à chaud (mesuré : 0,58× à l'état thermique sérieux).",
            options: [("off", "Non"), ("balanced", "Équilibré"), ("max", "Max Éco"), ("qos", "Cœurs éco")],
            selection: coolBoostSelection
        )
        row("Ignorer textures libérées (expérimental)", caption: "Expérimental, gain non mesuré : évite de recréer les textures libérées par le jeu. Peut causer des artefacts.",
            key: "skip_retired", fallback: "0", [("0", "Non"), ("1", "Oui")])
        let rows = GameSettingsFile.allEffectiveRows(id)
        let feats = vm.gfxFeatures
        if feats.shadows || (rows["skip_shadows"] ?? "0") != "0" {
            row("Ombres dynamiques (expérimental)", caption: "Réduit la fréquence (1/2, 1/3) ou coupe les passes d'ombres profondeur carrées (≥ 512×512) pour alléger le GPU.",
                key: "skip_shadows", fallback: "0", [("0", "Auto"), ("rate2", "1/2"), ("rate3", "1/3"), ("1", "Off")])
        }
        if feats.trilinear || (rows["no_trilinear"] ?? "0") != "0" {
            row("Filtrage bilinéaire (sans trilinéaire)", caption: "Expérimental : force le filtrage mipmap Nearest sur les surfaces 3D pour diviser par 2 les lectures de textures.",
                key: "no_trilinear", fallback: "0", [("0", "Non"), ("1", "Oui")])
        }
        if feats.aniso || (rows["aniso_cap"] ?? "auto") != "auto" {
            row("Plafond d'anisotropie (expérimental)", caption: "Expérimental : limite l'anisotropie maximale des textures 3D pour réduire la bande passante mémoire.",
                key: "aniso_cap", fallback: "auto", after: {
                    if let v = GameSettingsFile.value(id, "aniso_cap"), v != "auto" {
                        GameSettingsFile.remove(id, keys: ["aniso"])
                    }
                    refresh += 1
                }, [("auto", "Jeu"), ("2", "2×"), ("1", "1×")])
        }
        if feats.tess || (rows["skip_tess"] ?? "0") != "0" {
            row("Ignorer la tessellation (expérimental)", caption: "Expérimental : ignore les passes de tessellation (herbe, neige, déformation) pour éviter les pics GPU.",
                key: "skip_tess", fallback: "0", [("0", "Non"), ("1", "Oui")])
        }
        if feats.geo || (rows["skip_geo"] ?? "0") != "0" {
            row("Ignorer les geometry shaders (expérimental)", caption: "Expérimental : ignore les geometry shaders émulés sur Metal (particules, fourrure, géométrie procédurale).",
                key: "skip_geo", fallback: "0", [("0", "Non"), ("1", "Oui")])
        }
        if feats.bloom || (rows["skip_bloom"] ?? "0") != "0" {
            row("Couper le Bloom / Glow HDR (expérimental)", caption: "Expérimental : saute les passes HDR flottantes basse résolution (bloom, lueur) tout en protégeant l'auto-exposition.",
                key: "skip_bloom", fallback: "0", [("0", "Non"), ("1", "Oui")])
        }
        if feats.cubemap || (rows["skip_cubemap"] ?? "0") != "0" {
            row("Ignorer les réflexions cubemap (expérimental)", caption: "Expérimental : ignore la mise à jour des sondes cubemap dynamiques chaque image.",
                key: "skip_cubemap", fallback: "0", [("0", "Non"), ("1", "Oui")])
        }
        row("Maintien de cadence (FPS Hold)", caption: "Expérimental, gain non mesuré : tente de lisser les chutes sous le plafond de cadence.",
            key: "fps_hold", fallback: "1", [("1", "Oui"), ("0", "Non")])
        if GameSettingsFile.supportsSupersample(id) || ["1.25", "1.5", "2.0"].contains(rows["render_scale"] ?? "") {
            row("Suréchantillonnage (expérimental)", caption: "Rend la 3D plus grande que l'écran du jeu pour une image plus fine : bien plus de GPU, de chaleur et de mémoire. Seulement Tears of the Kingdom, Breath of the Wild 1.9.0 et Hades II.",
                key: "render_scale", fallback: "auto", after: { refresh += 1 },
                [("auto", "Auto"), ("1.25", "125 %"), ("1.5", "150 %"), ("2.0", "200 %")])
        }
        row("MetalFX temporel (expérimental)", caption: "Avec un mode MetalFX : remplace l'agrandissement par sa version temporelle. Les jeux Switch ne donnent pas leurs mouvements : traînées possibles quand ça bouge.",
            key: "mfx_temporal", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Interpolation MetalFX (expérimental)", caption: "Test seulement : vérifie si l'appareil saurait interpoler et l'écrit dans le log ; aucune image n'est ajoutée.",
            key: "mfx_interp", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Passes de rendu inutiles (expérimental)", caption: "« Audit » note seulement dans le log les passes qui semblent sans effet ; « Oui » les saute : un effet peut disparaître.",
            key: "pass_trim", fallback: "0", [("0", "Non"), ("audit", "Audit"), ("1", "Oui")])
        row("Textures compressées avec perte (expérimental)", caption: "Compresse les textures pour gagner de la mémoire, au prix d'un peu de finesse ; gain non mesuré.",
            key: "tex_lossy", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Textures adaptatives (expérimental)", caption: "Baisse la qualité des textures quand la mémoire manque ; gain non mesuré.",
            key: "tex_adaptive", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Textures nettes en échelle réduite", caption: "Quand l'échelle de rendu est réduite, garde les textures nettes (LOD bias négatif, filtrage anisotrope 8×). Sans effet en pleine échelle.",
            key: "lod_bias_auto", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Dithering anti-banding (SDR)", caption: "Ajoute un grain imperceptible pour supprimer les escaliers de dégradé dans les ciels et ombres. Sans effet en HDR, qui est activé par défaut : mets d'abord « HDR » sur « Non ».",
            key: "present_dither", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Couper le son du jeu", caption: "Lance le jeu en mode muet (DM_AUDIO_MUTE).",
            key: "audio_mute", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Mixer avec les autres apps", caption: "Laisse jouer la musique ou les podcasts en fond avec le son du jeu (DM_AUDIO_MIX).",
            key: "audio_mix", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Audio surround 5.1", caption: "Politique de canaux iOS : Stéréo (2.0) par défaut, ou 5.1 (6 canaux) sur sortie HDMI/AirPlay compatible (DM_AUDIO_CHANNELS).",
            key: "audio_channels", fallback: "2", [("2", "Stéréo"), ("auto", "5.1 auto")])
        let vpOn = GameSettingsFile.effective(id, "viewport_custom")?.value == "1"
        row("Cadrage paysage personnalisé", caption: "Active une taille et position personnalisées de l'image en paysage (DM_VIEWPORT_CUSTOM).",
            key: "viewport_custom", fallback: "0", after: { refresh += 1 }, [("0", "Non"), ("1", "Oui")])
        if searching || vpOn {
            row("Échelle du cadrage", caption: "Taille de l'image en paysage entre 60 % et 100 % (DM_VIEWPORT_SCALE).",
                key: "viewport_scale", fallback: "1.00", [("0.60", "60 %"), ("0.75", "75 %"), ("0.85", "85 %"), ("0.95", "95 %"), ("1.00", "100 %")])
            row("Position horizontale", caption: "Décalage horizontal de l'image en paysage (DM_VIEWPORT_X).",
                key: "viewport_x", fallback: "0", [("-1.00", "Gauche"), ("-0.50", "-50 %"), ("0", "Centre"), ("0.50", "+50 %"), ("1.00", "Droite")])
            row("Position verticale", caption: "Décalage vertical de l'image en paysage (DM_VIEWPORT_Y).",
                key: "viewport_y", fallback: "0", [("-1.00", "Haut"), ("-0.50", "-50 %"), ("0", "Centre"), ("0.50", "+50 %"), ("1.00", "Bas")])
        }
        row("HUD de performance Metal", caption: "Affiche l'overlay Metal d'Apple par-dessus le jeu : fps, temps GPU et mémoire (DM_METAL_HUD).",
            key: "metal_hud", fallback: "0", [("0", "Non"), ("1", "Oui")])
        row("Souris virtuelle Switch 2", caption: "Émule la souris Joy-Con 2 via le tactile ou un pointeur quand le jeu la demande.",
            key: "virtual_nmouse", fallback: "1", [("1", "Oui"), ("0", "Non")])
        row("Compression GPU BC → ASTC", caption: "Sur iPhone sans BC matériel (avant A17 Pro) : « Tout » convertit BC1–BC3 en ASTC 4×4, « BC1 » seulement BC1, « Non » décompresse tout en RGBA.",
            key: "no_bc_astc", fallback: "auto", [("auto", "Auto"), ("all", "Tout"), ("bc1", "BC1"), ("0", "Non")])
        row("Purge mémoire avant lancement", caption: "Libère la RAM physique avant de charger un gros jeu (garde 1,2 Go de marge) pour réduire les arrêts iOS Jetsam.",
            key: "mem_purge_mb", fallback: "0", [("0", "Non"), ("2048", "2 Go"), ("4096", "4 Go")])
        // an exported app builds no shader, and nobody reads the list it would write in its own folder
        if !ExportedGame.isPlayer {
            glslcCaptureRow
            vkCaptureRow
        }
        psoBundleRow
        if !ExportedGame.isPlayer { prewarmShareRow }
        if !feats.hasRuntimeFile, !searching {
            Text("Lance le jeu une fois pour détecter automatiquement ses effets GPU compatibles (bloom, cubemaps, ombres, tessellation…).")
                .font(Theme.body(11))
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 4)
        }
    }

    @ViewBuilder private var glslcCaptureRow: some View {
        let gdir = Engine.gameDir(id)
        let capDir = gdir.appendingPathComponent("glslc_capture")
        let capCount = ((try? FileManager.default.contentsOfDirectory(at: capDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []).count
        let playURL = gdir.appendingPathComponent("glslc_play.json")
        let hasPlay = FileManager.default.fileExists(atPath: playURL.path)
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Capture shaders GLSLC").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                    Text("Captures : \(capCount) · glslc_play.json : \(hasPlay ? String(localized: "Installé") : String(localized: "Aucun"))")
                        .font(Theme.body(11)).foregroundStyle(Theme.dim)
                }
                Spacer()
                Button { pickingGlslcPlay = true } label: {
                    Text("Importer JSON").font(Theme.body(11, .semibold))
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Capsule().fill(Color.white.opacity(0.08)))
                        .foregroundStyle(Theme.text)
                }
                .buttonStyle(.plain)
            }
            if !glslcNote.isEmpty {
                Text(glslcNote).font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
        .padding(.vertical, 4)
        .safeFileImporter(isPresented: $pickingGlslcPlay, allowedContentTypes: [.json], allowsMultipleSelection: false) { result in
            switch result {
            case .success(let urls):
                guard let url = urls.first else { return }
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                do {
                    let data = try Data(contentsOf: url)
                    try FileManager.default.createDirectory(at: gdir, withIntermediateDirectories: true)
                    try data.write(to: playURL, options: .atomic)
                    glslcNote = String(localized: "glslc_play.json importé. Reconstruis les shaders pour l'utiliser.")
                    refresh += 1
                } catch {
                    glslcNote = String(localized: "Import glslc_play.json impossible : \(error.localizedDescription)")
                }
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled {
                    glslcNote = String(localized: "Import glslc_play.json impossible : \(error.localizedDescription)")
                }
            }
        }
    }

    @ViewBuilder private var vkCaptureRow: some View {
        let gdir = Engine.gameDir(id)
        let capDir = gdir.appendingPathComponent("vk_capture")
        let spvCount = ((try? FileManager.default.contentsOfDirectory(at: capDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? [])
            .filter { $0.pathExtension.lowercased() == "spv" }.count
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Pré-capture Vulkan (vk_capture)").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                    Text("Shaders .spv capturés : \(spvCount)")
                        .font(Theme.body(11)).foregroundStyle(Theme.dim)
                }
                Spacer()
                Button { pickingVkCapture = true } label: {
                    Text("Importer dossier").font(Theme.body(11, .semibold))
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Capsule().fill(Color.white.opacity(0.08)))
                        .foregroundStyle(Theme.text)
                }
                .buttonStyle(.plain)
            }
            if !vkCaptureNote.isEmpty {
                Text(vkCaptureNote).font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
        .padding(.vertical, 4)
        .safeFileImporter(isPresented: $pickingVkCapture, allowedContentTypes: [.folder], allowsMultipleSelection: false) { result in
            switch result {
            case .success(let urls):
                guard let folder = urls.first else { return }
                let scoped = folder.startAccessingSecurityScopedResource()
                defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
                let fm = FileManager.default
                do {
                    let entries = try fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])
                    let spvs = entries.filter { $0.pathExtension.lowercased() == "spv" }
                    guard !spvs.isEmpty else {
                        vkCaptureNote = String(localized: "Aucun fichier .spv trouvé dans ce dossier.")
                        return
                    }
                    try fm.createDirectory(at: capDir, withIntermediateDirectories: true)
                    for src in spvs {
                        let data = try Data(contentsOf: src)
                        try data.write(to: capDir.appendingPathComponent(src.lastPathComponent), options: .atomic)
                    }
                    vkCaptureNote = String(localized: "\(spvs.count) shader(s) .spv importés. Reconstruis les shaders pour les compiler.")
                    refresh += 1
                } catch {
                    vkCaptureNote = String(localized: "Import vk_capture impossible : \(error.localizedDescription)")
                }
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled {
                    vkCaptureNote = String(localized: "Import vk_capture impossible : \(error.localizedDescription)")
                }
            }
        }
    }

    @ViewBuilder private var psoBundleRow: some View {
        let gdir = Engine.gameDir(id)
        let psoDir = gdir.appendingPathComponent("pso")
        let fm = FileManager.default
        let files = (try? fm.contentsOfDirectory(at: psoDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        let mtl4aCount = files.filter { $0.pathExtension.lowercased() == "mtl4a" }.count
        let hasPrebuilt = fm.fileExists(atPath: psoDir.appendingPathComponent("prebuilt.tsv").path)
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Archives Metal 4 (pso_offline)").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                    Text("Archives .mtl4a : \(mtl4aCount) · prebuilt.tsv : \(hasPrebuilt ? String(localized: "Présent") : String(localized: "Absent"))")
                        .font(Theme.body(11)).foregroundStyle(Theme.dim)
                }
                Spacer()
                HStack(spacing: 6) {
                    Button { pickingPsoBundle = true } label: {
                        Text("Importer pso/").font(Theme.body(11, .semibold))
                            .padding(.horizontal, 10).padding(.vertical, 6)
                            .background(Capsule().fill(Color.white.opacity(0.08)))
                            .foregroundStyle(Theme.text)
                    }
                    .buttonStyle(.plain)
                    if mtl4aCount > 0 || hasPrebuilt {
                        Button {
                            try? fm.removeItem(at: psoDir)
                            psoBundleNote = String(localized: "Archives Metal 4 supprimées pour ce jeu.")
                            refresh += 1
                        } label: {
                            Image(systemName: "trash").font(.system(size: 11, weight: .semibold))
                                .padding(7)
                                .background(Capsule().fill(Color.white.opacity(0.08)))
                                .foregroundStyle(Theme.warn)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            if !psoBundleNote.isEmpty {
                Text(psoBundleNote).font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
        .padding(.vertical, 4)
        .safeFileImporter(isPresented: $pickingPsoBundle, allowedContentTypes: [.folder], allowsMultipleSelection: false) { result in
            switch result {
            case .success(let urls):
                guard let folder = urls.first else { return }
                let scoped = folder.startAccessingSecurityScopedResource()
                defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
                do {
                    let entries = try fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.fileSizeKey], options: [.skipsHiddenFiles])
                    // checked before anything is copied: empty files and a prebuilt.tsv that is not the host's stamp are left out
                    let described = entries.map { url -> ShaderPrepPolicy.PsoImportEntry in
                        let size = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
                        let text = url.lastPathComponent.lowercased() == "prebuilt.tsv" ? (try? String(contentsOf: url, encoding: .utf8)) : nil
                        return ShaderPrepPolicy.PsoImportEntry(name: url.lastPathComponent, size: size, text: text)
                    }
                    let selection = ShaderPrepPolicy.psoImportSelection(described)
                    guard !selection.names.isEmpty else {
                        psoBundleNote = String(localized: "Aucun fichier .mtl4a ou prebuilt.tsv trouvé dans ce dossier.")
                        return
                    }
                    guard selection.active else {
                        psoBundleNote = String(localized: "Aucune archive .mtl4a ni prebuilt.tsv valide dans ce dossier : rien n'a été importé.")
                        return
                    }
                    try fm.createDirectory(at: psoDir, withIntermediateDirectories: true)
                    var failures: [String] = []
                    for name in selection.names {
                        let src = folder.appendingPathComponent(name)
                        let dst = psoDir.appendingPathComponent(name)
                        if src.resolvingSymlinksInPath().standardizedFileURL == dst.resolvingSymlinksInPath().standardizedFileURL {
                            continue
                        }
                        // copied next to it first, then put in place: a failed copy leaves the file that was there
                        let r: (found: [Bool], refusal: String?) = DLCImportStaging.importFile(src, to: dst,
                            place: { try fm.copyItem(at: $0, to: $1) }, check: { _ in ([true], nil) })
                        if let why = r.refusal { failures.append(why) }
                    }
                    if !failures.isEmpty {
                        psoBundleNote = String(localized: "Import pso_offline impossible : \(failures.joined(separator: ", "))")
                    } else {
                        psoBundleNote = String(localized: "\(selection.names.count) fichier(s) pso_offline importés (DM_PSO_BUNDLE actif au prochain lancement).")
                    }
                    refresh += 1
                } catch {
                    psoBundleNote = String(localized: "Import pso_offline impossible : \(error.localizedDescription)")
                }
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled {
                    psoBundleNote = String(localized: "Import pso_offline impossible : \(error.localizedDescription)")
                }
            }
        }
    }

    @ViewBuilder private var prewarmShareRow: some View {
        if PrewarmShare.psoUserURL(for: id) != nil {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Liste prewarm (pso_user.tsv)").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                        Text("Exporte ou partage les clés de pipelines filtrées (prewarm-filtered-v2).")
                            .font(Theme.body(11)).foregroundStyle(Theme.dim)
                    }
                    Spacer()
                    HStack(spacing: 6) {
                        Button {
                            let tid = id
                            Task {
                                // the read, the filter and the write of the list: off the main thread
                                let out = await Task.detached(priority: .userInitiated) { PrewarmShare.exportLocal(titleID: tid) }.value
                                switch out {
                                case .success(let r):
                                    prewarmShareNote = r.count == 1 ? String(localized: "Exporté : 1 pipeline valide (\(r.dropped) ignorés) dans prewarm-filtered-v2.tsv.")
                                        : String(localized: "Exporté : \(r.count) pipelines valides (\(r.dropped) ignorés) dans prewarm-filtered-v2.tsv.")
                                case .failure(let e):
                                    prewarmShareNote = e.localizedDescription
                                }
                            }
                        } label: {
                            Text("Exporter").font(Theme.body(11, .semibold))
                                .padding(.horizontal, 10).padding(.vertical, 6)
                                .background(Capsule().fill(Color.white.opacity(0.08)))
                                .foregroundStyle(Theme.text)
                        }
                        .buttonStyle(.plain)
                        if PrewarmShare.isOptedIn && !PrewarmShare.configuredEndpoint.isEmpty {
                            Button {
                                guard !prewarmUploading else { return }
                                prewarmUploading = true
                                Task {
                                    let out = await PrewarmShare.upload(titleID: id)
                                    await MainActor.run {
                                        prewarmUploading = false
                                        switch out {
                                        case .uploaded(let n):
                                            prewarmShareNote = n == 1 ? String(localized: "Envoyé : 1 pipeline prewarm.") : String(localized: "Envoyé : \(n) pipelines prewarm.")
                                        case .alreadyUploaded:
                                            prewarmShareNote = String(localized: "Déjà envoyé (liste identique).")
                                        case .disabled:
                                            prewarmShareNote = String(localized: "Partage prewarm désactivé dans Réglages.")
                                        case .invalidEndpoint:
                                            prewarmShareNote = String(localized: "URL inbox prewarm invalide.")
                                        case .noData:
                                            prewarmShareNote = String(localized: "Aucune ligne de pipeline valide à exporter.")
                                        case .failed(let msg):
                                            prewarmShareNote = String(localized: "Échec envoi prewarm : \(msg)")
                                        }
                                    }
                                }
                            } label: {
                                Text(prewarmUploading ? "Envoi…" : "Envoyer").font(Theme.body(11, .semibold))
                                    .padding(.horizontal, 10).padding(.vertical, 6)
                                    .background(Capsule().fill(Theme.accent.opacity(0.22)))
                                    .foregroundStyle(Theme.text)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                if !prewarmShareNote.isEmpty {
                    Text(prewarmShareNote).font(Theme.body(11)).foregroundStyle(Theme.dim)
                }
            }
            .padding(.vertical, 4)
        }
    }

    @ViewBuilder private var adviceBlock: some View {
        if let advice {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 10) {
                    Image(systemName: "sparkles").font(.system(size: 15, weight: .medium)).foregroundStyle(gameAccent).frame(width: 22)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(advice.title).font(Theme.body(15, .semibold)).foregroundStyle(Theme.text)
                        Text(advice.detail).font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 0)
                }
                Text("C'est un essai : après une partie d'au moins 90 s, l'app compare avec la précédente et te propose de garder ou de revenir.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                CapsuleButton(title: "Essayer ce conseil", symbol: "checkmark", kind: .secondary, height: 40, font: 14) {
                    let line = QualityAdvisor.apply(advice, to: id)
                    let wrote = advice.rows.allSatisfy { GameSettingsFile.value(id, $0.key) == $0.value }
                    if wrote {
                        SessionHistory.setTrial(advice.rows.map { "\($0.key)=\($0.value)" }.joined(separator: " "), titleID: id, documents: Engine.documents)
                    }
                    feedback = (wrote ? line : String(localized: "Le conseil n'a pas pu être écrit : le dossier du jeu est inaccessible."), wrote)
                    refresh += 1
                }
                .accessibilityIdentifier("advice-apply")
            }
            .padding(16)
            .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
        }
        if let feedback {
            Label(feedback.text, systemImage: feedback.ok ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .font(Theme.body(12, .medium)).foregroundStyle(feedback.ok ? Theme.ok : Theme.error)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}
