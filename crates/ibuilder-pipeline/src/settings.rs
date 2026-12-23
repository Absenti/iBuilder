//! The game's settings and the engine's environment switches (`DM_*`): what the pipeline file did around the engine's `settings.py` and before the
//! boot (`GAME_SETTINGS`, `LAUNCHER_NOTES`, `GAMEAPP_ROWS`, `write_launcher_settings`, `apply_game_settings`, `apply_env_files`, `launcher_*`, `game_gfxapi`).
//!
//! `Documents/games/<id>/launcher.json` is what the app's settings sheet draws; `Documents/games/<id>/settings.tsv` holds the player's choices (the
//! screen writes `mode`, `fps`, `picture`, `show_fps`, and a row per launcher switch by its name); `Documents/env.txt` and `games/<id>/env.txt` are
//! free-form switches for experiments without a new .ipa.

use crate::ctx::Ctx;
use crate::tsv::game_table_dir;
use crate::util::{is_file, read_text, write_atomic};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;

/// `GAME_SETTINGS`: `settings.tsv` row -> the engine's player switch.
pub fn game_setting(key: &str, value: &str) -> Option<(&'static str, String)> {
    let hit = |env: &'static str, v: &str| Some((env, v.to_string()));
    match (key, value) {
        ("mode", "handheld") => hit("DM_OPMODE", "0"),
        ("mode", "docked") => hit("DM_OPMODE", "1"),
        ("fps", "30") => hit("DM_FPS_TARGET", "30"),
        ("fps", "40") => hit("DM_FPS_TARGET", "40"),
        ("fps", "60") => hit("DM_FPS_TARGET", "60"),
        // only for a game whose profile says `fps_max 120` (read by the host since engine-patches-next/0673): any other runs at 60 and the host's log says so
        ("fps", "120") => hit("DM_FPS_TARGET", "120"),
        ("picture", "fill") => hit("DM_PICTURE_FIT", "fill"),
        ("picture", "fit") => hit("DM_PICTURE_FIT", "fit"),
        ("picture", "stretch") => hit("DM_PICTURE_FIT", "stretch"),
        ("show_fps", "1") => hit("DM_SHOW_FPS", "1"),
        ("show_fps", "0") => hit("DM_SHOW_FPS", "0"),
        ("upscaler", "off") => hit("DM_PRESENT_UPSCALE", "off"),
        (
            "render_scale",
            s @ ("1.0" | "0.75" | "0.67" | "0.65" | "0.59" | "0.5" | "0.4" | "0.33"),
        ) => hit("DM_RENDER_SCALE", s),
        // above 100 % (supersampling, experimental): with `DM_RENDER_SCALE_MAX_SUPER=1` (`game_setting_extras`) the host lifts its ceiling to 2.0 for the builds whose render-scale stub
        // takes it (engine 0606-0608: Tears of the Kingdom, Breath of the Wild 1.9.0; Hades II already up to 3.0); elsewhere the host logs `[RED]` and keeps the game's size.
        // The sheet offers these values only for those games ([`SUPERSAMPLE_GAMES`])
        ("render_scale", s @ ("1.25" | "1.5" | "2.0")) => hit("DM_RENDER_SCALE", s),
        // `DM_NVN_TEX_MIP_SKIP` is a NUMBER OF MIP LEVELS to skip, 0, 1 or 2 (`dm/gfx/nvn/nvn_mip_skip.h`, NX2Apple 0055); any larger number reads as 2. The sheet's older values were pixel
        // thresholds (`512`, `256`: the previous form of the switch, with `DM_NVN_TEX_MIP_LEVELS`, which the engine no longer reads): they are kept as the stored rows of games set up before
        // and mean what they were meant to, one level and two
        ("mip_skip", "off" | "0") => hit("DM_NVN_TEX_MIP_SKIP", "0"),
        ("mip_skip", "512" | "1") => hit("DM_NVN_TEX_MIP_SKIP", "1"),
        ("mip_skip", "256" | "2") => hit("DM_NVN_TEX_MIP_SKIP", "2"),
        ("mip_skip", "3") => hit("DM_NVN_TEX_MIP_SKIP", "3"),
        ("lod_bias", b @ ("0" | "0.5" | "1.0" | "1.5" | "2.0")) => hit("DM_NVN_LOD_BIAS", b),
        ("memless", "1") => hit("DM_NVN_MEMLESS", "1"),
        ("memless", "0") => hit("DM_NVN_MEMLESS", "0"),
        ("framegen", "off" | "0") => hit("DM_FRAMEGEN", "0"),
        ("framegen", "on" | "1" | "perf" | "ultra" | "eco") => hit("DM_FRAMEGEN", "1"),
        ("pso_nowait", "1") => hit("DM_PSO_NOWAIT", "1"),
        ("pso_nowait", "0") => hit("DM_PSO_NOWAIT", "0"),
        // `qos_map` is its own independent Advanced Setting (`DM_QOS_MAP=1/0` + `DM_QOS_EDGES=44,56`).
        // `coolboost=qos` is kept only as a legacy compatibility alias for older saved `settings.tsv` files.
        ("qos_map", "1" | "on") => hit("DM_QOS_MAP", "1"),
        ("qos_map", "0" | "off") => hit("DM_QOS_MAP", "0"),
        ("coolboost", "qos") => hit("DM_QOS_MAP", "1"),
        ("live_shaders", m @ ("pause" | "skip" | "off")) => hit("DM_LIVE_SHADERS", m),
        ("prewarm", "off") => hit("DM_PSO_PREPARE_TAIL", "0"),
        ("prewarm", "user") => hit("DM_PSO_PREPARE_TAIL", "user"),
        ("skip_retired", "1") => hit("DM_NVN_POOL_SKIP_RETIRED", "1"),
        ("skip_retired", "0") => hit("DM_NVN_POOL_SKIP_RETIRED", "0"),
        ("skip_shadows", "1") => hit("DM_NVN_SKIP_SHADOWS", "1"),
        ("skip_shadows", "0") => hit("DM_NVN_SKIP_SHADOWS", "0"),
        ("skip_shadows", "rate2") => hit("DM_NVN_SHADOW_RATE", "2"),
        ("skip_shadows", "rate3") => hit("DM_NVN_SHADOW_RATE", "3"),
        ("no_trilinear", "1") => hit("DM_NVN_NO_TRILINEAR", "1"),
        ("no_trilinear", "0") => hit("DM_NVN_NO_TRILINEAR", "0"),
        ("aniso_cap", "1") => hit("DM_NVN_ANISO_CAP", "1"),
        ("aniso_cap", "2") => hit("DM_NVN_ANISO_CAP", "2"),
        ("skip_tess", "1") => hit("DM_NVN_SKIP_TESS", "1"),
        ("skip_tess", "0") => hit("DM_NVN_SKIP_TESS", "0"),
        ("skip_geo", "1") => hit("DM_NVN_SKIP_GEO", "1"),
        ("skip_geo", "0") => hit("DM_NVN_SKIP_GEO", "0"),
        ("skip_bloom", "1") => hit("DM_NVN_SKIP_BLOOM", "1"),
        ("skip_bloom", "0") => hit("DM_NVN_SKIP_BLOOM", "0"),
        ("skip_cubemap", "1") => hit("DM_NVN_SKIP_CUBEMAP", "1"),
        ("skip_cubemap", "0") => hit("DM_NVN_SKIP_CUBEMAP", "0"),
        ("nvn_barrier", "full") => hit("DM_NVN_BARRIER", "full"),
        ("nvn_barrier", "game") => hit("DM_NVN_BARRIER", "game"),
        ("pass_split", "256") => hit("DM_NVN_PASS_SPLIT", "256"),
        ("pass_split", "0") => hit("DM_NVN_PASS_SPLIT", "0"),
        ("gfx_scale", s @ ("0" | "1" | "2")) => hit("DM_GFX_SCALE", s),
        ("fps_hold", "1" | "on") => hit("DM_FPS_HOLD", "on"),
        ("fps_hold", "0" | "off") => hit("DM_FPS_HOLD", "off"),
        ("fps_payback", "off" | "0") => hit("DM_FPS_PAYBACK", "off"),
        ("fps_payback", "on" | "1") => hit("DM_FPS_PAYBACK", "on"),
        ("present_snap", "1") => hit("DM_PRESENT_SNAP", "1"),
        ("present_snap", "0") => hit("DM_PRESENT_SNAP", "0"),
        ("pso_head", "5") => hit("DM_PSO_PREPARE_PERCENT", "5"),
        ("pso_head", "8") => hit("DM_PSO_PREPARE_PERCENT", "8"),
        ("pso_mtl4", "bases" | "full") => hit("DM_PSO_MTL4", "1"),
        ("pso_mtl4", "off") => hit("DM_PSO_MTL4", "0"),
        ("low_latency", "on" | "min") => hit("DM_PRESENT_DRAIN", "1"),
        ("low_latency", "off") => hit("DM_PRESENT_DRAIN", "0"),
        ("aniso", a @ ("4" | "8" | "16")) => hit("DM_NVN_ANISO", a),
        ("shader_prefetch", "1") => hit("DM_NVN_PREFETCH", "1"),
        ("shader_prefetch", "0") => hit("DM_NVN_PREFETCH", "0"),
        ("ue_tex_pool", p @ ("0" | "512" | "768" | "1024")) => hit("DM_UE_TEXTURE_POOL", p),
        ("ue_view_distance", v @ ("0.4" | "0.6" | "0.8" | "1.0")) => hit("DM_UE_VIEW_DISTANCE", v),
        ("ue_lod_bias", b @ ("0" | "1" | "2")) => hit("DM_UE_LOD_BIAS", b),
        ("low_memory", "1") => hit("DM_LOW_MEMORY", "1"),
        ("low_memory", "0") => hit("DM_LOW_MEMORY", "0"),
        ("thermal_cap", "1") => hit("DM_THERMAL_CAP", "1"),
        ("thermal_cap", "0") => hit("DM_THERMAL_CAP", "0"),
        // the heat gearbox (engine-patches-next/0711): a hot device, the game's own handheld picture before the 30 fps cap; the in-game menu changes it live (dm_heat_gears_set)
        ("heat_gears", "1") => hit("DM_HEAT_GEARS", "1"),
        ("heat_gears", "0") => hit("DM_HEAT_GEARS", "0"),
        ("present_sharp", s @ ("0" | "0.25" | "0.5" | "0.75" | "1.0")) => {
            hit("DM_PRESENT_SHARP", s)
        }
        ("pso_nowait_ms", m @ ("0" | "16" | "33" | "50" | "100")) => hit("DM_PSO_NOWAIT_MS", m),
        ("pso_warm_max", m @ ("0" | "3000" | "6000" | "12000" | "20000" | "30000")) => {
            hit("DM_PSO_WARM_MAX", m)
        }
        ("phone_haptics", "1") => hit("DM_PHONE_HAPTICS", "1"),
        ("phone_haptics", "0") => hit("DM_PHONE_HAPTICS", "0"),
        // local multiplayer (engine-patches-next/0566-0567): the game's sockets on the Wi-Fi, other players found by Bonjour, LDN rooms over the same network. Off writes
        // `off`, which the engine reads as no network (anything but `lan`/`online`), so a choice of Non really turns it off whatever an env file said
        ("lan_play", "1") => hit("DM_NETWORK", "lan"),
        ("lan_play", "0") => hit("DM_NETWORK", "off"),
        ("res_trickle", r @ ("0" | "1" | "2" | "4")) => hit("DM_NVN_RES_TRICKLE_MB", r),
        // the touch controls of the iPhone front end (DmGamepad.m reads these when the game starts): the game sheet's « Commandes » screen writes them
        ("touch_size", s @ ("small" | "medium" | "large")) => hit("DM_TOUCH_SIZE", s),
        ("touch_stick", s @ ("corner" | "higher" | "inward")) => hit("DM_TOUCH_STICK", s),
        ("touch_size_portrait", s @ ("small" | "medium" | "large")) => {
            hit("DM_TOUCH_SIZE_PORTRAIT", s)
        }
        ("touch_stick_portrait", s @ ("corner" | "higher" | "inward")) => {
            hit("DM_TOUCH_STICK_PORTRAIT", s)
        }
        // NX2Apple engine switches already present in base-next: mute audio, mix audio, rotation lock, stick deadzones, Switch 2 BLE controllers, Metal HUD, virtual Switch 2 mouse, GPU BC1-3 -> ASTC 4x4 on pre-A17 Pro GPUs
        ("audio_mute", m @ ("0" | "1")) => hit("DM_AUDIO_MUTE", m),
        ("audio_mix", m @ ("0" | "1")) => hit("DM_AUDIO_MIX", m),
        ("audio_channels", c @ ("2" | "6" | "0" | "auto")) => hit("DM_AUDIO_CHANNELS", c),
        ("viewport_custom", m @ ("0" | "1")) => hit("DM_VIEWPORT_CUSTOM", m),
        ("viewport_scale", s)
            if s.parse::<f32>()
                .is_ok_and(|v| v.is_finite() && (0.60..=1.00).contains(&v)) =>
        {
            hit("DM_VIEWPORT_SCALE", s)
        }
        ("viewport_x", s)
            if s.parse::<f32>()
                .is_ok_and(|v| v.is_finite() && (-1.00..=1.00).contains(&v)) =>
        {
            hit("DM_VIEWPORT_X", s)
        }
        ("viewport_y", s)
            if s.parse::<f32>()
                .is_ok_and(|v| v.is_finite() && (-1.00..=1.00).contains(&v)) =>
        {
            hit("DM_VIEWPORT_Y", s)
        }
        ("sw2_motion", m @ ("0" | "1")) => hit("DM_SW2_MOTION", m),
        ("sw2_motion_side", s @ ("L" | "R")) => hit("DM_SW2_MOTION_SIDE", s),
        ("shake_g", s)
            if s.parse::<f32>()
                .is_ok_and(|v| v.is_finite() && (0.5..=5.0).contains(&v)) =>
        {
            hit("DM_SHAKE_G", s)
        }
        ("pad_merge", m @ ("0" | "1")) => hit("DM_PAD_MERGE", m),
        ("stick_motion", m @ ("0" | "1")) => hit("DM_STICK_MOTION", m),
        // G-4.2: the engine draws one touch pad, "3d" (an older sheet's row) is that same pad; "tap" plays by touching the picture (handheld mode only); "auto" is the game's own
        ("pad_layout_preset", "2d" | "3d" | "0" | "1") => hit("DM_PROF_PAD_LAYOUT", "2d"),
        ("pad_layout_preset", "tap" | "2") => hit("DM_PROF_PAD_LAYOUT", "tap"),
        ("rotation", r @ ("auto" | "landscape" | "portrait")) => hit("DM_ROTATION", r),
        ("stick_deadzone_l", z @ ("0" | "5" | "10" | "15" | "20" | "25" | "30" | "40" | "50")) => {
            hit("DM_STICK_DEADZONE_L", z)
        }
        ("stick_deadzone_r", z @ ("0" | "5" | "10" | "15" | "20" | "25" | "30" | "40" | "50")) => {
            hit("DM_STICK_DEADZONE_R", z)
        }
        ("sw2_controllers", m @ ("0" | "1")) => hit("DM_SW2", m),
        ("metal_hud", m @ ("0" | "1")) => hit("DM_METAL_HUD", m),
        ("virtual_nmouse", m @ ("0" | "1")) => hit("DM_VIRTUAL_NMOUSE", m),
        ("no_bc_astc", m @ ("all" | "bc1" | "0")) => hit("DM_NO_BC_ASTC", m),
        // no `pad_layout_portrait` any more: nxnative 12809b7's DmGamepad.m has one touch layout (+ Tap, the in-game menu's) and reads no DM_PAD_LAYOUT_PORTRAIT
        // the Switch 2 controllers' GL / GR back buttons (nxnative 12809b7: DM_PAD_MAP's source-only names, unassigned by default; DmGamepad.m reads it at the start)
        ("pad_back", "zlzr") => hit("DM_PAD_MAP", "GL=ZL,GR=ZR"),
        ("pad_back", "lr") => hit("DM_PAD_MAP", "GL=L,GR=R"),
        ("pad_back", "l3r3") => hit("DM_PAD_MAP", "GL=LS,GR=RS"),
        // shaders missing from the library, translated while the game runs (paches/0008): the settings sheet and the in-game menu both write DM_LIVE_SHADERS
        ("DM_LIVE_SHADERS", m @ ("pause" | "skip" | "off")) => hit("DM_LIVE_SHADERS", m),
        // end-of-render present filters (engine patches 0601-0603, all off by default): edge smoothing on the final image, a colour profile, a 2D filter
        ("present_aa", a @ ("0" | "1")) => hit("DM_PRESENT_AA", a),
        ("present_color", c @ ("off" | "neutral" | "vivid" | "cinema")) => {
            hit("DM_PRESENT_COLOR", c)
        }
        ("present_filter", f @ ("off" | "integer" | "lcd" | "crt")) => hit("DM_PRESENT_FILTER", f),
        // experimental, all off by default (engine 0611-0613 GPU memory, 0620-0621 MetalFX): the sheet's « Expérimental » group
        ("mfx_temporal", t @ ("0" | "1")) => hit("DM_MFX_TEMPORAL", t),
        ("mfx_interp", t @ ("0" | "1")) => hit("DM_MFX_INTERP", t),
        ("pass_trim", t @ ("0" | "1" | "audit")) => hit("DM_NVN_PASS_TRIM", t),
        ("tex_lossy", t @ ("0" | "1")) => hit("DM_TEX_LOSSY", t),
        ("lod_bias_auto", t @ ("0" | "1")) => hit("DM_LOD_BIAS_AUTO", t),
        ("present_dither", t @ ("0" | "1")) => hit("DM_PRESENT_DITHER", t),
        ("tex_adaptive", t @ ("0" | "1")) => hit("DM_TEX_ADAPTIVE", t),
        // multi-account user slot (`DM_USER`, hle_account_users.c): 1..=8, default 1
        ("user" | "DM_USER", u @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8")) => {
            hit("DM_USER", u)
        }
        // explicit LAN peer IPv4 list (`DM_LAN_PEERS`, dm_lan_peers.h): comma, semicolon or space separated IPv4s
        ("lan_peers" | "DM_LAN_PEERS", raw) => {
            normalize_lan_peers(raw).map(|v| ("DM_LAN_PEERS", v))
        }
        // motion / gyro sensors (`DM_MOTION`, `DM_PHONE_MOTION`, hle_hid.c & DmGamepad.m)
        ("motion" | "DM_MOTION", m @ ("0" | "1")) => hit("DM_MOTION", m),
        ("phone_motion" | "DM_PHONE_MOTION", m @ ("auto" | "0" | "1")) => hit("DM_PHONE_MOTION", m),
        _ => None,
    }
}

/// Validate and normalize a `DM_LAN_PEERS` value (comma, semicolon, or whitespace separated IPv4
/// addresses, matching `dm_lan_peers.h`). Returns `None` when empty or when any token is not a
/// valid IPv4 address.
pub fn normalize_lan_peers(raw: &str) -> Option<String> {
    let mut out = Vec::new();
    for tok in raw.split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace()) {
        if tok.is_empty() {
            continue;
        }
        let ip: std::net::Ipv4Addr = tok.parse().ok()?;
        out.push(ip.to_string());
    }
    if out.is_empty() {
        None
    } else {
        Some(out.join(","))
    }
}

pub const LAUNCHER_DROP_UNLESS_PULLING: [&str; 2] = ["DM_PSO_MTL4", "DM_PSO_PREBUILD"];

