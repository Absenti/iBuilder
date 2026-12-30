import Foundation

/// A player-defined settings profile persisted as JSON in `Documents/custom-profiles.json`.
struct CustomProfile: Codable, Identifiable, Equatable {
    let id: String
    var name: String
    var basePreset: String
    var rows: [String: String]
    var createdAt: Date

    init(id: String = UUID().uuidString, name: String, basePreset: String, rows: [String: String], createdAt: Date = Date()) {
        self.id = id
        self.name = name
        self.basePreset = basePreset
        self.rows = rows
        self.createdAt = createdAt
    }
}

/// Manages persistence, cross-game filtering, and active matching of `CustomProfile` entries.
enum CustomProfilesStore {
    private static let unrealOnlyKeys: Set<String> = ["ue_tex_pool", "ue_view_distance", "ue_lod_bias"]

    private static let defaultValuesByKey: [String: Set<String>] = [
        "mode": ["auto"],
        "fps": ["auto"],
        "render_scale": ["auto"],
        "upscaler": ["off"],
        "mip_skip": ["off", "0"],
        "lod_bias": ["auto", "0"],
        "memless": ["0"],
        "framegen": ["off", "0"],
        "coolboost": ["off", "0"],
        "qos_map": ["0"],
        "prewarm": ["auto"],
        "pso_head": ["auto"],
        "pso_mtl4": ["auto"],
        "skip_retired": ["0"],
        "present_direct": ["0"],
        "skip_shadows": ["0"],
        "no_trilinear": ["0"],
        "aniso_cap": ["auto"],
        "skip_tess": ["0"],
        "skip_geo": ["0"],
        "skip_bloom": ["0"],
        "skip_cubemap": ["0"],
        "gfx_scale": ["0"],
        "fps_hold": ["1"],
        "fps_payback": ["on"],
        "present_snap": ["0"],
        "low_latency": ["auto"],
        "aniso": ["auto"],
        "shader_prefetch": ["auto"],
        "low_memory": ["auto"],
        "guest_file": ["auto"],
        "tex_evict": ["auto"],
        "pso_warm_max": ["auto"],
        "thermal_cap": ["auto"],
        "heat_gears": ["auto"],
        "present_sharp": ["auto", "0"],
        "ue_tex_pool": ["auto", "0"],
        "ue_view_distance": ["1.0"],
        "ue_lod_bias": ["0"],
        "present_aa": ["0"],
        "present_color": ["off"],
        "widescreen_aspect": ["off"],
        "present_filter": ["off"],
        "mfx_temporal": ["0"],
        "mfx_interp": ["0"],
        "pass_trim": ["0"],
        "tex_lossy": ["0"],
        "lod_bias_auto": ["0"],
        "present_dither": ["0"],
        "tex_adaptive": ["0"],
        "audio_mute": ["0"],
        "audio_mix": ["0"],
        "rotation": ["auto"],
        "stick_deadzone_l": ["default"],
        "stick_deadzone_r": ["default"],
        "sw2_controllers": ["0"],
        "motion": ["1"],
        "phone_motion": ["auto"],
        "metal_hud": ["0"],
        "virtual_nmouse": ["1"],
        "no_bc_astc": ["auto", "all"],
        "mem_purge_mb": ["0"],
        "touch_size_portrait": ["auto"],
        "touch_stick_portrait": ["auto"],
    ]

    /// The render scales above 100 % (experimental): only the builds whose render-scale stub takes them (`GameSettingsFile.supersampleGames`); dropped elsewhere.
    static let supersampleScales: Set<String> = ["1.25", "1.5", "2.0"]

    static func canonicalNonDefaultRows(_ rows: [String: String]) -> [String: String] {
        var out: [String: String] = [:]
        for (k, v) in rows {
            if k == "DM_PRESET" { continue }
            if defaultValuesByKey[k]?.contains(v) == true { continue }
            out[k] = v
        }
        return out
    }

    static func sanitizeName(_ raw: String) -> String {
        let collapsed = raw
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
            .joined(separator: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if collapsed.count <= 32 { return collapsed }
        return String(collapsed.prefix(32)).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    static func load(from url: URL) -> [CustomProfile] {
        (try? Data(contentsOf: url)).flatMap(decode) ?? []
    }

    private static func decode(_ data: Data) -> [CustomProfile]? {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return try? decoder.decode([CustomProfile].self, from: data)
    }

    @discardableResult
    static func save(_ profiles: [CustomProfile], to url: URL) -> Bool {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        encoder.dateEncodingStrategy = .iso8601
        guard let data = try? encoder.encode(profiles) else { return false }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: url, options: .atomic)
            return true
        } catch {
            return false
        }
    }

