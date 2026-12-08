//! The settings sheet's "Profile" row (`DM_PRESET`): Standard, or Memory saver (the Apple TV port of Ocarina of Time's memory set: DM_LOW_MEMORY, handheld, dynamic resolution, 30 fps,
//! render scale 0.5, no pipeline prebuild). Ocarina of Time starts at Memory saver; every other game at Standard. A row the player set, env.txt or the environment wins over the profile.
//! Hand-made fixtures only: every machine runs these.

mod common;

use common::*;
use ibuilder_pipeline::boot::prepare_boot;
use ibuilder_pipeline::env::Env;
use ibuilder_pipeline::settings::*;
use serde_json::{Value, json};

const OOT: &str = "0400486024DEC000";
const OTHER: &str = "0100DFA027504000";

fn game(tid: &str) -> Fx {
    let mut fx = Fx::new();
    fx.profile(&format!("title_id\t{tid}\n"));
    fx
}

fn settings(fx: &Fx, tid: &str, text: &str) {
    write(fx.p(&format!("games/{tid}/settings.tsv")), text);
}

/// The rows the catalogue gives a game like Ocarina of Time (the ones the profile covers, with their catalogue defaults, plus one it does not).
fn catalogue_rows() -> Vec<Value> {
    vec![
        json!({"env": "DM_FPS_TARGET", "kind": "choice", "section": "Game", "label": "Frame rate", "default": "60", "options": [["30", "30 fps"], ["60", "60 fps"]]}),
        json!({"env": "DM_DYNAMIC_RESOLUTION", "kind": "toggle", "section": "Game", "label": "Dynamic resolution", "default": "0", "on": "1", "off": "0"}),
        json!({"env": "DM_RENDER_SCALE", "kind": "range", "section": "Game", "label": "Render scale", "default": "1.0", "min": 0.5, "max": 1.0, "step": 0.05}),
        json!({"env": "DM_OPMODE", "kind": "choice", "section": "Game", "label": "Console mode", "default": "1", "options": [["1", "Docked"], ["0", "Handheld"]]}),
        json!({"env": "DM_LOW_MEMORY", "kind": "toggle", "section": "Performance", "label": "Low memory", "default": "0", "on": "1", "off": "0"}),
        json!({"env": "DM_SHOW_FPS", "kind": "toggle", "section": "Game", "label": "Frame-rate counter", "default": "1", "on": "1", "off": "0"}),
    ]
}

fn default_of<'a>(rows: &'a [Value], env: &str) -> &'a str {
    rows.iter()
        .find(|r| r["env"] == env)
        .and_then(|r| r["default"].as_str())
        .unwrap()
}

#[test]
fn ocarina_starts_at_memory_saver_and_other_games_at_standard() {
    assert_eq!(preset_default(OOT), PRESET_MEMORY);
    assert_eq!(preset_default(&OOT.to_lowercase()), PRESET_MEMORY);
    assert_eq!(preset_default(OTHER), PRESET_STANDARD);
    assert!(preset_values(PRESET_STANDARD).is_empty());
    assert!(preset_values("nonsense").is_empty());
    assert_eq!(
        preset_values(PRESET_MEMORY),
        &[
            ("DM_OPMODE", "0"),
            ("DM_DYNAMIC_RESOLUTION", "1"),
            ("DM_FPS_TARGET", "30"),
            ("DM_RENDER_SCALE", "0.5"),
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
            ("DM_LOW_MEMORY", "1"),
            ("DM_NVN_TEX_MIP_SKIP", "2"),
            ("DM_NVN_MEMLESS", "1"),
            ("DM_NVN_MS_FUSE", "1"),
            ("DM_PSO_PREBUILD", "0"),
            ("DM_PSO_PREPARE_TAIL", "1"),
            ("DM_PSO_TAIL_QOS", "background"),
            ("DM_PSO_TAIL_THREADS", "1"),
            ("DM_PSO_SEEN_FIRST", "1"),
            ("DM_SPIN_POLL", "250"),
            ("DM_YIELD_BACKOFF", "500:300"),
            ("DM_BC6H_RGB9E5", "1"),
            ("DM_UE_TEXTURE_POOL", "512"),
        ]
    );
}

