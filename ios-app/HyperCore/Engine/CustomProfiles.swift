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
        "pso_warm_max": ["auto"],
        "thermal_cap": ["auto"],
        "heat_gears": ["auto"],
        "present_sharp": ["auto", "0"],
        "ue_tex_pool": ["auto", "0"],
        "ue_view_distance": ["1.0"],
        "ue_lod_bias": ["0"],
        "present_aa": ["0"],
        "present_color": ["off"],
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
            if k == "DM_PRESET" { continue }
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
            chips.append(["perf", "ultra", "eco"].contains(fg) ? "2× \(fg)" : "2×")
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
        guard profile.basePreset == basePreset else { return false }
        let want = canonicalNonDefaultRows(applicableRows(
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
        ))
        if want.isEmpty && !canonicalNonDefaultRows(profile.rows).isEmpty {
            return false
        }
        var got: [String: String] = [:]
        for (k, v) in canonicalNonDefaultRows(effectiveRows) {
            if !supportsSwitch2 && k == "gfx_scale" { continue }
            if !supportsUnreal && unrealOnlyKeys.contains(k) { continue }
            if !supportsDynRes && k == "upscaler" && v == "metalfx_auto" { continue }
            if !gfxFeatures.supports(key: k) { continue }
            got[k] = v
        }
        return want == got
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