    @discardableResult
    static func create(name: String, basePreset: String, rows: [String: String], in url: URL) -> CustomProfile? {
        let clean = sanitizeName(name)
        guard !clean.isEmpty else { return nil }
        var filtered = rows
        filtered.removeValue(forKey: "DM_PRESET")
        guard StoreGuard.mayOverwrite(url, reads: { decode($0) != nil }) else { return nil }
        let profile = CustomProfile(name: clean, basePreset: basePreset, rows: filtered)
        var all = load(from: url)
        all.append(profile)
        guard save(all, to: url) else { return nil }
        return profile
    }

    /// The profiles a new export brought, beside the exported app's own: those stay as they are, and one already there is not added twice.
    static func merge(_ brought: [CustomProfile], into url: URL) -> Bool {
        var have = Set(load(from: url).map(\.id))
        let new = brought.filter { have.insert($0.id).inserted }
        guard !new.isEmpty else { return true }
        guard StoreGuard.mayOverwrite(url, reads: { decode($0) != nil }) else { return false }
        return save(load(from: url) + new, to: url)
    }

    @discardableResult
    static func rename(id: String, to newName: String, in url: URL) -> Bool {
        let clean = sanitizeName(newName)
        guard !clean.isEmpty else { return false }
        var all = load(from: url)
        guard let idx = all.firstIndex(where: { $0.id == id }) else { return false }
        all[idx].name = clean
        return save(all, to: url)
    }

    @discardableResult
    static func delete(id: String, in url: URL) -> Bool {
        var all = load(from: url)
        let before = all.count
        all.removeAll { $0.id == id }
        guard all.count != before else { return false }
        return save(all, to: url)
    }

    static func applicableRows(
        for profile: CustomProfile,
        supports40: Bool,
        supportsSwitch2: Bool,
        supportsUnreal: Bool,
        supportsDynRes: Bool,
        gfxFeatures: GameGfxFeatures = .all,
        supportsSupersample: Bool = false,
        supports120: Bool = false,
        accepted: [String: [String]] = [:],
        accepts: ((String, String) -> Bool)? = nil
    ) -> [String: String] {
        let isAccepted: (String, String) -> Bool = accepts ?? { k, v in accepted[k]?.contains(v) == true }
        var out: [String: String] = [:]
        for (k, rawVal) in profile.rows {
            if k == "DM_PRESET" || RetiredGameSettingsLogic.retiredRowKeys.contains(k) { continue }
            var v = rawVal
            if !supports40 && k == "fps" && v == "40" {
                v = "30"
            }
            if !supports120 && k == "fps" && v == "120" {
                v = "60"
            }
            if !supportsSwitch2 && k == "gfx_scale" { continue }
            if !supportsUnreal && unrealOnlyKeys.contains(k) { continue }
            if !supportsDynRes && k == "upscaler" && v == "metalfx_auto" { continue }
            if !gfxFeatures.supports(key: k) { continue }
            if !supportsSupersample && k == "render_scale" && supersampleScales.contains(v) { continue }
            guard isAccepted(k, v) else { continue }
            out[k] = v
        }
        return out
    }

    static func summaryChips(for profile: CustomProfile) -> [String] {
        var chips: [String] = []
        let r = canonicalNonDefaultRows(profile.rows)
        if let fps = r["fps"] {
            chips.append(String(localized: "\(fps) i/s"))
        }
        if let rs = r["render_scale"], let d = Double(rs) {
            chips.append("\(Int((d * 100).rounded())) %")
        }
        if let mip = r["mip_skip"] {
            let level = mip == "512" ? "1" : (mip == "256" ? "2" : mip)
            chips.append("Mip \(level)")
        }
        if r["upscaler"] != nil {
            chips.append("MetalFX")
        }
        if let fg = r["framegen"] {
            chips.append(["perf", "ultra", "eco", "camera"].contains(fg) ? "2× \(fg)" : "2×")
        }
        if let lod = r["lod_bias"] {
            chips.append("LOD +\(lod)")
        }
        if let gfx = r["gfx_scale"] {
            chips.append(gfx == "1" ? "Sw2 80 %" : String(localized: "Sw2 Éco"))
        }
        if r["ue_tex_pool"] != nil || r["ue_view_distance"] != nil || r["ue_lod_bias"] != nil {
            chips.append("UE")
        }
        if let sh = r["skip_shadows"] {
            switch sh {
            case "rate2": chips.append(String(localized: "Ombres 1/2"))
            case "rate3": chips.append(String(localized: "Ombres 1/3"))
            case "1":     chips.append(String(localized: "Sans ombres"))
            default: break
            }
        }
        if r["no_trilinear"] == "1" {
            chips.append(String(localized: "Bilinéaire"))
        }
        if let ac = r["aniso_cap"], ac == "1" || ac == "2" {
            chips.append(String(localized: "Aniso ≤\(ac)×"))
        }
        if r["skip_bloom"] == "1" {
            chips.append(String(localized: "Sans bloom"))
        }
        if r["coolboost"] != nil {
            chips.append("CoolBoost")
        }
        return Array(chips.prefix(4))
    }