/// A line under each row of the settings sheet that the engine's catalogue leaves without one (GameApp's words, from docs/env_switches.tsv's meaning of each switch).
// table rows are kept one per line as written (rustfmt would put every field of every row on its own line)
#[rustfmt::skip]
pub const LAUNCHER_NOTES: [(&str, &str); 19] = [
    ("DM_FPS_TARGET", "The frame-rate cap. Each frame stays on screen a whole number of refreshes, so the rate is steady (30, 60 or 120) instead of uneven."),
    ("DM_PRESENT_INTERVAL", "30 fps follows the rate the game sets for itself; 60 fps shows a frame at every refresh."),
    ("DM_RENDER_SCALE", "The size of the game's 3D image. Lower is faster and keeps the phone cooler; the picture is scaled up to the screen."),
    ("DM_UPSCALER", "The game's own upscaling shaders, or Apple's MetalFX in their place."),
    ("DM_LANG", "The language the game starts in."),
    ("DM_SHOW_FPS", "Shows the frames per second at the top of the screen. The gear's menu in the game turns it on and off too."),
    ("DM_TOUCH_HAPTICS", "A light tap you feel when you press an on-screen button."),
    ("DM_RUMBLE", "The game's vibrations, on a connected controller or on the phone."),
    ("DM_RUMBLE_GAIN", "How strong the vibrations are: 1 is the game's own strength, 0 is silent, 3 is three times stronger."),
    ("DM_RUMBLE_MIN", "Vibrations fainter than this level are dropped, and the rest keep their full range. Raise it if a controller keeps humming in a game that sends constant faint rumble (Mario Kart 8 Deluxe: 0.45). The phone is not affected."),
    ("DM_PAD_PRESS_TO_JOIN", "With several controllers: a controller becomes a player only when you press one of its buttons, and takes the first free player number. Off, each controller gets a player number when it connects."),
    ("DM_PAD_LETTERS", "A controller that is not Nintendo's: its face buttons do what their letter says (Xbox A is A) instead of keeping their place (the bottom button is B)."),
    ("DM_NVN_ENC_THREAD", "Prepares the GPU's work on a second thread while the game goes on. Faster in most games; turn it off only if a game shows glitches."),
    ("DM_FPS_HOLD", "When frames come late, each one stays on screen one more refresh: a steady 30 instead of an uneven 40 to 55 that stutters. Off, every frame aims for the cap: more frames, less even."),
    ("DM_METAL_HUD", "Apple's Metal overlay over the game: frame rate, frame and GPU time, memory. For checking performance."),
    ("DM_USER", "The local user slot (1 to 8, default 1) preselected when the game starts. Each user keeps separate account save data."),
    ("DM_LAN_PEERS", "Comma, semicolon or space separated IPv4 addresses of other players on the same Wi-Fi or Ethernet network (used with LAN play)."),
    ("DM_MOTION", "Enables six-axis motion and gyro sensors from connected controllers and the phone (1 on, 0 off)."),
    ("DM_PHONE_MOTION", "Whether the phone's own gyro feeds player 1's six-axis sensor: auto (only while no controller sends motion), 1 (always), or 0 (never)."),
];

/// Notes that replace the catalogue's own (`DM_PRESENT_SNAP`'s and `DM_OPMODE`'s say more than the catalogue's).
// table rows are kept one per line as written (rustfmt would put every field of every row on its own line)
#[rustfmt::skip]
pub const LAUNCHER_NOTES_REPLACE: [(&str, &str); 3] = [
    ("DM_FRAMEGEN", "Makes an extra frame between each two of the game's frames while it runs at 30 fps: it looks like 60. Nothing is made at 40, 60 or 120 fps. Costs GPU time and at least half a frame more delay; fast moving edges may shimmer."),
    ("DM_PRESENT_SNAP", "Copies each finished frame aside so the game can start the next one at once. Can smooth heavy scenes, at the cost of up to one frame more display latency."),
    ("DM_OPMODE", "Docked renders as on a TV (often up to 1080p); handheld as on the Switch's own screen (up to 720p): about half the pixels or fewer, so faster and cooler. This is the way to lower the resolution of any game. Read when the game starts."),
];

/// The engine switches a `settings.tsv` row sets BESIDE what [`game_setting`] maps it to (one player choice, several switches). Every name here is read by the engine
/// (`hc-flags/tests/engine_env.rs` checks it against the engine's sources).
///
/// `upscaler` values: `metalfx_quality|balanced|performance` turn the present's MetalFX spatial scaler on with a render scale of 0.67 / 0.59 / 0.5 (Apple's own presets: 1/1.5, 1/1.7, 1/2 of the
/// output; the engine has only the SPATIAL scaler in the present, no temporal one). `metalfx_auto` is MetalFX plus the game's own dynamic resolution (`DM_DYNAMIC_RESOLUTION=1`, no
/// `DM_RENDER_SCALE`, which would hold the size and turn the dynamic resolution off): the engine reads it only for the builds in [`DYNAMIC_RESOLUTION_GAMES`] and their bounds are the game's own. `metalfx_game` (older stored rows and the
/// sheet's first version call it `metalfx_temporal`: it never was a temporal scaler) also replaces the GAME's own upscaler network (NDSR) by MetalFX's SPATIAL scaler (`DM_UPSCALER=metalfx`,
/// `nvn_mtl.m` `up_mfx_encode`, docs/env_switches.tsv: "draws the game's own upscaler shaders with MetalFX's spatial scaler"); it has an effect only in a game that has such shaders.
pub fn game_setting_extras(key: &str, value: &str) -> &'static [EnvPair] {
    match (key, value) {
        ("upscaler", "metalfx_quality") => &[
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
            ("DM_RENDER_SCALE", "0.67"),
        ],
        ("upscaler", "metalfx_balanced") => &[
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
            ("DM_RENDER_SCALE", "0.59"),
        ],
        ("upscaler", "metalfx_auto") => &[
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
            ("DM_DYNAMIC_RESOLUTION", "1"),
        ],
        ("upscaler", "metalfx_performance") => &[
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
            ("DM_RENDER_SCALE", "0.5"),
        ],
        ("upscaler", "metalfx_game" | "metalfx_temporal") => {
            &[("DM_UPSCALER", "metalfx"), ("DM_PRESENT_UPSCALE", "off")]
        }
        ("memless", "1") => &[("DM_NVN_MS_FUSE", "1")],
        ("framegen", "on" | "1") => &[("DM_PRESENT_SNAP", "1")],
        // The motion between two frames is found off the GPU (engine 0700): by the video encoder, else by the Neural Engine. A device with neither gets « on »'s pictures from the GPU
        ("framegen", "eco") => &[("DM_FRAMEGEN_ENGINE", "auto"), ("DM_PRESENT_SNAP", "1")],
        ("framegen", "perf") => &[
            ("DM_FRAMEGEN_SCALE", "0.65"),
            ("DM_PRESENT_SNAP", "1"),
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
        ],
        ("framegen", "ultra") => &[
            ("DM_FRAMEGEN_SCALE", "0.5"),
            ("DM_PRESENT_SNAP", "1"),
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_FX_DYNIN", "1"),
        ],
        ("qos_map", "1" | "on") => &[("DM_QOS_EDGES", "44,56")],
        // Legacy `coolboost=qos` alias: balanced's switches plus the engine's thread QoS map (`hle_thread.c`).
        ("coolboost", "qos") => &[
            ("DM_QOS_EDGES", "44,56"),
            ("DM_SPIN_POLL", "250"),
            ("DM_YIELD_BACKOFF", "500:300"),
            ("DM_BC6H_RGB9E5", "1"),
        ],
        ("coolboost", "balanced" | "1") => &[
            ("DM_SPIN_POLL", "250"),
            ("DM_YIELD_BACKOFF", "500:300"),
            ("DM_BC6H_RGB9E5", "1"),
        ],
        ("coolboost", "max") => &[
            ("DM_SPIN_POLL", "200"),
            ("DM_YIELD_BACKOFF", "500:300"),
            ("DM_BC6H_RGB9E5", "1"),
            ("DM_RT_FRAME", "0"),
            ("DM_RT_COMP", "5"),
            ("DM_NVN_PREFETCH", "0"),
            ("DM_TOUCH_HAPTICS", "0"),
            ("DM_RUMBLE_MIN", "0.35"),
        ],
        ("prewarm", "user") => &[
            ("DM_PSO_TAIL_QOS", "background"),
            ("DM_PSO_TAIL_THREADS", "1"),
            ("DM_PSO_SEEN_FIRST", "1"),
        ],
        ("prewarm", "low") => &[
            ("DM_PSO_PREPARE_TAIL", "1"),
            ("DM_PSO_TAIL_QOS", "background"),
            ("DM_PSO_TAIL_THREADS", "1"),
            ("DM_PSO_SEEN_FIRST", "1"),
        ],
        ("prewarm", "fast") => &[
            ("DM_PSO_PREPARE_TAIL", "1"),
            ("DM_PSO_TAIL_QOS", "utility"),
            ("DM_PSO_TAIL_THREADS", "2"),
            ("DM_PSO_SEEN_FIRST", "1"),
        ],
        ("pso_mtl4", "bases") => &[("DM_PSO_HYBRID", "0"), ("DM_PSO_PREBUILD", "0")],
        ("pso_mtl4", "full") => &[("DM_PSO_HYBRID", "1"), ("DM_PSO_PREBUILD", "1")],
        ("low_latency", "on") => &[("DM_PRESENT_LATCH", "1")],
        // « Min »: one frame of latency AND two drawables (engine 0606-0608 `DM_PRESENT_DRAWABLES=2`, unset = the system's 3). Never two drawables with DM_PRESENT_LATENCY=2
        ("low_latency", "min") => &[
            ("DM_PRESENT_LATCH", "1"),
            ("DM_PRESENT_LATENCY", "1"),
            ("DM_PRESENT_DRAWABLES", "2"),
        ],
        ("render_scale", "1.25" | "1.5" | "2.0") => &[("DM_RENDER_SCALE_MAX_SUPER", "1")],
        ("low_latency", "off") => &[("DM_PRESENT_LATCH", "0")],
        ("ue_view_distance", "0.4") => &[
            ("DM_UE_FOLIAGE_DISTANCE", "0.4"),
            ("DM_UE_SHADOW_DISTANCE", "0.4"),
        ],
        ("ue_view_distance", "0.6") => &[
            ("DM_UE_FOLIAGE_DISTANCE", "0.6"),
            ("DM_UE_SHADOW_DISTANCE", "0.6"),
        ],
        ("ue_view_distance", "0.8") => &[
            ("DM_UE_FOLIAGE_DISTANCE", "0.8"),
            ("DM_UE_SHADOW_DISTANCE", "0.8"),
        ],
        ("ue_view_distance", "1.0") => &[
            ("DM_UE_FOLIAGE_DISTANCE", "1.0"),
            ("DM_UE_SHADOW_DISTANCE", "1.0"),
        ],
        ("skip_shadows", "rate2" | "rate3") => &[("DM_NVN_SKIP_SHADOWS", "0")],
        ("skip_shadows", "0" | "1") => &[("DM_NVN_SHADOW_RATE", "0")],
        ("aniso_cap", "1" | "2") => &[("DM_NVN_ANISO", "0")],
        _ => &[],
    }
}

/// Every `DM_*` environment variable governed by a short `settings.tsv` key (case-insensitive).
/// Used by `apply_preset` so explicit `"auto"`, `"off"`, or `"0"` player choices prevent the preset
/// from backfilling switches belonging to that setting.
pub fn setting_owned_envs(key: &str) -> &'static [&'static str] {
    match key.to_ascii_lowercase().as_str() {
        "mode" => &["DM_OPMODE"],
        "fps" => &["DM_FPS_TARGET"],
        "picture" => &["DM_PICTURE_FIT"],
        "show_fps" => &["DM_SHOW_FPS"],
        "upscaler" => &[
            "DM_UPSCALER",
            "DM_PRESENT_UPSCALE",
            "DM_FX_DYNIN",
            "DM_DYNAMIC_RESOLUTION",
            "DM_RENDER_SCALE",
        ],
        "render_scale" => &["DM_RENDER_SCALE", "DM_RENDER_SCALE_MAX_SUPER"],
        "mip_skip" => &["DM_NVN_TEX_MIP_SKIP"],
        "lod_bias" => &["DM_NVN_LOD_BIAS"],
        "memless" => &["DM_NVN_MEMLESS", "DM_NVN_MS_FUSE"],
        "framegen" => &[
            "DM_FRAMEGEN",
            "DM_FRAMEGEN_SCALE",
            "DM_FRAMEGEN_ENGINE",
            "DM_PRESENT_SNAP",
            "DM_PRESENT_UPSCALE",
            "DM_FX_DYNIN",
        ],
        "pso_nowait" => &["DM_PSO_NOWAIT"],
        "coolboost" => &[
            "DM_QOS_MAP",
            "DM_QOS_EDGES",
            "DM_SPIN_POLL",
            "DM_YIELD_BACKOFF",
            "DM_BC6H_RGB9E5",
            "DM_RT_FRAME",
            "DM_RT_COMP",
            "DM_NVN_PREFETCH",
            "DM_TOUCH_HAPTICS",
            "DM_RUMBLE_MIN",
        ],
        "qos_map" => &["DM_QOS_MAP", "DM_QOS_EDGES"],
        "live_shaders" | "dm_live_shaders" => &["DM_LIVE_SHADERS"],
        "prewarm" => &[
            "DM_PSO_PREPARE_TAIL",
            "DM_PSO_TAIL_QOS",
            "DM_PSO_TAIL_THREADS",
            "DM_PSO_SEEN_FIRST",
        ],
        "pso_head" => &["DM_PSO_PREPARE_PERCENT"],
        "pso_mtl4" => &["DM_PSO_MTL4", "DM_PSO_HYBRID", "DM_PSO_PREBUILD"],
        "skip_shadows" => &["DM_NVN_SKIP_SHADOWS", "DM_NVN_SHADOW_RATE"],
        "no_trilinear" => &["DM_NVN_NO_TRILINEAR"],
        "aniso_cap" => &["DM_NVN_ANISO_CAP", "DM_NVN_ANISO"],
        "skip_tess" => &["DM_NVN_SKIP_TESS"],
        "skip_geo" => &["DM_NVN_SKIP_GEO"],
        "skip_bloom" => &["DM_NVN_SKIP_BLOOM"],
        "skip_cubemap" => &["DM_NVN_SKIP_CUBEMAP"],
        "skip_retired" => &["DM_NVN_POOL_SKIP_RETIRED"],
        "nvn_barrier" => &["DM_NVN_BARRIER"],
        "pass_split" => &["DM_NVN_PASS_SPLIT"],
        "gfx_scale" => &["DM_GFX_SCALE"],
        "fps_hold" => &["DM_FPS_HOLD"],
        "fps_payback" => &["DM_FPS_PAYBACK"],
        "present_snap" => &["DM_PRESENT_SNAP"],
        "low_latency" => &[
            "DM_PRESENT_DRAIN",
            "DM_PRESENT_LATCH",
            "DM_PRESENT_LATENCY",
            "DM_PRESENT_DRAWABLES",
        ],
        "aniso" => &["DM_NVN_ANISO"],
        "shader_prefetch" => &["DM_NVN_PREFETCH"],
        "ue_tex_pool" => &["DM_UE_TEXTURE_POOL"],
        "ue_view_distance" => &[
            "DM_UE_VIEW_DISTANCE",
            "DM_UE_FOLIAGE_DISTANCE",
            "DM_UE_SHADOW_DISTANCE",
        ],
        "ue_lod_bias" => &["DM_UE_LOD_BIAS"],
        "low_memory" => &["DM_LOW_MEMORY"],
        "thermal_cap" => &["DM_THERMAL_CAP"],
        "heat_gears" => &["DM_HEAT_GEARS"],
        "present_sharp" => &["DM_PRESENT_SHARP"],
        "pso_nowait_ms" => &["DM_PSO_NOWAIT_MS"],
        "pso_warm_max" => &["DM_PSO_WARM_MAX"],
        "phone_haptics" => &["DM_PHONE_HAPTICS"],
        "lan_play" => &["DM_NETWORK"],
        "res_trickle" => &["DM_NVN_RES_TRICKLE_MB"],
        "touch_size" => &["DM_TOUCH_SIZE"],
        "touch_stick" => &["DM_TOUCH_STICK"],
        "touch_size_portrait" => &["DM_TOUCH_SIZE_PORTRAIT"],
        "touch_stick_portrait" => &["DM_TOUCH_STICK_PORTRAIT"],
        "audio_mute" => &["DM_AUDIO_MUTE"],
        "audio_mix" => &["DM_AUDIO_MIX"],
        "audio_channels" => &["DM_AUDIO_CHANNELS"],
        "viewport_custom" => &["DM_VIEWPORT_CUSTOM"],
        "viewport_scale" => &["DM_VIEWPORT_SCALE"],
        "viewport_x" => &["DM_VIEWPORT_X"],
        "viewport_y" => &["DM_VIEWPORT_Y"],
        "sw2_motion" => &["DM_SW2_MOTION"],
        "sw2_motion_side" => &["DM_SW2_MOTION_SIDE"],
        "shake_g" => &["DM_SHAKE_G"],
        "pad_merge" => &["DM_PAD_MERGE"],
        "stick_motion" => &["DM_STICK_MOTION"],
        "pad_layout_preset" => &["DM_PROF_PAD_LAYOUT"],
        "rotation" => &["DM_ROTATION"],
        "stick_deadzone_l" => &["DM_STICK_DEADZONE_L"],
        "stick_deadzone_r" => &["DM_STICK_DEADZONE_R"],
        "sw2_controllers" => &["DM_SW2"],
        "metal_hud" => &["DM_METAL_HUD"],
        "virtual_nmouse" => &["DM_VIRTUAL_NMOUSE"],
        "no_bc_astc" => &["DM_NO_BC_ASTC"],
        "pad_back" => &["DM_PAD_MAP"],
        "present_aa" => &["DM_PRESENT_AA"],
        "present_color" => &["DM_PRESENT_COLOR"],
        "present_filter" => &["DM_PRESENT_FILTER"],
        "mfx_temporal" => &["DM_MFX_TEMPORAL"],
        "mfx_interp" => &["DM_MFX_INTERP"],
        "pass_trim" => &["DM_NVN_PASS_TRIM"],
        "tex_lossy" => &["DM_TEX_LOSSY"],
        "lod_bias_auto" => &["DM_LOD_BIAS_AUTO"],
        "present_dither" => &["DM_PRESENT_DITHER"],
        "tex_adaptive" => &["DM_TEX_ADAPTIVE"],
        "user" | "dm_user" => &["DM_USER"],
        "lan_peers" | "dm_lan_peers" => &["DM_LAN_PEERS"],
        "motion" | "dm_motion" => &["DM_MOTION"],
        "phone_motion" | "dm_phone_motion" => &["DM_PHONE_MOTION"],
        _ => &[],
    }
}

/// Whether the player's `value` for the row `key` really decides `env`, one of [`setting_owned_envs`]'s. Frame generation speaks for the upscaler only with the choices that turn it on
/// (`perf`, `ultra`): « Off » beside a profile that draws the 3D at 59 % took MetalFX away and left the small picture stretched (C-3.13).
fn owned_by_value(key: &str, value: &str, env: &str) -> bool {
    !(key.eq_ignore_ascii_case("framegen")
        && matches!(env, "DM_PRESENT_UPSCALE" | "DM_FX_DYNIN")
        && !matches!(value, "perf" | "ultra"))
}

/// Every `settings.tsv` row (key, values) the app's sheet writes and this module understands: [`settable_switches`] runs them through [`game_setting`] and [`game_setting_extras`].
/// Add a row here with every new arm of those two functions.
// table rows are kept one per line as written
#[rustfmt::skip]
pub const GAME_SETTING_CHOICES: [(&str, &[&str]); 90] = [
    ("mode", &["handheld", "docked"]),
    ("fps", &["30", "40", "60", "120"]),
    ("picture", &["fill", "fit", "stretch"]),
    ("show_fps", &["1", "0"]),
    ("upscaler", &["off", "metalfx_quality", "metalfx_balanced", "metalfx_performance", "metalfx_auto", "metalfx_game", "metalfx_temporal"]),
    ("render_scale", &["1.0", "0.75", "0.67", "0.65", "0.59", "0.5", "0.4", "0.33", "1.25", "1.5", "2.0"]),
    ("mip_skip", &["off", "0", "512", "1", "256", "2", "3"]),
    ("lod_bias", &["0", "0.5", "1.0", "1.5", "2.0"]),
    ("memless", &["1", "0"]),
    ("framegen", &["off", "0", "on", "1", "perf", "ultra", "eco"]),
    ("pso_nowait", &["1", "0"]),
    ("coolboost", &["off", "0", "balanced", "1", "max", "qos"]),
    ("qos_map", &["1", "0"]),
    ("live_shaders", &["pause", "skip", "off"]),
    ("prewarm", &["off", "user", "low", "fast"]),
    ("pso_head", &["auto", "5", "8"]),
    ("pso_mtl4", &["bases", "full", "off"]),
    ("skip_shadows", &["0", "rate2", "rate3", "1"]),
    ("no_trilinear", &["0", "1"]),
    ("aniso_cap", &["auto", "2", "1"]),
    ("skip_tess", &["0", "1"]),
    ("skip_geo", &["0", "1"]),
    ("skip_bloom", &["0", "1"]),
    ("skip_cubemap", &["0", "1"]),
    ("DM_LIVE_SHADERS", &["pause", "skip", "off"]),
    ("skip_retired", &["1", "0"]),
    ("nvn_barrier", &["full", "game"]),
    ("pass_split", &["256", "0"]),
    ("gfx_scale", &["0", "1", "2"]),
    ("fps_hold", &["1", "0"]),
    ("fps_payback", &["on", "off"]),
    ("present_snap", &["0", "1"]),
    ("low_latency", &["on", "min", "off"]),
    ("aniso", &["4", "8", "16"]),
    ("shader_prefetch", &["1", "0"]),
    ("ue_tex_pool", &["0", "512", "768", "1024"]),
    ("ue_view_distance", &["0.4", "0.6", "0.8", "1.0"]),
    ("ue_lod_bias", &["0", "1", "2"]),
    ("low_memory", &["1", "0"]),
    ("thermal_cap", &["1", "0"]),
    ("heat_gears", &["1", "0"]),
    ("present_sharp", &["0", "0.25", "0.5", "0.75", "1.0"]),
    ("pso_nowait_ms", &["0", "16", "33", "50", "100"]),
    ("pso_warm_max", &["0", "3000", "6000", "12000", "20000", "30000"]),
    ("phone_haptics", &["1", "0"]),
    ("lan_play", &["1", "0"]),
    ("res_trickle", &["0", "1", "2", "4"]),
    ("touch_size", &["small", "medium", "large"]),
    ("touch_stick", &["corner", "higher", "inward"]),
    ("touch_size_portrait", &["small", "medium", "large"]),
    ("touch_stick_portrait", &["corner", "higher", "inward"]),
    ("audio_mute", &["0", "1"]),
    ("audio_mix", &["0", "1"]),
    ("audio_channels", &["2", "6", "auto"]),
    ("viewport_custom", &["0", "1"]),
    ("viewport_scale", &["0.60", "0.80", "1.00"]),
    ("viewport_x", &["-0.50", "0", "0.50"]),
    ("viewport_y", &["-0.50", "0", "0.50"]),
    ("sw2_motion", &["0", "1"]),
    ("sw2_motion_side", &["L", "R"]),
    ("shake_g", &["1.0", "1.5", "2.5"]),
    ("pad_merge", &["0", "1"]),
    ("stick_motion", &["0", "1"]),
    ("pad_layout_preset", &["auto", "2d", "tap"]),
    ("rotation", &["auto", "landscape", "portrait"]),
    ("stick_deadzone_l", &["0", "5", "10", "15", "20", "25", "30", "40", "50"]),
    ("stick_deadzone_r", &["0", "5", "10", "15", "20", "25", "30", "40", "50"]),
    ("sw2_controllers", &["0", "1"]),
    ("metal_hud", &["0", "1"]),
    ("virtual_nmouse", &["1", "0"]),
    ("no_bc_astc", &["all", "bc1", "0"]),
    ("pad_back", &["zlzr", "lr", "l3r3"]),
    ("present_aa", &["0", "1"]),
    ("present_color", &["off", "neutral", "vivid", "cinema"]),
    ("present_filter", &["off", "integer", "lcd", "crt"]),
    ("mfx_temporal", &["0", "1"]),
    ("mfx_interp", &["0", "1"]),
    ("pass_trim", &["0", "audit", "1"]),
    ("tex_lossy", &["0", "1"]),
    ("lod_bias_auto", &["0", "1"]),
    ("present_dither", &["0", "1"]),
    ("tex_adaptive", &["0", "1"]),
    ("user", &["1", "2", "3", "4", "5", "6", "7", "8"]),
    ("DM_USER", &["1", "2", "3", "4", "5", "6", "7", "8"]),
    ("lan_peers", &["192.168.1.10", "192.168.1.10,192.168.1.11"]),
    ("DM_LAN_PEERS", &["192.168.1.10", "192.168.1.10,192.168.1.11"]),
    ("motion", &["1", "0"]),
    ("DM_MOTION", &["1", "0"]),
    ("phone_motion", &["auto", "1", "0"]),
    ("DM_PHONE_MOTION", &["auto", "1", "0"]),
];

