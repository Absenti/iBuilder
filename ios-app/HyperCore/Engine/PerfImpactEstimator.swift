import Foundation

struct PerfImpactBadge: Equatable {
    enum Tone: Equatable {
        case ok, accent, warn, neutral
    }

    let label: String
    let symbol: String
    let tone: Tone
}

struct PerfImpactEstimate: Equatable {
    let fps: PerfImpactBadge
    let heat: PerfImpactBadge
    let ram: PerfImpactBadge
}

/// Pure, indicative estimation of FPS, thermal load and RAM impact from a game's EFFECTIVE settings rows: the profile's own rows (the core's
/// `preset_rows`, through `GameSettingsFile.allEffectiveRows`) with the player's overrides on top, so a profile is counted once, through what it
/// sets, and a row the player changed replaces the profile's. Every sheet row with a cost or a gain is read (`GAME_SETTING_CHOICES` of
/// settings.rs); the figures are rough orders of magnitude, not measurements (the sheet says so), and each total is capped.
enum PerfImpactEstimator {
    static func estimate(preset: String, rows: [String: String], honoursRenderScale: Bool = true) -> PerfImpactEstimate {
        func r(_ k: String) -> String { (rows[k] ?? "").lowercased() }
        var fpsPct = 0
        var heatDelta = 0   // positive = cooler, negative = hotter
        var ramDelta = 0    // positive = less RAM

        // Frame rate cap: a lower cap is a cooler phone, a higher one a hotter phone (FPS gain is not claimed for a cap).
        switch r("fps") {
        case "30":  heatDelta += 15
        case "60":  heatDelta -= 10
        case "120": heatDelta -= 20
        default: break
        }

        // Resolution: the 3D size and MetalFX's levels set the same thing (the render scale); the larger of the two gains counts, not both.
        // Neither gives anything to a game whose build does not honour the render scale: MetalFX enlarges there without making the 3D smaller.
        if honoursRenderScale {
            var scaleFps = 0, scaleHeat = 0, scaleRam = 0
            switch r("render_scale") {
            case "0.75", "0.67", "0.65": (scaleFps, scaleHeat) = (15, 10)
            case "0.59", "0.5": (scaleFps, scaleHeat, scaleRam) = (25, 15, 5)
            case "0.4", "0.33": (scaleFps, scaleHeat, scaleRam) = (35, 20, 10)
            default: break
            }
            var mfxFps = 0, mfxHeat = 0
            switch r("upscaler") {
            case "metalfx_quality": (mfxFps, mfxHeat) = (10, 5)
            case "metalfx_balanced": (mfxFps, mfxHeat) = (20, 10)
            case "metalfx_performance": (mfxFps, mfxHeat) = (30, 15)
            case "metalfx_auto": (mfxFps, mfxHeat) = (15, 5)
            default: break   // off, metalfx_game (in place of the game's own upscaler: no change of cost claimed)
            }
            fpsPct += max(scaleFps, mfxFps)
            heatDelta += max(scaleHeat, mfxHeat)
            ramDelta += scaleRam
        }

        switch r("gfx_scale") {
        case "1": fpsPct += 10; heatDelta += 10
        case "2": fpsPct += 20; heatDelta += 15
        default: break
        }

        switch r("framegen") {
        case "on", "1", "perf", "ultra": fpsPct += 40; heatDelta -= 10   // frames shown, not frames the game runs
        case "eco": fpsPct += 40; heatDelta -= 3   // the GPU only moves the pictures, a fifth of the work (engine 0700)
        case "camera": fpsPct += 40; heatDelta -= 5   // the same, and the game's depth and picture without the HUD kept for it (engine 0800)
        default: break
        }

        switch r("skip_shadows") {
        case "rate2": fpsPct += 10; heatDelta += 10; ramDelta += 5
        case "rate3": fpsPct += 15; heatDelta += 12; ramDelta += 5
        case "1": fpsPct += 20; heatDelta += 15; ramDelta += 10
        default: break
        }
        if r("no_trilinear") == "1" { fpsPct += 5; heatDelta += 5; ramDelta += 5 }
        switch r("aniso_cap") {
        case "2": ramDelta += 5
        case "1": fpsPct += 5; ramDelta += 10
        default: break
        }
        for k in ["skip_tess", "skip_geo", "skip_bloom", "skip_cubemap"] where r(k) == "1" { fpsPct += 5; heatDelta += 3 }

        switch r("mip_skip") {
        case "1", "512": ramDelta += 10
        case "2", "256": ramDelta += 20
        case "3": ramDelta += 25
        default: break
        }
        if r("memless") == "1" { ramDelta += 5 }
        if r("low_memory") == "1" { ramDelta += 10 }
        if r("guest_file") == "1" { ramDelta += 40 }   // Elden Ring 7.1 → 3.4 GB, Dragon's Dogma 2 8.0 → 4.1 (Mac, 2026-12-27)
        if r("tex_evict") == "1" { ramDelta += 5 }
        // the engine ignores the limit with Metal 4 pipelines (active by default when `pso_mtl4` is auto/bases/full; C2-C-3.20)
        if ["3000", "6000"].contains(r("pso_warm_max")), ["off", "0"].contains(r("pso_mtl4")) { ramDelta += 5 }
        if let bias = Double(r("lod_bias")), bias >= 1 { fpsPct += 5; ramDelta += 5 }

        // Unreal Engine games (C2-C-4.5: `ue_tex_pool` only raises `r.Streaming.PoolSize`, never saves RAM)
        switch r("ue_lod_bias") {
        case "1": fpsPct += 10
        case "2": fpsPct += 15
        default: break
        }
        if let d = Double(r("ue_view_distance")), d < 1 { fpsPct += d <= 0.4 ? 15 : d <= 0.6 ? 10 : 5 }

        // « Qualité du jeu »: measured on two games (docs/reference/rendering.md of the engine), a quarter to a half more GPU time
        switch r("DM_GAME_QUALITY") {
        case "1": heatDelta -= 5
        case "2": heatDelta -= 15
        default: break
        }

        if r("thermal_cap") == "1" { heatDelta += 15 }
        switch r("coolboost") {
        case "balanced", "1", "qos": heatDelta += 15
        case "max": heatDelta += 25
        default: break
        }

        fpsPct = min(fpsPct, 80)
        heatDelta = max(-40, min(heatDelta, 40))
        ramDelta = min(ramDelta, 50)

        let fpsBadge: PerfImpactBadge
        if r("fps") == "40" && fpsPct <= 10 {
            fpsBadge = PerfImpactBadge(label: String(localized: "Cible 40 i/s"), symbol: "gauge.with.dots.needle.67percent", tone: .accent)
        } else if fpsPct > 0 {
            fpsBadge = PerfImpactBadge(label: String(localized: "FPS +\(fpsPct) %"), symbol: "bolt.fill", tone: .ok)
        } else {
            fpsBadge = PerfImpactBadge(label: String(localized: "FPS std"), symbol: "bolt", tone: .neutral)
        }

        let heatBadge: PerfImpactBadge
        if heatDelta > 0 {
            heatBadge = PerfImpactBadge(label: String(localized: "Chauffe −\(heatDelta) %"), symbol: "thermometer.snowflake", tone: .ok)
        } else if heatDelta < 0 {
            heatBadge = PerfImpactBadge(label: String(localized: "Chauffe +\(abs(heatDelta)) %"), symbol: "flame.fill", tone: .warn)
        } else {
            heatBadge = PerfImpactBadge(label: String(localized: "Chauffe std"), symbol: "thermometer.medium", tone: .neutral)
        }

        let ramBadge: PerfImpactBadge
        if ramDelta > 0 {
            ramBadge = PerfImpactBadge(label: String(localized: "RAM −\(ramDelta) %"), symbol: "memorychip", tone: .accent)
        } else {
            ramBadge = PerfImpactBadge(label: String(localized: "RAM std"), symbol: "memorychip", tone: .neutral)
        }

        return PerfImpactEstimate(fps: fpsBadge, heat: heatBadge, ram: ramBadge)
    }
}