    static func matches(
        profile: CustomProfile,
        basePreset: String,
        basePresetRows: [String: String] = [:],
        effectiveRows: [String: String],
        supports40: Bool,
        supportsSwitch2: Bool,
        supportsUnreal: Bool,
        supportsDynRes: Bool,
        gfxFeatures: GameGfxFeatures = .all,
        supportsSupersample: Bool = false,
        supports120: Bool = false,
        accepted: [String: [String]] = [:],
        accepts: ((String, String) -> Bool)? = nil
    ) -> Bool {
        let profileBase = RetiredGameSettingsLogic.migratePreset(profile.basePreset) ?? profile.basePreset
        let currentBase = RetiredGameSettingsLogic.migratePreset(basePreset) ?? basePreset
        guard profileBase == currentBase else { return false }
        let applicable = applicableRows(
            for: profile,
            supports40: supports40,
            supportsSwitch2: supportsSwitch2,
            supportsUnreal: supportsUnreal,
            supportsDynRes: supportsDynRes,
            gfxFeatures: gfxFeatures,
            supportsSupersample: supportsSupersample,
            supports120: supports120,
            accepted: accepted,
            accepts: accepts
        )
        // Safeguard (1): check emptiness before merging base preset rows so a profile whose rows were all filtered never matches the bare preset.
        if canonicalNonDefaultRows(applicable).isEmpty && !canonicalNonDefaultRows(profile.rows).isEmpty {
            return false
        }
        // Safeguard (2): merge base preset rows + explicit overrides (dropping render_scale when upscaler is set) before canonicalizing defaults.
        var merged = basePresetRows
        if applicable["upscaler"] != nil { merged["render_scale"] = nil }
        for (k, v) in applicable { merged[k] = v }
        // Safeguard (3): apply identical device/retired filters to both want and got.
        func filterForDevice(_ rows: [String: String]) -> [String: String] {
            var out: [String: String] = [:]
            for (k, v) in canonicalNonDefaultRows(rows) {
                if RetiredGameSettingsLogic.retiredRowKeys.contains(k) { continue }
                if !supportsSwitch2 && k == "gfx_scale" { continue }
                if !supportsUnreal && unrealOnlyKeys.contains(k) { continue }
                if !supportsDynRes && k == "upscaler" && v == "metalfx_auto" { continue }
                if !gfxFeatures.supports(key: k) { continue }
                out[k] = v
            }
            return out
        }
        return filterForDevice(merged) == filterForDevice(effectiveRows)
    }
}

/// Pure bidirectional mappers for merged settings controls (keeping underlying `settings.tsv` and `AppSettings` keys unchanged).
enum MergedSettings {
    enum PsoNoWaitMode: String, CaseIterable {
        case off = "off"
        case auto = "auto"
        case ms16 = "16"
        case ms33 = "33"
        case ms50 = "50"

        /// « Auto » is no row at all: the chain decides for the game (`profile::set_pso_nowait`: a draw waits for its pipeline, except for a seed list over 10,000 lines, and
        /// Mario Kart 8 Deluxe always waits). « Non » is an explicit `pso_nowait=0`; 16 / 33 / 50 ms skip draws with that budget a frame.
        static func read(psoNoWait: String?, psoNoWaitMs: String?) -> PsoNoWaitMode {
            guard let on = psoNoWait else { return .auto }
            guard on != "0" else { return .off }
            switch psoNoWaitMs {
            case "16": return .ms16
            case "33": return .ms33
            // a `pso_nowait=1` written by the earlier « Auto » (it forced skipping): shown as the skipping choice it is, with the host's former 50 ms budget
            default: return .ms50
            }
        }