#[test]
fn the_profile_row_comes_first_and_carries_both_sets_of_values() {
    let mut rows = catalogue_rows();
    add_preset_row(&mut rows, OOT);
    let p = &rows[0];
    assert_eq!(p["env"], PRESET_ENV);
    assert_eq!(p["kind"], "choice");
    assert_eq!(p["default"], PRESET_MEMORY);
    assert_eq!(
        p["options"],
        json!([["standard", "Standard"], ["memory", "Memory saver"]])
    );
    // standard: the catalogue's own defaults; memory: the profile's values; only the rows the sheet has (no DM_PSO_PREBUILD row, no DM_SHOW_FPS)
    assert_eq!(
        p["presets"]["standard"],
        json!({"DM_DYNAMIC_RESOLUTION": "0", "DM_FPS_TARGET": "60", "DM_LOW_MEMORY": "0", "DM_OPMODE": "1", "DM_RENDER_SCALE": "1.0"})
    );
    assert_eq!(
        p["presets"]["memory"],
        json!({"DM_DYNAMIC_RESOLUTION": "1", "DM_FPS_TARGET": "30", "DM_LOW_MEMORY": "1", "DM_OPMODE": "0", "DM_RENDER_SCALE": "0.5"})
    );
    // Ocarina's sheet shows what the game will run with
    for (env, v) in [
        ("DM_FPS_TARGET", "30"),
        ("DM_DYNAMIC_RESOLUTION", "1"),
        ("DM_RENDER_SCALE", "0.5"),
        ("DM_OPMODE", "0"),
        ("DM_LOW_MEMORY", "1"),
    ] {
        assert_eq!(default_of(&rows, env), v, "{env}");
    }
    assert_eq!(
        default_of(&rows, "DM_SHOW_FPS"),
        "1",
        "a row the profile does not cover is untouched"
    );
    // a second pass (a launcher.json written again) keeps one row
    add_preset_row(&mut rows, OOT);
    assert_eq!(rows.iter().filter(|r| r["env"] == PRESET_ENV).count(), 1);
}

#[test]
fn another_game_keeps_its_defaults_and_offers_the_profile() {
    let mut rows = catalogue_rows();
    add_preset_row(&mut rows, OTHER);
    assert_eq!(rows[0]["env"], PRESET_ENV);
    assert_eq!(rows[0]["default"], PRESET_STANDARD);
    for (env, v) in [
        ("DM_FPS_TARGET", "60"),
        ("DM_DYNAMIC_RESOLUTION", "0"),
        ("DM_RENDER_SCALE", "1.0"),
        ("DM_OPMODE", "1"),
        ("DM_LOW_MEMORY", "0"),
    ] {
        assert_eq!(default_of(&rows, env), v, "{env}");
    }
    // a catalogue with none of the covered rows gets no Profile row
    let mut none = vec![
        json!({"env": "DM_SHOW_FPS", "kind": "toggle", "default": "1", "on": "1", "off": "0"}),
    ];
    add_preset_row(&mut none, OOT);
    assert_eq!(none.len(), 1);
}

