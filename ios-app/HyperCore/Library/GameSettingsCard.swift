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
        "framegen": ["off", "on", "perf", "ultra", "eco", "camera"],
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
        "present_direct": ["0", "1"],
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
        // the game's own memory in files (DM_GUEST_FILE), and uploaded textures idle for 30 s freed (DM_NVN_TEX_EVICT_IDLE): `auto` leaves the engine's rule
        "guest_file": ["auto", "1", "0"],
        "tex_evict": ["auto", "1", "0"],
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
        "no_bc_astc": ["auto", "all", "bc123", "bc1", "0"],
        "mem_purge_mb": ["0", "2048", "4096"],
        // HDR output (DM_HDR, passed through as a switch the game's launcher.json offers): 0 off, 1 SDR shown as HDR (BT.2446), 2 the game's own HDR, 3 the light the game's tone map hid
        "DM_HDR": ["0", "1", "2", "3"],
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
        // the quality settings an Unreal or Unity game turned down for the Switch (engine 0780): offered only when the build found them (`fixups:GAME_QUALITY`)
        "DM_GAME_QUALITY": ["0", "1", "2"],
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
    /// The screen showing the game effectively goes to 120 Hz (ProMotion, not Low Power Mode, not on a 60 Hz external display).
    static var screenIs120Hz: Bool { DynamicScaleGovernor.screenMaxHzForGame >= 120 }
    /// Whether « 40 » is offered for this game: its build has the 1/120 s step, or the screen is 120 Hz and the core asks for the engine's generic 40
    /// (`DM_FPS40_GENERIC=1` beside `DM_FPS_TARGET=40`, settings.rs `apply_preset`). The generic 40 is honoured only by the NVN games that present at the display's rate
    /// without an engine limiter; any other game keeps its own rate (the engine says so in its log), which the sheet says (`fps40IsGeneric`).
    static func supports40(_ id: String) -> Bool { screenIs120Hz }
    /// The build's own 40 (`fps40Games`): sure to apply.
    static func natively40(_ id: String) -> Bool { fps40Games.contains(id.uppercased()) }
    /// « 40 » is the engine's generic one here: it works on some games only.
    static func fps40IsGeneric(_ id: String) -> Bool { !natively40(id) }

    /// The build has a render-scale stub (`# RENDER_SCALE` in its fixups header): `DM_RENDER_SCALE` is honoured. nil before the first build.
    static func honoursRenderScale(_ id: String) -> Bool? {
        guard let header = UnrealGameDetector.fixupsHeader(titleID: id, documentsDir: Engine.documents) else { return nil }
        return UnrealGameDetector.fixupsRenderScaleMax(header) != nil
    }

    /// « 120 » is offered on a 120 Hz screen to a game checked at that speed (its table says `fps_max 120`); the engine runs any other at 60.
    static func supports120(_ id: String) -> Bool {
        screenIs120Hz && (UnrealGameDetector.gameTsvText(titleID: id, documentsDir: Engine.documents, bundleDir: Bundle.main.bundleURL)
            .map(UnrealGameDetector.gameTsvChecked120) ?? false)
    }

    /// « Auto » may choose 40: the build's own 40, or a 120 Hz screen and a game the engine's generic 40 holds (not one its table unlocks to 60: it stays at 60).
    static func autoTuneAllows40(_ id: String) -> Bool { screenIs120Hz && (natively40(id) || QualityAdvisor.allows40Advice(for: id)) }

    /// The chosen images per second when this game really gets them from the screen's 120 Hz: 40 (three refreshes an image) or 120; nil for 30, 60 and the game's own.
    static func rateOn120HzLink(_ id: String) -> String? {
        switch effective(id, "fps")?.value {
        case "120" where supports120(id): return "120"
        case "40" where screenIs120Hz && autoTuneAllows40(id): return "40"
        default: return nil
        }
    }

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
        // without a row, a profile or a fixed MetalFX mode brings its smaller size back: the steps up started again, session after session
        if v == "auto", let size = effectiveRenderScale(id), size < next { set(id, "render_scale", "1.0") }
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
        SettingsRowLogic.value(rows(id), key: key, older: legacyKeys[key])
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

    /// MetalFX is forced on at present when frame generation 2× « Perf. » / « Ultra » is selected (`DM_FRAMEGEN_SCALE < 1` turns MetalFX back on even for `off` / `metalfx_game`).
    static func metalFXImpliedByFramegen(_ id: String) -> Bool {
        guard let fg = effective(id, "framegen")?.value, fg == "perf" || fg == "ultra" else { return false }
        guard let up = effective(id, "upscaler")?.value else { return true }
        return up == "off" || up == "metalfx_game" || up == "metalfx_temporal"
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

    /// How a setting of the NVN renderer alone stands for this game (`LauncherRowLogic.nvnOnly`).
    static func nvnOnly(_ id: String, _ key: String) -> LauncherRowLogic.NVNOnly {
        LauncherRowLogic.nvnOnly(launcherJSON: launcherJSON(id), chosen: value(id, key))
    }

    /// The rows of the game's launcher.json by switch (`LauncherRowLogic`): the engine settings this game offers on this device; none before the first build.
    static func launcherRows(_ id: String) -> [String: LauncherRow] {
        LauncherRowLogic.rows(launcherJSON: launcherJSON(id))
    }

    /// Whether the game's language can be chosen yet, and why not.
    static func languageAvailability(_ id: String) -> GameLanguageLogic.Availability {
        GameLanguageLogic.availability(launcherJSON: launcherJSON(id))
    }

    /// The HDR modes this game offers (`GameHDRLogic.modes`): « du jeu » only when its launcher.json lists it.
    static func hdrModes(_ id: String) -> [String] {
        GameHDRLogic.modes(launcherJSON: launcherJSON(id))
    }

    /// Removes retired keys and migrates retired presets from a game's `settings.tsv` so an old saved value never keeps acting silently.
    /// Idempotent: touches disk only when a retired key or preset is actually present.
    @discardableResult
    static func cleanRetiredSettings(_ id: String) -> Bool {
        guard !id.isEmpty, let all = readRows(id) else { return false }
        let cleaned = RetiredGameSettingsLogic.clean(rows: all)
        guard cleaned.changed else { return false }
        do {
            try FileManager.default.createDirectory(at: Engine.gameDir(id), withIntermediateDirectories: true)
            let text = cleaned.rows.map { "\($0.0)\t\($0.1)" }.joined(separator: "\n") + (cleaned.rows.isEmpty ? "" : "\n")
            try text.write(to: url(id), atomically: true, encoding: .utf8)
            invalidateRowsCache(id)
            var parts: [String] = []
            if let from = cleaned.migratedFrom, let to = cleaned.migratedTo {
                parts.append("profil \(from) → \(to)")
            }
            if !cleaned.removedKeys.isEmpty {
                parts.append("remis en Auto : \(cleaned.removedKeys.joined(separator: ", "))")
            }
            RunJournal.app("réglages (\(id)) : \(parts.joined(separator: " ; "))")
            return true
        } catch {
            return false
        }
    }

    /// Clears a single key from every game's `settings.tsv` when the user updates its device-wide default in `SettingsHome`.
    static func clearRowAcrossGames(key: String) {
        let fm = FileManager.default
        guard let dirs = try? fm.contentsOfDirectory(at: Engine.gamesDir, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles]) else {
            return
        }
        for dir in dirs {
            let tid = dir.lastPathComponent
            guard !tid.isEmpty, fm.fileExists(atPath: url(tid).path) else { continue }
            remove(tid, keys: [key])
        }
    }

    /// The HDR mode, picture shape and device-wide play preferences this game boots with, as the engine's switches:
    /// cleans any retired rows first, then combines per-game choices with global `GlobalPlayPrefsLogic` defaults.
    /// The caller drops those `env.txt` names. `inset`: the window's safe area where the island or the notch is.
    static func playDefaults(_ id: String, window: CGSize, inset: CGFloat = 0) -> [(String, String)] {
        cleanRetiredSettings(id)
        var out = [(GameHDRLogic.key, effective(id, GameHDRLogic.key)?.value ?? GameHDRLogic.defaultMode(modes: hdrModes(id)))]
        let row = LauncherRowLogic.rows(launcherJSON: launcherJSON(id))[ScreenShapeLogic.key]
        if let shape = ScreenShapeLogic.engineValue(chosen: effective(id, ScreenShapeLogic.key)?.value, row: row, window: window) {
            out.append((ScreenShapeLogic.key, shape))
        }
        out += ScreenShapeLogic.wideSwitches(chosen: effective(id, "widescreen_aspect")?.value, picture: effective(id, "picture")?.value, pictureChosen: pictureChosen(id),
                                             header: UnrealGameDetector.fixupsHeader(titleID: id, documentsDir: Engine.documents), window: window, inset: inset)
        out += GlobalPlayPrefsLogic.engineEnv(global: AppSettings.string, perGame: { value(id, $0) })
        return out
    }

    /// « Cadrage de l'image » was picked by the player, not by « Format large » (which sets « Étirée » for the games that need it).
    static func pictureChosen(_ id: String) -> Bool { UserDefaults.standard.bool(forKey: "pictureChosen.\(id)") }
    static func notePictureChosen(_ id: String, _ on: Bool) {
        if on { UserDefaults.standard.set(true, forKey: "pictureChosen.\(id)") } else { UserDefaults.standard.removeObject(forKey: "pictureChosen.\(id)") }
    }

    /// The row says what the game does: « Étirée » goes once the build showed that « Format large » has no use for it.
    static func tidyPicture(_ id: String) {
        guard !pictureChosen(id), ScreenShapeLogic.needlessStretch(chosen: value(id, "widescreen_aspect"), picture: value(id, "picture"), build: wideBuild(id)) else { return }
        remove(id, keys: ["picture"])
    }

    /// What the last build did about « Format large ».
    static func wideBuild(_ id: String) -> ScreenShapeLogic.WideBuild {
        ScreenShapeLogic.wideBuild(header: UnrealGameDetector.fixupsHeader(titleID: id, documentsDir: Engine.documents))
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

    /// `ScreenShapeLogic.stretchGoesWithWide` for the rows this game has now.
    private static func stretchGoes(_ id: String, wideAfter: String?) -> Bool {
        ScreenShapeLogic.stretchGoesWithWide(before: value(id, "widescreen_aspect"), after: wideAfter, picture: value(id, "picture"), pictureChosen: pictureChosen(id))
    }

    @discardableResult
    static func replaceAll(_ id: String, basePreset: String, rows: [String: String]) -> Bool {
        guard readRows(id) != nil else { return false }  // the rows kept across profiles would be lost
        var lines = ["DM_PRESET\t\(basePreset)"]
        var rows = rows
        // the game's language and its touch controls are the player's, not a profile's: a profile applied keeps them
        let leftStretched = stretchGoes(id, wideAfter: rows["widescreen_aspect"])   // a picture the profile sets itself is applied
        for k in keptAcrossProfiles where rows[k] == nil && !(k == "picture" && leftStretched) {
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
        let base = RetiredGameSettingsLogic.migratePreset(profile.basePreset) ?? profile.basePreset
        return replaceAll(id, basePreset: base, rows: filtered)
    }

    @discardableResult
    static func applyBuiltInPreset(_ preset: String, to id: String) -> Bool {
        let old = self.preset(id)
        var clearKeys = Set(presetRows(old, for: id).keys)
            .union(presetRows(preset, for: id).keys)
        // « Standard » is the game's settings as they are, and sets no row of its own: the ones a custom profile or a hand left would stay behind « appliqué »
        if preset == "standard" { clearKeys.formUnion(allExplicitRows(id).keys) }
        if clearKeys.contains("widescreen_aspect"), stretchGoes(id, wideAfter: nil) { clearKeys.insert("picture") }
        _ = remove(id, keys: Array(clearKeys))
        return set(id, "DM_PRESET", preset)
    }

    static func presetDisplayName(_ key: String) -> String {
        switch key {
        case "memory", "performance_8gb": return String(localized: "Éco / Mémoire")
        case "quality_40": return String(localized: "Fluide 40")
        case "coolboost": return "CoolBoost"
        case "turbo_fps": return String(localized: "Turbo FPS")
        default: return String(localized: "Standard")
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
                        write(opt.0)
                        isImplied = implied?() == true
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
        .onAppear { (value, fromProfile) = read(); isImplied = implied?() == true }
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
    /// `save.users` refused the last name: the field shows the one that is really there
    @State private var unsaved = false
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
                        write(nil)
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
            if unsaved {
                Text("Nom non enregistré : save.users est abîmé ou ne peut pas être écrit.")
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
        unsaved = false
    }

    private func write(_ name: String?) {
        if AccountUsersLogic.setNickname(name, for: slot, in: Engine.gameDir(id)) {
            unsaved = false
        } else {
            reload()
            unsaved = true
        }
    }

    private func commit() {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            invalid = false
            text = ""
            write(nil)
            return
        }
        guard AccountUsersLogic.isValidNickname(trimmed) else {
            invalid = true
            return
        }
        invalid = false
        text = trimmed
        write(trimmed)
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
        .init(key: "memory", title: "Éco / Mémoire", line: "30 images/s, 3D à moitié taille (si gérée), textures et shaders allégés"),
        .init(key: "quality_40", title: "Fluide 40", line: "40 images/s, MetalFX qualité"),
    ]

    private var profiles: [Profile] {
        Self.coreProfiles.filter { p in
            guard GameSettingsFile.accepts(key: "DM_PRESET", value: p.key) else { return false }
            if p.key == "quality_40" { return GameSettingsFile.supports40(id) || value == "quality_40" }
            return true
        }
    }

    private var activeCustomID: String? {
        guard !customProfiles.isEmpty, let support, support.id == id else { return nil }
        let base = GameSettingsFile.preset(id)
        let baseRows = GameSettingsFile.presetRows(base, for: id)
        let eff = GameSettingsFile.allEffectiveRows(id)
        let s40 = GameSettingsFile.supports40(id)
        let s2 = GameSettingsFile.supportsSwitch2(id)
        let sdyn = GameSettingsFile.supportsDynamicResolution(id)
        return customProfiles.first {
            CustomProfilesStore.matches(
                profile: $0,
                basePreset: base,
                basePresetRows: baseRows,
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
            value = RetiredGameSettingsLogic.migratePreset(cp.basePreset) ?? cp.basePreset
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
    /// `GameSettingsFile.honoursRenderScale`, which reads files: nil before a build
    @Published var honoursScale: Bool?
    @Published var gfxFeatures = GameGfxFeatures(
        hasRuntimeFile: false,
        shadows: true, trilinear: true, aniso: true,
        tess: false, geo: false, bloom: false, cubemap: false
    )
    private var loadedID: String?

    func loadIfNeeded(id: String) {
        guard loadedID != id else { return }
        loadedID = id
        honoursScale = nil
        let docs = Engine.documents
        let bundle = Bundle.main.bundleURL
        Task.detached(priority: .userInitiated) {
            let ue = UnrealGameDetector.isUnreal(titleID: id, documentsDir: docs, bundleDir: bundle)
            let gfx = GameGfxFeatureDetector.detect(titleID: id, documentsDir: docs, bundleDir: bundle)
            let scale = UnrealGameDetector.fixupsHeader(titleID: id, documentsDir: docs).map { UnrealGameDetector.fixupsRenderScaleMax($0) != nil }
            await MainActor.run {
                // a slow detection of the game shown before must not overwrite this one's
                guard self.loadedID == id else { return }
                self.supportsUnreal = ue
                self.gfxFeatures = gfx
                self.honoursScale = scale
            }
        }
    }
}

/// The file work of the card's three imports, run off the main actor (a `pso/` folder may weigh hundreds of MB).  Each takes and gives back the picked
/// item's security scope itself, copies beside the file before it takes its place (`DLCImportStaging`), and answers with what to say under its row and
/// whether the game's folder changed.
enum GameShaderImports {
    /// `glslc_play.json` is a list of paths: anything bigger is not one.
    static let maxPlayListBytes = 16 << 20

    typealias Answer = (note: String, changed: Bool)

    /// One file, copied aside and then put in place (never loaded in memory): nil, or why not.
    nonisolated private static func copy(_ src: URL, to dst: URL) -> String? {
        let fm = FileManager.default
        let r: (found: [Bool], refusal: String?) = DLCImportStaging.importFile(src, to: dst,
            place: { try fm.copyItem(at: $0, to: $1) }, check: { _ in ([true], nil) })
        return r.refusal
    }

    nonisolated static func playList(_ url: URL, to playURL: URL) -> Answer {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let src = url.resolvingSymlinksInPath()
        do {
            guard let size = try src.resourceValues(forKeys: [.fileSizeKey]).fileSize, size <= maxPlayListBytes else {
                return (String(localized: "Import glslc_play.json impossible : \(String(localized: "fichier trop gros ou illisible"))"), false)
            }
            try FileManager.default.createDirectory(at: playURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        } catch {
            return (String(localized: "Import glslc_play.json impossible : \(error.localizedDescription)"), false)
        }
        if let why = copy(src, to: playURL) { return (String(localized: "Import glslc_play.json impossible : \(why)"), false) }
        return (String(localized: "glslc_play.json importé. Reconstruis les shaders pour l'utiliser."), true)
    }

    nonisolated static func vkCapture(_ folder: URL, into capDir: URL) -> Answer {
        let scoped = folder.startAccessingSecurityScopedResource()
        defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
        let fm = FileManager.default
        do {
            let entries = try fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])
            let spvs = entries.filter { $0.pathExtension.lowercased() == "spv" }
            guard !spvs.isEmpty else { return (String(localized: "Aucun fichier .spv trouvé dans ce dossier."), false) }
            try fm.createDirectory(at: capDir, withIntermediateDirectories: true)
            for (done, src) in spvs.enumerated() {
                if let why = copy(src, to: capDir.appendingPathComponent(src.lastPathComponent)) {
                    return (String(localized: "Import vk_capture impossible : \(why)"), done > 0)
                }
            }
            return (String(localized: "\(spvs.count) shader(s) .spv importés. Reconstruis les shaders pour les compiler."), true)
        } catch {
            return (String(localized: "Import vk_capture impossible : \(error.localizedDescription)"), false)
        }
    }

    nonisolated static func psoBundle(_ folder: URL, into psoDir: URL) -> Answer {
        let scoped = folder.startAccessingSecurityScopedResource()
        defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
        let fm = FileManager.default
        do {
            let entries = try fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.fileSizeKey], options: [.skipsHiddenFiles])
            // checked before anything is copied: empty files and a prebuilt.tsv that is not the host's stamp are left out
            let described = entries.map { url -> ShaderPrepPolicy.PsoImportEntry in
                let size = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
                let text = url.lastPathComponent.lowercased() == "prebuilt.tsv" ? (try? String(contentsOf: url, encoding: .utf8)) : nil
                return ShaderPrepPolicy.PsoImportEntry(name: url.lastPathComponent, size: size, text: text)
            }
            let selection = ShaderPrepPolicy.psoImportSelection(described)
            guard !selection.names.isEmpty else { return (String(localized: "Aucun fichier .mtl4a ou prebuilt.tsv trouvé dans ce dossier."), false) }
            guard selection.active else {
                return (String(localized: "Aucune archive .mtl4a ni prebuilt.tsv valide dans ce dossier : rien n'a été importé."), false)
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
                if let why = copy(src, to: dst) { failures.append(why) }
            }
            if !failures.isEmpty { return (String(localized: "Import pso_offline impossible : \(failures.joined(separator: ", "))"), true) }
            return (String(localized: "\(selection.names.count) fichier(s) pso_offline importés (DM_PSO_BUNDLE actif au prochain lancement)."), true)
        } catch {
            return (String(localized: "Import pso_offline impossible : \(error.localizedDescription)"), false)
        }
    }
}

/// « Réglages de ce jeu »: Essentiel, then Avancé (grouped & merged), then Expérimental (collapsed), then advice.
struct GameSettingsCard: View {
    let id: String
    @StateObject private var vm = GameSettingsViewModel()
    @State private var advancedOpen = false
    @State private var experimentalOpen = false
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

    /// A row of a setting the engine reads in its NVN renderer only: an OpenGL or Vulkan game is not offered what would do nothing.
    private func nvnRow(_ label: LocalizedStringKey, caption: LocalizedStringKey, key: String, fallback: String, _ options: [(String, LocalizedStringKey)]) -> AnyView {
        switch GameSettingsFile.nvnOnly(id, key) {
        case .offered: return row(label, caption: caption, key: key, fallback: fallback, options)
        case .inert: return row(label, caption: "Sans effet sur ce jeu, qui dessine en OpenGL ou Vulkan.", key: key, fallback: fallback, options)
        case .hidden: return AnyView(EmptyView())
        }
    }

    private var searching: Bool { !SettingsSearchLogic.words(query).isEmpty }

    /// A setting of the card: always there without a search, else only when its title, its explanation, its choices or its keys match.
    @ViewBuilder private func found<V: View>(_ label: LocalizedStringKey, _ caption: LocalizedStringKey? = nil,
                                             options: [(String, LocalizedStringKey)] = [], key: String = "",
                                             aliases: [String] = [], @ViewBuilder _ content: () -> V) -> some View {
        if !searching {
            content()
        } else if SettingsSearchLogic.matches(query, texts: label.searchTexts + (caption?.searchTexts ?? []) + [key] + aliases
            // « Oui », « Non » and « Auto » are on nearly every row: they would find everything
            + options.filter { !["0", "1", "on", "off", "auto"].contains($0.0) }.flatMap { $0.1.searchTexts }) {
            content().preference(key: SettingsMatchCount.self, value: 1)
        }
    }

    /// A « Segmented » bound to several rows at once, searchable like the others.
    private func boundRow(_ label: LocalizedStringKey, caption: LocalizedStringKey, aliases: [String] = [],
                          options: [(String, LocalizedStringKey)], selection: Binding<String>) -> some View {
        found(label, caption, options: options, aliases: aliases) { Segmented(label: label, caption: caption, options: options, selection: selection) }
    }

    /// A merged control whose primary path is NVN-only: hidden on OpenGL/Vulkan unless Unreal or explicitly chosen.
    private func nvnBoundRow(_ label: LocalizedStringKey, caption: LocalizedStringKey, key: String, allowNonNVN: Bool = false,
                             aliases: [String] = [], options: [(String, LocalizedStringKey)], selection: Binding<String>) -> AnyView {
        if allowNonNVN {
            return AnyView(boundRow(label, caption: caption, aliases: aliases, options: options, selection: selection))
        }
        switch GameSettingsFile.nvnOnly(id, key) {
        case .offered:
            return AnyView(boundRow(label, caption: caption, aliases: aliases, options: options, selection: selection))
        case .inert:
            return AnyView(boundRow(label, caption: "Sans effet sur ce jeu, qui dessine en OpenGL ou Vulkan.", aliases: aliases, options: options, selection: selection))
        case .hidden:
            return AnyView(EmptyView())
        }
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

    /// « HDR »'s choices: « Lumières » and « Du jeu » only for a game whose launcher.json lists them (`3`, `2`).
    private var hdrOptions: [(String, LocalizedStringKey)] {
        var out: [(String, LocalizedStringKey)] = [(GameHDRLogic.off, "Non"), (GameHDRLogic.toneMap, "Auto")]
        if GameSettingsFile.hdrModes(id).contains(GameHDRLogic.scene) { out.append((GameHDRLogic.scene, "Lumières")) }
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
            lines.append(String(localized: "2× Perf. et 2× Ultra activent MetalFX en présentation même sur « Aucun » ou « Du jeu »."))
        } else if mode == "metalfx_auto" {
            lines.append(String(localized: "Auto : la résolution suit la charge, dans les bornes du jeu. Seuls Ocarina of Time et NieR:Automata savent le faire ; ailleurs, MetalFX agrandit sans changer la taille de la 3D."))
        } else if mode == "metalfx_game" {
            lines.append(String(localized: "« Du jeu » remplace l'upscaler interne du jeu par MetalFX en une seule passe et coupe la seconde passe de présentation (~3 ms GPU gagnés)."))
            lines.append(String(localized: "2× Perf. et 2× Ultra activent MetalFX en présentation même sur « Aucun » ou « Du jeu »."))
        } else {
            lines.append(String(localized: "Dessine en plus petit puis agrandit (jeux compatibles) : plus fluide, un peu moins net."))
            if mode == nil || mode == "off" {
                lines.append(String(localized: "2× Perf. et 2× Ultra activent MetalFX en présentation même sur « Aucun » ou « Du jeu »."))
            }
        }
        if mode == "metalfx_auto", scale == nil {
            // no fixed size: nothing to print
        } else if let scale, mode != nil, mode != "off", !UnrealGameDetector.scaleIsIgnored(honoured: vm.honoursScale, scale: scale) {
            let size = pct(scale)
            lines.append(String(localized: "3D rendue à \(size) % de la taille du jeu, pour les jeux qui acceptent une taille de rendu."))
        }
        return LocalizedStringKey(lines.joined(separator: "\n"))
    }

    /// Under a setting that asks for a 3D size this build does not take: the choice did nothing and nothing said so (a DARK SOULS player at 1080p on a phone too hot, 28/12/2026).
    @ViewBuilder private func ignoredScaleNotice(_ scale: Double?) -> some View {
        if !searching, UnrealGameDetector.scaleIsIgnored(honoured: vm.honoursScale, scale: scale) {
            let tip = GameSettingsFile.effective(id, "mode")?.value == "handheld" ? "" : " " + String(localized: "Pour l'alléger, essaie le mode de la console « Portable ».")
            Label {
                Text(verbatim: String(localized: "Ce jeu garde sa propre taille d'image : ce réglage ne réduit pas la 3D et n'allège pas le GPU.") + tip)
            } icon: {
                Image(systemName: "exclamationmark.triangle.fill")
            }
            .font(Theme.body(11, .medium))
            .foregroundStyle(Theme.warn)
            .fixedSize(horizontal: false, vertical: true)
        }
    }

    /// The size the MetalFX row asks for: none on « Aucun », where the size row speaks for itself.
    private var upscalerScale: Double? {
        guard let mode = GameSettingsFile.effective(id, "upscaler")?.value, mode != "off" else { return nil }
        return GameSettingsFile.effectiveRenderScale(id)
    }

    /// « Affichage direct »: what it does, then the player's own settings beside which it does nothing.
    private func directPresentCaption() -> LocalizedStringKey {
        var lines = [String(localized: "Le jeu dessine directement dans l'image de l'écran, sans la dernière copie : jusqu'à 1,5 ms de GPU en moins par image, donc un peu moins de chaleur. Nouveau, pas encore mesuré sur iPhone : coupe-le si l'image saccade.")]
        let hdr = GameSettingsFile.screenSupportsHDR
            ? GameSettingsFile.effective(id, GameHDRLogic.key)?.value ?? GameHDRLogic.defaultMode(modes: GameSettingsFile.hdrModes(id)) : nil
        let blockers = DirectPresentLogic.blockers(hdr: hdr, rate: GameSettingsFile.rateOn120HzLink(id)) { GameSettingsFile.effective(id, $0)?.value }
        if !blockers.isEmpty {
            let names = blockers.map { b -> String in
                switch b {
                case .hdr: return String(localized: "HDR")
                case .framegen: return String(localized: "Frame generation")
                case .metalFX: return String(localized: "Upscaling MetalFX")
                case .latency: return String(localized: "Présentation & latence")
                case .picture: return String(localized: "Netteté, couleurs, filtre, lissage ou cadrage")
                case .rate(let fps): return String(localized: "\(fps) i/s")
                }
            }.joined(separator: ", ")
            lines.append(String(localized: "Sans effet tant que ces réglages sont actifs : \(names)."))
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

    /// « Format large »: the listed formats and, on an iPad or an iPhone wider than 16:9, the screen's own, unless the game follows the screen by itself (« Forme de l'image »).
    private var widescreenOptions: [(String, LocalizedStringKey)] {
        var out: [(String, LocalizedStringKey)] = [("off", "Non")]
        if GameSettingsFile.launcherRows(id)[ScreenShapeLogic.key] == nil,
           let ratio = ScreenShapeLogic.widescreenValue(screen: UIScreen.main.nativeBounds.size) {
            out.append((ScreenShapeLogic.screenChoice(stored: GameSettingsFile.value(id, "widescreen_aspect"), here: ratio), "Écran"))
        }
        out += [("16:10", "16:10"), ("19.5:9", "19.5:9"), ("21:9", "21:9")]
        return out
    }

    /// The game still draws in a 16:9 image: its proportions are right once that image is stretched to the screen; without the wider format the stretch goes.
    /// A game known to draw the sides itself needs none (`ScreenShapeLogic.wideSwitches` sees to it for one the first build finds).
    private func widescreenChosen() {
        var draws = false
        if case .drawn = GameSettingsFile.wideBuild(id) { draws = true }
        GameSettingsFile.notePictureChosen(id, false)
        if let v = GameSettingsFile.value(id, "widescreen_aspect"), v != "off", !draws {
            GameSettingsFile.set(id, "picture", "stretch")
        } else if GameSettingsFile.value(id, "picture") == "stretch" {
            GameSettingsFile.remove(id, keys: ["picture"])
        }
        refresh += 1
    }

    /// The line under « Format large »: what it does, then what the last build found in this game.
    private func widescreenCaption() -> LocalizedStringKey {
        let chosen = GameSettingsFile.value(id, "widescreen_aspect")
        let build = GameSettingsFile.wideBuild(id)
        if ScreenShapeLogic.widescreenIsStretched(chosen: chosen, build: build) {
            return LocalizedStringKey(String(localized: "Dans ce jeu, l'image 16:9 est étirée à la forme choisie (Cadrage : « Étirée »). Cette forme est fixée au build pour tous les écrans, télé comprise."))
        }
        var lines = [String(localized: "Le jeu montre plus de décor sur les côtés, à la forme de l'écran où il s'affiche, au lieu des bandes noires (expérimental, selon le jeu). Une télé 16:9 garde le 16:9. L'image a jusqu'à 22 % de pixels en plus : plus de travail pour le GPU, plus de chaleur. Nécessite de reconstruire le jeu (étape 2).")]
        if let v = chosen, v != "off" {
            switch build {
            case .drawn where (ScreenShapeLogic.ratio(v) ?? 0) <= ScreenShapeLogic.wideFrom: lines.append(String(localized: "À cette forme, l'image de ce jeu reste en 16:9."))
            case .drawn: lines.append(String(localized: "Ce jeu dessine lui-même les côtés. L'image évite l'encoche et les coins arrondis ; « Remplie » (Cadrage de l'image) va jusqu'aux bords. S'il refuse, il revient tout seul en 16:9."))
            case .stretched: break
            case .nothing: lines.append(String(localized: "Rien n'a pu être élargi dans ce jeu : son image reste en 16:9."))
            case .unknown: break
            }
        }
        return LocalizedStringKey(lines.joined(separator: "\n"))
    }

    /// The rows shown first, without opening anything.
    @ViewBuilder private func essentialRows(_ lr: [String: LauncherRow]) -> some View {
        found("Langue du jeu", key: GameLanguageLogic.key) { GameLanguagePicker(id: id) }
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
        ignoredScaleNotice(upscalerScale)
        engineRow("Qualité du jeu", caption: "Remonte les réglages que le jeu a baissés pour la Switch : objets lointains, distance d'affichage, ombres, bords lissés. Plus de travail pour le GPU, plus de chaleur, un peu plus de mémoire. Si le jeu ralentit, chauffe ou manque de mémoire, ses réglages d'origine reviennent tout seuls.",
                  env: "DM_GAME_QUALITY", rows: lr, [("0", "Switch"), ("1", "Élevée"), ("2", "Maximale")])
        row("Mode de la console", caption: inGame(.consoleMode), key: "mode", fallback: "auto", [("auto", "Auto"), ("handheld", "Portable"), ("docked", "Dock")])
        // DM_DISPLAY_RES needs DM_OPMODE=1: the TV resolution counts only docked
        if LauncherRowLogic.docked(mode: GameSettingsFile.effective(id, "mode")?.value, rows: lr) {
            engineRow("Résolution TV", caption: "La résolution de télé que le jeu croit avoir en mode Dock. Plus haut : plus de pixels, plus lent et plus chaud.",
                      env: "DM_DISPLAY_RES", rows: lr, [("auto", "Auto"), ("720", "720p"), ("1080", "1080p"), ("1440", "1440p"), ("2160", "4K")])
        }
        if GameSettingsFile.screenSupportsHDR {
            row("HDR", caption: "Image plus lumineuse sur un écran HDR. Activé par défaut. « Auto » éclaircit toute l'image, menus compris. « Lumières » (nouveau, à essayer) n'éclaircit que les vraies lumières du jeu, comme le soleil, le feu ou les reflets : les menus et les textes gardent leur blanc normal. Si le jeu n'a pas de lumière plus forte que le blanc, l'image reste normale. Si le moteur ne les trouve pas, ou avec la frame generation, « Auto » prend le relais. « Du jeu » utilise le HDR que le jeu dessine lui-même (seulement les jeux qui le gèrent). Consomme un peu plus de batterie. S'applique au prochain lancement.",
                key: GameHDRLogic.key, fallback: GameHDRLogic.defaultMode(modes: GameSettingsFile.hdrModes(id)),
                hdrOptions)
        }
        row("Cadrage de l'image", caption: "« Ajustée » : toute l'image, avec des bandes noires si l'écran n'a pas sa forme. « Remplie » : tout l'écran, les bords de l'image sont coupés. « Étirée » : toute l'image sur tout l'écran, un peu déformée. Se change aussi pendant la partie.",
            key: "picture", fallback: "fit", after: { GameSettingsFile.notePictureChosen(id, true) }, [("fit", "Ajustée"), ("fill", "Remplie"), ("stretch", "Étirée")])
        // iPadOS lets no app that can share the screen choose its orientation (`GameOrientation.mask`)
        if UIDevice.current.userInterfaceIdiom != .pad {
            row("Orientation de l'écran", caption: "Verrouille l'orientation du jeu en paysage ou en portrait, ou suit l'appareil (DM_ROTATION).",
                key: "rotation", fallback: "auto", [("auto", "Auto"), ("landscape", "Paysage"), ("portrait", "Portrait")])
        }
        engineRow("Forme de l'image", caption: "Le jeu dessine une image à la forme de l'écran au lieu du 16:9. Plus haute : plus de pixels, un peu plus de GPU et de chaleur. « Portrait plein » étend l'image en portrait jusqu'en haut de l'écran.",
                  env: "DM_SCREEN_ASPECT", rows: lr,
                  [("auto", "Écran"), ("portrait-full", "Portrait plein"), ("1.43", "1,43:1"), ("0", "16:9")])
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
        row("Multijoueur local", caption: "Joue avec d'autres appareils sur le même Wi-Fi (modes LAN et sans fil local du jeu). iOS demande l'accès au réseau local au lancement ; si tu l'as refusé, réactive Réseau local dans les Réglages iOS de l'app.",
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
        DisclosureHeader(title: "Avancé", subtitle: "Qualité 3D, shaders, mémoire et chaleur", open: $advancedOpen)
            .accessibilityIdentifier("game-settings-advanced")
        if advancedOpen {
            Hairline()
            VStack(alignment: .leading, spacing: 16) { advancedRows }.padding(16)
        }
        Hairline()
        DisclosureHeader(title: "Expérimental", subtitle: ExportedGame.isPlayer ? "FrameGen, Metal 4, effets GPU" : "FrameGen, Metal 4, format large, effets GPU", tint: Theme.warn, open: $experimentalOpen)
            .accessibilityIdentifier("game-settings-experimental")
        if experimentalOpen {
            Hairline()
            VStack(alignment: .leading, spacing: 16) { experimentalRows(lr) }.padding(16)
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
                            advancedRows
                            experimentalRows(lr)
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
                Text("Les réglages s'appliquent au prochain lancement du jeu. Les commandes par jeu sont dans « Commandes », et l'audio ou les manettes globales dans Réglages.").font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
        .onAppear {
            GameSettingsFile.cleanRetiredSettings(id)
            GameSettingsFile.tidyPicture(id)
            refresh += 1
            vm.loadIfNeeded(id: id)
            advice = QualityAdvisor.recommend(for: id)
            // which engine entry points exist: the captions say « en direct », « au prochain lancement » or « non exporté par ce moteur »
            HostSurfaceProbe.refresh { _, _ in capsProbe += 1 }
            loadHistory()
        }
        .onChange(of: id) { _, newID in
            GameSettingsFile.cleanRetiredSettings(newID)
            GameSettingsFile.tidyPicture(newID)
            vm.loadIfNeeded(id: newID)
            advice = QualityAdvisor.recommend(for: newID)
            loadHistory()
        }
        .onChange(of: refresh) { _, _ in advice = QualityAdvisor.recommend(for: id) }
        .onReceive(NotificationCenter.default.publisher(for: .NSProcessInfoPowerStateDidChange).receive(on: DispatchQueue.main)) { _ in
            refresh += 1
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didBecomeActiveNotification).receive(on: DispatchQueue.main)) { _ in
            refresh += 1
        }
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

    private static func signed(_ v: Double) -> String { (v >= 0 ? "+" : "−") + String(format: "%.1f", locale: .current, abs(v)) }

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
                Text(String(localized: "Images par seconde : \(String(format: "%.1f", locale: .current, c.before.avgFps)) → \(String(format: "%.1f", locale: .current, c.after.avgFps)) (\(Self.signed(c.fpsDelta)))"))
                    .font(Theme.body(12)).foregroundStyle(Theme.muted)
                if let g = c.gpuDelta, let b = c.before.avgGpuMs, let a = c.after.avgGpuMs {
                    Text(String(localized: "GPU : \(String(format: "%.1f", locale: .current, b)) → \(String(format: "%.1f", locale: .current, a)) ms (\(Self.signed(g)))")).font(Theme.body(12)).foregroundStyle(Theme.muted)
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
            let cleaned = RetiredGameSettingsLogic.clean(rows: rows.map { ($0.key, $0.value) })
            rows = Dictionary(cleaned.rows, uniquingKeysWith: { _, last in last })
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

    private func applyMergedPlan(_ plan: (set: [(String, String)], remove: [String])) {
        if !plan.remove.isEmpty { GameSettingsFile.remove(id, keys: plan.remove) }
        for (k, v) in plan.set { GameSettingsFile.set(id, k, v) }
        refresh += 1
    }

    private var textureQualitySelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.TextureQualityMode.read(
                    mipSkip: GameSettingsFile.effective(id, "mip_skip")?.value,
                    lodBias: GameSettingsFile.effective(id, "lod_bias")?.value,
                    lodBiasAuto: GameSettingsFile.effective(id, "lod_bias_auto")?.value,
                    ueLodBias: GameSettingsFile.effective(id, "ue_lod_bias")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.TextureQualityMode(rawValue: raw) else { return }
                let forces = GameSettingsFile.presetRows(GameSettingsFile.preset(id), for: id)["mip_skip"] != nil
                applyMergedPlan(MergedSettings.TextureQualityMode.write(mode, isUnreal: vm.supportsUnreal, profileForcesMipSkip: forces))
            }
        )
    }

    private var anisoSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.AnisoMode.read(
                    aniso: GameSettingsFile.effective(id, "aniso")?.value,
                    anisoCap: GameSettingsFile.effective(id, "aniso_cap")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.AnisoMode(rawValue: raw) else { return }
                applyMergedPlan(MergedSettings.AnisoMode.write(mode))
            }
        )
    }

    private var imageFilterSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.ImageFilterMode.read(
                    presentAA: GameSettingsFile.effective(id, "present_aa")?.value,
                    presentSharp: GameSettingsFile.effective(id, "present_sharp")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.ImageFilterMode(rawValue: raw) else { return }
                applyMergedPlan(MergedSettings.ImageFilterMode.write(mode))
            }
        )
    }

    private var shaderPrepSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.ShaderPrepMode.read(
                    prewarm: GameSettingsFile.effective(id, "prewarm")?.value,
                    prefetch: GameSettingsFile.effective(id, "shader_prefetch")?.value,
                    psoHead: GameSettingsFile.effective(id, "pso_head")?.value,
                    psoNoWait: GameSettingsFile.effective(id, "pso_nowait")?.value,
                    psoNoWaitMs: GameSettingsFile.effective(id, "pso_nowait_ms")?.value,
                    psoWarmMax: GameSettingsFile.effective(id, "pso_warm_max")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.ShaderPrepMode(rawValue: raw) else { return }
                let forces = GameSettingsFile.presetRows(GameSettingsFile.preset(id), for: id)["prewarm"] != nil
                applyMergedPlan(MergedSettings.ShaderPrepMode.write(mode, profileForcesPrewarm: forces))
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
                applyMergedPlan(MergedSettings.PresentLatencyMode.write(mode))
            }
        )
    }

    private var thermalSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.ThermalMode.read(
                    thermalCap: GameSettingsFile.effective(id, "thermal_cap")?.value,
                    heatGears: GameSettingsFile.effective(id, "heat_gears")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.ThermalMode(rawValue: raw) else { return }
                applyMergedPlan(MergedSettings.ThermalMode.write(mode))
            }
        )
    }

    private var gpuReliefSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.GpuEffectsReliefMode.read(
                    skipShadows: GameSettingsFile.effective(id, "skip_shadows")?.value,
                    noTrilinear: GameSettingsFile.effective(id, "no_trilinear")?.value,
                    skipTess: GameSettingsFile.effective(id, "skip_tess")?.value,
                    skipGeo: GameSettingsFile.effective(id, "skip_geo")?.value,
                    skipBloom: GameSettingsFile.effective(id, "skip_bloom")?.value,
                    skipCubemap: GameSettingsFile.effective(id, "skip_cubemap")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.GpuEffectsReliefMode(rawValue: raw) else { return }
                applyMergedPlan(MergedSettings.GpuEffectsReliefMode.write(mode))
            }
        )
    }

    /// True when SDR color profiles can actually take effect (HDR is off or unavailable on this screen).
    private var sdrColorAvailable: Bool {
        guard GameSettingsFile.screenSupportsHDR else { return true }
        let hdr = GameSettingsFile.effective(id, GameHDRLogic.key)?.value ?? GameHDRLogic.defaultMode(modes: GameSettingsFile.hdrModes(id))
        return hdr == GameHDRLogic.off
    }

    /// The frame rate row's caption: with a generic 40 on offer, say it works on some games only.
    private var fpsCaption: LocalizedStringKey {
        guard GameSettingsFile.supports40(id), GameSettingsFile.fps40IsGeneric(id) else { return inGame(.fpsCap) }
        return LocalizedStringKey(inGameText(.fpsCap) + "\n" + String(localized: "40 sur écran 120 Hz : seulement certains jeux le prennent (les autres gardent leur cadence) ; un jeu dont la logique est calée sur 30/60 peut tourner plus lentement."))
    }

    @ViewBuilder private var advancedRows: some View {
        let rows = GameSettingsFile.allEffectiveRows(id)
        let superOn = GameSettingsFile.supportsSupersample(id) || ["1.25", "1.5", "2.0"].contains(rows["render_scale"] ?? "")
        subHeader("Qualité & 3D")
        row("Taille de la 3D",
            caption: superOn
                ? "Fixe la taille du rendu 3D, avec ou sans MetalFX. Au-delà de 100 % (suréchantillonnage) : image plus fine mais beaucoup plus de GPU, de chaleur et de mémoire."
                : "Fixe la taille du rendu 3D, avec ou sans MetalFX (un mode MetalFX la fixe déjà, et ce réglage l'emporte s'il est posé après). Pour les jeux qui acceptent une taille de rendu.",
            key: "render_scale", fallback: "auto", after: { refresh += 1 },
            [("auto", "Auto"), ("1.0", "100 %"), ("0.75", "75 %"), ("0.67", "67 %"), ("0.5", "50 %"), ("0.4", "40 %"), ("0.33", "33 %")]
                + (superOn ? [("1.25", "125 %"), ("1.5", "150 %"), ("2.0", "200 %")] : []))
        ignoredScaleNotice(GameSettingsFile.effective(id, "render_scale").flatMap { Double($0.value) })
        if GameSettingsFile.supportsSwitch2(id) {
            row("Échelle graphique Switch 2", caption: "Réduit le budget GPU natif des jeux Switch 2 (80 % ou Éco) : moins de bande passante mémoire et de chauffe.",
                key: "gfx_scale", fallback: "0", [("0", "100 %"), ("1", "80 %"), ("2", "Éco")])
        }
        nvnBoundRow(
            "Qualité des textures",
            caption: "Auto : réglages du jeu. Haute : garde les textures nettes même en échelle réduite. Normale ou Basse : allège les textures (mipmaps et LOD) pour économiser RAM et GPU.",
            key: "mip_skip",
            allowNonNVN: vm.supportsUnreal,
            aliases: ["mip_skip", "lod_bias", "lod_bias_auto", "ue_lod_bias", "textures réduites", "lod"],
            options: [("auto", "Auto"), ("high", "Haute"), ("normal", "Normale"), ("low", "Basse")],
            selection: textureQualitySelection
        )
        nvnBoundRow(
            "Filtrage anisotrope",
            caption: "Auto : choix du jeu. 4× à 16× rend les sols et textures en angle rasant plus nets. 1× ou 2× plafonne le filtrage pour économiser de la bande passante mémoire.",
            key: "aniso",
            aliases: ["aniso", "aniso_cap", "anisotropie"],
            options: [("auto", "Auto"), ("1", "1×"), ("2", "2×"), ("4", "4×"), ("8", "8×"), ("16", "16×")],
            selection: anisoSelection
        )
        boundRow(
            "Netteté & lissage",
            caption: LocalizedStringKey(String(localized: "Lissage (FXAA) adoucit les bords en escalier ; Netteté (RCAS) accentue les détails fins de l'image.") + "\n" + inGameText(.sharpness)),
            aliases: ["present_aa", "present_sharp", "fxaa", "rcas"],
            options: [("auto", "Auto"), ("smooth", "Lissage"), ("sharp_soft", "Netteté douce"), ("sharp_strong", "Netteté forte"), ("both", "Les deux")],
            selection: imageFilterSelection
        )
        if searching || sdrColorAvailable {
            row("Couleurs", caption: "« Plage complète » corrige les jeux délavés (plage 16–235 étendue à 0–255). « Vif » sature pour les écrans OLED, « Cinéma » adoucit. Disponible uniquement quand le HDR est désactivé.",
                key: "present_color", fallback: "off", [("off", "Non"), ("neutral", "Plage complète"), ("vivid", "Vif (OLED)"), ("cinema", "Cinéma (doux)")])
        }
        row("Style 2D rétro", caption: "Pour jeux 2D/rétro : pixels nets (agrandissement entier), grille LCD ou écran CRT. Coupe MetalFX, le lissage et la netteté tant qu'il est actif.",
            key: "present_filter", fallback: "off", [("off", "Non"), ("integer", "Pixels nets"), ("lcd", "LCD"), ("crt", "CRT")])
        if vm.supportsUnreal {
            row("Pool textures Unreal Engine", caption: "Uniquement pour les jeux Unreal Engine (sans effet ailleurs) : agrandit r.Streaming.PoolSize pour éviter les textures floues. Prudence au-delà de 512–768 Mo sur iPhone 8 Go.",
                key: "ue_tex_pool", fallback: "auto", [("auto", "Auto"), ("0", "Jeu"), ("512", "512 Mo"), ("768", "768 Mo"), ("1024", "1 Go")])
            row("Distance d'affichage (Unreal)", caption: "Uniquement pour les jeux Unreal Engine : réduit la distance de vue, le feuillage et les ombres (sans effet ailleurs).",
                key: "ue_view_distance", fallback: "auto", [("auto", "Auto"), ("0.4", "40 %"), ("0.6", "60 %"), ("0.8", "80 %"), ("1.0", "100 %")])
        }

        subHeader("Shaders")
        if ExportedGame.translates {
            nvnRow("Shaders manquants en partie", caption: "Quand un shader n'a pas été préparé : attendre sa traduction, continuer sans lui, ou ne rien traduire.",
                key: "DM_LIVE_SHADERS", fallback: "pause", [("pause", "Attendre"), ("skip", "Continuer"), ("off", "Aucun")])
        }
        nvnBoundRow(
            "Préparation des shaders",
            caption: "Auto : l'app choisit pour ce jeu. Rapide : pré-charge et prépare vite en arrière-plan. Légère : économise CPU et RAM pendant la partie. Sans blocage : l'image ne fige pas pendant qu'un pipeline compile (un dessin peut manquer brièvement). Aucune : coupe la préparation en arrière-plan.",
            key: "prewarm",
            aliases: ["prewarm", "shader_prefetch", "pso_head", "pso_nowait", "pso_nowait_ms", "pso_warm_max", "stutter"],
            options: [("auto", "Auto"), ("fast", "Rapide"), ("light", "Légère"), ("nowait", "Sans blocage"), ("off", "Aucune")],
            selection: shaderPrepSelection
        )

        subHeader("Mémoire")
        row("Mémoire du jeu sur le stockage", caption: "Met la mémoire du jeu dans des fichiers : iOS en compte beaucoup moins et ferme moins les gros jeux. Auto : seulement si le jeu est trop gros pour cet \(DeviceCompat.deviceWord). En échange, beaucoup d'écritures, des à-coups possibles, et le jeu s'arrête s'il reste moins de 2 Go libres. « Non » garde tout en RAM : iOS peut fermer un gros jeu.",
            key: "guest_file", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Non")])
        nvnRow("Textures inutilisées libérées", caption: "Libère les textures dont le jeu ne s'est pas servi depuis 30 s. Auto : sur les appareils de 8 Go ou moins. Un petit à-coup est possible en revenant dans une zone.",
            key: "tex_evict", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Non")])
        nvnRow("Mode mémoire GPU basse (anti-Jetsam)", caption: "Garde moins de mémoire GPU en réserve. Auto : coupé. À activer si iOS ferme le jeu par manque de RAM ; le jeu peut ralentir si le GPU est déjà à fond.",
            key: "low_memory", fallback: "auto", [("auto", "Auto"), ("1", "Activé"), ("0", "Non")])

        subHeader("Cadence & Chaleur")
        row("Rattrapage de cadence (Payback)", caption: "Coupé : après une frame lente, le jeu n'accélère pas brutalement pour rattraper le retard (supprime les micro-saccades à 30 images/s sur Ocarina of Time).",
            key: "fps_payback", fallback: "on", [("on", "Activé"), ("off", "Coupé")])
        boundRow(
            "Présentation & latence",
            caption: "Fluide (3×) lisse les mouvements (+1 frame de latence). Basse / Min 1f réduit le délai commandes → écran (~16 ms à 60 i/s) ; Min 1f est la basse latence à 2 images.",
            aliases: ["present_snap", "low_latency", "latence"],
            options: [("auto", "Auto"), ("smooth", "Fluide (3×)"), ("low", "Basse"), ("min", "Min 1f")],
            selection: presentLatencySelection
        )
        boundRow(
            "Gestion de la chaleur",
            caption: "Auto : passe l'image en mode portable puis limite à 30 FPS les jeux qui le permettent si l'appareil reste chaud. Image seule : baisse l'image sans brider les FPS. Aucune : garde l'image et la cadence.",
            aliases: ["thermal_cap", "heat_gears", "chauffe", "bridage"],
            options: [("auto", "Auto"), ("picture", "Image seule"), ("off", "Coupée")],
            selection: thermalSelection
        )
    }

    @ViewBuilder private func experimentalRows(_ lr: [String: LauncherRow]) -> some View {
        if !searching {
            Label("Options expérimentales : peuvent provoquer des artefacts, ralentir le jeu ou augmenter la chauffe.",
                  systemImage: "exclamationmark.triangle.fill")
                .font(Theme.body(11, .medium))
                .foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.warn.opacity(0.12)))
        }

        // « Éco » and « Caméra » only where the device can find the motion off its GPU (FrameGenSupport), or when one is already chosen (an imported profile).
        if FrameGenSupport.offered(FrameGenSupport.offGPU, chosen: GameSettingsFile.effective(id, "framegen")?.value) {
            nvnRow("Frame generation", caption: "Ajoute une image entre deux quand le jeu tourne à 30 images/s : l'écran en montre 60. « Éco » cherche le mouvement avec le moteur vidéo ou le Neural Engine : beaucoup moins de travail pour le GPU, un peu plus de délai (expérimental). « Caméra » (nouveau, à essayer) suit en plus la vraie caméra du jeu : le décor reste plus net quand on tourne ou qu'on roule vite. Si la caméra du jeu n'est pas trouvée, l'image est la même qu'avec « Éco ». Sans effet à 40, 60 ou 120 images/s.",
                key: "framegen", fallback: "off", [("off", "Aucune"), ("eco", "2× Éco"), ("camera", "2× Caméra"), ("on", "2× Qualité"), ("perf", "2× Perf."), ("ultra", "2× Ultra")])
        } else {
            nvnRow("Frame generation", caption: "Ajoute une image entre deux quand le jeu tourne à 30 images/s : l'écran en montre 60. Sans effet à 40, 60 ou 120 images/s.",
                key: "framegen", fallback: "off", [("off", "Aucune"), ("on", "2× Qualité"), ("perf", "2× Perf."), ("ultra", "2× Ultra")])
        }
        if !ExportedGame.isPlayer && (lr[ScreenShapeLogic.key] == nil || GameSettingsFile.value(id, "widescreen_aspect") != nil) {
            row("Format large (Widescreen)",
                caption: widescreenCaption(),
                key: "widescreen_aspect", fallback: "off", after: widescreenChosen,
                widescreenOptions)
        }
        nvnRow("Affichage direct (expérimental)", caption: directPresentCaption(),
            key: DirectPresentLogic.key, fallback: "0", [("0", "Non"), ("1", "Oui")])
        nvnRow("Pipelines Metal 4 (expérimental)", caption: "« Auto » : pipelines Metal 4 en mode « Bases » si les shaders hybrides sont en texte (évite les gels), sinon « Complet ». « Bases » : sans les hybrides. « Complet » : force les hybrides anti-stutter. « Non » : l'ancien système. Empreinte RAM plus élevée avec Metal 4 : risque d'arrêt Jetsam sur les gros jeux.",
            key: "pso_mtl4", fallback: "auto", [("auto", "Auto"), ("bases", "Bases"), ("full", "Complet"), ("off", "Non")])
        nvnBoundRow(
            "Allègement effets GPU (expérimental)",
            caption: "Léger : ombres à demi-cadence et filtrage bilinéaire. Fort : coupe ombres, bloom, cubemaps, tessellation et geometry shaders pour soulager le GPU au maximum.",
            key: "skip_shadows",
            aliases: ["skip_shadows", "no_trilinear", "skip_tess", "skip_geo", "skip_bloom", "skip_cubemap", "ombres", "bloom"],
            options: [("off", "Non"), ("light", "Léger"), ("strong", "Fort")],
            selection: gpuReliefSelection
        )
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

/// Developer shader & pipeline file tools for one game (`glslc_capture`, `vk_capture`, `pso_offline`, `pso_user.tsv`),
/// shown collapsed in `GameSheet` › « Mods & Fichiers » rather than cluttering `GameSettingsCard`.
struct GameShaderDevToolsView: View {
    let id: String
    @Binding var refresh: Int
    @State private var open = false
    @State private var pickingGlslcPlay = false
    @State private var glslcNote = ""
    @State private var pickingVkCapture = false
    @State private var vkCaptureNote = ""
    @State private var pickingPsoBundle = false
    @State private var psoBundleNote = ""
    @State private var glslcImporting = false
    @State private var vkImporting = false
    @State private var psoImporting = false
    @State private var confirmingPsoDelete = false
    @State private var prewarmShareNote = ""
    @State private var prewarmUploading = false

    var body: some View {
        GroupCard {
            DisclosureHeader(
                title: "Outils développeur (shaders)",
                subtitle: "GLSLC, Vulkan, archives Metal 4, prewarm",
                open: $open
            )
            .accessibilityIdentifier("game-shader-dev-tools")
            if open {
                Hairline()
                VStack(alignment: .leading, spacing: 12) {
                    if !ExportedGame.isPlayer {
                        glslcCaptureRow
                        vkCaptureRow
                    }
                    psoBundleRow
                    if !ExportedGame.isPlayer { prewarmShareRow }
                }
                .padding(16)
            }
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
                    Text(glslcImporting ? "Copie en cours…" : "Importer JSON").font(Theme.body(11, .semibold))
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Capsule().fill(Color.white.opacity(0.08)))
                        .foregroundStyle(Theme.text)
                }
                .buttonStyle(.plain)
                .disabled(glslcImporting)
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
                glslcImporting = true
                glslcNote = ""
                Task {
                    let r = await Task.detached(priority: .userInitiated) { GameShaderImports.playList(url, to: playURL) }.value
                    glslcImporting = false
                    glslcNote = r.note
                    if r.changed { refresh += 1 }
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
                    Text(vkImporting ? "Copie en cours…" : "Importer dossier").font(Theme.body(11, .semibold))
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Capsule().fill(Color.white.opacity(0.08)))
                        .foregroundStyle(Theme.text)
                }
                .buttonStyle(.plain)
                .disabled(vkImporting)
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
                vkImporting = true
                vkCaptureNote = ""
                let job = LongJob("vk-capture-import")
                Task {
                    let r = await Task.detached(priority: .userInitiated) { GameShaderImports.vkCapture(folder, into: capDir) }.value
                    job.end()
                    vkImporting = false
                    vkCaptureNote = r.note
                    if r.changed { refresh += 1 }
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
                        Text(psoImporting ? "Copie en cours…" : "Importer pso/").font(Theme.body(11, .semibold))
                            .padding(.horizontal, 10).padding(.vertical, 6)
                            .background(Capsule().fill(Color.white.opacity(0.08)))
                            .foregroundStyle(Theme.text)
                    }
                    .buttonStyle(.plain)
                    .disabled(psoImporting)
                    if mtl4aCount > 0 || hasPrebuilt {
                        Button { confirmingPsoDelete = true } label: {
                            Image(systemName: "trash").font(.system(size: 11, weight: .semibold))
                                .padding(7)
                                .background(Capsule().fill(Color.white.opacity(0.08)))
                                .foregroundStyle(Theme.warn)
                        }
                        .buttonStyle(.plain)
                        .disabled(psoImporting)
                        .accessibilityLabel(Text("Supprimer"))
                    }
                }
            }
            if !psoBundleNote.isEmpty {
                Text(psoBundleNote).font(Theme.body(11)).foregroundStyle(Theme.dim)
            }
        }
        .padding(.vertical, 4)
        .alert("Supprimer les archives Metal 4 ?", isPresented: $confirmingPsoDelete) {
            Button("Supprimer", role: .destructive) {
                do {
                    try fm.removeItem(at: psoDir)
                    psoBundleNote = String(localized: "Archives Metal 4 supprimées pour ce jeu.")
                } catch {
                    psoBundleNote = String(localized: "Suppression impossible : \(error.localizedDescription)")
                }
                refresh += 1
            }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text("Le dossier pso/ de ce jeu sera effacé. Cela ne peut pas être annulé.")
        }
        .safeFileImporter(isPresented: $pickingPsoBundle, allowedContentTypes: [.folder], allowsMultipleSelection: false) { result in
            switch result {
            case .success(let urls):
                guard let folder = urls.first else { return }
                psoImporting = true
                psoBundleNote = ""
                let job = LongJob("pso-import")
                Task {
                    let r = await Task.detached(priority: .userInitiated) { GameShaderImports.psoBundle(folder, into: psoDir) }.value
                    job.end()
                    psoImporting = false
                    psoBundleNote = r.note
                    if r.changed { refresh += 1 }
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
}