        static func write(_ mode: PsoNoWaitMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .off:
                return ([("pso_nowait", "0")], ["pso_nowait_ms"])
            case .auto:
                return ([], ["pso_nowait", "pso_nowait_ms"])
            case .ms16, .ms33, .ms50:
                return ([("pso_nowait", "1"), ("pso_nowait_ms", mode.rawValue)], [])
            }
        }
    }

    enum PresentLatencyMode: String, CaseIterable {
        case auto = "auto"
        case smooth = "smooth"
        case low = "low"
        case min = "min"

        static func read(presentSnap: String?, lowLatency: String?) -> PresentLatencyMode {
            if presentSnap == "1" { return .smooth }
            if lowLatency == "min" { return .min }
            if lowLatency == "on" { return .low }
            return .auto
        }

        static func write(_ mode: PresentLatencyMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto:
                return ([], ["present_snap", "low_latency"])
            case .smooth:
                return ([("present_snap", "1"), ("low_latency", "off")], [])
            case .low:
                return ([("present_snap", "0"), ("low_latency", "on")], [])
            case .min:
                return ([("present_snap", "0"), ("low_latency", "min")], [])
            }
        }
    }

    enum CoolBoostMode: String, CaseIterable {
        case off = "off"
        case balanced = "balanced"
        case max = "max"
        case qos = "qos"

        static func read(coolboost: String?, qosMap: String?) -> CoolBoostMode {
            if qosMap == "1" || qosMap == "on" || coolboost == "qos" { return .qos }
            if coolboost == "max" { return .max }
            if coolboost == "balanced" || coolboost == "1" { return .balanced }
            return .off
        }

        static func write(_ mode: CoolBoostMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .off:
                return ([("coolboost", "off"), ("qos_map", "0")], [])
            case .balanced:
                return ([("coolboost", "balanced"), ("qos_map", "0")], [])
            case .max:
                return ([("coolboost", "max"), ("qos_map", "0")], [])
            case .qos:
                return ([("coolboost", "balanced"), ("qos_map", "1")], [])
            }
        }
    }

    enum BuildPaceMode: String, CaseIterable {
        case gentle = "gentle"
        case balanced = "balanced"
        case fast = "fast"

        static func read(gentleBg: Bool, lowPerf: Bool, parallel: Bool, fast: Bool) -> BuildPaceMode {
            if fast { return .fast }
            if gentleBg || lowPerf || !parallel { return .gentle }
            return .balanced
        }

        static func values(for mode: BuildPaceMode) -> (gentleBg: Bool, lowPerf: Bool, parallel: Bool, fast: Bool) {
            switch mode {
            case .gentle: return (true, true, false, false)
            case .balanced: return (false, false, true, false)
            case .fast: return (false, false, true, true)
            }
        }
    }

    /// Merges `mip_skip`, `lod_bias`, `lod_bias_auto`, and `ue_lod_bias` into one « Qualité des textures » control.
    enum TextureQualityMode: String, CaseIterable {
        case auto = "auto"
        case high = "high"
        case normal = "normal"
        case low = "low"

        static func read(mipSkip: String?, lodBias: String?, lodBiasAuto: String?, ueLodBias: String?) -> TextureQualityMode {
            if ["2", "3", "256"].contains(mipSkip ?? "") || ueLodBias == "2" || ["1.5", "2.0"].contains(lodBias ?? "") {
                return .low
            }
            if ["1", "512"].contains(mipSkip ?? "") || ueLodBias == "1" || ["0.5", "1.0"].contains(lodBias ?? "") {
                return .normal
            }
            // `mip_skip=off` with nothing else is what « Auto » writes over a profile that sets it: « Haute » always writes lod_bias with it
            if lodBiasAuto == "1" || mipSkip == "0" || lodBias == "0" || ueLodBias == "0" {
                return .high
            }
            return .auto
        }

        static func write(_ mode: TextureQualityMode, isUnreal: Bool, profileForcesMipSkip: Bool = false) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto:
                // When the active profile sets mip_skip (e.g. memory), write explicit mip_skip=off so backfill does not rebound to low.
                if profileForcesMipSkip {
                    return ([("mip_skip", "off")], ["lod_bias", "lod_bias_auto", "ue_lod_bias"])
                }
                return ([], ["mip_skip", "lod_bias", "lod_bias_auto", "ue_lod_bias"])
            case .high:
                let set: [(String, String)] = [("mip_skip", "off"), ("lod_bias", "0"), ("lod_bias_auto", "1")]
                    + (isUnreal ? [("ue_lod_bias", "0")] : [])
                return (set, isUnreal ? [] : ["ue_lod_bias"])
            case .normal:
                let set: [(String, String)] = [("mip_skip", "1"), ("lod_bias", "0.5")]
                    + (isUnreal ? [("ue_lod_bias", "1")] : [])
                return (set, ["lod_bias_auto"] + (isUnreal ? [] : ["ue_lod_bias"]))
            case .low:
                let set: [(String, String)] = [("mip_skip", "2"), ("lod_bias", "1.0")]
                    + (isUnreal ? [("ue_lod_bias", "2")] : [])
                return (set, ["lod_bias_auto"] + (isUnreal ? [] : ["ue_lod_bias"]))
            }
        }
    }

    /// Merges `aniso` (4×/8×/16×) and `aniso_cap` (1×/2×) into one « Filtrage anisotrope » control.
    enum AnisoMode: String, CaseIterable {
        case auto = "auto"
        case x1 = "1"
        case x2 = "2"
        case x4 = "4"
        case x8 = "8"
        case x16 = "16"

        static func read(aniso: String?, anisoCap: String?) -> AnisoMode {
            switch anisoCap {
            case "1": return .x1
            case "2": return .x2
            default: break
            }
            switch aniso {
            case "4": return .x4
            case "8": return .x8
            case "16": return .x16
            default: return .auto
            }
        }

        static func write(_ mode: AnisoMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto: return ([], ["aniso", "aniso_cap"])
            case .x1: return ([("aniso_cap", "1")], ["aniso"])
            case .x2: return ([("aniso_cap", "2")], ["aniso"])
            case .x4: return ([("aniso", "4")], ["aniso_cap"])
            case .x8: return ([("aniso", "8")], ["aniso_cap"])
            case .x16: return ([("aniso", "16")], ["aniso_cap"])
            }
        }
    }

    /// Merges `prewarm`, `shader_prefetch`, `pso_head`, `pso_nowait`, `pso_nowait_ms`, and `pso_warm_max` into one « Préparation des shaders » control.
    enum ShaderPrepMode: String, CaseIterable {
        case auto = "auto"
        case fast = "fast"
        case light = "light"
        case noWait = "nowait"
        case off = "off"

        static func read(
            prewarm: String?,
            prefetch: String?,
            psoHead: String?,
            psoNoWait: String?,
            psoNoWaitMs: String?,
            psoWarmMax: String?
        ) -> ShaderPrepMode {
            if prewarm == "off" { return .off }
            if psoNoWait == "1" { return .noWait }
            if prewarm == "fast" { return .fast }
            let hasHead = psoHead != nil && psoHead != "auto"
            let hasWarmMax = psoWarmMax != nil && psoWarmMax != "auto"
            if prewarm == "low" || prewarm == "user" || prefetch == "0" || hasHead || hasWarmMax || psoNoWait == "0" {
                return .light
            }
            return .auto
        }

        static func write(_ mode: ShaderPrepMode, profileForcesPrewarm: Bool = false) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto:
                // When the active profile sets prewarm (e.g. memory), write explicit prewarm=auto so backfill does not rebound to light.
                if profileForcesPrewarm {
                    return ([("prewarm", "auto")], ["shader_prefetch", "pso_head", "pso_nowait", "pso_nowait_ms", "pso_warm_max"])
                }
                return ([], ["prewarm", "shader_prefetch", "pso_head", "pso_nowait", "pso_nowait_ms", "pso_warm_max"])
            case .fast:
                return ([("prewarm", "fast"), ("shader_prefetch", "1")], ["pso_head", "pso_nowait", "pso_nowait_ms", "pso_warm_max"])
            case .light:
                return ([("prewarm", "low"), ("shader_prefetch", "0")], ["pso_head", "pso_nowait", "pso_nowait_ms", "pso_warm_max"])
            case .noWait:
                return ([("pso_nowait", "1"), ("pso_nowait_ms", "33")], ["prewarm", "shader_prefetch", "pso_head", "pso_warm_max"])
            case .off:
                return ([("prewarm", "off"), ("shader_prefetch", "0"), ("pso_nowait", "0")], ["pso_head", "pso_nowait_ms", "pso_warm_max"])
            }
        }
    }

    /// Merges `thermal_cap` and `heat_gears` into one « Gestion de la chaleur » control.
    enum ThermalMode: String, CaseIterable {
        case auto = "auto"
        case pictureOnly = "picture"
        case off = "off"

        static func read(thermalCap: String?, heatGears: String?) -> ThermalMode {
            if heatGears == "0" { return .off }
            if thermalCap == "0" { return .pictureOnly }
            return .auto
        }

        static func write(_ mode: ThermalMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto: return ([], ["thermal_cap", "heat_gears"])
            case .pictureOnly: return ([("heat_gears", "1"), ("thermal_cap", "0")], [])
            case .off: return ([("heat_gears", "0"), ("thermal_cap", "0")], [])
            }
        }
    }

    /// Merges `present_aa` (FXAA) and `present_sharp` (RCAS) into one « Netteté & lissage » control.
    enum ImageFilterMode: String, CaseIterable {
        case auto = "auto"
        case smooth = "smooth"
        case sharpSoft = "sharp_soft"
        case sharpStrong = "sharp_strong"
        case both = "both"

        static func read(presentAA: String?, presentSharp: String?) -> ImageFilterMode {
            let aa = presentAA == "1"
            let sharp = Double(presentSharp ?? "") ?? 0
            if aa && sharp > 0 { return .both }
            if aa { return .smooth }
            if sharp >= 0.6 { return .sharpStrong }
            if sharp > 0 { return .sharpSoft }
            return .auto
        }

        static func write(_ mode: ImageFilterMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto: return ([], ["present_aa", "present_sharp"])
            case .smooth: return ([("present_aa", "1"), ("present_sharp", "0")], [])
            case .sharpSoft: return ([("present_aa", "0"), ("present_sharp", "0.25")], [])
            case .sharpStrong: return ([("present_aa", "0"), ("present_sharp", "0.75")], [])
            case .both: return ([("present_aa", "1"), ("present_sharp", "0.5")], [])
            }
        }
    }

    /// Merges `phone_haptics`, `DM_RUMBLE`, `DM_RUMBLE_GAIN`, and `DM_RUMBLE_MIN` into one « Vibrations » control.
    enum VibrationMode: String, CaseIterable {
        case auto = "auto"
        case soft = "soft"
        case strong = "strong"
        case off = "off"

        static func read(phoneHaptics: String?, rumble: String?, gain: String?, min: String?) -> VibrationMode {
            if rumble == "0" || phoneHaptics == "0" { return .off }
            if let g = Double(gain ?? ""), g >= 1.4 { return .strong }
            if (Double(gain ?? "").map { $0 < 0.9 } ?? false) || (Double(min ?? "").map { $0 >= 0.2 } ?? false) {
                return .soft
            }
            return .auto
        }

        static func write(_ mode: VibrationMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .auto:
                return ([], ["phone_haptics", "DM_RUMBLE", "DM_RUMBLE_GAIN", "DM_RUMBLE_MIN"])
            case .soft:
                return ([("phone_haptics", "1"), ("DM_RUMBLE", "1"), ("DM_RUMBLE_GAIN", "0.5"), ("DM_RUMBLE_MIN", "0.35")], [])
            case .strong:
                return ([("phone_haptics", "1"), ("DM_RUMBLE", "1"), ("DM_RUMBLE_GAIN", "2.0")], ["DM_RUMBLE_MIN"])
            case .off:
                return ([("phone_haptics", "0"), ("DM_RUMBLE", "0")], ["DM_RUMBLE_GAIN", "DM_RUMBLE_MIN"])
            }
        }
    }

    /// Merges `stick_deadzone_l` and `stick_deadzone_r` into one « Zone morte des sticks » control.
    enum StickDeadzoneMode: String, CaseIterable {
        case auto = "default"
        case p5 = "5"
        case p10 = "10"
        case p15 = "15"
        case p20 = "20"
        case p30 = "30"

        static func read(left: String?, right: String?) -> StickDeadzoneMode {
            let values = [left, right].compactMap { $0.flatMap(Int.init) }
            guard let highest = values.max() else { return .auto }
            if highest <= 5 { return .p5 }
            if highest <= 10 { return .p10 }
            if highest <= 15 { return .p15 }
            if highest <= 20 { return .p20 }
            return .p30
        }

        static func normalize(_ raw: String?) -> StickDeadzoneMode {
            guard let raw, let exact = StickDeadzoneMode(rawValue: raw) else { return .auto }
            return exact
        }
    }

    /// Merges the 6 GPU micro-toggles (`skip_shadows`, `no_trilinear`, `skip_tess`, `skip_geo`, `skip_bloom`, `skip_cubemap`)
    /// into one « Allègement effets GPU » control.
    enum GpuEffectsReliefMode: String, CaseIterable {
        case off = "off"
        case light = "light"
        case strong = "strong"

        static func read(
            skipShadows: String?,
            noTrilinear: String?,
            skipTess: String?,
            skipGeo: String?,
            skipBloom: String?,
            skipCubemap: String?
        ) -> GpuEffectsReliefMode {
            if skipShadows == "1" || skipShadows == "rate3" || skipTess == "1" || skipGeo == "1" || skipBloom == "1" || skipCubemap == "1" {
                return .strong
            }
            if skipShadows == "rate2" || noTrilinear == "1" {
                return .light
            }
            return .off
        }

        static func write(_ mode: GpuEffectsReliefMode) -> (set: [(String, String)], remove: [String]) {
            switch mode {
            case .off:
                return ([], ["skip_shadows", "no_trilinear", "skip_tess", "skip_geo", "skip_bloom", "skip_cubemap"])
            case .light:
                return ([("skip_shadows", "rate2"), ("no_trilinear", "1")], ["skip_tess", "skip_geo", "skip_bloom", "skip_cubemap"])
            case .strong:
                return ([
                    ("skip_shadows", "1"),
                    ("no_trilinear", "1"),
                    ("skip_tess", "1"),
                    ("skip_geo", "1"),
                    ("skip_bloom", "1"),
                    ("skip_cubemap", "1"),
                ], [])
            }
        }
    }
}