#[test]
fn ocarina_with_no_choice_gets_the_whole_memory_set() {
    let fx = game(OOT);
    let set = apply_preset(&fx.ctx);
    assert_eq!(set.len(), 21, "{set:?}");
    let mut want: std::collections::BTreeMap<&str, &str> =
        preset_values(PRESET_MEMORY).iter().copied().collect();
    for (k, v) in preset_game_extras(OOT, PRESET_MEMORY) {
        want.insert(k, v);
    }
    for (env, v) in &want {
        assert_eq!(fx.env.get(env).as_deref(), Some(*v), "{env}");
    }
    assert!(
        fx.log
            .any(|l| l.starts_with("game profile: memory (this game's default): ")),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn a_row_the_player_set_env_txt_and_the_environment_win() {
    let fx = game(OOT);
    settings(&fx, OOT, "DM_FPS_TARGET\t60\nDM_OPMODE\t1\n");
    fx.env.set("DM_RENDER_SCALE", "0.75"); // env.txt or a harness put it there first
    let set = apply_preset(&fx.ctx);
    assert_eq!(set.get("DM_FPS_TARGET"), None);
    assert_eq!(set.get("DM_OPMODE"), None);
    assert_eq!(set.get("DM_RENDER_SCALE"), None);
    assert_eq!(fx.env.get("DM_RENDER_SCALE").as_deref(), Some("0.75"));
    assert_eq!(fx.env.get("DM_LOW_MEMORY").as_deref(), Some("1"));
    assert_eq!(
        fx.env.get("DM_NVN_LOD_BIAS"),
        None,
        "not part of the profile"
    );
    assert_eq!(fx.env.get("DM_PSO_PREBUILD").as_deref(), Some("0"));
    assert_eq!(fx.env.get("DM_PSO_PREPARE_TAIL").as_deref(), Some("1"));
    assert_eq!(fx.env.get("DM_PSO_TAIL_QOS").as_deref(), Some("background"));
    assert_eq!(fx.env.get("DM_PSO_TAIL_THREADS").as_deref(), Some("1"));
    assert!(
        fx.log.any(
            |l| l.contains("kept as chosen elsewhere: DM_OPMODE DM_FPS_TARGET DM_RENDER_SCALE")
        ),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn standard_chosen_for_ocarina_sets_nothing() {
    let fx = game(OOT);
    settings(&fx, OOT, "DM_PRESET\tstandard\nDM_FPS_TARGET\t60\n");
    assert!(apply_preset(&fx.ctx).is_empty());
    assert_eq!(fx.env.get("DM_LOW_MEMORY"), None);
    assert_eq!(fx.env.get("DM_PSO_PREBUILD"), None);
}

#[test]
fn another_game_sets_nothing_unless_memory_saver_is_chosen() {
    let fx = game(OTHER);
    assert!(apply_preset(&fx.ctx).is_empty());
    assert_eq!(fx.env.get("DM_LOW_MEMORY"), None);
    let fx = game(OTHER);
    settings(&fx, OTHER, "DM_PRESET\tmemory\n");
    assert_eq!(apply_preset(&fx.ctx).len(), 19);
    assert!(
        fx.log
            .any(|l| l.starts_with("game profile: memory (chosen in the game's settings)")),
        "{:?}",
        fx.log.lines()
    );
    let fx = game(OTHER);
    settings(&fx, OTHER, "DM_PRESET\tturbo\n");
    assert!(apply_preset(&fx.ctx).is_empty());
    assert!(
        fx.log
            .any(|l| l.contains("'turbo'") && l.contains("nothing set")),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn the_boot_applies_the_profile_after_the_settings_and_env_txt() {
    let fx = game(OOT);
    settings(&fx, OOT, "DM_FPS_TARGET\t60\n");
    // the settings' rows reach the engine only when the game's launcher.json offers them
    let mut rows = catalogue_rows();
    add_preset_row(&mut rows, OOT);
    write(
        fx.p(&format!("games/{OOT}/launcher.json")),
        json!({"settings": rows}).to_string(),
    );
    write(fx.p(&format!("games/{OOT}/env.txt")), "DM_LOW_MEMORY=0\n");
    prepare_boot(&fx.ctx);
    assert_eq!(
        fx.env.get("DM_FPS_TARGET").as_deref(),
        Some("60"),
        "the settings' row"
    );
    assert_eq!(fx.env.get("DM_LOW_MEMORY").as_deref(), Some("0"), "env.txt");
    assert_eq!(fx.env.get("DM_OPMODE").as_deref(), Some("0"), "the profile");
    assert_eq!(
        fx.env.get("DM_PSO_PREBUILD").as_deref(),
        Some("0"),
        "the profile, a switch with no row"
    );
}

/// The black screen of 2026-11-30 : a profile that skips the pipeline prewarm tail makes the engine compile its Metal libraries one by one at the draw.
/// No profile may set `DM_PSO_PREPARE_TAIL=0` again; `memory` and `performance_8gb` set exactly what `prewarm=low` sets, and still keep the bulk prebuild off.
#[test]
fn no_profile_turns_the_prewarm_tail_off_and_the_lean_ones_prewarm_like_low() {
    for name in [
        PRESET_MEMORY,
        PRESET_PERF_8GB,
        PRESET_QUALITY_40,
        PRESET_TURBO_FPS,
        PRESET_COOLBOOST,
    ] {
        assert!(
            !preset_values(name).contains(&("DM_PSO_PREPARE_TAIL", "0")),
            "{name} turns the prewarm tail off"
        );
    }
    for name in [
        PRESET_MEMORY,
        PRESET_PERF_8GB,
        PRESET_TURBO_FPS,
        PRESET_COOLBOOST,
    ] {
        let v = preset_values(name);
        for pair in game_setting_extras("prewarm", "low") {
            assert!(v.contains(pair), "{name} lacks {pair:?} of prewarm=low");
        }
    }
    for name in [PRESET_MEMORY, PRESET_PERF_8GB] {
        let v = preset_values(name);
        assert_eq!(
            v.iter()
                .filter(|(k, _)| *k == "DM_PSO_PREPARE_TAIL")
                .count(),
            1
        );
    }
    assert!(preset_values(PRESET_MEMORY).contains(&("DM_PSO_PREBUILD", "0")));
    assert!(preset_values(PRESET_PERF_8GB).contains(&("DM_PSO_PREBUILD", "0")));
}

fn rows_text(name: &str, tid: &str) -> String {
    preset_rows(name, tid)
        .iter()
        .map(|(r, v)| format!("{r}\t{v}\n"))
        .collect()
}

/// The rows a profile sets, in the game sheet's vocabulary : what the sheet shows as "30 (profile)".
#[test]
fn a_profile_names_the_sheets_rows_it_sets() {
    assert_eq!(
        rows_text(PRESET_MEMORY, OOT),
        "fps\t30\nrender_scale\t0.5\nmode\thandheld\nupscaler\tmetalfx_game\nmip_skip\t2\nmemless\t1\nprewarm\tlow\ncoolboost\tbalanced\ngfx_scale\t1\nue_tex_pool\t512\nlow_memory\t1\n"
    );
    assert_eq!(
        rows_text(PRESET_PERF_8GB, OOT),
        "fps\t30\nrender_scale\t0.59\nmode\thandheld\nupscaler\tmetalfx_balanced\nmip_skip\t1\nmemless\t1\nprewarm\tlow\npresent_sharp\t0.25\n"
    );
    assert_eq!(
        rows_text(PRESET_QUALITY_40, OOT),
        "fps\t40\nrender_scale\t0.67\nmode\thandheld\nupscaler\tmetalfx_quality\nmemless\t1\n"
    );
    assert_eq!(
        rows_text(PRESET_TURBO_FPS, OOT),
        "fps\t30\nrender_scale\t0.5\nmode\thandheld\nupscaler\tmetalfx_performance\nmip_skip\t1\nmemless\t1\nprewarm\tlow\nframegen\tperf\npso_nowait\t1\ncoolboost\tbalanced\npresent_snap\t1\nshader_prefetch\t0\nue_tex_pool\t512\npresent_sharp\t0.25\n"
    );
    assert_eq!(
        rows_text(PRESET_COOLBOOST, OOT),
        "fps\t30\nrender_scale\t0.5\nmode\thandheld\nupscaler\tmetalfx_game\nmip_skip\t1\nmemless\t1\nprewarm\tlow\nframegen\toff\npso_nowait\t1\ncoolboost\tmax\ngfx_scale\t1\nshader_prefetch\t0\nue_tex_pool\t512\npresent_sharp\t0.25\n"
    );
    // the same for a game that has no extras of its own (no DM_DYNAMIC_RESOLUTION row anyway)
    assert_eq!(
        rows_text(PRESET_PERF_8GB, OTHER),
        rows_text(PRESET_PERF_8GB, OOT)
    );
    assert_eq!(rows_text(PRESET_STANDARD, OOT), "");
    assert_eq!(rows_text("nonsense", OOT), "");
    assert_eq!(rows_text("", ""), "");
}

/// Applying the rows a profile names through `game_setting` / `game_setting_extras` (what `apply_game_settings` does with `settings.tsv`) gives, for every switch that has a row, the value the profile
/// sets: the sheet and the engine agree. Every row and value is one the sheet accepts.
#[test]
fn the_rows_of_a_profile_set_the_switches_it_sets() {
    for name in [
        PRESET_MEMORY,
        PRESET_PERF_8GB,
        PRESET_QUALITY_40,
        PRESET_TURBO_FPS,
        PRESET_COOLBOOST,
    ] {
        let rows = preset_rows(name, OOT);
        assert!(!rows.is_empty(), "{name}");
        let mut env = std::collections::BTreeMap::new();
        let mut extras = Vec::new();
        for (k, v) in &rows {
            let accepted = GAME_SETTING_CHOICES
                .iter()
                .any(|(row, values)| row == k && values.contains(&v.as_str()));
            assert!(accepted, "{name}: {k} {v} is not a value of the sheet");
            if let Some((e, val)) = game_setting(k, v) {
                env.entry(e).or_insert(val);
            }
            extras.extend_from_slice(game_setting_extras(k, v));
        }
        for (e, v) in extras {
            env.entry(e).or_insert_with(|| v.to_string());
        }
        let mut expected: std::collections::BTreeMap<&str, &str> =
            preset_values(name).iter().copied().collect();
        for (k, v) in preset_game_extras(OOT, name) {
            expected.insert(k, v);
        }
        for e in [
            "DM_FPS_TARGET",
            "DM_RENDER_SCALE",
            "DM_OPMODE",
            "DM_UPSCALER",
            "DM_PRESENT_UPSCALE",
            "DM_PRESENT_SHARP",
            "DM_NVN_TEX_MIP_SKIP",
            "DM_NVN_MEMLESS",
            "DM_PSO_PREPARE_TAIL",
            "DM_PSO_TAIL_QOS",
            "DM_PSO_TAIL_THREADS",
            "DM_FRAMEGEN",
            "DM_FRAMEGEN_SCALE",
            "DM_PSO_NOWAIT",
            "DM_SPIN_POLL",
            "DM_GFX_SCALE",
            "DM_TOUCH_HAPTICS",
            "DM_RUMBLE_MIN",
        ] {
            if let Some(want) = expected.get(e) {
                assert_eq!(env.get(e).map(String::as_str), Some(*want), "{name}: {e}");
            }
        }
    }
}