/// The names of [`gameapp_rows`] that are read by the app itself and not by the engine (`DM_METALFX` is expanded into engine switches, `DM_EXTERNAL_DISPLAY` is GameAppExternal's)
pub const APP_LEVEL_SWITCHES: [&str; 2] = ["DM_METALFX", "DM_EXTERNAL_DISPLAY"];
/// The names of [`gameapp_rows`] the engine (or its host layer) reads
pub const GAMEAPP_ENGINE_SWITCHES: [&str; 3] = [
    "DM_PRESENT_DRAIN",
    "DM_LIVE_SHADERS",
    "DM_PSO_BINARY_ARCHIVE",
];

/// Every engine switch (`DM_*`) this module can send to the engine: the settings rows, their extras, the linked switches, MetalFX's levels and the profiles. The engine must read each one:
/// `crates/hc-flags/tests/engine_env.rs` fails on a name the engine's sources do not read, so a switch that does nothing cannot be added silently.
pub fn settable_switches() -> BTreeSet<&'static str> {
    let mut out: BTreeSet<&'static str> = BTreeSet::new();
    for (key, values) in GAME_SETTING_CHOICES {
        for v in values {
            if let Some((e, _)) = game_setting(key, v) {
                out.insert(e);
            }
            out.extend(game_setting_extras(key, v).iter().map(|(e, _)| *e));
        }
    }
    for ((e, _), extra) in LINKED_SWITCHES {
        out.insert(e);
        out.extend(extra.iter().map(|(e, _)| *e));
    }
    out.insert("DM_RENDER_SCALE");
    out.insert("DM_PRESENT_UPSCALE");
    // the rows GameApp adds to the sheet that the engine reads (the others are in `APP_LEVEL_SWITCHES`; a test keeps the two lists equal to `gameapp_rows`)
    out.extend(GAMEAPP_ENGINE_SWITCHES);
    for set in [
        &PRESET_MEMORY_VALUES[..],
        &PRESET_PERF_8GB_VALUES[..],
        &PRESET_QUALITY_40_VALUES[..],
        &PRESET_TURBO_FPS_VALUES[..],
        &PRESET_COOLBOOST_VALUES[..],
    ] {
        out.extend(set.iter().map(|(e, _)| *e));
    }
    out.extend(PRESET_GAME_EXTRAS.iter().map(|(_, _, e, _)| *e));
    out.insert(FPS40_GENERIC_ENV);
    out.insert("DM_RENDER_SCALE_MAX_SUPER");
    out.retain(|e| e.starts_with("DM_"));
    out
}

/// `GAMEAPP_ROWS`: rows GameApp adds to the engine's catalogue. Low latency: DM_PRESENT_DRAIN drains the frames standing in the display link's queue, and
/// DM_PRESENT_LATCH (which needs the drain) shows a present on the tick that woke it; both on on the Mac (present-to-screen 48.3 -> 31.8 ms on Ocarina of Time, upstream PR #2757).
/// Not set on iOS, the engine drains and does no more (engine-patches-next/0671): the row's default is on, so « off » is written and really stops it. The app's own sheet has the
/// `low_latency` row instead, whose « Auto » leaves the switch unset; its « on » sets the drain and the latch (`LINKED_SWITCHES`).
pub fn gameapp_rows() -> Vec<Value> {
    vec![
        json!({"env": "DM_PRESENT_DRAIN", "kind": "toggle", "section": "Performance", "label": "Low latency", "default": "1", "on": "1", "off": "0",
               "note": "Keeps finished frames from waiting in line for the screen, so one long hitch does not leave the picture late behind your input for the rest of the game. On by default. Not measured on iPhone by the engine: turn it off if the game stutters every few seconds."}),
        // paches/0008: a shader the game's library lacks is translated while the game runs, and kept for the next starts
        json!({"env": "DM_LIVE_SHADERS", "kind": "choice", "section": "Graphics", "label": "Missing graphics", "default": "pause", "level": "basic",
               "options": [["pause", "Pause the game a moment"], ["skip", "Keep playing"], ["off", "Off"]],
               "note": "When the game draws something its shader library lacks, the app translates it while you play and keeps it for the next starts. Pause: the picture stops a moment and the object is drawn from its first frame. Keep playing: it appears a moment later. Off: it is not drawn. Also in the in-game menu."}),
        // engine patch 0414 (it replaces paches/0009): pipelines kept in a bounded per-game binary archive written at backgrounding, SIGTERM and exit (the host reads DM_PSO_BINARY_ARCHIVE: 0 off)
        json!({"env": "DM_PSO_BINARY_ARCHIVE", "kind": "toggle", "section": "Performance", "label": "Pipeline cache", "default": "1", "on": "1", "off": "0",
               "note": "Keeps the graphics pipelines the game builds (up to 256 MB on the phone) so the next starts do not build them again. Built in the background; cleared when the app, the OS or the shaders change. Turn it off if the phone runs short of storage."}),
        // DM_METALFX is expanded into the engine's own switches (METALFX_LEVELS, apply_game_settings)
        json!({"env": "DM_METALFX", "kind": "choice", "section": "Graphics", "label": "MetalFX upscaling", "default": "off", "level": "basic",
               "options": [["off", "Off"], ["quality", "Quality"], ["performance", "Performance"]],
               "note": "Apple's MetalFX scales the picture up to the screen instead of a plain stretch. Quality renders the game's 3D image at 0.67 of its size, Performance at 0.5, in the games that allow it (Render scale); the rest keep their size and only the final scaling changes. Uses some GPU time; cooler than a larger picture."}),
        // gameapp/GameAppExternal.cs reads this one (the environment, else the game's settings.tsv): no engine switch behind it
        json!({"env": "DM_EXTERNAL_DISPLAY", "kind": "choice", "section": "Graphics", "label": "External display", "default": "tv", "level": "basic",
               "options": [["tv", "Game on the TV, iPhone as controller"], ["mirror", "Mirror the iPhone"]],
               "note": "With a TV or monitor connected (USB-C or AirPlay), the game fills it at its own resolution and the iPhone becomes the controller: bigger buttons, the game menu, and \"Playing on the TV\" when a controller is connected. Mirror shows the iPhone on the display as it is. Taking the display away brings the game back to the phone without stopping it."}),
    ]
}

/// An (engine switch, value) pair.
pub type EnvPair = (&'static str, &'static str);

/// `LINKED_SWITCHES`: one player toggle that needs a second switch.
pub const LINKED_SWITCHES: [(EnvPair, &[EnvPair]); 1] =
    [(("DM_PRESENT_DRAIN", "1"), &[("DM_PRESENT_LATCH", "1")])];

/// `METALFX_LEVELS`: DM_METALFX -> the engine's switches: `DM_PRESENT_UPSCALE=metalfx` (the present's spatial scaler, nvn_mtl.m fx_encode) and, where the game has a render scale stub,
/// `DM_RENDER_SCALE` (the host holds it to the stub's range and ignores it without one).
pub const METALFX_LEVELS: [(&str, &str); 2] = [("quality", "0.67"), ("performance", "0.5")];

/// The builds whose render-scale stub takes a size above 100 % once `DM_RENDER_SCALE_MAX_SUPER=1` lifts the host's ceiling (engine 0606-0608): Tears of the Kingdom, Breath of the Wild
/// (1.9.0 only: another version keeps the game's size and the host says so in its log), Hades II (already up to 3.0). The sheet offers 125 / 150 / 200 % for these games only.
pub const SUPERSAMPLE_GAMES: [&str; 3] =
    ["0100F2C0115B6000", "01007EF00011E000", "0100A00019DE0000"];

/// The builds whose frame step stub takes ticks of 1/120 s (`FRAME_STEP_120`: Ocarina of Time): their `DM_FPS_TARGET=40` is the stub's own 40.
pub const FPS40_STEP_GAMES: [&str; 1] = ["0400486024DEC000"];
/// The engine's generic 40 fps (engine 0606-0608): with `DM_FPS_TARGET=40` AND this switch at exactly `1`, an NVN game whose profile declares `present_interval display` and that has no
/// engine frame limiter shows a frame every 3 refreshes of a 120 Hz screen. Any other game: the engine logs it and keeps the game's own rate.
pub const FPS40_GENERIC_ENV: &str = "DM_FPS40_GENERIC";

/// The rate above 40 a profile (a game's table, or the runtime profile rendered from it) unlocks a game to. The engine writes it into the game's own limiter, and with one refuses its generic
/// 40 even to a game that steps by the time that passed (`dm_fps_lock_engine`: Luigi's Mansion 3, NieR:Automata, Frostbite and Unreal games). The settings' advice has the same rule
/// (QualityAdvisor.swift `allowsGeneric40`).
fn unlocked_rate(profile: &str) -> Option<String> {
    profile
        .lines()
        .find_map(|l| l.strip_prefix("fps_target\t"))
        .map(|v| v.split('#').next().unwrap_or("").trim())
        .filter(|v| v.parse::<u32>().is_ok_and(|n| n > 40))
        .map(str::to_string)
}

/// Whether a boot whose final `DM_FPS_TARGET` is `fps_target` asks the engine for the generic 40: a 40 on a game that has no `FRAME_STEP_120` stub.
pub fn fps40_generic_wanted(tid: &str, fps_target: Option<&str>) -> bool {
    fps_target.map(str::trim) == Some("40")
        && !FPS40_STEP_GAMES
            .iter()
            .any(|g| g.eq_ignore_ascii_case(tid.trim()))
}

/// After the settings, env.txt and the profile: `DM_FPS40_GENERIC=1` beside a final `DM_FPS_TARGET=40` on a game without the 1/120 s stub (unless the environment already names it).
/// A game the engine unlocks answers 40 with its own limit, 30 (hle_fpslock.c takes 0, 30, 60 or 120): it keeps its table's rate ([`unlocked_rate`]).
/// Once the program that starts is chosen: another program of a collection has its own profile.
pub fn apply_fps40_generic(ctx: &Ctx) {
    let path = crate::profile::active_profile(ctx);
    let Some(tid) = crate::tsv::profile_title_id(&path).or_else(|| ctx.title_id()) else {
        return;
    };
    let tid = tid.as_str();
    if ctx.env.get(FPS40_GENERIC_ENV).is_some() {
        return;
    }
    if fps40_generic_wanted(tid, ctx.env.get("DM_FPS_TARGET").as_deref()) {
        let profile = read_text(&path).unwrap_or_default();
        if let Some(rate) = unlocked_rate(&profile) {
            ctx.env.set("DM_FPS_TARGET", &rate);
            ctx.log(&format!(
                "40 fps: the engine cannot hold {tid} at 40 (its frame limit takes 30, 60 or 120) and would bring its own limit back: DM_FPS_TARGET={rate}, the rate of its profile"
            ));
            return;
        }
        ctx.env.set(FPS40_GENERIC_ENV, "1");
        ctx.log(&format!(
            "40 fps: {tid} has no 1/120 s frame step: {FPS40_GENERIC_ENV}=1 asks the engine for its generic 40 (only games presenting at the display's rate without an engine limiter; elsewhere the engine keeps the game's rate)"
        ));
    }
}

/// The builds whose frame step stub declares the DYNAMIC_RESOLUTION capability (NieR:Automata 1.0.3, both of its releases, Ocarina of Time): the only games where `DM_DYNAMIC_RESOLUTION=1` (the « Auto » MetalFX mode) does anything.
pub const DYNAMIC_RESOLUTION_GAMES: [&str; 3] =
    ["0100B8E016F76000", "010056B015FE8000", "0400486024DEC000"];

/// The settings sheet's "Profile" row (`DM_PRESET`, read by the app and by [`apply_preset`], no engine switch behind it): a set of values for several rows at once. `standard` changes nothing;
/// `memory` is the memory-saving set derived from the Apple TV port of Ocarina of Time (2026-11-20): handheld mode, the game's dynamic resolution, 30 fps, the 3D views at half size (640 x 360 for
/// a 1280 x 720 handheld picture: the host's lowest render scale), no bulk pipeline prebuild before the first frame (`DM_PSO_PREBUILD=0`), and a gentle background prewarm of the rest while the game runs (the same set as `prewarm=low`: `DM_PSO_PREPARE_TAIL=1`, `DM_PSO_TAIL_QOS=background`,
/// `DM_PSO_TAIL_THREADS=1`, `DM_PSO_SEEN_FIRST=1`). It was switched off (`DM_PSO_PREPARE_TAIL=0`) until the device log of 2026-11-30: with the tail skipped the engine compiled its Metal libraries one by one at the draw, 0.1 to 1.1 s each,
/// and the submit thread stayed blocked (no frame after Ocarina's intro movie); iBuilder's own preparation fills the system's Metal cache beforehand, and the tail finishes what it left.
/// `DM_LOW_MEMORY` was in the first version and was taken out after the device log of 2026-11-20 evening (Ocarina, iPhone 15 Pro): its two command allocators kept the submit thread waiting
/// 40-325 ms a frame for 11 ms of work, GPU event waits of 5 s appeared (none in the session without it), and the GPU memory still rose from 2.8 to 5.2 GB in play. Its row stays in the sheet.
/// No profile (nor CoolBoost) sets `DM_UE_TEXTURE_POOL`: the engine only ever raises the game's pool (hle_uecvar.c), so 512 gave DRAGON QUEST VII, which asks for 200, 312 MB more to hold.
/// Each row stays editable: a row the player set wins.
pub const PRESET_ENV: &str = "DM_PRESET";
pub const PRESET_STANDARD: &str = "standard";
pub const PRESET_MEMORY: &str = "memory";
pub const PRESET_PERF_8GB: &str = "performance_8gb";
pub const PRESET_QUALITY_40: &str = "quality_40";
pub const PRESET_TURBO_FPS: &str = "turbo_fps";
pub const PRESET_COOLBOOST: &str = "coolboost";

#[rustfmt::skip]
pub const PRESET_PERF_8GB_VALUES: [(&str, &str); 14] = [
    ("DM_OPMODE", "0"),
    ("DM_FPS_TARGET", "30"),
    ("DM_PRESENT_UPSCALE", "metalfx"),
    ("DM_PRESENT_SHARP", "0.25"),
    ("DM_RENDER_SCALE", "0.59"),
    ("DM_FX_DYNIN", "1"),
    ("DM_NVN_MEMLESS", "1"),
    ("DM_NVN_MS_FUSE", "1"),
    ("DM_NVN_TEX_MIP_SKIP", "1"),
    ("DM_PSO_PREBUILD", "0"),
    ("DM_PSO_PREPARE_TAIL", "1"),
    ("DM_PSO_TAIL_QOS", "background"),
    ("DM_PSO_TAIL_THREADS", "1"),
    ("DM_PSO_SEEN_FIRST", "1"),
];

#[rustfmt::skip]
/// `DM_FPS_TARGET=40` is read by the engine's frame step only for a build whose stub takes ticks of 1/120 s (`FRAME_STEP_120`: Ocarina of Time; `dm/host/loader.c`, docs/env_switches.tsv): on any
/// other build the engine's generic 40 (0606-0608) takes over when [`apply_fps40_generic`] adds `DM_FPS40_GENERIC=1` ([`fps40_generic_wanted`]): honoured only by an NVN game whose profile declares
/// `present_interval display` and that has no engine frame limiter (a frame every 3 refreshes of a 120 Hz screen); any other game keeps its own rate and the engine says so in its log.
/// The sheet offers 40 on a 120 Hz screen and says it works on some games only.
pub const PRESET_QUALITY_40_VALUES: [(&str, &str); 7] = [
    ("DM_OPMODE", "0"),
    ("DM_FPS_TARGET", "40"),
    ("DM_PRESENT_UPSCALE", "metalfx"),
    ("DM_RENDER_SCALE", "0.67"),
    ("DM_FX_DYNIN", "1"),
    ("DM_NVN_MEMLESS", "1"),
    ("DM_NVN_MS_FUSE", "1"),
];
#[rustfmt::skip]
pub const PRESET_TURBO_FPS_VALUES: [(&str, &str); 21] = [
    ("DM_OPMODE", "0"),
    ("DM_FPS_TARGET", "30"),
    ("DM_FRAMEGEN", "1"),
    ("DM_FRAMEGEN_SCALE", "0.65"),
    ("DM_PRESENT_SNAP", "1"),
    ("DM_PRESENT_UPSCALE", "metalfx"),
    ("DM_PRESENT_SHARP", "0.25"),
    ("DM_RENDER_SCALE", "0.5"),
    ("DM_FX_DYNIN", "1"),
    ("DM_NVN_MEMLESS", "1"),
    ("DM_NVN_MS_FUSE", "1"),
    ("DM_NVN_TEX_MIP_SKIP", "1"),
    ("DM_PSO_NOWAIT", "1"),
    ("DM_PSO_PREPARE_TAIL", "1"),
    ("DM_PSO_TAIL_QOS", "background"),
    ("DM_PSO_TAIL_THREADS", "1"),
    ("DM_PSO_SEEN_FIRST", "1"),
    ("DM_SPIN_POLL", "250"),
    ("DM_YIELD_BACKOFF", "500:300"),
    ("DM_BC6H_RGB9E5", "1"),
    ("DM_NVN_PREFETCH", "0"),
];
#[rustfmt::skip]
pub const PRESET_COOLBOOST_VALUES: [(&str, &str); 23] = [
    ("DM_OPMODE", "0"),
    ("DM_FPS_TARGET", "30"),
    ("DM_FRAMEGEN", "0"),
    ("DM_PRESENT_UPSCALE", "metalfx"),
    ("DM_PRESENT_SHARP", "0.25"),
    ("DM_RENDER_SCALE", "0.5"),
    ("DM_FX_DYNIN", "1"),
    ("DM_NVN_MEMLESS", "1"),
    ("DM_NVN_MS_FUSE", "1"),
    ("DM_NVN_TEX_MIP_SKIP", "1"),
    ("DM_PSO_NOWAIT", "1"),
    ("DM_PSO_PREPARE_TAIL", "1"),
    ("DM_PSO_TAIL_QOS", "background"),
    ("DM_PSO_TAIL_THREADS", "1"),
    ("DM_PSO_SEEN_FIRST", "1"),
    ("DM_RT_FRAME", "0"),
    ("DM_RT_COMP", "5"),
    ("DM_SPIN_POLL", "200"),
    ("DM_YIELD_BACKOFF", "500:300"),
    ("DM_BC6H_RGB9E5", "1"),
    ("DM_NVN_PREFETCH", "0"),
    ("DM_TOUCH_HAPTICS", "0"),
    ("DM_RUMBLE_MIN", "0.35"),
];
/// What a profile sets for ONE game only, on top of [`preset_values`]: a switch the engine reads only on builds that declare the capability. `DM_DYNAMIC_RESOLUTION` is read only for NieR:Automata and
/// Ocarina of Time (the DYNAMIC_RESOLUTION capability of the frame step stub; `loader.c`, `hle_fpslock.c`), so it does not belong to a generic profile: it was in `performance_8gb`'s values for every game.
// table rows are kept one per line as written
#[rustfmt::skip]
pub const PRESET_GAME_EXTRAS: [(&str, &str, &str, &str); 9] = [
    // (title id, profile, switch, value)
    ("0400486024DEC000", PRESET_MEMORY, "DM_UPSCALER", "metalfx"),
    ("0400486024DEC000", PRESET_MEMORY, "DM_PRESENT_UPSCALE", "off"),
    ("0400486024DEC000", PRESET_MEMORY, "DM_GFX_SCALE", "1"),
    ("0400486024DEC000", PRESET_PERF_8GB, "DM_DYNAMIC_RESOLUTION", "1"),
    ("0400486024DEC000", PRESET_TURBO_FPS, "DM_DYNAMIC_RESOLUTION", "1"),
    ("0400486024DEC000", PRESET_COOLBOOST, "DM_DYNAMIC_RESOLUTION", "1"),
    ("0400486024DEC000", PRESET_COOLBOOST, "DM_UPSCALER", "metalfx"),
    ("0400486024DEC000", PRESET_COOLBOOST, "DM_PRESENT_UPSCALE", "off"),
    ("0400486024DEC000", PRESET_COOLBOOST, "DM_GFX_SCALE", "1"),
];