/// Cleans per-game `settings.tsv` rows whose controls were retired from the game sheet or moved to global device settings,
/// so an old saved value never continues acting silently in the background. Pure logic: tested by `gate-swift-tests.sh`.
enum RetiredGameSettingsLogic {
    /// Experimental / diagnostic / custom-viewport keys removed from the per-game settings UI.
    static let removedUIKeys: Set<String> = [
        "mfx_interp", "pass_trim", "metal_hud",
        "res_trickle", "skip_retired", "fps_hold", "tex_lossy", "tex_adaptive",
        "memless", "mfx_temporal", "coolboost", "qos_map",
        "present_dither", "no_bc_astc", "mem_purge_mb",
        "viewport_custom", "viewport_scale", "viewport_x", "viewport_y",
    ]

    /// Device-wide audio & controller keys moved from per-game `settings.tsv` to global `AppSettings` (`GlobalPlayPrefsCard`).
    /// Note: `show_fps` and `DM_TOUCH_HAPTICS` stay editable per game in the in-game Overlay C, so they are not stripped here.
    static let movedToGlobalKeys: Set<String> = [
        "audio_mute", "audio_mix", "audio_channels",
        "DM_PAD_LETTERS", "DM_PAD_PRESS_TO_JOIN",
        "sw2_controllers", "sw2_motion", "sw2_motion_side", "pad_back", "virtual_nmouse",
        "stick_deadzone_l", "stick_deadzone_r",
        "DM_MENU_BUTTON",
    ]

    static let retiredRowKeys: Set<String> = removedUIKeys.union(movedToGlobalKeys)

    /// Maps retired built-in preset names to their current equivalents. Returns nil when the preset is kept.
    static func migratePreset(_ preset: String?) -> String? {
        switch preset {
        case "performance_8gb": return "memory"
        case "turbo_fps", "coolboost": return "standard"
        default: return nil
        }
    }

    struct CleanResult: Equatable {
        let rows: [(String, String)]
        let removedKeys: [String]
        let migratedFrom: String?
        let migratedTo: String?

        var changed: Bool { !removedKeys.isEmpty || migratedTo != nil }

        static func == (lhs: CleanResult, rhs: CleanResult) -> Bool {
            lhs.rows.count == rhs.rows.count
                && zip(lhs.rows, rhs.rows).allSatisfy { $0.0 == $1.0 && $0.1 == $1.1 }
                && lhs.removedKeys == rhs.removedKeys
                && lhs.migratedFrom == rhs.migratedFrom
                && lhs.migratedTo == rhs.migratedTo
        }
    }

    /// Removes retired keys and migrates retired presets while preserving every other row and its order.
    static func clean(rows: [(String, String)]) -> CleanResult {
        var out: [(String, String)] = []
        var removed: [String] = []
        var fromPreset: String?
        var toPreset: String?
        for (k, v) in rows {
            if k == "DM_PRESET" || k == "PRESET" {
                if let next = migratePreset(v) {
                    fromPreset = v
                    toPreset = next
                    out.append((k, next))
                    continue
                }
            }
            if retiredRowKeys.contains(k) {
                if !removed.contains(k) { removed.append(k) }
                continue
            }
            out.append((k, v))
        }
        return CleanResult(rows: out, removedKeys: removed, migratedFrom: fromPreset, migratedTo: toPreset)
    }
}