/// The values a profile sets for this game beyond the generic ones ([`PRESET_GAME_EXTRAS`]).
pub fn preset_game_extras(tid: &str, name: &str) -> Vec<(&'static str, &'static str)> {
    PRESET_GAME_EXTRAS
        .iter()
        .filter(|(g, p, _, _)| g.eq_ignore_ascii_case(tid) && *p == name)
        .map(|(_, _, k, v)| (*k, *v))
        .collect()
}

/// (switch, value) of the `memory` profile. `DM_PSO_PREBUILD` (no row in GameApp's sheet: `LAUNCHER_DROP_UNLESS_PULLING`) and `DM_PSO_PREPARE_TAIL` (no row at all) are set by the boot from the profile alone.
// table rows are kept one per line as written
#[rustfmt::skip]
pub const PRESET_MEMORY_VALUES: [(&str, &str); 18] = [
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
];
/// The games whose Profile row starts at `memory` (the player can pick Standard): Ocarina of Time (Switch 2), killed for its memory on an iPhone 15 Pro (device logs, 2026-11-20).
pub const PRESET_MEMORY_GAMES: [&str; 1] = ["0400486024DEC000"];

/// The profile a game starts with when the player has not chosen one.
pub fn preset_default(tid: &str) -> &'static str {
    if PRESET_MEMORY_GAMES
        .iter()
        .any(|g| g.eq_ignore_ascii_case(tid))
    {
        PRESET_MEMORY
    } else {
        PRESET_STANDARD
    }
}

/// The values a profile sets, by its name (`standard` and any unknown name: none).
pub fn preset_values(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        PRESET_MEMORY => &PRESET_MEMORY_VALUES,
        PRESET_PERF_8GB => &PRESET_PERF_8GB_VALUES,
        PRESET_QUALITY_40 => &PRESET_QUALITY_40_VALUES,
        PRESET_TURBO_FPS => &PRESET_TURBO_FPS_VALUES,
        PRESET_COOLBOOST => &PRESET_COOLBOOST_VALUES,
        _ => &[],
    }
}

/// The profile `name`'s switches for this game: [`preset_values`] with the game's own ([`preset_game_extras`]) in their place. `DM_PSO_NOWAIT=1` is left out for a game whose
/// skipped draws leave the picture black (`profile::PSO_NOWAIT_WAIT_TITLES`): `set_pso_nowait` takes a value already there as the player's choice (C-3.14).
fn preset_values_for(tid: &str, name: &str) -> Vec<(&'static str, &'static str)> {
    let mut values = preset_values(name).to_vec();
    for (k, v) in preset_game_extras(tid, name) {
        match values.iter_mut().find(|(ek, _)| *ek == k) {
            Some(slot) => slot.1 = v,
            None => values.push((k, v)),
        }
    }
    if crate::profile::pso_nowait_wait_title(tid) {
        values.retain(|(k, v)| (*k, *v) != ("DM_PSO_NOWAIT", "1"));
    }
    values
}

/// The sheet's rows a profile sets, `(row, value)` in the game sheet's own vocabulary (the keys and values `settings.tsv` takes and [`game_setting`] understands), for this game: the inverse of
/// what [`apply_game_settings`] does with those rows. It reads the profile's switches ([`preset_values`] plus the game's [`preset_game_extras`]) and names the row each one is the effect of:
/// `fps`, `render_scale`, `mode`, `upscaler` (the closest `metalfx_*`, by the render scale; `metalfx_game` when the profile also replaces the game's own upscaler), `mip_skip` (a number of
/// levels), `memless`, `prewarm` (`off`, `low` or `fast`, by the tail's switches), `framegen` (`off`, `on`, `perf`, `ultra`, `eco`), `pso_nowait`, `coolboost` (`off`, `balanced`, `max`). A switch that
/// has no row in that list (`DM_PSO_PREBUILD`, `DM_DYNAMIC_RESOLUTION`...) is not listed; `standard` and any unknown profile give none. Every pair returned is a row and a value of [`GAME_SETTING_CHOICES`].
pub fn preset_rows(name: &str, tid: &str) -> Vec<(&'static str, String)> {
    let env: BTreeMap<&str, &str> = preset_values_for(tid, name).into_iter().collect();
    if env.is_empty() {
        return Vec::new();
    }
    let closest = |choices: &[&'static str], v: &str| -> Option<&'static str> {
        let x: f64 = v.trim().parse().ok()?;
        choices
            .iter()
            .copied()
            .filter_map(|c| c.parse::<f64>().ok().map(|n| (c, (n - x).abs())))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c)
    };
    let scale: Option<&'static str> = env.get("DM_RENDER_SCALE").and_then(|v| {
        closest(
            &["1.0", "0.75", "0.67", "0.65", "0.59", "0.5", "0.4", "0.33"],
            v,
        )
    });
    let mut rows: Vec<(&'static str, String)> = Vec::new();
    if let Some(v) = env
        .get("DM_FPS_TARGET")
        .and_then(|v| closest(&["30", "40", "60"], v))
    {
        rows.push(("fps", v.to_string()));
    }
    if let Some(s) = scale {
        rows.push(("render_scale", s.to_string()));
    }
    match env.get("DM_OPMODE").copied() {
        Some("0") => rows.push(("mode", "handheld".into())),
        Some("1") => rows.push(("mode", "docked".into())),
        _ => {}
    }
    if env.get("DM_UPSCALER") == Some(&"metalfx") {
        rows.push(("upscaler", "metalfx_game".into()));
    } else {
        match env.get("DM_PRESENT_UPSCALE").copied() {
            Some("metalfx") => {
                let v = match scale {
                    Some("0.75" | "0.67" | "1.0") => "metalfx_quality",
                    Some("0.5" | "0.4" | "0.33") => "metalfx_performance",
                    None if env.get("DM_DYNAMIC_RESOLUTION").copied() == Some("1") => {
                        "metalfx_auto"
                    }
                    _ => "metalfx_balanced",
                };
                rows.push(("upscaler", v.to_string()));
            }
            Some("off") => rows.push(("upscaler", "off".into())),
            _ => {}
        }
    }
    if let Some(n) = env
        .get("DM_NVN_TEX_MIP_SKIP")
        .and_then(|v| v.trim().parse::<u32>().ok())
    {
        rows.push(("mip_skip", n.min(3).to_string()));
    }
    if let Some(b @ ("0" | "0.5" | "1.0" | "1.5" | "2.0")) = env.get("DM_NVN_LOD_BIAS").copied() {
        rows.push(("lod_bias", b.into()));
    }
    match env.get("DM_NVN_MEMLESS").copied() {
        Some("1") => rows.push(("memless", "1".into())),
        Some("0") => rows.push(("memless", "0".into())),
        _ => {}
    }
    match env.get("DM_PSO_PREPARE_TAIL").copied() {
        Some("0") => rows.push(("prewarm", "off".into())),
        Some("user") => rows.push(("prewarm", "user".into())),
        Some("1") => {
            let (q, n) = (
                env.get("DM_PSO_TAIL_QOS").copied(),
                env.get("DM_PSO_TAIL_THREADS").copied(),
            );
            for level in ["low", "fast"] {
                let ex = game_setting_extras("prewarm", level);
                let has = |k: &str| ex.iter().find(|(e, _)| *e == k).map(|(_, v)| *v);
                if q == has("DM_PSO_TAIL_QOS") && n == has("DM_PSO_TAIL_THREADS") {
                    rows.push(("prewarm", level.into()));
                    break;
                }
            }
        }
        _ => {}
    }
    match env.get("DM_FRAMEGEN").copied() {
        Some("0") => rows.push(("framegen", "off".into())),
        Some("1") => {
            let v = match env.get("DM_FRAMEGEN_SCALE").copied() {
                Some("0.5") => "ultra",
                Some("0.65") => "perf",
                _ if env.get("DM_FRAMEGEN_ENGINE").copied() == Some("auto") => "eco",
                _ => "on",
            };
            rows.push(("framegen", v.into()));
        }
        _ => {}
    }
    match env.get("DM_PSO_NOWAIT").copied() {
        Some("1") => rows.push(("pso_nowait", "1".into())),
        Some("0") => rows.push(("pso_nowait", "0".into())),
        _ => {}
    }
    // `qos_map` (`DM_QOS_MAP`) and `coolboost` (`DM_SPIN_POLL`) are independent settings rows.
    match env.get("DM_QOS_MAP").copied() {
        Some("1") => rows.push(("qos_map", "1".into())),
        Some("0") => rows.push(("qos_map", "0".into())),
        _ => {}
    }
    if let Some(spin) = env.get("DM_SPIN_POLL").copied() {
        let v = if spin == "200" || env.get("DM_TOUCH_HAPTICS") == Some(&"0") {
            "max"
        } else {
            "balanced"
        };
        rows.push(("coolboost", v.into()));
    }
    match env.get("DM_NVN_POOL_SKIP_RETIRED").copied() {
        Some("1") => rows.push(("skip_retired", "1".into())),
        Some("0") => rows.push(("skip_retired", "0".into())),
        _ => {}
    }
    if env.get("DM_NVN_SKIP_SHADOWS").copied() == Some("1") {
        rows.push(("skip_shadows", "1".into()));
    } else if let Some(r @ ("2" | "3")) = env.get("DM_NVN_SHADOW_RATE").copied() {
        rows.push(("skip_shadows", format!("rate{r}")));
    } else if env.get("DM_NVN_SKIP_SHADOWS").copied() == Some("0") {
        rows.push(("skip_shadows", "0".into()));
    }
    match env.get("DM_NVN_NO_TRILINEAR").copied() {
        Some("1") => rows.push(("no_trilinear", "1".into())),
        Some("0") => rows.push(("no_trilinear", "0".into())),
        _ => {}
    }
    if let Some(v @ ("1" | "2")) = env.get("DM_NVN_ANISO_CAP").copied() {
        rows.push(("aniso_cap", v.into()));
    }
    match env.get("DM_NVN_SKIP_TESS").copied() {
        Some("1") => rows.push(("skip_tess", "1".into())),
        Some("0") => rows.push(("skip_tess", "0".into())),
        _ => {}
    }
    match env.get("DM_NVN_SKIP_GEO").copied() {
        Some("1") => rows.push(("skip_geo", "1".into())),
        Some("0") => rows.push(("skip_geo", "0".into())),
        _ => {}
    }
    match env.get("DM_NVN_SKIP_BLOOM").copied() {
        Some("1") => rows.push(("skip_bloom", "1".into())),
        Some("0") => rows.push(("skip_bloom", "0".into())),
        _ => {}
    }
    match env.get("DM_NVN_SKIP_CUBEMAP").copied() {
        Some("1") => rows.push(("skip_cubemap", "1".into())),
        Some("0") => rows.push(("skip_cubemap", "0".into())),
        _ => {}
    }
    if let Some(v @ ("full" | "game")) = env.get("DM_NVN_BARRIER").copied() {
        rows.push(("nvn_barrier", v.into()));
    }
    if let Some(v @ ("256" | "0")) = env.get("DM_NVN_PASS_SPLIT").copied() {
        rows.push(("pass_split", v.into()));
    }
    if let Some(v @ ("0" | "1" | "2")) = env.get("DM_GFX_SCALE").copied() {
        rows.push(("gfx_scale", v.into()));
    }
    match env.get("DM_FPS_HOLD").copied() {
        Some("1" | "on") => rows.push(("fps_hold", "1".into())),
        Some("0" | "off") => rows.push(("fps_hold", "0".into())),
        _ => {}
    }
    match env.get("DM_FPS_PAYBACK").copied() {
        Some("off" | "0") => rows.push(("fps_payback", "off".into())),
        Some("on" | "1") => rows.push(("fps_payback", "on".into())),
        _ => {}
    }
    match env.get("DM_PRESENT_SNAP").copied() {
        Some("0") => rows.push(("present_snap", "0".into())),
        Some("1") => rows.push(("present_snap", "1".into())),
        _ => {}
    }
    if let Some(v @ ("5" | "8")) = env.get("DM_PSO_PREPARE_PERCENT").copied() {
        rows.push(("pso_head", v.into()));
    }
    match env.get("DM_PSO_MTL4").copied() {
        Some("0") => rows.push(("pso_mtl4", "off".into())),
        Some("1") => {
            let v = if env.get("DM_PSO_HYBRID") == Some(&"0") {
                "bases"
            } else {
                "full"
            };
            rows.push(("pso_mtl4", v.into()));
        }
        _ => {}
    }
    match env.get("DM_PRESENT_DRAIN").copied() {
        Some("0") => rows.push(("low_latency", "off".into())),
        Some("1") => {
            let v = if env.get("DM_PRESENT_LATENCY") == Some(&"1") {
                "min"
            } else {
                "on"
            };
            rows.push(("low_latency", v.into()));
        }
        _ => {}
    }
    if let Some(a @ ("4" | "8" | "16")) = env.get("DM_NVN_ANISO").copied() {
        rows.push(("aniso", a.into()));
    }
    match env.get("DM_NVN_PREFETCH").copied() {
        Some("1") => rows.push(("shader_prefetch", "1".into())),
        Some("0") => rows.push(("shader_prefetch", "0".into())),
        _ => {}
    }
    if let Some(p @ ("0" | "512" | "768" | "1024")) = env.get("DM_UE_TEXTURE_POOL").copied() {
        rows.push(("ue_tex_pool", p.into()));
    }
    if let Some(v @ ("0.4" | "0.6" | "0.8" | "1.0")) = env.get("DM_UE_VIEW_DISTANCE").copied() {
        rows.push(("ue_view_distance", v.into()));
    }
    if let Some(b @ ("0" | "1" | "2")) = env.get("DM_UE_LOD_BIAS").copied() {
        rows.push(("ue_lod_bias", b.into()));
    }
    match env.get("DM_LOW_MEMORY").copied() {
        Some("1") => rows.push(("low_memory", "1".into())),
        Some("0") => rows.push(("low_memory", "0".into())),
        _ => {}
    }
    match env.get("DM_THERMAL_CAP").copied() {
        Some("1") => rows.push(("thermal_cap", "1".into())),
        Some("0") => rows.push(("thermal_cap", "0".into())),
        _ => {}
    }
    match env.get("DM_HEAT_GEARS").copied() {
        Some("1") => rows.push(("heat_gears", "1".into())),
        Some("0") => rows.push(("heat_gears", "0".into())),
        _ => {}
    }
    if let Some(s @ ("0" | "0.25" | "0.5" | "0.75" | "1.0")) = env.get("DM_PRESENT_SHARP").copied()
    {
        rows.push(("present_sharp", s.into()));
    }
    if let Some(m @ ("0" | "16" | "33" | "50" | "100")) = env.get("DM_PSO_NOWAIT_MS").copied() {
        rows.push(("pso_nowait_ms", m.into()));
    }
    if let Some(m @ ("0" | "3000" | "6000" | "12000" | "20000" | "30000")) =
        env.get("DM_PSO_WARM_MAX").copied()
    {
        rows.push(("pso_warm_max", m.into()));
    }
    match env.get("DM_PHONE_HAPTICS").copied() {
        Some("1") => rows.push(("phone_haptics", "1".into())),
        Some("0") => rows.push(("phone_haptics", "0".into())),
        _ => {}
    }
    match env.get("DM_NETWORK").copied() {
        Some("lan") => rows.push(("lan_play", "1".into())),
        Some("off") => rows.push(("lan_play", "0".into())),
        _ => {}
    }
    if let Some(r @ ("0" | "1" | "2" | "4")) = env.get("DM_NVN_RES_TRICKLE_MB").copied() {
        rows.push(("res_trickle", r.into()));
    }
    match env.get("DM_PICTURE_FIT").copied() {
        Some("1") => rows.push(("picture", "fit".into())),
        Some("0") => rows.push(("picture", "fill".into())),
        _ => {}
    }
    match env.get("DM_SHOW_FPS").copied() {
        Some("1") => rows.push(("show_fps", "1".into())),
        Some("0") => rows.push(("show_fps", "0".into())),
        _ => {}
    }
    if let Some(v @ ("pause" | "skip" | "off")) = env.get("DM_LIVE_SHADERS").copied() {
        rows.push(("live_shaders", v.into()));
    }
    // only what the sheet takes (a row can be all extras, like `prewarm low`, which `game_setting` has no arm for)
    rows.retain(|(k, v)| {
        GAME_SETTING_CHOICES
            .iter()
            .any(|(row, values)| row == k && values.contains(&v.as_str()))
    });
    rows
}

/// The "Profile" row of a game's launcher.json, built from the rows the sheet already has: its `presets` map gives, for each profile, the value of each row it covers (`standard`: the
/// row's own default as the catalogue resolved it for this game; `memory`: [`PRESET_MEMORY_VALUES`]); the app writes those values into the rows when the player picks a profile. When the
/// game's default profile is `memory`, the covered rows' defaults become the memory values, so the sheet shows what the game will run with. Rows the sheet does not have are left out.
pub fn add_preset_row(rows: &mut Vec<Value>, tid: &str) {
    rows.retain(|r| r.get("env").and_then(|e| e.as_str()) != Some(PRESET_ENV));
    let default = preset_default(tid);
    let mut standard = Map::new();
    let mut memory = Map::new();
    for r in rows.iter_mut() {
        let env = r
            .get("env")
            .and_then(|e| e.as_str())
            .unwrap_or("")
            .to_string();
        let Some((_, v)) = PRESET_MEMORY_VALUES.iter().find(|(k, _)| *k == env) else {
            continue;
        };
        let Some(m) = r.as_object_mut() else { continue };
        let own = m
            .get("default")
            .map(|d| {
                d.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| d.to_string())
            })
            .unwrap_or_default();
        standard.insert(env.clone(), json!(own));
        memory.insert(env.clone(), json!(v));
        if default == PRESET_MEMORY {
            m.insert("default".into(), json!(v));
        }
    }
    if memory.is_empty() {
        return;
    }
    let covered: Vec<String> = memory.keys().cloned().collect();
    rows.insert(0, json!({
        "env": PRESET_ENV, "kind": "choice", "section": "Game", "label": "Profile", "default": default, "level": "basic",
        "options": [[PRESET_STANDARD, "Standard"], [PRESET_MEMORY, "Memory saver"]],
        "presets": {PRESET_STANDARD: standard, PRESET_MEMORY: memory},
        "note": format!("Sets several rows at once; each can still be changed below. Memory saver: handheld mode, dynamic resolution, 30 fps, 3D at half size, no pipeline prebuild before the first frame and a light shader pass in the background while you play. Less memory and a cooler phone, at the cost of a blurrier 3D image and less fluid motion. Applies the next time the game starts. ({})", covered.join(", ")),
    }));
}

/// `apply_preset`: the profile's values for the switches that nothing chose yet (the environment, a row of settings.tsv, env.txt: each wins over it), after the settings and env.txt.
/// The profile is settings.tsv's `DM_PRESET` row, else the game's default ([`preset_default`]). Returns {env: value} set.
pub fn apply_preset(ctx: &Ctx) -> BTreeMap<String, String> {
    let Some(tid) = ctx.title_id() else {
        return BTreeMap::new();
    };
    apply_preset_values(ctx, &tid)
}

fn apply_preset_values(ctx: &Ctx, tid: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let tid = tid.to_string();
    let text = read_text(&ctx.docs.game_dir(&tid).join("settings.tsv")).unwrap_or_default();
    let mut chosen: Option<String> = None;
    let mut explicit = BTreeSet::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('\t') else {
            continue;
        };
        let key = k.trim().to_uppercase();
        if key == PRESET_ENV || key == "PRESET" {
            chosen = Some(v.trim().to_string());
        }
        explicit.insert(key);
        for owned in setting_owned_envs(k.trim()) {
            if owned_by_value(k.trim(), v.trim(), owned) {
                explicit.insert((*owned).to_string());
            }
        }
    }
    let (name, why) = match chosen {
        Some(c) if !c.is_empty() => (c, "chosen in the game's settings"),
        _ => (preset_default(&tid).to_string(), "this game's default"),
    };
    let values = preset_values_for(&tid, &name);
    if values.is_empty() {
        if name != PRESET_STANDARD {
            ctx.log(&format!(
                "game profile: '{name}' ({why}) is not a profile this app knows: nothing set"
            ));
        }
        return out;
    }
    let mut kept = vec![];
    for (env, v) in values {
        if explicit.contains(env) || ctx.env.get(env).is_some() {
            kept.push(env);
            continue;
        }
        ctx.env.set(env, v);
        out.insert(env.to_string(), v.to_string());
    }
    ctx.log(&format!(
        "game profile: {name} ({why}): {}{}",
        if out.is_empty() {
            "nothing left to set".to_string()
        } else {
            out.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        },
        if kept.is_empty() {
            String::new()
        } else {
            format!(" (kept as chosen elsewhere: {})", kept.join(" "))
        }
    ));
    out
}

/// Prefixes of the names `env.txt` may set: engine switches (docs/env_switches.tsv) and Metal's own diagnostics.
pub const ENV_FILE_PREFIXES: [&str; 2] = ["DM_", "MTL_"];

fn py_repr(s: &str) -> String {
    format!("'{s}'")
}

// ---- reading what the app wrote ------------------------------------------------------------------------------------------------

fn launcher_json_path(ctx: &Ctx, tid: &str) -> std::path::PathBuf {
    ctx.docs.game_dir(tid).join("launcher.json")
}