/// Device-wide play preferences stored in `gameapp.settings.tsv` (`AppSettings`) and forwarded to the engine at boot
/// (`ChainRunner.playDefaults` -> `GameSettingsFile.playDefaults`). Pure logic: tested by `gate-swift-tests.sh`.
enum GlobalPlayPrefsLogic {
    static let audioMuteKey = "play_audio_mute"
    static let audioMixKey = "play_audio_mix"
    static let audioChannelsKey = "play_audio_channels"
    static let showFpsKey = "play_show_fps"
    static let touchHapticsKey = "play_touch_haptics"
    static let menuButtonKey = "play_menu_button"
    static let padLettersKey = "play_pad_letters"
    static let padPressToJoinKey = "play_pad_press_to_join"
    static let stickDeadzoneKey = "play_stick_deadzone"
    static let sw2ControllersKey = "play_sw2_controllers"
    static let sw2MotionKey = "play_sw2_motion"
    static let sw2MotionSideKey = "play_sw2_motion_side"
    static let padBackKey = "play_pad_back"
    static let virtualNmouseKey = "play_virtual_nmouse"

    static func audioMix(global: (String) -> String?) -> Bool {
        global(audioMixKey) == "1"
    }

    static func audioChannels(global: (String) -> String?) -> String? {
        guard let v = global(audioChannelsKey), ["2", "auto", "6", "0"].contains(v) else { return nil }
        return v
    }

    static func showFps(global: (String) -> String?) -> Bool? {
        switch global(showFpsKey) {
        case "0": return false
        case "1": return true
        default: return nil
        }
    }

    static func touchHaptics(global: (String) -> String?) -> Bool? {
        switch global(touchHapticsKey) {
        case "0": return false
        case "1": return true
        default: return nil
        }
    }

    /// Computes engine environment switches from global device preferences.
    /// A per-game override (`perGame(key) != nil`, e.g. Overlay C's `show_fps` or `DM_TOUCH_HAPTICS`) takes precedence over the global default.
    static func engineEnv(global: (String) -> String?, perGame: (String) -> String? = { _ in nil }) -> [(String, String)] {
        var env: [(String, String)] = []

        if perGame("audio_mute") == nil, global(audioMuteKey) == "1" {
            env.append(("DM_AUDIO_MUTE", "1"))
        }
        if perGame("audio_mix") == nil, global(audioMixKey) == "1" {
            env.append(("DM_AUDIO_MIX", "1"))
        }
        if perGame("audio_channels") == nil, let ch = audioChannels(global: global), ch != "2" {
            env.append(("DM_AUDIO_CHANNELS", ch))
        }
        if perGame("show_fps") == nil, let v = global(showFpsKey), v == "0" || v == "1" {
            env.append(("DM_SHOW_FPS", v))
        }
        if perGame("DM_TOUCH_HAPTICS") == nil, let v = global(touchHapticsKey), v == "0" || v == "1" {
            env.append(("DM_TOUCH_HAPTICS", v))
        }
        if perGame("DM_MENU_BUTTON") == nil, let v = global(menuButtonKey), ["fade", "off"].contains(v) {
            env.append(("DM_MENU_BUTTON", v))
        }
        if perGame("DM_PAD_LETTERS") == nil, global(padLettersKey) == "1" {
            env.append(("DM_PAD_LETTERS", "1"))
        }
        if perGame("DM_PAD_PRESS_TO_JOIN") == nil, global(padPressToJoinKey) == "1" {
            env.append(("DM_PAD_PRESS_TO_JOIN", "1"))
        }
        if perGame("stick_deadzone_l") == nil && perGame("stick_deadzone_r") == nil {
            let dz = MergedSettings.StickDeadzoneMode.normalize(global(stickDeadzoneKey))
            if dz != .auto {
                env.append(("DM_STICK_DEADZONE_L", dz.rawValue))
                env.append(("DM_STICK_DEADZONE_R", dz.rawValue))
            }
        }
        if perGame("sw2_controllers") == nil, global(sw2ControllersKey) == "1" {
            env.append(("DM_SW2", "1"))
            if perGame("sw2_motion") == nil, global(sw2MotionKey) == "0" {
                env.append(("DM_SW2_MOTION", "0"))
            }
            if perGame("sw2_motion_side") == nil, global(sw2MotionSideKey) == "L" {
                env.append(("DM_SW2_MOTION_SIDE", "L"))
            }
            if perGame("pad_back") == nil {
                switch global(padBackKey) {
                case "zlzr": env.append(("DM_PAD_MAP", "GL=ZL,GR=ZR"))
                case "lr": env.append(("DM_PAD_MAP", "GL=L,GR=R"))
                case "l3r3": env.append(("DM_PAD_MAP", "GL=LS,GR=RS"))
                default: break
                }
            }
        }
        // Engine enables DM_VIRTUAL_NMOUSE by default independently of DM_SW2 (hle_hid.c).
        if perGame("virtual_nmouse") == nil, global(virtualNmouseKey) == "0" {
            env.append(("DM_VIRTUAL_NMOUSE", "0"))
        }

        return env
    }
}

/// A list kept in one file is read as empty when the file cannot be read or decoded.  Before such a list is written back, the file is
/// copied beside itself (`<name>.bad`), so what it held is never lost to the next save.
enum StoreGuard {
    /// Whether `url` may be replaced: it is absent, `reads` accepts it, or a copy of it was kept.  False: leave the file alone.
    static func mayOverwrite(_ url: URL, reads: (Data) -> Bool) -> Bool {
        if let data = try? Data(contentsOf: url), data.isEmpty || reads(data) { return true }
        return keepAside(url)
    }

    /// Copies `url` to `<name>.bad` (the last bad copy only); true also when there is no such file.
    static func keepAside(_ url: URL) -> Bool {
        let fm = FileManager.default
        guard fm.fileExists(atPath: url.path) else { return true }
        let bad = url.appendingPathExtension("bad")
        let tmp = url.appendingPathExtension("bad.part")
        try? fm.removeItem(at: tmp)
        guard (try? fm.copyItem(at: url, to: tmp)) != nil else { return false }
        try? fm.removeItem(at: bad)
        return (try? fm.moveItem(at: tmp, to: bad)) != nil
    }
}