/// `launcher_envs`: the switches the game's launcher.json offers, or an empty set.
pub fn launcher_envs(ctx: &Ctx, tid: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(text) = read_text(&launcher_json_path(ctx, tid)) else {
        return out;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    if let Some(rows) = doc.get("settings").and_then(|s| s.as_array()) {
        for r in rows {
            if let Some(env) = r.get("env").and_then(|e| e.as_str())
                && env.starts_with("DM_")
            {
                out.insert(env.to_string());
            }
        }
    }
    out
}

/// The values each `choice` row of the game's launcher.json lists, by switch: a value the row does not list (a mode the game stopped offering after a
/// rebuild, a hand-edited or imported settings.tsv) must not reach the engine, which then keeps its own default, as the settings sheet shows.
fn launcher_choices(ctx: &Ctx, tid: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    let Ok(text) = read_text(&launcher_json_path(ctx, tid)) else {
        return out;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    for r in doc
        .get("settings")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
    {
        let Some(env) = r.get("env").and_then(|e| e.as_str()) else {
            continue;
        };
        // a toggle takes its two words (`on` / `off`), nothing else
        if r.get("kind").and_then(|k| k.as_str()) == Some("toggle") {
            let words: BTreeSet<String> = ["on", "off"]
                .iter()
                .filter_map(|k| r.get(*k).and_then(|v| v.as_str()).map(str::to_string))
                .collect();
            if words.len() == 2 {
                out.insert(env.to_string(), words);
            }
            continue;
        }
        let Some(opts) = r.get("options").and_then(|o| o.as_array()) else {
            continue;
        };
        if r.get("kind").and_then(|k| k.as_str()) != Some("choice") || opts.is_empty() {
            continue;
        }
        let values = opts
            .iter()
            .filter_map(|o| o.get(0).unwrap_or(o).as_str().map(str::to_string))
            .collect();
        out.insert(env.to_string(), values);
    }
    out
}

/// The bounds of each `range` row of the game's launcher.json, by switch: a value that is not a number within them (a hand-edited or imported
/// settings.tsv) does not reach the engine, which keeps its default.
fn launcher_ranges(ctx: &Ctx, tid: &str) -> BTreeMap<String, (f64, f64)> {
    let mut out = BTreeMap::new();
    let Ok(text) = read_text(&launcher_json_path(ctx, tid)) else {
        return out;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    for r in doc
        .get("settings")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
    {
        if r.get("kind").and_then(|k| k.as_str()) != Some("range") {
            continue;
        }
        if let (Some(env), Some(lo), Some(hi)) = (
            r.get("env").and_then(|e| e.as_str()),
            r.get("min").and_then(|v| v.as_f64()),
            r.get("max").and_then(|v| v.as_f64()),
        ) {
            out.insert(env.to_string(), (lo, hi));
        }
    }
    out
}

/// `launcher_catalogue`: a digest of what a launcher.json is made from: the bundled settings catalogue (`dm/games/settings.tsv`, which an engine patch can
/// extend: 0203's Skip draws, 0205's Frame generation) and GameApp's own notes and rows. A game built by an older app keeps its rows until this changes;
/// then its next boot writes them again (`launcher_stale`). The player's choices live apart from launcher.json and are kept.
/// (Not the Python app's digest: sha256 over a canonical form, so the first boot after the switch rewrites every launcher.json once.)
pub fn launcher_catalogue(ctx: &Ctx) -> String {
    let mut h = Sha256::new();
    if let Ok(b) = fs::read(ctx.bundle.join("dm").join("games").join("settings.tsv")) {
        h.update(&b);
    }
    let mut notes: Vec<_> = LAUNCHER_NOTES.to_vec();
    notes.sort();
    let mut repl: Vec<_> = LAUNCHER_NOTES_REPLACE.to_vec();
    repl.sort();
    h.update(
        serde_json::to_string(&json!([
            notes,
            repl,
            gameapp_rows(),
            PRESET_MEMORY_VALUES,
            PRESET_MEMORY_GAMES
        ]))
        .unwrap_or_default()
        .as_bytes(),
    );
    hex16(&h.finalize())
}

fn hex16(d: &[u8]) -> String {
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// `launcher_stale`: true when the game has no launcher.json, or one written from another catalogue.
pub fn launcher_stale(ctx: &Ctx, tid: &str) -> bool {
    let Ok(text) = read_text(&launcher_json_path(ctx, tid)) else {
        return true;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return true;
    };
    if doc.get("catalogue").and_then(|c| c.as_str()) != Some(launcher_catalogue(ctx).as_str()) {
        return true;
    }
    // the "Skip draws while they compile" row's default follows the game's seed list (profile::pso_nowait_default), which may have come with the pack after the sheet was written
    let nowait = doc
        .get("settings")
        .and_then(|s| s.as_array())
        .and_then(|rows| {
            rows.iter()
                .find(|r| r.get("env").and_then(|e| e.as_str()) == Some("DM_PSO_NOWAIT"))
        });
    nowait.is_some_and(|r| {
        r.get("default").and_then(|d| d.as_str())
            != Some(crate::profile::pso_nowait_default(ctx, tid))
    })
}

/// The « Skip draws while they compile » row of an existing launcher.json (`DM_PSO_NOWAIT`'s `default`) made what the boot will choose NOW. The chain writes the sheet after stage 2
/// (`chain::RewriteStage`), before stage 3 has built the pack: the shader keys a refreshed seed list is weighed against (`shaderpack::refresh_pack_tables`' census) come from the map the
/// split makes, so `profile::pso_nowait_default` could only guess them then. Stage 3 calls this once the pack is there (`chain::ShadersStage`), so the boot that follows in the same run and the
/// sheet agree (tests/contract_equivalence.rs). Only that row's default is written, atomically, and only when it differs; no sheet, no row: nothing. Returns whether it wrote.
pub fn sync_launcher_pso_nowait(ctx: &Ctx, tid: &str) -> bool {
    let path = launcher_json_path(ctx, tid);
    let Ok(text) = read_text(&path) else {
        return false;
    };
    let Ok(mut doc) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let want = crate::profile::pso_nowait_default(ctx, tid);
    let Some(row) = doc
        .get_mut("settings")
        .and_then(|s| s.as_array_mut())
        .and_then(|rows| {
            rows.iter_mut()
                .find(|r| r.get("env").and_then(|e| e.as_str()) == Some("DM_PSO_NOWAIT"))
        })
        .and_then(|r| r.as_object_mut())
    else {
        return false;
    };
    if row.get("default").and_then(|d| d.as_str()) == Some(want) {
        return false;
    }
    row.insert("default".into(), json!(want));
    match write_atomic(&path, to_python_json(&doc).as_bytes()) {
        Ok(()) => {
            ctx.log(&format!("launcher settings: DM_PSO_NOWAIT default {want} (the seed list of the pack stage 3 left)"));
            true
        }
        Err(e) => {
            ctx.log(&format!(
                "launcher settings: could not update {}: {e}",
                path.display()
            ));
            false
        }
    }
}

// ---- before the boot --------------------------------------------------------------------------------------------------------------

/// The gear of the running game (`front_pad.m`, `setting_keep`) keeps its choice by the ENGINE's name at the end of settings.tsv (`DM_OPMODE`, `DM_SHOW_FPS`, `DM_PRESENT_DRAIN` with
/// `DM_PRESENT_LATCH`), the settings sheet by its own row (`mode`, `show_fps`, `low_latency`). Both can be there: the gear's row is the newer one (the sheet folds it when it writes,
/// `foldGearRows` in Swift does the same), so it takes the place of the sheet's.
pub fn fold_gear_rows(text: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    for (env, sheet) in [
        ("DM_OPMODE", "mode"),
        ("DM_SHOW_FPS", "show_fps"),
        ("DM_PRESENT_DRAIN", "low_latency"),
    ] {
        let Some(gear) = rows
            .iter()
            .rev()
            .find(|(k, _)| k == env)
            .map(|r| r.1.clone())
        else {
            continue;
        };
        let was = rows
            .iter()
            .find(|(k, _)| k == sheet)
            .map(|r| r.1.as_str())
            .unwrap_or_default();
        let value = match (env, gear.as_str()) {
            ("DM_OPMODE", "0") => "handheld",
            ("DM_OPMODE", "1") => "docked",
            ("DM_SHOW_FPS", "0" | "1") => gear.as_str(),
            ("DM_PRESENT_DRAIN", "0") => "off",
            ("DM_PRESENT_DRAIN", "1") if was == "min" => "min",
            ("DM_PRESENT_DRAIN", "1") => "on",
            _ => continue, // not something the gear writes: left as it is
        }
        .to_string();
        let latch = env == "DM_PRESENT_DRAIN";
        rows.retain(|(k, v)| k != env && !(latch && k == "DM_PRESENT_LATCH" && *v == gear));
        match rows.iter_mut().find(|(k, _)| k == sheet) {
            Some(r) => r.1 = value,
            None => rows.push((sheet.to_string(), value)),
        }
    }
    rows
}

/// The running game's menus read `settings.tsv` and `mods.tsv` as strict UTF-8 and write them again whole (`front_pad.m`, `cheats_menu.m`): one stray byte (a file edited on a PC) and
/// every other row was lost at the first change. Such a file is written again as UTF-8 before the boot; a clean one is not touched.
fn make_utf8(ctx: &Ctx, path: &Path) {
    let Ok(bytes) = fs::read(path) else { return };
    if let Err(e) = std::str::from_utf8(&bytes) {
        let clean = String::from_utf8_lossy(&bytes);
        let done = write_atomic(path, clean.as_bytes());
        ctx.log(&format!(
            "{}: {e}, {}",
            path.display(),
            match done {
                Ok(()) => "written again as UTF-8".to_string(),
                Err(e) => format!("could not be written again: {e}"),
            }
        ));
    }
}

/// `apply_game_settings`: the player's settings for this game (the screen writes `Documents/games/<id>/settings.tsv`: mode, fps, picture, show_fps) as the
/// engine's own switches (DM_OPMODE, DM_FPS_TARGET, DM_PICTURE_FIT, DM_SHOW_FPS), set before the boot. `auto` and missing keys leave the profile's choice; an
/// environment that already names a switch wins. Returns {env: value} set.
pub fn apply_game_settings(ctx: &Ctx) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(tid) = ctx.title_id() else {
        return out;
    };
    let path = ctx.docs.game_dir(&tid).join("settings.tsv");
    make_utf8(ctx, &path);
    make_utf8(ctx, &ctx.docs.game_dir(&tid).join("mods.tsv"));
    let Ok(text) = read_text(&path) else {
        return out;
    };
    let offered = launcher_envs(ctx, &tid);
    let choices = launcher_choices(ctx, &tid);
    let ranges = launcher_ranges(ctx, &tid);
    let mut extra_pairs: Vec<(&'static str, &'static str)> = Vec::new();
    for (key, value) in &fold_gear_rows(&text) {
        let (key, value) = (key.as_str(), value.as_str());
        let mut hit = game_setting(key, value).map(|(e, v)| (e.to_string(), v));
        if hit.is_none()
            && offered.contains(&key.to_uppercase())
            && !value.is_empty()
            && !value.contains('\n')
            && choices
                .get(&key.to_uppercase())
                .is_none_or(|listed| listed.contains(value))
            && ranges.get(&key.to_uppercase()).is_none_or(|(lo, hi)| {
                value
                    .parse::<f64>()
                    .is_ok_and(|x| x.is_finite() && x >= *lo && x <= *hi)
            })
        {
            hit = Some((key.to_uppercase(), value.to_string())); // a row of the game's own launcher.json, by its switch's name
        }
        let Some((env, v)) = hit else {
            extra_pairs.extend_from_slice(game_setting_extras(key, value)); // values with companions only (MetalFX presets, coolboost, prewarm low/fast…)
            continue;
        };
        if ctx.env.get(&env).is_some() {
            continue; // env.txt or an earlier line set this switch: its companions (game_setting_extras) stay unset too
        }
        extra_pairs.extend_from_slice(game_setting_extras(key, value));
        ctx.env.set(&env, &v);
        out.insert(env, v);
    }
    for (e2, v2) in extra_pairs {
        if ctx.env.get(e2).is_none() {
            ctx.env.set(e2, v2);
            out.insert(e2.to_string(), v2.to_string());
        }
    }
    for ((env, value), extra) in LINKED_SWITCHES {
        if out.get(env).map(|s| s.as_str()) == Some(value) {
            for (e2, v2) in extra {
                if ctx.env.get(e2).is_none() {
                    ctx.env.set(e2, v2);
                    out.insert(e2.to_string(), v2.to_string());
                }
            }
        }
    }
    // one player choice, two engine switches; one the environment already names stays
    let scale = out
        .get("DM_METALFX")
        .and_then(|v| METALFX_LEVELS.iter().find(|(k, _)| k == v))
        .map(|(_, s)| *s);
    if let Some(scale) = scale {
        for (e2, v2) in [
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_RENDER_SCALE", scale),
        ] {
            if ctx.env.get(e2).is_none() {
                ctx.env.set(e2, v2);
                out.insert(e2.to_string(), v2.to_string());
            }
        }
    }
    if !out.is_empty() {
        ctx.log.line(&format!(
            "game settings ({}): {}",
            path.display(),
            out.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    out
}

/// The language row's default in the game's launcher.json (`DM_LANG`'s `default`): what the settings sheet shows when the player chose none. Not always the host's own
/// default (`en-US`, hle_oe.c GetDesiredLanguage): a game whose control data does not list American English shows its first language there (ibuilder-ffi launcher.rs).
pub fn launcher_default_language(ctx: &Ctx, tid: &str) -> Option<String> {
    let text = read_text(&launcher_json_path(ctx, tid)).ok()?;
    let doc = serde_json::from_str::<Value>(&text).ok()?;
    doc.get("settings")?
        .as_array()?
        .iter()
        .find(|r| r.get("env").and_then(|e| e.as_str()) == Some("DM_LANG"))?
        .get("default")?
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.is_empty() && !s.contains('\n'))
}

/// `apply_default_language`: a game whose language nobody chose (no settings.tsv row, no env.txt line, no harness) starts in the language its settings sheet SHOWS (the launcher row's
/// default), not in whatever the host falls back to (`en-US`): the sheet and the game agree. Runs after `apply_game_settings` and `apply_env_files` (prepare_boot), so any of those wins.
/// Returns the language it set.
pub fn apply_default_language(ctx: &Ctx) -> Option<String> {
    let tid = ctx.title_id()?;
    if ctx.env.get("DM_LANG").is_some() {
        return None;
    }
    let lang = launcher_default_language(ctx, &tid)?;
    ctx.env.set("DM_LANG", &lang);
    ctx.log(&format!("game settings: DM_LANG={lang} (no language chosen: the one the game's settings show, from its launcher.json)"));
    Some(lang)
}

/// `apply_env_files`: free-form engine switches for experiments without a new .ipa: `Documents/env.txt` (every game) and `Documents/games/<id>/env.txt` (this game,
/// read last, so it wins over the global file), one `NAME=value` per line, `#` comments. Only DM_* and MTL_* names are taken; a switch the environment already names
/// (the settings sheet's, a harness's) is left alone. Returns {name: value}.
pub fn apply_env_files(ctx: &Ctx) -> BTreeMap<String, String> {
    let wanted = env_file_values(&ctx.docs, ctx.title_id().as_deref());
    let mut out = BTreeMap::new();
    for (name, value) in wanted {
        if let Some(have) = ctx.env.get(&name) {
            ctx.log.line(&format!(
                "env file: {name} already set to {}, {} from env.txt ignored",
                py_repr(&have),
                py_repr(&value)
            ));
            continue;
        }
        ctx.env.set(&name, &value);
        out.insert(name, value);
    }
    if !out.is_empty() {
        ctx.log.line(&format!(
            "env file: {}",
            out.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    out
}

/// The switches `apply_env_files` takes from `Documents/env.txt` and `Documents/games/<id>/env.txt` (the game's file read last, so it wins), before the environment is
/// consulted: {name: value}. The memory advisory (`memfit`) reads them too, so it sees the `DM_GUEST_FILE*` / `DM_ALIAS_SIZE` the next boot will.
pub fn env_file_values(docs: &crate::layout::Docs, tid: Option<&str>) -> BTreeMap<String, String> {
    let mut paths = vec![docs.env_txt()];
    if let Some(tid) = tid {
        paths.push(docs.game_dir(tid).join("env.txt"));
    }
    let mut wanted: BTreeMap<String, String> = BTreeMap::new();
    for p in paths {
        let Ok(text) = read_text(&p) else { continue };
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some((n, v)) = line.split_once('=') else {
                continue;
            };
            let (name, value) = (n.trim(), v.trim());
            if ENV_FILE_PREFIXES.iter().any(|p| name.starts_with(p))
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            {
                wanted.insert(name.to_string(), value.to_string());
            }
        }
    }
    wanted
}

// ---- the graphics API --------------------------------------------------------------------------------------------------------------

/// `game_gfxapi`: the graphics API the game renders with, as the engine's survey decides it (`profile_guess.shader_sources`): `nvn` when main imports
/// nvnBootstrapLoader, `vulkan` when it imports Vulkan functions without it, `gl` for EGL with glShaderSource; `nvn` when the module cannot be read.
/// Read from the rewritten (decompressed) main, in blocks: main is 160 MB and the phone's memory is the budget.
pub fn game_gfxapi(patched_main: &Path) -> &'static str {
    let Ok(mut f) = fs::File::open(patched_main) else {
        return "nvn";
    };
    const NVN: &[u8] = b"nvnBootstrapLoader\0";
    const VK: &[u8] = b"vkCreateInstance\0";
    const EGL: &[u8] = b"eglCreateWindowSurface\0";
    const GLS: &[u8] = b"glShaderSource";
    let keep = [NVN.len(), VK.len(), EGL.len(), GLS.len()]
        .into_iter()
        .max()
        .unwrap()
        - 1;
    let (mut vk, mut egl, mut gls) = (false, false, false);
    let mut buf = vec![0u8; 4 << 20];
    let mut carry = 0usize;
    loop {
        let n = match f.read(&mut buf[carry..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return "nvn",
        };
        let data = &buf[..carry + n];
        if find(data, NVN) {
            return "nvn";
        }
        vk |= find(data, VK);
        egl |= find(data, EGL);
        gls |= find(data, GLS);
        let tail = data.len().min(keep);
        let start = data.len() - tail;
        buf.copy_within(start..start + tail, 0);
        carry = tail;
    }
    if vk {
        "vulkan"
    } else if egl && gls {
        "gl"
    } else {
        "nvn"
    }
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| w == needle)
}

/// `shader_pulling_wanted`: the engine's `ios_wants_pulling` for this app: the "pulling" libraries (_bp, ~27% of a pack) are read by the Metal 4
/// pipelines (DM_PSO_MTL4). Upstream retired the `pso_mtl4` key in `game.tsv` (Metal 4 pipelines run by default for every NVN game on Mac and iOS):
/// when `game.tsv` exists, pulling libraries are built unless `pso_mtl4` is explicitly set to `off` (or `shader_pull=0` forces them off).
/// Without a `game.tsv` in `profile_dir`, returns `false` unless forced via `shader_pull=1` or `IBUILDER_SHADER_PULL=1`.
pub fn shader_pulling_wanted(profile_dir: &Path, cfg: &crate::config::Config) -> bool {
    match cfg.get("shader_pull") {
        Some("0") => return false,
        Some("1") => return true,
        _ => {}
    }
    if crate::env::rust_option("IBUILDER_SHADER_PULL").as_deref() == Some("1") {
        return true;
    }
    let Ok(text) = read_text(&profile_dir.join("game.tsv")) else {
        return false;
    };
    for line in text.lines() {
        let (key, _, value) = partition_tab(line);
        if key.trim() == "pso_mtl4" {
            return matches!(
                value
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_lowercase()
                    .as_str(),
                "on" | "1" | "yes" | "true"
            );
        }
    }
    // Upstream retired `pso_mtl4` from `game.tsv` (Metal 4 pipelines are on by default for NVN games):
    // a present `game.tsv` that omits `pso_mtl4` wants pulling libraries.
    true
}

fn partition_tab(line: &str) -> (&str, &str, &str) {
    match line.split_once('\t') {
        Some((a, b)) => (a, "\t", b),
        None => (line, "", ""),
    }
}

// ---- launcher.json ----------------------------------------------------------------------------------------------------------------------

/// `write_launcher_settings`: the game's own settings screen, as the engine's launcher has it: the engine's `settings.py` (the `LauncherBase` adapter: the rows
/// of settings.tsv whose condition holds for THIS game) written as `Documents/games/<id>/launcher.json`, which the app's settings sheet draws. The Metal 4
/// rows are dropped unless the game's pack has the pulling libraries they need (`shader_pulling_wanted`), and rows get GameApp's line of explanation where
/// the catalogue has none (`LAUNCHER_NOTES`). `main_dir` holds `main.patched.bin` and `main.fixups.tsv` (rewrite/main, or flat/). Returns the path, or `None`.
pub fn write_launcher_settings(ctx: &Ctx, main_dir: &Path) -> Option<std::path::PathBuf> {
    let Some(tid) = ctx.title_id() else {
        ctx.log("launcher settings: no title id");
        return None;
    };
    let Some(launcher) = ctx.adapters.launcher.clone() else {
        ctx.log(
            "launcher settings: no settings generator (dm/games/settings.py port) in this build",
        );
        return None;
    };
    let out_dir = ctx.docs.game_dir(&tid);
    let out = out_dir.join("launcher.json");
    let run = || -> Result<(Vec<String>, &'static str), String> {
        fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
        let control = Path::new(ctx.cfg.get_or("extract_out", "")).join("control.nacp");
        let gfx = game_gfxapi(&main_dir.join("main.patched.bin"));
        let derived = ctx.docs.derived_dir(&tid);
        // the folder holding <tid>/game.tsv when the bundle has none: this app's derived table, else the upstream profile cache (docs/UPSTREAM-PROFILES.md)
        let derived_root = if is_file(&derived.join("game.tsv")) {
            Some(ctx.docs.profile_derived())
        } else if is_file(&ctx.docs.profiles_cache().join(&tid).join("game.tsv")) {
            Some(ctx.docs.profiles_cache())
        } else {
            None
        };
        let mut doc = launcher
            .base_document(
                &ctx.view(),
                &tid,
                main_dir,
                &control,
                gfx,
                derived_root.as_deref(),
            )
            .map_err(|e| e.to_string())?;
        let table = game_table_dir(&ctx.docs.profile_derived(), &ctx.bundle, &tid)
            .or_else(|| {
                let cached = ctx.docs.profiles_cache().join(&tid);
                is_file(&cached.join("game.tsv")).then_some(cached)
            })
            .unwrap_or_default();
        let obj = doc
            .as_object_mut()
            .ok_or("the settings document is not an object")?;
        let settings = obj
            .entry("settings")
            .or_insert_with(|| Value::Array(vec![]));
        let rows = settings.as_array_mut().ok_or("settings is not a list")?;
        if !crate::settings::shader_pulling_wanted(&table, &ctx.cfg) {
            rows.retain(|r| {
                !LAUNCHER_DROP_UNLESS_PULLING
                    .contains(&r.get("env").and_then(|e| e.as_str()).unwrap_or(""))
            });
        }
        for r in rows.iter_mut() {
            let env = r
                .get("env")
                .and_then(|e| e.as_str())
                .unwrap_or("")
                .to_string();
            let Some(m) = r.as_object_mut() else { continue };
            if env == "DM_SHOW_FPS" {
                m.insert("default".into(), json!("1")); // GameApp shows the counter unless told not to (load/front_pad.m fps_wanted)
            }
            if env == "DM_PSO_NOWAIT" {
                // what the boot will do for this game (profile::set_pso_nowait), not the engine's "1": the sheet showed ON while the game waited, and ON was never written (review r4 B3)
                m.insert(
                    "default".into(),
                    json!(crate::profile::pso_nowait_default(ctx, &tid)),
                );
            }
            if let Some((_, note)) = LAUNCHER_NOTES_REPLACE.iter().find(|(e, _)| *e == env) {
                m.insert("note".into(), json!(note));
            } else if m
                .get("note")
                .map(|n| n.as_str().map(|s| s.is_empty()).unwrap_or(n.is_null()))
                .unwrap_or(true)
                && let Some((_, note)) = LAUNCHER_NOTES.iter().find(|(e, _)| *e == env)
            {
                m.insert("note".into(), json!(note));
            }
        }
        if gfx == "nvn" {
            let have: BTreeSet<String> = rows
                .iter()
                .filter_map(|r| r.get("env").and_then(|e| e.as_str()).map(String::from))
                .collect();
            for r in gameapp_rows() {
                if !have.contains(r["env"].as_str().unwrap_or("")) {
                    rows.push(r);
                }
            }
            // MetalFX upscaling has one row (DM_METALFX); the engine's Off / MetalFX "Upscaling" row would be a second, competing one
            rows.retain(|r| r.get("env").and_then(|e| e.as_str()) != Some("DM_PRESENT_UPSCALE"));
            add_preset_row(rows, &tid); // "Profile": several rows at once (Memory saver)
        }
        let names: Vec<String> = rows
            .iter()
            .map(|r| {
                r.get("env")
                    .and_then(|e| e.as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        obj.insert("gfxapi".into(), json!(gfx));
        obj.insert("catalogue".into(), json!(launcher_catalogue(ctx)));
        let text = to_python_json(&doc);
        write_atomic(&out, text.as_bytes()).map_err(|e| e.to_string())?;
        Ok((names, gfx))
    };
    match run() {
        Ok((names, gfx)) => {
            ctx.log(&format!(
                "launcher settings: {} ({} rows: {}; graphics {})",
                out.display(),
                names.len(),
                names.join(" "),
                gfx
            ));
            Some(out)
        }
        Err(e) => {
            ctx.log(&format!("launcher settings: [RED] not written: {e}"));
            None
        }
    }
}

/// `json.dump(doc, f, indent=1)`: one-space indent, `ensure_ascii` (non-ASCII as \uXXXX), keys in insertion order.
pub fn to_python_json(v: &Value) -> String {
    use serde::Serialize;
    use serde_json::ser::{Formatter, PrettyFormatter, Serializer};
    struct Ascii<'a>(PrettyFormatter<'a>);
    macro_rules! fwd {
        ($($name:ident($($arg:ident: $ty:ty),*);)*) => { $(fn $name<W: ?Sized + std::io::Write>(&mut self, w: &mut W $(, $arg: $ty)*) -> std::io::Result<()> { self.0.$name(w $(, $arg)*) })* };
    }
    impl Formatter for Ascii<'_> {
        fwd! {
            begin_array(); end_array(); begin_array_value(first: bool); end_array_value();
            begin_object(); end_object(); begin_object_key(first: bool); end_object_key(); begin_object_value(); end_object_value();
        }
        fn write_string_fragment<W: ?Sized + std::io::Write>(
            &mut self,
            w: &mut W,
            fragment: &str,
        ) -> std::io::Result<()> {
            let mut buf = [0u16; 2];
            for ch in fragment.chars() {
                if ch.is_ascii() {
                    w.write_all(&[ch as u8])?;
                } else {
                    for u in ch.encode_utf16(&mut buf) {
                        write!(w, "\\u{:04x}", u)?;
                    }
                }
            }
            Ok(())
        }
    }
    let mut out = Vec::new();
    {
        let mut ser =
            Serializer::with_formatter(&mut out, Ascii(PrettyFormatter::with_indent(b" ")));
        v.serialize(&mut ser).expect("a JSON value serializes");
    }
    // `json.dump` writes no final newline
    String::from_utf8(out).expect("ascii")
}

/// Build a settings row the way `settings.py` does, for adapters that generate documents (a convenience for the CLI and the mock).
pub fn empty_document(game: &str) -> Value {
    let mut m = Map::new();
    m.insert("schema".into(), json!(1));
    m.insert("game".into(), json!(game));
    m.insert("settings".into(), json!([]));
    Value::Object(m)
}

#[cfg(test)]
mod generic_settings_tests {
    use super::*;

    #[test]
    fn touch_rows_map_to_the_front_ends_touch_switches() {
        for s in ["small", "medium", "large"] {
            assert_eq!(
                game_setting("touch_size", s),
                Some(("DM_TOUCH_SIZE", s.into()))
            );
        }
        for s in ["corner", "higher", "inward"] {
            assert_eq!(
                game_setting("touch_stick", s),
                Some(("DM_TOUCH_STICK", s.into()))
            );
        }
        // `auto` (the sheet's « leave it ») and an unknown word set nothing: the engine keeps medium / corner
        assert_eq!(game_setting("touch_size", "auto"), None);
        assert_eq!(game_setting("touch_stick", "huge"), None);
        assert_eq!(setting_owned_envs("touch_size"), &["DM_TOUCH_SIZE"]);
        assert_eq!(setting_owned_envs("touch_stick"), &["DM_TOUCH_STICK"]);
        // the old portrait layout row sets nothing: the engine no longer reads DM_PAD_LAYOUT_PORTRAIT (a settings.tsv that has it stays harmless)
        assert_eq!(game_setting("pad_layout_portrait", "3d"), None);
        assert!(setting_owned_envs("pad_layout_portrait").is_empty());
    }

    #[test]
    fn switch2_back_buttons_write_dm_pad_map() {
        // GL / GR are DM_PAD_MAP's source-only names (input_map.h im_pad_source): each choice assigns both, `auto` leaves them unassigned
        for (v, m) in [
            ("zlzr", "GL=ZL,GR=ZR"),
            ("lr", "GL=L,GR=R"),
            ("l3r3", "GL=LS,GR=RS"),
        ] {
            assert_eq!(game_setting("pad_back", v), Some(("DM_PAD_MAP", m.into())));
        }
        assert_eq!(game_setting("pad_back", "auto"), None);
        assert_eq!(game_setting("pad_back", "a"), None);
        assert_eq!(setting_owned_envs("pad_back"), &["DM_PAD_MAP"]);
        assert!(LAUNCHER_NOTES.iter().any(|(k, _)| *k == "DM_PAD_LETTERS"));
    }

    #[test]
    fn lan_play_row_maps_to_the_engine_network_switch_both_ways() {
        assert_eq!(
            game_setting("lan_play", "1"),
            Some(("DM_NETWORK", "lan".into()))
        );
        assert_eq!(
            game_setting("lan_play", "0"),
            Some(("DM_NETWORK", "off".into()))
        );
        assert_eq!(game_setting("lan_play", "online"), None);
        assert_eq!(setting_owned_envs("lan_play"), &["DM_NETWORK"]);
        // no profile turns the network on
        for p in [
            "standard",
            "memory",
            "performance_8gb",
            "quality_40",
            "turbo_fps",
            "coolboost",
        ] {
            assert!(
                preset_rows(p, "0100152000022000")
                    .iter()
                    .all(|(k, _)| *k != "lan_play"),
                "{p}"
            );
        }
    }

    /// `apply_game_settings` then `apply_preset` for a game with these settings.tsv rows
    fn boot_env(tid: &str, settings: &str) -> std::sync::Arc<crate::env::MapEnv> {
        let d = crate::testutil::TempDir::new("settings-preset");
        crate::testutil::write(d.join("profile.tsv"), format!("title_id\t{tid}\n"));
        crate::testutil::write(d.join(format!("games/{tid}/settings.tsv")), settings);
        let env = std::sync::Arc::new(crate::env::MapEnv::new());
        let ctx = Ctx::builder(d.path())
            .env(env.clone())
            .config(crate::config::Config::parse(&format!(
                "profile={}\n",
                d.join("profile.tsv").display()
            )))
            .build();
        apply_game_settings(&ctx);
        apply_preset(&ctx);
        env
    }

    /// C-3.13: « Frame generation: Off » beside the 8 GB profile keeps the profile's MetalFX, whose 3D is drawn at 59 %.
    #[test]
    fn frame_generation_off_leaves_the_profiles_upscaler() {
        use crate::env::Env;
        const TID: &str = "0100ABCD12340000";
        for v in ["off", "0", "on"] {
            let e = boot_env(
                TID,
                &format!("DM_PRESET\t{PRESET_PERF_8GB}\nframegen\t{v}\n"),
            );
            assert_eq!(e.get("DM_RENDER_SCALE").as_deref(), Some("0.59"), "{v}");
            assert_eq!(
                e.get("DM_PRESENT_UPSCALE").as_deref(),
                Some("metalfx"),
                "{v}"
            );
            assert_eq!(e.get("DM_FX_DYNIN").as_deref(), Some("1"), "{v}");
        }
        // off beside the Turbo profile: no frame made, none of its own switches
        let e = boot_env(
            TID,
            &format!("DM_PRESET\t{PRESET_TURBO_FPS}\nframegen\toff\n"),
        );
        assert_eq!(e.get("DM_FRAMEGEN").as_deref(), Some("0"));
        assert!(e.get("DM_FRAMEGEN_SCALE").is_none() && e.get("DM_PRESENT_SNAP").is_none());
        // the upscaler's own row still decides the upscaler
        let e = boot_env(
            TID,
            &format!("DM_PRESET\t{PRESET_PERF_8GB}\nupscaler\toff\nframegen\toff\n"),
        );
        assert_eq!(e.get("DM_PRESENT_UPSCALE").as_deref(), Some("off"));
    }

    /// Lot A (engine 0700): « 2× Éco » is frame generation with the motion found off the GPU, at the game's own size, and is read back as itself; the other choices leave the engine's default.
    #[test]
    fn frame_generation_eco_finds_the_motion_off_the_gpu() {
        use crate::env::Env;
        const TID: &str = "0100ABCD12340000";
        let e = boot_env(TID, "framegen\teco\n");
        assert_eq!(e.get("DM_FRAMEGEN").as_deref(), Some("1"));
        assert_eq!(e.get("DM_FRAMEGEN_ENGINE").as_deref(), Some("auto"));
        assert_eq!(e.get("DM_PRESENT_SNAP").as_deref(), Some("1"));
        assert!(
            e.get("DM_FRAMEGEN_SCALE").is_none() && e.get("DM_PRESENT_UPSCALE").is_none(),
            "the picture keeps its size"
        );
        for v in ["off", "on", "perf", "ultra"] {
            let e = boot_env(TID, &format!("framegen\t{v}\n"));
            assert!(e.get("DM_FRAMEGEN_ENGINE").is_none(), "{v}");
        }
        // beside a profile that makes the frames on the GPU below their size: the player's row takes both over
        let e = boot_env(
            TID,
            &format!("DM_PRESET\t{PRESET_TURBO_FPS}\nframegen\teco\n"),
        );
        assert_eq!(e.get("DM_FRAMEGEN_ENGINE").as_deref(), Some("auto"));
        assert!(e.get("DM_FRAMEGEN_SCALE").is_none());
    }

    /// C-3.14: a profile does not make Mario Kart 8 Deluxe skip draws (its race is then black); the player's own row still can.
    #[test]
    fn a_profile_never_skips_draws_in_a_game_that_needs_them() {
        use crate::env::Env;
        const MK8: &str = "0100152000022000";
        for p in [PRESET_TURBO_FPS, PRESET_COOLBOOST] {
            let e = boot_env(MK8, &format!("DM_PRESET\t{p}\n"));
            assert_eq!(e.get("DM_PSO_NOWAIT"), None, "{p}");
            assert_eq!(e.get("DM_RENDER_SCALE").as_deref(), Some("0.5"), "{p}");
            assert!(preset_rows(p, MK8).iter().all(|(k, _)| *k != "pso_nowait"));
            let e = boot_env("0100ABCD12340000", &format!("DM_PRESET\t{p}\n"));
            assert_eq!(e.get("DM_PSO_NOWAIT").as_deref(), Some("1"), "{p}");
        }
        let e = boot_env(
            MK8,
            &format!("DM_PRESET\t{PRESET_TURBO_FPS}\npso_nowait\t1\n"),
        );
        assert_eq!(e.get("DM_PSO_NOWAIT").as_deref(), Some("1"));
    }

    /// The 120 the player chose reaches the host as it is: no profile's cap and not the generic 40 beside it.
    #[test]
    fn a_120_fps_choice_reaches_the_host() {
        use crate::env::Env;
        assert!(GAME_SETTING_CHOICES.contains(&("fps", &["30", "40", "60", "120"])));
        for p in [
            PRESET_STANDARD,
            PRESET_PERF_8GB,
            PRESET_QUALITY_40,
            PRESET_TURBO_FPS,
        ] {
            let e = boot_env("0100ABCD12340000", &format!("DM_PRESET\t{p}\nfps\t120\n"));
            assert_eq!(e.get("DM_FPS_TARGET").as_deref(), Some("120"), "{p}");
            assert_eq!(e.get(FPS40_GENERIC_ENV), None, "{p}");
        }
        assert_eq!(game_setting("fps", "144"), None);
    }

    /// The row says what the engine does when nothing is set (engine-patches-next/0671): the drain is on.
    #[test]
    fn the_low_latency_row_starts_on_as_the_engine_does() {
        let rows = gameapp_rows();
        let r = rows
            .iter()
            .find(|r| r["env"] == "DM_PRESENT_DRAIN")
            .unwrap();
        assert_eq!(r["default"], "1");
        assert!(r["note"].as_str().unwrap().contains("On by default"));
    }

    /// G-4.2: the touch layouts the engine really has.
    #[test]
    fn the_pad_layout_rows_are_the_engines_two_layouts() {
        let of = |v: &str| game_setting("pad_layout_preset", v).map(|(_, v)| v);
        assert_eq!(of("auto"), None);
        assert_eq!(of("tap").as_deref(), Some("tap"));
        for v in ["2d", "3d", "0", "1"] {
            assert_eq!(of(v).as_deref(), Some("2d"), "{v}");
        }
        assert_eq!(of("full"), None);
    }

    #[test]
    fn generic_presets_and_game_settings_cover_any_game() {
        assert!(!preset_values(PRESET_PERF_8GB).is_empty());
        assert!(!preset_values(PRESET_QUALITY_40).is_empty());
        assert_eq!(
            game_setting("upscaler", "off"),
            Some(("DM_PRESENT_UPSCALE", "off".into()))
        );
        assert_eq!(
            game_setting("mip_skip", "256"),
            Some(("DM_NVN_TEX_MIP_SKIP", "2".into()))
        );
        assert_eq!(
            game_setting("memless", "1"),
            Some(("DM_NVN_MEMLESS", "1".into()))
        );
        assert_eq!(
            game_setting("prewarm", "off"),
            Some(("DM_PSO_PREPARE_TAIL", "0".into()))
        );
    }

    #[test]
    fn mip_skip_is_sent_in_the_engines_levels_form_and_the_old_threshold_switch_is_gone() {
        for (row, want) in [
            ("off", "0"),
            ("0", "0"),
            ("512", "1"),
            ("1", "1"),
            ("256", "2"),
            ("2", "2"),
        ] {
            assert_eq!(
                game_setting("mip_skip", row),
                Some(("DM_NVN_TEX_MIP_SKIP", want.to_string())),
                "{row}"
            );
        }
        // `DM_NVN_TEX_MIP_LEVELS` is read by no engine any more; a pixel threshold would read as "2 levels". The name is built in two pieces: scripts/build-host.sh lists
        // the switches the app sets by grepping quoted "DM_*" literals in crates/, and this test (inline, so not under a tests/ folder) must not count as setting it.
        let gone = concat!("DM_", "NVN_TEX_MIP_LEVELS");
        assert!(!settable_switches().contains(gone));
        for set in [
            &PRESET_PERF_8GB_VALUES[..],
            &PRESET_QUALITY_40_VALUES[..],
            &PRESET_MEMORY_VALUES[..],
        ] {
            for (k, v) in set {
                assert_ne!(*k, gone);
                if *k == "DM_NVN_TEX_MIP_SKIP" {
                    assert!(matches!(*v, "0" | "1" | "2"), "{v}");
                }
            }
        }
    }

    #[test]
    fn a_generic_profile_sets_no_switch_that_only_some_games_read() {
        for name in [PRESET_PERF_8GB, PRESET_QUALITY_40] {
            assert!(
                !preset_values(name)
                    .iter()
                    .any(|(k, _)| *k == "DM_DYNAMIC_RESOLUTION"),
                "{name}: dynamic resolution is read only by NieR:Automata and Ocarina of Time"
            );
        }
        // the one game that has it gets it back, by name; another does not
        assert_eq!(
            preset_game_extras("0400486024DEC000", PRESET_PERF_8GB),
            vec![("DM_DYNAMIC_RESOLUTION", "1")]
        );
        assert!(preset_game_extras("0100000000000000", PRESET_PERF_8GB).is_empty());
        assert!(preset_game_extras("0400486024DEC000", PRESET_QUALITY_40).is_empty());
    }

    #[test]
    fn the_metalfx_game_upscaler_row_has_one_meaning_under_both_names() {
        let a = game_setting_extras("upscaler", "metalfx_game");
        assert_eq!(a, game_setting_extras("upscaler", "metalfx_temporal"));
        assert!(a.contains(&("DM_UPSCALER", "metalfx")));
        assert!(a.contains(&("DM_PRESENT_UPSCALE", "off")));
        assert!(a.iter().all(|(k, _)| *k != "DM_RENDER_SCALE"));
        assert!(
            game_setting_extras("upscaler", "metalfx_quality")
                .iter()
                .all(|(k, _)| *k != "DM_UPSCALER")
        );
    }

    #[test]
    fn render_scale_accepts_04_and_033_and_preset_extras_override_base() {
        assert_eq!(
            game_setting("render_scale", "0.4"),
            Some(("DM_RENDER_SCALE", "0.4".into()))
        );
        assert_eq!(
            game_setting("render_scale", "0.33"),
            Some(("DM_RENDER_SCALE", "0.33".into()))
        );
        let dir =
            std::env::temp_dir().join(format!("ibuilder-preset-override-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prof = dir.join("profile.tsv");
        std::fs::write(&prof, "title_id\t0400486024DEC000\n").unwrap();
        let mut ctx = crate::ctx::Ctx::builder(&dir).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        let set = apply_preset(&ctx);
        assert_eq!(set.get("DM_UPSCALER").map(String::as_str), Some("metalfx"));
        assert_eq!(
            set.get("DM_PRESENT_UPSCALE").map(String::as_str),
            Some("off")
        );
        assert_eq!(set.get("DM_GFX_SCALE").map(String::as_str), Some("1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_settable_switches_cover_every_arm() {
        let all = settable_switches();
        for want in [
            "DM_OPMODE",
            "DM_FPS_TARGET",
            "DM_NVN_MEMLESS",
            "DM_NVN_MS_FUSE",
            "DM_FX_DYNIN",
            "DM_PSO_TAIL_QOS",
            "DM_PSO_TAIL_THREADS",
            "DM_PSO_SEEN_FIRST",
            "DM_PSO_PREPARE_TAIL",
            "DM_NVN_TEX_MIP_SKIP",
            "DM_UPSCALER",
            "DM_PRESENT_UPSCALE",
            "DM_DYNAMIC_RESOLUTION",
        ] {
            assert!(all.contains(want), "{want}");
        }
    }

    #[test]
    fn every_gameapp_row_is_either_the_engines_or_the_apps() {
        let rows: BTreeSet<String> = gameapp_rows()
            .iter()
            .filter_map(|r| r.get("env").and_then(|e| e.as_str()).map(String::from))
            .collect();
        let known: BTreeSet<String> = GAMEAPP_ENGINE_SWITCHES
            .iter()
            .chain(APP_LEVEL_SWITCHES.iter())
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            rows, known,
            "a GameApp row must be listed as engine-bound or app-level, so the engine-read check sees it"
        );
    }

    #[test]
    fn coolboost_switches_and_preset_are_wired() {
        // the QoS map is an explicit choice only: balanced and max leave it to the engine (off)
        assert_eq!(game_setting("coolboost", "balanced"), None);
        assert_eq!(game_setting("coolboost", "max"), None);
        assert_eq!(
            game_setting("coolboost", "qos"),
            Some(("DM_QOS_MAP", "1".into()))
        );
        assert!(game_setting_extras("coolboost", "qos").contains(&("DM_QOS_EDGES", "44,56")));
        for v in ["balanced", "max"] {
            assert!(
                game_setting_extras("coolboost", v)
                    .iter()
                    .all(|(k, _)| !k.starts_with("DM_QOS_")),
                "{v}"
            );
        }
        for p in [
            PRESET_MEMORY,
            PRESET_PERF_8GB,
            PRESET_QUALITY_40,
            PRESET_TURBO_FPS,
            PRESET_COOLBOOST,
        ] {
            assert!(
                preset_values(p)
                    .iter()
                    .all(|(k, _)| !k.starts_with("DM_QOS_")),
                "{p} sets the QoS map"
            );
        }
        // `coolboost=off` no longer touches `DM_QOS_MAP` so it never clobbers `qos_map=1`.
        assert_eq!(game_setting("coolboost", "off"), None);
        assert_eq!(
            game_setting("qos_map", "1"),
            Some(("DM_QOS_MAP", "1".into()))
        );
        assert_eq!(
            game_setting("qos_map", "0"),
            Some(("DM_QOS_MAP", "0".into()))
        );
        assert!(game_setting_extras("qos_map", "1").contains(&("DM_QOS_EDGES", "44,56")));
        let max_ex = game_setting_extras("coolboost", "max");
        assert!(max_ex.contains(&("DM_SPIN_POLL", "200")));
        assert!(max_ex.contains(&("DM_BC6H_RGB9E5", "1")));
        assert!(max_ex.contains(&("DM_TOUCH_HAPTICS", "0")));
        // a cooling profile adds no GPU work: no frame generation
        assert!(
            preset_values(PRESET_COOLBOOST)
                .iter()
                .any(|(k, v)| *k == "DM_FRAMEGEN" && *v == "0")
        );
        assert!(
            preset_values(PRESET_TURBO_FPS)
                .iter()
                .any(|(k, v)| *k == "DM_FRAMEGEN" && *v == "1")
        );
        assert!(
            preset_values(PRESET_COOLBOOST)
                .iter()
                .any(|(k, v)| *k == "DM_RUMBLE_MIN" && *v == "0.35")
        );
        assert_eq!(
            preset_game_extras("0400486024DEC000", PRESET_COOLBOOST),
            vec![
                ("DM_DYNAMIC_RESOLUTION", "1"),
                ("DM_UPSCALER", "metalfx"),
                ("DM_PRESENT_UPSCALE", "off"),
                ("DM_GFX_SCALE", "1"),
            ]
        );
    }

    #[test]
    fn qos_map_is_independent_of_coolboost() {
        let dir =
            std::env::temp_dir().join(format!("ibuilder-qos-map-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tid = "0100000000010000";
        let gdir = dir.join("games").join(tid);
        std::fs::create_dir_all(&gdir).unwrap();

        let prof = dir.join("profile.tsv");
        std::fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();

        let run_rows = |rows: &str| {
            std::fs::write(gdir.join("settings.tsv"), rows).unwrap();
            let mut ctx = crate::ctx::Ctx::builder(&dir).build();
            ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
            apply_game_settings(&ctx)
        };

        for rows in [
            "coolboost\toff\nqos_map\t1\n",
            "qos_map\t1\ncoolboost\toff\n",
        ] {
            let out = run_rows(rows);
            assert_eq!(
                out.get("DM_QOS_MAP").map(String::as_str),
                Some("1"),
                "{rows}"
            );
            assert_eq!(
                out.get("DM_QOS_EDGES").map(String::as_str),
                Some("44,56"),
                "{rows}"
            );
            assert!(!out.contains_key("DM_SPIN_POLL"), "{rows}");
        }

        let both = run_rows("coolboost\tbalanced\nqos_map\t1\n");
        assert_eq!(both.get("DM_QOS_MAP").map(String::as_str), Some("1"));
        assert_eq!(both.get("DM_QOS_EDGES").map(String::as_str), Some("44,56"));
        assert_eq!(both.get("DM_SPIN_POLL").map(String::as_str), Some("250"));

        let off = run_rows("coolboost\tbalanced\nqos_map\t0\n");
        assert_eq!(off.get("DM_QOS_MAP").map(String::as_str), Some("0"));
        assert!(!off.contains_key("DM_QOS_EDGES"));
        assert_eq!(off.get("DM_SPIN_POLL").map(String::as_str), Some("250"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_metalfx_modes_are_apples_presets_and_auto_leaves_the_size_to_the_game() {
        let scale = |v: &str| {
            game_setting_extras("upscaler", v)
                .iter()
                .find(|(k, _)| *k == "DM_RENDER_SCALE")
                .map(|(_, s)| *s)
        };
        assert_eq!(scale("metalfx_quality"), Some("0.67"));
        assert_eq!(scale("metalfx_balanced"), Some("0.59"));
        assert_eq!(scale("metalfx_performance"), Some("0.5"));
        // a fixed render scale would hold the size and turn the game's dynamic resolution off
        assert_eq!(scale("metalfx_auto"), None);
        let auto = game_setting_extras("upscaler", "metalfx_auto");
        assert!(auto.contains(&("DM_PRESENT_UPSCALE", "metalfx")));
        assert!(auto.contains(&("DM_DYNAMIC_RESOLUTION", "1")));
        // the modes' sizes are rows of the sheet, and the profiles that use them read back as the same mode
        assert_eq!(
            game_setting("render_scale", "0.67"),
            Some(("DM_RENDER_SCALE", "0.67".into()))
        );
        assert!(
            preset_rows(PRESET_QUALITY_40, "ANY")
                .contains(&("upscaler", "metalfx_quality".to_string()))
        );
        assert!(
            preset_rows(PRESET_PERF_8GB, "ANY")
                .contains(&("upscaler", "metalfx_balanced".to_string()))
        );
        assert!(DYNAMIC_RESOLUTION_GAMES.contains(&"0400486024DEC000"));
    }

    #[test]
    fn pso_head_maps_to_dm_pso_prepare_percent() {
        assert_eq!(
            game_setting("pso_head", "5"),
            Some(("DM_PSO_PREPARE_PERCENT", "5".into()))
        );
        assert_eq!(
            game_setting("pso_head", "8"),
            Some(("DM_PSO_PREPARE_PERCENT", "8".into()))
        );
        assert_eq!(game_setting("pso_head", "auto"), None);
    }

    #[test]
    fn frame_pacing_switches_and_rt_comp_are_wired() {
        assert_eq!(
            game_setting("fps_payback", "off"),
            Some(("DM_FPS_PAYBACK", "off".into()))
        );
        assert_eq!(
            game_setting("fps_payback", "on"),
            Some(("DM_FPS_PAYBACK", "on".into()))
        );
        assert_eq!(
            game_setting("present_snap", "1"),
            Some(("DM_PRESENT_SNAP", "1".into()))
        );
        assert_eq!(
            game_setting("present_snap", "0"),
            Some(("DM_PRESENT_SNAP", "0".into()))
        );
        assert!(
            PRESET_COOLBOOST_VALUES
                .iter()
                .any(|(k, v)| *k == "DM_RT_COMP" && *v == "5")
        );
    }

    #[test]
    fn pso_mtl4_and_fps_hold_are_wired_correctly() {
        assert_eq!(
            game_setting("fps_hold", "0"),
            Some(("DM_FPS_HOLD", "off".into()))
        );
        assert_eq!(
            game_setting("fps_hold", "1"),
            Some(("DM_FPS_HOLD", "on".into()))
        );
        assert_eq!(
            game_setting("pso_mtl4", "bases"),
            Some(("DM_PSO_MTL4", "1".into()))
        );
        assert_eq!(
            game_setting_extras("pso_mtl4", "bases"),
            &[("DM_PSO_HYBRID", "0"), ("DM_PSO_PREBUILD", "0")]
        );
        assert_eq!(
            game_setting("pso_mtl4", "full"),
            Some(("DM_PSO_MTL4", "1".into()))
        );
        assert_eq!(
            game_setting_extras("pso_mtl4", "full"),
            &[("DM_PSO_HYBRID", "1"), ("DM_PSO_PREBUILD", "1")]
        );
        assert_eq!(
            game_setting("pso_mtl4", "off"),
            Some(("DM_PSO_MTL4", "0".into()))
        );
        assert_eq!(game_setting("pso_mtl4", "auto"), None);
    }

    #[test]
    fn present_filters_and_experimental_rows_map_to_their_switches() {
        for (k, env, vals) in [
            ("present_aa", "DM_PRESENT_AA", &["0", "1"][..]),
            (
                "present_color",
                "DM_PRESENT_COLOR",
                &["off", "neutral", "vivid", "cinema"][..],
            ),
            (
                "present_filter",
                "DM_PRESENT_FILTER",
                &["off", "integer", "lcd", "crt"][..],
            ),
            ("mfx_temporal", "DM_MFX_TEMPORAL", &["0", "1"][..]),
            ("mfx_interp", "DM_MFX_INTERP", &["0", "1"][..]),
            ("pass_trim", "DM_NVN_PASS_TRIM", &["0", "audit", "1"][..]),
            ("tex_lossy", "DM_TEX_LOSSY", &["0", "1"][..]),
            ("tex_adaptive", "DM_TEX_ADAPTIVE", &["0", "1"][..]),
            ("lod_bias_auto", "DM_LOD_BIAS_AUTO", &["0", "1"][..]),
            ("present_dither", "DM_PRESENT_DITHER", &["0", "1"][..]),
        ] {
            assert_eq!(game_setting(k, "auto"), None, "{k}=auto stays unset");
            assert_eq!(game_setting(k, "bogus"), None, "{k} rejects unknown values");
            for v in vals {
                assert_eq!(game_setting(k, v), Some((env, v.to_string())), "{k}={v}");
            }
            assert_eq!(setting_owned_envs(k), &[env], "{k} owns {env}");
            let row = GAME_SETTING_CHOICES
                .iter()
                .find(|(n, _)| *n == k)
                .expect("row listed");
            for v in vals {
                assert!(row.1.contains(v), "{k} lists {v}");
            }
            assert!(settable_switches().contains(env), "{env} settable");
        }
        // the drawables are folded into « Min », not a row of their own
        assert_eq!(game_setting("present_drawables", "2"), None);
        assert!(
            setting_owned_envs("low_latency").contains(&"DM_PRESENT_DRAWABLES"),
            "auto/off on low_latency must hold back a preset's drawables"
        );
        // never two drawables with a latency of 2
        for v in ["on", "off", "auto"] {
            assert!(
                game_setting_extras("low_latency", v)
                    .iter()
                    .all(|(e, _)| *e != "DM_PRESENT_DRAWABLES")
            );
        }
    }

    /// The six engine switches the game sheet exposes (rotation, stick deadzones, Switch 2 pads, audio mix, Metal HUD):
    /// each value the engine reads maps to its switch, the row lists it, and anything else (the sheet's `default` for a deadzone) sets nothing.
    #[test]
    fn engine_ready_rows_map_to_their_switches() {
        let deadzones = &["0", "5", "10", "15", "20", "25", "30", "40", "50"][..];
        for (k, env, vals) in [
            ("audio_mix", "DM_AUDIO_MIX", &["0", "1"][..]),
            (
                "rotation",
                "DM_ROTATION",
                &["auto", "landscape", "portrait"][..],
            ),
            ("stick_deadzone_l", "DM_STICK_DEADZONE_L", deadzones),
            ("stick_deadzone_r", "DM_STICK_DEADZONE_R", deadzones),
            ("sw2_controllers", "DM_SW2", &["0", "1"][..]),
            ("metal_hud", "DM_METAL_HUD", &["0", "1"][..]),
        ] {
            assert_eq!(game_setting(k, "bogus"), None, "{k} rejects unknown values");
            for v in vals {
                assert_eq!(game_setting(k, v), Some((env, v.to_string())), "{k}={v}");
            }
            assert_eq!(setting_owned_envs(k), &[env], "{k} owns {env}");
            let row = GAME_SETTING_CHOICES
                .iter()
                .find(|(n, _)| *n == k)
                .expect("row listed");
            for v in vals {
                assert!(row.1.contains(v), "{k} lists {v}");
            }
            assert!(settable_switches().contains(env), "{env} settable");
        }
        // a deadzone past the engine's 50 % cap, or the sheet's « default », keeps the backend's own deadzone
        for k in ["stick_deadzone_l", "stick_deadzone_r"] {
            assert_eq!(game_setting(k, "default"), None);
            assert_eq!(game_setting(k, "60"), None);
        }
    }

    #[test]
    fn render_scale_above_100_lifts_the_hosts_ceiling() {
        for v in ["1.25", "1.5", "2.0"] {
            assert_eq!(
                game_setting("render_scale", v),
                Some(("DM_RENDER_SCALE", v.into()))
            );
            assert_eq!(
                game_setting_extras("render_scale", v),
                &[("DM_RENDER_SCALE_MAX_SUPER", "1")]
            );
        }
        assert_eq!(game_setting("render_scale", "3.0"), None);
        assert!(game_setting_extras("render_scale", "0.75").is_empty());
        assert!(setting_owned_envs("render_scale").contains(&"DM_RENDER_SCALE_MAX_SUPER"));
        assert!(settable_switches().contains("DM_RENDER_SCALE_MAX_SUPER"));
        assert!(SUPERSAMPLE_GAMES.contains(&"0100F2C0115B6000"));
        assert!(SUPERSAMPLE_GAMES.contains(&"01007EF00011E000"));
        assert!(SUPERSAMPLE_GAMES.contains(&"0100A00019DE0000"));
    }

    #[test]
    fn fps40_generic_rides_beside_a_40_target_except_on_the_120_step_stub() {
        assert!(fps40_generic_wanted("0100F2C0115B6000", Some("40")));
        assert!(fps40_generic_wanted("01003F800CF5C000", Some(" 40 ")));
        assert!(!fps40_generic_wanted("0400486024DEC000", Some("40")));
        assert!(!fps40_generic_wanted("0400486024dec000", Some("40")));
        assert!(!fps40_generic_wanted("0100F2C0115B6000", Some("30")));
        assert!(!fps40_generic_wanted("0100F2C0115B6000", None));
        assert!(settable_switches().contains(FPS40_GENERIC_ENV));

        let run = |tid: &str, settings: &str| {
            let d =
                std::env::temp_dir().join(format!("ib_fps40_generic_{}_{tid}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let gdir = d.join("games").join(tid);
            std::fs::create_dir_all(&gdir).unwrap();
            let prof = d.join("profile.tsv");
            std::fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
            std::fs::write(gdir.join("settings.tsv"), settings).unwrap();
            let mut ctx = crate::ctx::Ctx::builder(&d).build();
            ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
            ctx.env.set("DM_FPS_TARGET", "40");
            let out = apply_preset(&ctx);
            apply_fps40_generic(&ctx);
            let got = ctx.env.get(FPS40_GENERIC_ENV);
            let _ = std::fs::remove_dir_all(&d);
            (out.contains_key(FPS40_GENERIC_ENV), got)
        };
        assert_eq!(
            run("0100F2C0115B6000", "fps\t40\n"),
            (false, Some("1".into()))
        );
        assert_eq!(run("0400486024DEC000", "fps\t40\n"), (false, None));
    }

    /// 203 of the engine's tables unlock a game to 60: « 40 » reached a limiter that takes 30, 60 or 120 and put the game's own 30 back.
    #[test]
    fn forty_on_a_game_its_table_unlocks_keeps_the_table_s_rate() {
        let run = |rows: &str, tid: &str| {
            let d = crate::testutil::TempDir::new("fps40-unlocked");
            let prof = d.join("profile.tsv");
            std::fs::write(&prof, format!("title_id\t{tid}\n{rows}")).unwrap();
            let mut ctx = crate::ctx::Ctx::builder(d.path()).build();
            ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
            ctx.env.set("DM_FPS_TARGET", "40");
            apply_fps40_generic(&ctx);
            (
                ctx.env.get("DM_FPS_TARGET").unwrap(),
                ctx.env.get(FPS40_GENERIC_ENV),
            )
        };
        const GAME: &str = "0100AAAA00001000";
        let own = |v: &str| (v.to_string(), None);
        let generic = ("40".to_string(), Some("1".to_string()));
        // the runtime profile writes 0 / 1, a collection's other programs have their table as it is
        assert_eq!(
            run("present_interval\t0\nfps_target\t60\n", GAME),
            own("60")
        );
        assert_eq!(run("fps_target\t60 # unlocked\n", GAME), own("60"));
        // steps by the time that passed, unlocked all the same: the engine writes 60 in its limiter (Luigi's Mansion 3, NieR:Automata, EA SPORTS FC 27)
        for shown in ["1", "display"] {
            let rows = format!("present_interval\t{shown}\nfps_target\t60\n");
            assert_eq!(run(&rows, GAME), own("60"));
        }
        // not unlocked above 40: the engine decides, as before
        for rows in [
            "present_interval\t1\nfps_target\t0\n",
            "present_interval\tdisplay\n",
            "present_interval\t0\nfps_target\t0\n",
            "fps_target\t30\n",
        ] {
            assert_eq!(run(rows, GAME), generic, "{rows}");
        }
        // Ocarina of Time's own 40
        assert_eq!(run("fps_target\t60\n", FPS40_STEP_GAMES[0]), own("40"));
    }

    /// `ue_texture_pool` can only grow a game's pool (hle_uecvar.c): a profile that saves memory does not set it; the player's own row still does.
    #[test]
    fn only_the_player_s_row_raises_unreal_s_texture_pool() {
        const POOL: &str = "DM_UE_TEXTURE_POOL";
        for p in [
            PRESET_MEMORY,
            PRESET_PERF_8GB,
            PRESET_QUALITY_40,
            PRESET_TURBO_FPS,
            PRESET_COOLBOOST,
        ] {
            assert!(preset_values(p).iter().all(|(k, _)| *k != POOL), "{p}");
        }
        for v in ["qos", "balanced", "1", "max"] {
            assert!(
                game_setting_extras("coolboost", v)
                    .iter()
                    .all(|(k, _)| *k != POOL),
                "{v}"
            );
        }
        assert_eq!(
            game_setting("ue_tex_pool", "768"),
            Some((POOL, "768".into()))
        );
        assert_eq!(setting_owned_envs("ue_tex_pool"), &[POOL]);
    }

    #[test]
    fn new_display_and_texture_switches_are_wired() {
        assert_eq!(game_setting("low_latency", "auto"), None);
        assert_eq!(
            game_setting("low_latency", "on"),
            Some(("DM_PRESENT_DRAIN", "1".into()))
        );
        assert_eq!(
            game_setting_extras("low_latency", "on"),
            &[("DM_PRESENT_LATCH", "1")]
        );
        assert_eq!(
            game_setting("low_latency", "min"),
            Some(("DM_PRESENT_DRAIN", "1".into()))
        );
        assert_eq!(
            game_setting_extras("low_latency", "min"),
            &[
                ("DM_PRESENT_LATCH", "1"),
                ("DM_PRESENT_LATENCY", "1"),
                ("DM_PRESENT_DRAWABLES", "2")
            ]
        );
        assert_eq!(
            game_setting("low_latency", "off"),
            Some(("DM_PRESENT_DRAIN", "0".into()))
        );
        assert_eq!(
            game_setting_extras("low_latency", "off"),
            &[("DM_PRESENT_LATCH", "0")]
        );

        assert_eq!(game_setting("aniso", "auto"), None);
        assert_eq!(
            game_setting("aniso", "8"),
            Some(("DM_NVN_ANISO", "8".into()))
        );

        assert_eq!(game_setting("shader_prefetch", "auto"), None);
        assert_eq!(
            game_setting("shader_prefetch", "1"),
            Some(("DM_NVN_PREFETCH", "1".into()))
        );
        assert_eq!(
            game_setting("shader_prefetch", "0"),
            Some(("DM_NVN_PREFETCH", "0".into()))
        );

        assert_eq!(game_setting("ue_tex_pool", "auto"), None);
        assert_eq!(
            game_setting("ue_tex_pool", "512"),
            Some(("DM_UE_TEXTURE_POOL", "512".into()))
        );

        assert_eq!(game_setting("low_memory", "auto"), None);
        assert_eq!(
            game_setting("low_memory", "1"),
            Some(("DM_LOW_MEMORY", "1".into()))
        );
        assert_eq!(
            game_setting("low_memory", "0"),
            Some(("DM_LOW_MEMORY", "0".into()))
        );

        assert_eq!(game_setting("pso_warm_max", "auto"), None);
        assert_eq!(
            game_setting("pso_warm_max", "6000"),
            Some(("DM_PSO_WARM_MAX", "6000".into()))
        );
        assert_eq!(
            game_setting("pso_warm_max", "0"),
            Some(("DM_PSO_WARM_MAX", "0".into()))
        );

        assert_eq!(game_setting("heat_gears", "auto"), None);
        assert_eq!(
            game_setting("heat_gears", "0"),
            Some(("DM_HEAT_GEARS", "0".into()))
        );
        assert_eq!(game_setting("thermal_cap", "auto"), None);
        assert_eq!(
            game_setting("thermal_cap", "1"),
            Some(("DM_THERMAL_CAP", "1".into()))
        );
        assert_eq!(
            game_setting("thermal_cap", "0"),
            Some(("DM_THERMAL_CAP", "0".into()))
        );

        assert_eq!(
            game_setting("present_sharp", "0"),
            Some(("DM_PRESENT_SHARP", "0".into()))
        );
        assert_eq!(
            game_setting("present_sharp", "0.5"),
            Some(("DM_PRESENT_SHARP", "0.5".into()))
        );
        assert_eq!(
            game_setting("present_sharp", "1.0"),
            Some(("DM_PRESENT_SHARP", "1.0".into()))
        );
        assert_eq!(game_setting("present_sharp", "2.0"), None);

        assert_eq!(
            game_setting("pso_nowait_ms", "33"),
            Some(("DM_PSO_NOWAIT_MS", "33".into()))
        );
        assert_eq!(game_setting("pso_nowait_ms", "99"), None);
        assert_eq!(
            game_setting("phone_haptics", "1"),
            Some(("DM_PHONE_HAPTICS", "1".into()))
        );
        assert_eq!(
            game_setting("phone_haptics", "0"),
            Some(("DM_PHONE_HAPTICS", "0".into()))
        );
        assert_eq!(
            game_setting("res_trickle", "2"),
            Some(("DM_NVN_RES_TRICKLE_MB", "2".into()))
        );
        assert_eq!(game_setting("res_trickle", "8"), None);
        assert_eq!(
            game_setting("mip_skip", "3"),
            Some(("DM_NVN_TEX_MIP_SKIP", "3".into()))
        );
        assert_eq!(
            game_setting("lod_bias", "1.5"),
            Some(("DM_NVN_LOD_BIAS", "1.5".into()))
        );
        assert_eq!(game_setting("lod_bias", "9.0"), None);
        assert_eq!(
            game_setting("ue_view_distance", "0.6"),
            Some(("DM_UE_VIEW_DISTANCE", "0.6".into()))
        );
        assert_eq!(
            game_setting_extras("ue_view_distance", "0.6"),
            &[
                ("DM_UE_FOLIAGE_DISTANCE", "0.6"),
                ("DM_UE_SHADOW_DISTANCE", "0.6")
            ]
        );
        assert_eq!(
            game_setting("ue_lod_bias", "2"),
            Some(("DM_UE_LOD_BIAS", "2".into()))
        );
        assert_eq!(game_setting("ue_lod_bias", "5"), None);
        assert_eq!(
            game_setting("skip_shadows", "1"),
            Some(("DM_NVN_SKIP_SHADOWS", "1".into()))
        );
        assert_eq!(
            game_setting("skip_shadows", "0"),
            Some(("DM_NVN_SKIP_SHADOWS", "0".into()))
        );
        assert_eq!(
            game_setting("skip_shadows", "rate2"),
            Some(("DM_NVN_SHADOW_RATE", "2".into()))
        );
        assert_eq!(
            game_setting("skip_shadows", "rate3"),
            Some(("DM_NVN_SHADOW_RATE", "3".into()))
        );
        assert_eq!(game_setting("skip_shadows", "2"), None);
        assert_eq!(
            game_setting("no_trilinear", "1"),
            Some(("DM_NVN_NO_TRILINEAR", "1".into()))
        );
        assert_eq!(
            game_setting("no_trilinear", "0"),
            Some(("DM_NVN_NO_TRILINEAR", "0".into()))
        );
        assert_eq!(
            game_setting("aniso_cap", "1"),
            Some(("DM_NVN_ANISO_CAP", "1".into()))
        );
        assert_eq!(
            game_setting("aniso_cap", "2"),
            Some(("DM_NVN_ANISO_CAP", "2".into()))
        );
        assert_eq!(game_setting("aniso_cap", "auto"), None);
        assert_eq!(
            game_setting("skip_tess", "1"),
            Some(("DM_NVN_SKIP_TESS", "1".into()))
        );
        assert_eq!(
            game_setting("skip_geo", "1"),
            Some(("DM_NVN_SKIP_GEO", "1".into()))
        );
        assert_eq!(
            game_setting("skip_bloom", "1"),
            Some(("DM_NVN_SKIP_BLOOM", "1".into()))
        );
        assert_eq!(
            game_setting("skip_cubemap", "1"),
            Some(("DM_NVN_SKIP_CUBEMAP", "1".into()))
        );

        // Every (key, value) in GAME_SETTING_CHOICES only emits DM_* vars covered by setting_owned_envs(key)
        for (k, vals) in GAME_SETTING_CHOICES {
            let owned = setting_owned_envs(k);
            for v in vals {
                if let Some((env, _)) = game_setting(k, v) {
                    assert!(
                        owned.contains(&env),
                        "{k}={v} emitted {env} missing from setting_owned_envs"
                    );
                }
                for (env, _) in game_setting_extras(k, v) {
                    assert!(
                        owned.contains(env),
                        "{k}={v} extra emitted {env} missing from setting_owned_envs"
                    );
                }
            }
        }
        assert_eq!(
            game_setting_extras("skip_shadows", "rate2"),
            &[("DM_NVN_SKIP_SHADOWS", "0")]
        );
        assert_eq!(
            game_setting_extras("skip_shadows", "0"),
            &[("DM_NVN_SHADOW_RATE", "0")]
        );

        // apply_preset respects explicit "auto" and "off" choices via setting_owned_envs
        let d = std::env::temp_dir().join(format!("ib_preset_auto_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let tid = "010015100B514000";
        let gdir = d.join("games").join(tid);
        std::fs::create_dir_all(&gdir).unwrap();
        let prof = d.join("profile.tsv");
        std::fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
        std::fs::write(
            gdir.join("settings.tsv"),
            "DM_PRESET\tcoolboost\nfps\tauto\ncoolboost\toff\nupscaler\tmetalfx_auto\n",
        )
        .unwrap();
        let mut ctx = crate::ctx::Ctx::builder(&d).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        let applied = apply_preset(&ctx);
        assert!(
            !applied.contains_key("DM_FPS_TARGET"),
            "fps=auto must suppress preset DM_FPS_TARGET"
        );
        assert!(
            !applied.contains_key("DM_SPIN_POLL"),
            "coolboost=off must suppress preset DM_SPIN_POLL"
        );
        assert!(
            !applied.contains_key("DM_RENDER_SCALE"),
            "metalfx_auto must suppress preset DM_RENDER_SCALE"
        );
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(game_setting("widescreen_aspect", "21:9"), None);
        assert_eq!(game_setting("widescreen_aspect", "4:3"), None);
        assert!(!settable_switches().contains("IBUILDER_WIDESCREEN_ASPECT"));
        for preset in [PRESET_PERF_8GB, PRESET_TURBO_FPS, PRESET_COOLBOOST] {
            assert!(
                preset_values(preset)
                    .iter()
                    .any(|(k, v)| *k == "DM_PRESENT_SHARP" && *v == "0.25"),
                "{preset}"
            );
        }
    }

    #[test]
    fn dm_user_and_dm_lan_peers_map_validate_and_forward_in_boot() {
        // DM_USER: valid slots 1..=8, invalid values rejected
        for slot in ["1", "2", "3", "4", "5", "6", "7", "8"] {
            assert_eq!(game_setting("user", slot), Some(("DM_USER", slot.into())));
            assert_eq!(
                game_setting("DM_USER", slot),
                Some(("DM_USER", slot.into()))
            );
        }
        for bad in ["0", "9", "", " 2", "user1", "10"] {
            assert_eq!(game_setting("user", bad), None, "user={bad}");
            assert_eq!(game_setting("DM_USER", bad), None, "DM_USER={bad}");
        }
        assert_eq!(setting_owned_envs("user"), &["DM_USER"]);
        assert_eq!(setting_owned_envs("DM_USER"), &["DM_USER"]);
        assert!(settable_switches().contains("DM_USER"));

        // DM_LAN_PEERS: comma, semicolon, or whitespace separated IPv4s normalized to comma-separated
        assert_eq!(
            game_setting("lan_peers", "192.168.1.10"),
            Some(("DM_LAN_PEERS", "192.168.1.10".into()))
        );
        assert_eq!(
            game_setting(
                "lan_peers",
                "192.168.1.10, 192.168.1.11; 10.0.0.5 172.16.0.2"
            ),
            Some((
                "DM_LAN_PEERS",
                "192.168.1.10,192.168.1.11,10.0.0.5,172.16.0.2".into()
            ))
        );
        assert_eq!(
            game_setting("DM_LAN_PEERS", "192.168.1.20;192.168.1.21"),
            Some(("DM_LAN_PEERS", "192.168.1.20,192.168.1.21".into()))
        );
        for bad in ["", "   ", "not-an-ip", "192.168.1.10,999.0.0.1", "::1"] {
            assert_eq!(game_setting("lan_peers", bad), None, "lan_peers={bad}");
        }
        assert_eq!(setting_owned_envs("lan_peers"), &["DM_LAN_PEERS"]);
        assert_eq!(setting_owned_envs("DM_LAN_PEERS"), &["DM_LAN_PEERS"]);
        assert!(settable_switches().contains("DM_LAN_PEERS"));

        // Forwarded through settings.tsv -> apply_game_settings -> ctx.env, while explicit env wins
        let d = crate::testutil::TempDir::new("user-lan-peers");
        let tid = "010015100B514000";
        let gdir = d.join("games").join(tid);
        std::fs::create_dir_all(&gdir).unwrap();
        let prof = d.join("profile.tsv");
        std::fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
        std::fs::write(
            gdir.join("settings.tsv"),
            "user\t3\nlan_peers\t192.168.1.10; 192.168.1.11\n",
        )
        .unwrap();

        let mut ctx = crate::ctx::Ctx::builder(d.path()).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        let applied = apply_game_settings(&ctx);
        assert_eq!(applied.get("DM_USER").map(String::as_str), Some("3"));
        assert_eq!(
            applied.get("DM_LAN_PEERS").map(String::as_str),
            Some("192.168.1.10,192.168.1.11")
        );
        assert_eq!(ctx.env.get("DM_USER").as_deref(), Some("3"));
        assert_eq!(
            ctx.env.get("DM_LAN_PEERS").as_deref(),
            Some("192.168.1.10,192.168.1.11")
        );

        // Explicit environment variable takes precedence over settings.tsv
        let mut ctx2 = crate::ctx::Ctx::builder(d.path()).build();
        ctx2.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        ctx2.env.set("DM_USER", "5");
        ctx2.env.set("DM_LAN_PEERS", "10.0.0.9");
        let applied2 = apply_game_settings(&ctx2);
        assert!(!applied2.contains_key("DM_USER"));
        assert!(!applied2.contains_key("DM_LAN_PEERS"));
        assert_eq!(ctx2.env.get("DM_USER").as_deref(), Some("5"));
        assert_eq!(ctx2.env.get("DM_LAN_PEERS").as_deref(), Some("10.0.0.9"));

        // A switch already set keeps its companions off too; a value with companions only still brings them.
        std::fs::write(
            gdir.join("settings.tsv"),
            "framegen\tperf\nupscaler\tmetalfx_quality\n",
        )
        .unwrap();
        let mut ctx3 = crate::ctx::Ctx::builder(d.path()).build();
        ctx3.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        ctx3.env.set("DM_FRAMEGEN", "0");
        let applied3 = apply_game_settings(&ctx3);
        assert!(!applied3.contains_key("DM_FRAMEGEN"));
        assert!(!applied3.contains_key("DM_FRAMEGEN_SCALE"));
        assert_eq!(
            applied3.get("DM_RENDER_SCALE").map(String::as_str),
            Some("0.67")
        );
        assert_eq!(
            applied3.get("DM_PRESENT_UPSCALE").map(String::as_str),
            Some("metalfx")
        );
    }

    #[test]
    fn dm_motion_and_dm_phone_motion_map_validate_and_forward_in_boot() {
        for v in ["0", "1"] {
            assert_eq!(game_setting("motion", v), Some(("DM_MOTION", v.into())));
            assert_eq!(game_setting("DM_MOTION", v), Some(("DM_MOTION", v.into())));
        }
        for bad in ["", "2", "auto", "on", "true"] {
            assert_eq!(game_setting("motion", bad), None, "motion={bad}");
            assert_eq!(game_setting("DM_MOTION", bad), None, "DM_MOTION={bad}");
        }
        for v in ["auto", "0", "1"] {
            assert_eq!(
                game_setting("phone_motion", v),
                Some(("DM_PHONE_MOTION", v.into()))
            );
            assert_eq!(
                game_setting("DM_PHONE_MOTION", v),
                Some(("DM_PHONE_MOTION", v.into()))
            );
        }
        for bad in ["", "2", "always", "off"] {
            assert_eq!(
                game_setting("phone_motion", bad),
                None,
                "phone_motion={bad}"
            );
            assert_eq!(
                game_setting("DM_PHONE_MOTION", bad),
                None,
                "DM_PHONE_MOTION={bad}"
            );
        }
        assert_eq!(setting_owned_envs("motion"), &["DM_MOTION"]);
        assert_eq!(setting_owned_envs("DM_MOTION"), &["DM_MOTION"]);
        assert_eq!(setting_owned_envs("phone_motion"), &["DM_PHONE_MOTION"]);
        assert_eq!(setting_owned_envs("DM_PHONE_MOTION"), &["DM_PHONE_MOTION"]);
        assert!(settable_switches().contains("DM_MOTION"));
        assert!(settable_switches().contains("DM_PHONE_MOTION"));

        let d = crate::testutil::TempDir::new("motion-settings");
        let tid = "010015100B514000";
        let gdir = d.join("games").join(tid);
        std::fs::create_dir_all(&gdir).unwrap();
        let prof = d.join("profile.tsv");
        std::fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
        std::fs::write(gdir.join("settings.tsv"), "motion\t0\nphone_motion\t1\n").unwrap();

        let mut ctx = crate::ctx::Ctx::builder(d.path()).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        let applied = apply_game_settings(&ctx);
        assert_eq!(applied.get("DM_MOTION").map(String::as_str), Some("0"));
        assert_eq!(
            applied.get("DM_PHONE_MOTION").map(String::as_str),
            Some("1")
        );
        assert_eq!(ctx.env.get("DM_MOTION").as_deref(), Some("0"));
        assert_eq!(ctx.env.get("DM_PHONE_MOTION").as_deref(), Some("1"));

        // Explicit environment variable takes precedence over settings.tsv
        let mut ctx2 = crate::ctx::Ctx::builder(d.path()).build();
        ctx2.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        ctx2.env.set("DM_MOTION", "1");
        ctx2.env.set("DM_PHONE_MOTION", "auto");
        let applied2 = apply_game_settings(&ctx2);
        assert!(!applied2.contains_key("DM_MOTION"));
        assert!(!applied2.contains_key("DM_PHONE_MOTION"));
        assert_eq!(ctx2.env.get("DM_MOTION").as_deref(), Some("1"));
        assert_eq!(ctx2.env.get("DM_PHONE_MOTION").as_deref(), Some("auto"));
    }

    #[test]
    fn the_gear_choice_takes_the_place_of_the_sheet_row() {
        let pairs = |t: &str| {
            fold_gear_rows(t)
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            pairs("mode\tdocked\r\nfps\t30\nshow_fps\t0\nDM_OPMODE\t0\nDM_SHOW_FPS\t1\n"),
            "mode=handheld fps=30 show_fps=1"
        );
        assert_eq!(
            pairs("low_latency\tmin\nDM_PRESENT_DRAIN\t1\nDM_PRESENT_LATCH\t1\n"),
            "low_latency=min"
        );
        assert_eq!(
            pairs("low_latency\tmin\nDM_PRESENT_DRAIN\t0\nDM_PRESENT_LATCH\t0\n"),
            "low_latency=off"
        );
        assert_eq!(pairs("DM_PRESENT_DRAIN\t1\n"), "low_latency=on");
        // a value the gear never writes stays under its own name
        assert_eq!(
            pairs("mode\tdocked\nDM_OPMODE\tx\n"),
            "mode=docked DM_OPMODE=x"
        );
    }

    #[test]
    fn a_settings_file_with_a_stray_byte_is_utf8_before_the_boot() {
        let d = crate::testutil::TempDir::new("settings-utf8");
        let ctx = crate::ctx::Ctx::builder(d.path()).build();
        let p = d.path().join("settings.tsv");
        std::fs::write(&p, b"mode\tdocked\nnote\t\xe9\n").unwrap();
        make_utf8(&ctx, &p);
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "mode\tdocked\nnote\t\u{fffd}\n"
        );
    }
}
