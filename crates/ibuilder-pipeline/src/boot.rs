//! Stage 5: the boot, and `boot_only`: stage 5 by itself, in a process that has run NO stage of the chain.
//!
//! Why this exists, measured (docs/DECISIONS.md trap 17): the chain's footprint at the boot is what it PEAKED at, not its live set -- releasing after every module collects real garbage
//! and the footprint does not move, because `malloc_zone_pressure_relief` hands back 0 MiB every time. So an in-process boot asks the guest to fit into what is left of the device's
//! 3365 MiB ceiling: `available 520 MiB` on the 2026-11-17 device run, and the app was killed inside the boot. A launch that has rewritten nothing has ~3.3 GiB free, which is the whole point
//! of running the boot there. The chain asks for this (`Documents/gameapp.boot-only`) whenever the margin it sees is smaller than `boot_floor_mib`.

use crate::adapters::BootRequest;
use crate::ctx::Ctx;
use crate::markers::{
    boot_only_consume, boot_only_mark_attempted, framework_is_export_only, framework_requires_jit,
    note_boot_result, read_framework_stamp,
};
use crate::memory::{mem_line, release_memory};
use crate::mods::apply_mods;
use crate::previous_engine;
use crate::profile::{
    active_profile, apply_heap_check, check_address_space, presize_heap, profile_modules_in,
    prune_orphan_derived_table, set_alias_size, set_game_env,
};
use crate::settings::{
    apply_default_language, apply_env_files, apply_fps40_generic, apply_game_settings,
    apply_preset, launcher_stale, write_launcher_settings,
};
use crate::shaderpack::{set_shader_map, set_shader_pack};
use crate::shaders::{LiveShaders, ensure_shaders_for_boot};
use crate::stage::write_stage;
use crate::state::framework_matches;
use crate::util::{is_dir, is_file};
use std::fs;
use std::path::{Path, PathBuf};

pub const BOOT_STAGE_TEXT: &str =
    "booting the guest (dlopen + dm_host_probe_boot -> nnMain; quit from the gear menu)";

/// The steps both boots take before the guest runs, in their order: the heap region for a first boot, the heap check from the last boot's log, the player's settings, `env.txt`, the mods, the shader pack and
/// map, the save/temp folders, the alias region, the address-space check. Everything lands in `ctx.env` and is made visible to the host by `Env::commit` right before the boot.
pub fn prepare_boot(ctx: &Ctx) {
    prune_orphan_derived_table(ctx);
    presize_heap(ctx);
    apply_heap_check(ctx);
    apply_game_settings(ctx);
    apply_env_files(ctx);
    apply_default_language(ctx); // a language nobody chose: the one the settings sheet shows (an exported game too: its launcher.json travels with it)
    apply_preset(ctx); // the settings' Profile (Memory saver): its values for what the settings and env.txt left unset
    apply_mods(ctx); // the enabled mods' RomFS files and cheats: DM_ROMFS_OVERLAY, DM_CHEATS (a failure never stops the boot)
    crate::romfs_defaults::apply_overlay(ctx); // staged native RomFS defaults (*_defaults.tsv / romfs_defaults/) after user mods
    set_shader_pack(ctx);
    crate::glcapture::prepare(ctx); // an NVN game that compiles OpenGL shaders (its profile's gl_capture.tsv): gl/ from the last boots' captures, and this boot captures
    set_shader_map(ctx);
    set_game_env(ctx);
    set_programs_env(ctx);
    set_active_profile_env(ctx); // after the program is chosen: its profile, its start parameter
    apply_fps40_generic(ctx); // and what its profile says of 40 fps
    crate::jit::set_jit_env(ctx); // the nn::jit image the build embedded (DM_JIT_SERVE), or a capture run (the setting jit_capture, on the Mac)
    set_alias_size(ctx);
    check_address_space(ctx);
    set_bc_cpu(ctx); // last: a GPU without BC textures needs it whatever env.txt or a setting said
}

/// File written by `hle_oe.c` (`DM_EXEC_OUT`) on iOS when a multi-program game calls `oe::ExecuteProgram(index, param)`
/// or by the app when the player picks a program directly: 4-byte LE `i32` program index followed by optional launch parameter bytes.
pub const PROGRAM_BIN: &str = "program.bin";
/// Beside `program.bin`: the title id of the game that booted last with `DM_EXEC_OUT` set, so a handoff one game wrote is never read by another (the app removes it when the player picks
/// a program by hand: no owner means the request is for whichever game boots next).
pub const PROGRAM_OWNER: &str = "program.owner";
/// Environment variable telling `hle_oe.c` where to write the next program handoff on iOS.
pub const DM_EXEC_OUT_ENV: &str = "DM_EXEC_OUT";
/// Environment variable naming the active program index (`0`, `1`, …) for the engine host.
pub const DM_PROGRAM_ENV: &str = "DM_PROGRAM";
/// File holding the opaque launch parameter bytes passed across `oe::ExecuteProgram` (`DM_LAUNCH_PARAM`).
pub const LAUNCH_PARAM_BIN: &str = "launch_param.bin";
/// Environment variable pointing to `launch_param.bin` (`hle_oe.c`).
pub const DM_LAUNCH_PARAM_ENV: &str = "DM_LAUNCH_PARAM";

/// Parsed row from `programs.tsv` (`<index>\t<KEY=VALUE>...`).
struct ProgramRow {
    arg: Option<PathBuf>,
    env: std::collections::BTreeMap<String, String>,
}

/// The engine reads the other programs' rows of `programs.tsv` by itself (`program_romfs`, hle_fs.c), so the paths a reinstall made stale are replaced in the file too, not only in the
/// chosen program's environment. `None` when nothing is stale.
fn rebase_programs_text(
    text: &str,
    data_root: Option<&str>,
    bundle: Option<&str>,
) -> Option<String> {
    let mut moved = false;
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if line.starts_with('#') {
            out.push_str(line);
        } else {
            let cols: Vec<String> = line
                .split('\t')
                .map(|f| {
                    f.split_once('=')
                        .and_then(|(k, v)| {
                            let (v, _) = crate::rebase::rebase_value(v, data_root, bundle)?;
                            moved = true;
                            Some(format!("{k}={v}"))
                        })
                        .unwrap_or_else(|| f.to_string())
                })
                .collect();
            out.push_str(&cols.join("\t"));
        }
        out.push('\n');
    }
    moved.then_some(out)
}

fn rebase_programs_file(ctx: &Ctx, tsv: &Path) {
    let Ok(text) = fs::read_to_string(tsv) else {
        return;
    };
    let docs = ctx.docs.root().to_string_lossy().into_owned();
    let bundle = ctx
        .bundle
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let bundle = crate::rebase::bundle_root(&bundle);
    if let Some(new) = rebase_programs_text(&text, crate::rebase::container_root(&docs), bundle) {
        match crate::util::write_atomic(tsv, new.as_bytes()) {
            Ok(()) => ctx.log("boot: programs.tsv: paths of an earlier install replaced"),
            Err(e) => ctx.log(&format!("[RED] boot: cannot write {}: {e}", tsv.display())),
        }
    }
}

fn parse_programs_tsv_rows(tsv: &Path) -> std::collections::BTreeMap<u16, ProgramRow> {
    let mut rows = std::collections::BTreeMap::new();
    let Ok(text) = fs::read_to_string(tsv) else {
        return rows;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut cols = trimmed.split('\t');
        let Some(idx) = cols.next().and_then(|s| s.parse::<u16>().ok()) else {
            continue;
        };
        let mut arg = None;
        let mut env = std::collections::BTreeMap::new();
        for field in cols {
            let Some((k, v)) = field.split_once('=') else {
                continue;
            };
            if k == "arg" {
                if !v.is_empty() {
                    arg = Some(PathBuf::from(v));
                }
            } else if k.starts_with("DM_") && !v.is_empty() {
                env.insert(k.to_string(), v.to_string());
            }
        }
        rows.insert(idx, ProgramRow { arg, env });
    }
    rows
}

/// Export `DM_PROGRAMS` pointing to `<extract_out>/programs.tsv` and `DM_EXEC_OUT` pointing to
/// `<docs>/program.bin` when a multi-program manifest exists on disk and `DM_PROGRAMS` is not
/// already set in the environment. If `<docs>/program.bin` is present (from `oe::ExecuteProgram`
/// or a manual pick in the app), consume it once, write any trailing launch parameter bytes to
/// `<docs>/launch_param.bin` (`DM_LAUNCH_PARAM`), and select that program's `DM_PROGRAM`,
/// `DM_EMBED_TAG`, `DM_ROMFS`, `DM_PROFILE`, and `DM_JIT_SERVE` from `programs.tsv`.
/// Single-program games have no `programs.tsv` and stay unchanged.
pub fn set_programs_env(ctx: &Ctx) -> Option<PathBuf> {
    if ctx
        .env
        .get(crate::assemble::DM_PROGRAMS_ENV)
        .is_some_and(|v| !v.trim().is_empty())
    {
        return None;
    }
    let extract_out = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let tsv = extract_out.join(crate::assemble::PROGRAMS_TSV);
    if !is_file(&tsv) {
        return None;
    }
    rebase_programs_file(ctx, &tsv);
    let rows = parse_programs_tsv_rows(&tsv);
    let rec = ctx.docs.root().join(PROGRAM_BIN);
    let lp = ctx.docs.root().join(LAUNCH_PARAM_BIN);
    let owner = ctx.docs.root().join(PROGRAM_OWNER);
    let tid = ctx.title_id();
    let owner_tid = fs::read_to_string(&owner)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let _ = fs::remove_file(&owner);

    let mut chosen: u16 = 0;
    let mut payload: Option<Vec<u8>> = None;
    if let Ok(bytes) = fs::read(&rec) {
        let _ = fs::remove_file(&rec);
        if let (Some(o), Some(t)) = (&owner_tid, &tid)
            && !o.eq_ignore_ascii_case(t)
        {
            ctx.log(&format!(
                "[RED] boot: {PROGRAM_BIN} was written by the game {o}, not {t}: ignored, program 0"
            ));
        } else if bytes.len() >= 4 {
            let raw = i32::from_le_bytes(bytes[..4].try_into().unwrap());
            let idx = u16::try_from(raw).ok().filter(|n| rows.contains_key(n));
            match idx {
                Some(n) if n > 0 && program_boot_dir(&extract_out, &rows, n, None).is_none() => {
                    ctx.log(&format!(
                        "[RED] boot: program {n} has no modules (its folder is missing or empty); program 0"
                    ));
                }
                Some(n) => {
                    chosen = n;
                    if bytes.len() > 4 {
                        payload = Some(bytes[4..].to_vec());
                    }
                }
                None => {
                    ctx.log(&format!(
                        "[RED] boot: program {raw} is not in this app; program 0"
                    ));
                }
            }
        }
    }
    if let Some(t) = &tid
        && let Err(e) = crate::util::write_atomic(&owner, t.as_bytes())
    {
        ctx.log(&format!("boot: cannot write {}: {e}", owner.display()));
    }

    if let Some(data) = &payload {
        match crate::util::write_atomic(&lp, data) {
            Ok(()) => ctx.env.set(DM_LAUNCH_PARAM_ENV, &lp.to_string_lossy()),
            Err(e) => ctx.log(&format!("[RED] boot: cannot write {}: {e}", lp.display())),
        }
    } else if ctx
        .env
        .get(DM_LAUNCH_PARAM_ENV)
        .is_none_or(|v| v.trim().is_empty())
    {
        let _ = fs::remove_file(&lp);
    }

    let tag = crate::assemble::program_tag(chosen);
    ctx.env
        .set(crate::assemble::DM_PROGRAMS_ENV, &tsv.to_string_lossy());
    if ctx
        .env
        .get(DM_EXEC_OUT_ENV)
        .is_none_or(|v| v.trim().is_empty())
    {
        ctx.env.set(DM_EXEC_OUT_ENV, &rec.to_string_lossy());
    }
    ctx.env.set(DM_PROGRAM_ENV, &chosen.to_string());
    if chosen > 0
        || ctx
            .env
            .get(crate::assemble::DM_EMBED_TAG_ENV)
            .is_none_or(|v| v.trim().is_empty())
    {
        ctx.env.set(crate::assemble::DM_EMBED_TAG_ENV, &tag);
    }

    if chosen > 0
        && let Some(row) = rows.get(&chosen)
    {
        // Re-root stale absolute paths written into programs.tsv before an app reinstall or IPA export
        // moved the container UUID.
        if let Some(val) = row.env.get("DM_ROMFS") {
            let p = Path::new(val);
            if p.exists() {
                ctx.env.set("DM_ROMFS", val);
            } else {
                let fallback = extract_out.join("program").join(chosen.to_string()).join(
                    p.file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new("RomFS.img")),
                );
                if fallback.exists() {
                    ctx.env.set("DM_ROMFS", &fallback.to_string_lossy());
                } else {
                    ctx.env.set("DM_ROMFS", val);
                }
            }
        }
        if let Some(val) = row.env.get("DM_PROFILE") {
            let p = Path::new(val);
            if is_file(p) {
                ctx.env.set("DM_PROFILE", val);
            } else if let Some(tid) = p
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
            {
                let resolved = crate::profile::table_dir(ctx, tid)
                    .map(|d| d.join("game.tsv"))
                    .filter(|cand| is_file(cand))
                    .unwrap_or_else(|| ctx.bundle.join("dm/games").join(tid).join("game.tsv"));
                if is_file(&resolved) {
                    ctx.env.set("DM_PROFILE", &resolved.to_string_lossy());
                } else {
                    ctx.env.set("DM_PROFILE", val);
                }
            } else {
                ctx.env.set("DM_PROFILE", val);
            }
        }
        if let Some(val) = row.env.get(crate::jit::SERVE_ENV) {
            // the host stops on a DM_JIT_SERVE folder that is not there: the staged image is looked for beside the program's flat folder. Found nowhere (its last staging failed), the row is
            // left out: the game runs without the image, and the engine interprets the code it makes
            let moved = extract_out
                .join("flat_multi")
                .join(crate::assemble::program_tag(chosen))
                .join(crate::jit::JIT_DIR);
            if is_file(&Path::new(val).join("jit.tsv")) {
                ctx.env.set(crate::jit::SERVE_ENV, val);
            } else if is_file(&moved.join("jit.tsv")) {
                ctx.env.set(crate::jit::SERVE_ENV, &moved.to_string_lossy());
            } else {
                ctx.env.remove(crate::jit::SERVE_ENV);
            }
        }
        // Shader pack is shared across sibling programs: keep program 0's live path when the
        // absolute path recorded in programs.tsv went stale after a reinstall.
        for key in ["DM_MSL_DIR", "DM_NVN_SHMAP"] {
            if let Some(val) = row.env.get(key)
                && (Path::new(val).exists() || ctx.env.get(key).is_none())
            {
                ctx.env.set(key, val);
            }
        }
        // Per-program Vulkan capture and offline Metal 4 bundles: override or clear program 0's
        // values set earlier by set_game_env so sibling programs (e.g. Super Mario Sunshine) get
        // their own folder and non-Vulkan siblings do not inherit program 0's. Re-root into the
        // current Documents/games/<tid>/ when a reinstall moved the container.
        for (key, leaf) in [("DM_VK_CAPTURE", "vk_capture"), ("DM_PSO_BUNDLE", "pso")] {
            if let Some(val) = row.env.get(key) {
                let p = Path::new(val);
                let resolved = if p.starts_with(ctx.docs.root()) {
                    p.to_path_buf()
                } else if let Some(tid) = p
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|s| s.to_str())
                {
                    ctx.docs.game_dir(tid).join(leaf)
                } else {
                    p.to_path_buf()
                };
                if key == "DM_VK_CAPTURE" {
                    let _ = fs::create_dir_all(&resolved);
                }
                ctx.env.set(key, &resolved.to_string_lossy());
            } else {
                ctx.env.remove(key);
            }
        }
    }

    ctx.log(&format!(
        "game env: {}={} (program {chosen}, tag {tag}, {} bytes of launch parameter)",
        crate::assemble::DM_PROGRAMS_ENV,
        tsv.display(),
        payload.as_ref().map_or(0, Vec::len)
    ));
    Some(tsv)
}

/// Three rows of the started program's profile (`DM_PROFILE`, else the config's) a host built for every game may not read from it, sent as the switches every host reads:
/// - `invalidate_wait on` (Donkey Kong Bananza: grass missing without it) as `DM_NVN_INVALIDATE_WAIT=1` (C-3.5);
/// - `launch_param`, what the collection's menu hands a program: started from the game's sheet it gets nothing, and Super Mario Sunshine / 64 quit at the start without it (C-3.3).
///   Only when no parameter came with the request (`DM_LAUNCH_PARAM` unset);
/// - `program_id`, which another program of a collection has as its table writes it, hexadecimal without `0x`: the host (hle_profile.c, `strtoull` in base 0) took it for octal.
pub fn set_active_profile_env(ctx: &Ctx) {
    let Ok(text) = crate::util::read_text(&active_profile(ctx)) else {
        return;
    };
    let row = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('\t'))
            .map(|v| v.split('#').next().unwrap_or("").trim())
            .filter(|v| !v.is_empty())
    };
    let unset = |env: &str| ctx.env.get(env).is_none_or(|v| v.trim().is_empty());
    if row("invalidate_wait")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "yes" | "true"))
        && unset("DM_NVN_INVALIDATE_WAIT")
    {
        ctx.env.set("DM_NVN_INVALIDATE_WAIT", "1");
        ctx.log("game env: DM_NVN_INVALIDATE_WAIT=1 (the profile's invalidate_wait)");
    }
    if let Some(id) = row("program_id").and_then(host_program_id)
        && unset(PROGRAM_ID_ENV)
    {
        ctx.env.set(PROGRAM_ID_ENV, &id);
    }
    if let Some(spec) = row("launch_param")
        && unset(DM_LAUNCH_PARAM_ENV)
    {
        let lang = ctx
            .env
            .get("DM_LANG")
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| "en-US".into());
        let Some(data) = launch_param_bytes(spec, &lang) else {
            ctx.log(&format!(
                "[RED] boot: the profile's launch_param is not understood: {spec}"
            ));
            return;
        };
        let lp = ctx.docs.root().join(LAUNCH_PARAM_BIN);
        match crate::util::write_atomic(&lp, &data) {
            Ok(()) => {
                ctx.env.set(DM_LAUNCH_PARAM_ENV, &lp.to_string_lossy());
                ctx.log(&format!(
                    "game env: {DM_LAUNCH_PARAM_ENV}={} ({} bytes from the profile: {spec})",
                    lp.display(),
                    data.len()
                ));
            }
            Err(e) => ctx.log(&format!("[RED] boot: cannot write {}: {e}", lp.display())),
        }
    }
}

/// The host's profile override (`hle_profile.c read_env`) for `program_id`.
pub(crate) const PROGRAM_ID_ENV: &str = "DM_PROF_PROGRAM_ID";

/// A table's `program_id` as the host reads a number, when the table's own form is not one: `None` for a rendered profile's (`0x...`) and for what is no id.
pub(crate) fn host_program_id(v: &str) -> Option<String> {
    let v = v.split('#').next().unwrap_or("").trim();
    (v.len() == 16 && v.bytes().all(|b| b.is_ascii_hexdigit())).then(|| format!("0x{v}"))
}

/// The bytes a profile's `launch_param` describes, as `h_oe_PopLaunchParam` (hle_oe.c) makes them: `lang8` the language code in 8 bytes, `f32:` / `u32:` 4 bytes little-endian,
/// `hex:` the bytes themselves. `None` for a field that is none of these.
fn launch_param_bytes(spec: &str, lang: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for t in spec.split_whitespace() {
        if t == "lang8" {
            let mut code = [0u8; 8];
            for (d, s) in code[..7].iter_mut().zip(lang.bytes()) {
                *d = s;
            }
            out.extend_from_slice(&code);
        } else if let Some(v) = t.strip_prefix("f32:") {
            out.extend_from_slice(&v.parse::<f32>().ok()?.to_le_bytes());
        } else if let Some(v) = t.strip_prefix("u32:") {
            let v = u32::try_from(crate::util::parse_int0(v)?).ok()?;
            out.extend_from_slice(&v.to_le_bytes());
        } else {
            let v = t
                .strip_prefix("hex:")
                .filter(|v| v.is_ascii() && v.len().is_multiple_of(2))?;
            for i in (0..v.len()).step_by(2) {
                out.push(u8::from_str_radix(&v[i..i + 2], 16).ok()?);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Program `idx`'s flat folder and its modules: the row's `arg`, else `<extract_out>/flat_multi/p<N>` (the same folder re-rooted, when the row's absolute path went stale after a
/// reinstall moved the app's container). None when neither holds a module.
/// `listed`: the program's profile `modules` row ([`sibling_listed_modules`]); a folder staged before that row was honoured still holds every module.
fn program_boot_dir(
    extract_out: &Path,
    rows: &std::collections::BTreeMap<u16, ProgramRow>,
    idx: u16,
    listed: Option<&[String]>,
) -> Option<(PathBuf, Vec<String>)> {
    let fallback = extract_out
        .join("flat_multi")
        .join(crate::assemble::program_tag(idx));
    rows.get(&idx)
        .and_then(|r| r.arg.clone())
        .into_iter()
        .chain(std::iter::once(fallback))
        .filter(|d| is_dir(d))
        .map(|d| {
            let mods = crate::assemble::keep_listed_modules(
                crate::assemble::flat_modules(&d, &[]),
                listed,
            );
            (d, mods)
        })
        .find(|(_, mods)| !mods.is_empty())
}

/// The `modules` row of the profile a sibling program's row names (`DM_PROFILE`). A reinstall moves the bundle, so a stale path is looked up again by its title folder.
fn sibling_listed_modules(ctx: &Ctx, row: Option<&ProgramRow>) -> Option<Vec<String>> {
    let prof = PathBuf::from(row?.env.get("DM_PROFILE")?);
    if let Some(m) = crate::assemble::profile_listed_modules(&prof) {
        return Some(m);
    }
    let tid = prof.parent()?.file_name()?.to_str()?.to_string();
    crate::profile::table_dir(ctx, &tid)
        .and_then(|d| crate::assemble::profile_listed_modules(&d.join("game.tsv")))
        .or_else(|| {
            crate::assemble::profile_listed_modules(
                &ctx.bundle.join("dm/games").join(&tid).join("game.tsv"),
            )
        })
}

/// Resolve the active program's flat directory and module list when `DM_PROGRAM` selects a
/// sibling program (`> 0`) staged under `flat_multi/p<N>/`. Falls back to `(flat, modules)` with a red line (`set_programs_env` already refuses such a program, so only a
/// `DM_PROGRAM` set by hand gets here).
fn resolve_program_boot(ctx: &Ctx, flat: &Path, modules: &str) -> (PathBuf, String) {
    let idx = ctx
        .env
        .get(DM_PROGRAM_ENV)
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(0);
    if idx == 0 {
        return (flat.to_path_buf(), modules.to_string());
    }
    let extract_out = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let tsv = extract_out.join(crate::assemble::PROGRAMS_TSV);
    let rows = parse_programs_tsv_rows(&tsv);
    let listed = sibling_listed_modules(ctx, rows.get(&idx));
    match program_boot_dir(&extract_out, &rows, idx, listed.as_deref()) {
        Some((dir, mods)) => (dir, mods.join(" ")),
        None => {
            ctx.log(&format!(
                "[RED] boot: program {idx} has no modules (its folder is missing or empty); program 0"
            ));
            // the environment follows the modules: program 0's index, tag and own folders
            ctx.env.set(DM_PROGRAM_ENV, "0");
            ctx.env.set(
                crate::assemble::DM_EMBED_TAG_ENV,
                &crate::assemble::program_tag(0),
            );
            ctx.env.remove(PROGRAM_ID_ENV);
            if let Some(row) = rows.get(&0) {
                for (k, v) in &row.env {
                    if k != DM_PROGRAM_ENV && k != crate::assemble::DM_EMBED_TAG_ENV {
                        ctx.env.set(k, v);
                    }
                }
            }
            (flat.to_path_buf(), modules.to_string())
        }
    }
}

/// The one line a boot on a GPU without BC textures logs.
pub const BC_CPU_LINE: &str =
    "GPU without BC textures: textures decoded on the CPU (slower, more memory)";
/// The host's profile override (`hle_profile.c read_env`: `DM_PROF_<KEY>` on top of `DM_PROFILE`'s file, read at the first `dm_profile()`, after the dlopen): with `tex_bc_cpu` on,
/// `nvn_mtl.m mtl_init_once` sets `g_bc_cpu = !supportsBCTextureCompression && tex_bc_cpu` and decodes BC1-7 on the CPU (`nvn_bcdec.c`) instead of `MDIE("... has no BC texture formats")`.
pub const BC_CPU_ENV: &str = "DM_PROF_TEX_BC_CPU";

/// A GPU without BC textures (`Ctx::gpu_without_bc`, measured by the app through Metal): every game boots with `DM_PROF_TEX_BC_CPU=1`. A GPU with them (or one not measured) gets
/// nothing here: its environment and profile are exactly what they were. Returns whether it set the switch.
pub fn set_bc_cpu(ctx: &Ctx) -> bool {
    if !ctx.gpu_without_bc {
        return false;
    }
    if let Some(v) = ctx.env.get(BC_CPU_ENV).filter(|v| v.trim() != "1") {
        ctx.log(&format!("game env: {BC_CPU_ENV} was '{v}': set to 1, this GPU cannot read BC textures (the host would stop at the first one)"));
    }
    ctx.env.set(BC_CPU_ENV, "1");
    ctx.log(BC_CPU_LINE);
    true
}

/// What a boot returned: `(stage, guest)`, `(3, -1)` for no boot host.
pub fn run_boot(ctx: &mut Ctx, framework: &Path, flat: &Path, modules: &str) -> Option<(i32, i32)> {
    let host = ctx.adapters.boot.clone()?;
    let seconds = ctx.cfg.int_or("boot_seconds", 45);
    let (boot_flat, boot_modules) = resolve_program_boot(ctx, flat, modules);
    let profile = active_profile(ctx);
    let romfs = ctx
        .env
        .get("DM_ROMFS")
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| ctx.cfg.get_or("romfs", "").to_string());
    let mut live = LiveShaders::start(ctx);
    ctx.env.commit(); // the host is C code in this process: it reads the real environment
    crate::diag::event(
        "boot_begin",
        serde_json::json!({"framework": framework.display().to_string(), "modules": &boot_modules, "romfs": romfs, "profile": profile.display().to_string(), "mem": crate::diag::mem_value(&ctx.mem.mem())}),
    );
    let r = host.boot(
        &BootRequest {
            framework,
            patched: &boot_flat,
            modules: &boot_modules,
            profile: &profile,
            romfs: &romfs,
            seconds,
        },
        &ctx.view(),
    );
    live.stop();
    crate::diag::event(
        "boot_end",
        serde_json::json!({"stage": r.stage, "guest": r.guest, "mem": crate::diag::mem_value(&ctx.mem.mem())}),
    );
    Some((r.stage, r.guest))
}

const BOOT_RETURN_NOTE: &str = "(stage 0 = the guest ran and came back; 3 = dlopen failed, 4 = dm_host_probe_boot not found, guest -1 = it was never called)";
/// The in-process boot of `_chain` words it differently from `boot_only` (the Python has two texts).
const BOOT_RETURN_NOTE_IN_PROCESS: &str = "(stage 0 = the guest ran in this process and came back; 3 = dlopen failed, 4 = dm_host_probe_boot not found, guest -1 = never called)";

/// The framework on disk against `crate::previous_engine`, with the game's pack of this config.
fn previous_engine_of(ctx: &Ctx) -> previous_engine::Verdict {
    let stamp = fs::read_to_string(ctx.docs.framework_stamp()).ok();
    let Some(tid) = ctx.title_id() else {
        return previous_engine::Verdict::Refused(
            "le jeu n'a pas d'identifiant dans profile.tsv".into(),
        );
    };
    previous_engine::verdict(
        stamp.as_deref(),
        &ctx.shader_packs.join(&tid),
        previous_engine::HYPER_ABI_VERSION,
    )
}

/// This boot runs the framework's own engine: its library's chain replaces this app's in the config of THIS run (the file is not written), nothing is built (`shader_build=0`:
/// this app's translator makes another chain, which the old host refuses), and the engine marker says `previous` (the OTA history does not judge the active engine on it).
fn use_previous_engine(ctx: &mut Ctx, chain: &str) {
    if !chain.is_empty() {
        ctx.cfg.set("shader_chain", chain);
    }
    ctx.cfg.set("shader_build", "0");
    // a shader pack waiting in Documents is of another chain (prepared for a rebuild): installed now it would replace the library this engine reads (`shaders::build_shaders_with_mode`)
    ctx.cfg.set(previous_engine::PREVIOUS_ENGINE_CFG, "1");
    crate::sys::boot::set_marker_host(Some(previous_engine::PREVIOUS_ENGINE_MARKER));
}

/// `boot_only`: stage 5 by itself. Returns the chain's result (0 the boot ran and came back, 1 the boot did not run: the dlopen failed or the host has no entry point, 2 no boot host,
/// 3 nothing to boot, 4 the boot was refused: the game has no shader library and this launch could not build it, 131 / 130 a pause / a cancel during that stage 3: not booted). The Python returned 0 for a boot that did not run (review r3 §5.2): a
/// caller that decides on the code took it for a game that ran.
pub fn boot_only(ctx: &mut Ctx) -> i32 {
    crate::sys::boot::set_marker_host(None); // this boot's engine is decided below
    if ctx.adapters.boot.is_none() {
        ctx.log("boot-only: no boot host in this build (the dlopen adapter is not registered)");
        return 2;
    }
    let framework = ctx.cfg.get_or("framework_out", "").to_string();
    let flat = ctx
        .cfg
        .get("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract())
        .join("flat");
    let modules = profile_modules_in(ctx, &flat)
        .unwrap_or_else(|| ctx.cfg.get_or("modules", "main subsdk0 sdk").to_string());
    let profile = ctx.cfg.get_or("profile", "").to_string();
    // Nothing to boot from: the request can never be honoured until a build exists, so it goes (an armed request nobody can honour would make every launch try, and fail, by itself).
    // The next tap runs the whole chain.
    if framework.is_empty() || !is_file(Path::new(&framework)) {
        ctx.log(&format!("boot-only: no built framework at '{framework}' -- run a build first (this launch has nothing to boot)"));
        boot_only_consume(
            ctx,
            "there is no framework to boot, so a build has to come first",
        );
        return 3;
    }
    if !is_dir(&flat) {
        ctx.log(&format!("boot-only: no {} -- the framework was built from a rewrite that is no longer there; run a build", flat.display()));
        boot_only_consume(
            ctx,
            "the rewrite the framework was built from is gone, so a build has to come first",
        );
        return 3;
    }
    // A framework whose stamp names another app/host interface is never booted, whatever the config says of the app: a config left by an earlier build (an app updated since,
    // whose launch did not rewrite it) still names that build's app, so the identity check below would take the framework for this app's own (review of 16f4fa1, bug 1b).
    let stamped_abi = read_framework_stamp(ctx)
        .get("hyper_abi")
        .map(|v| v.trim().parse::<u32>().unwrap_or(u32::MAX));
    if let Some(why) = stamped_abi
        .and_then(|abi| previous_engine::abi_refusal(abi, previous_engine::HYPER_ABI_VERSION))
    {
        ctx.log(&format!(
            "boot-only: the framework on disk cannot be booted with its own engine ({why}), so it is not booted; run a build"
        ));
        boot_only_consume(
            ctx,
            "the framework was built for another app/host interface, so a build has to come first",
        );
        return 3;
    }
    // Only a framework THIS app may boot is booted without a rebuild: its stamp's framework id is this app's (`framework_id`), or, for a stamp from before framework ids, its
    // build id is (`state::framework_matches`). A config with neither (a harness that predates them) skips the check; the app always writes both.
    let want = ctx.cfg.get_or("app_build", "").to_string();
    let want_fw = ctx.cfg.get_or("framework_id", "").to_string();
    if !want.is_empty() || !want_fw.is_empty() {
        let stamp = read_framework_stamp(ctx);
        let have = stamp.get_or("app_build", "").to_string();
        let have_fw = stamp.get_or("framework_id", "").to_string();
        if !framework_matches(&have, &have_fw, &want, &want_fw) {
            let id = |b: &str, f: &str| match (b.is_empty(), f.is_empty()) {
                (true, true) => "an unstamped build".to_string(),
                (false, true) => b.to_string(),
                (true, false) => format!("framework id {f}"),
                (false, false) => format!("{b} (framework id {f})"),
            };
            // « Lancer avec le moteur d'origine » (crate::previous_engine): the framework holds the host it was built with, and its rewrite and library are that host's
            match previous_engine_of(ctx) {
                previous_engine::Verdict::Bootable { chain } => {
                    ctx.log(&format!(
                        "boot-only: the framework on disk was built by '{}', this app is '{}' -- booted with ITS OWN engine (the host inside the framework{}); rebuild it to move it to this app's engine",
                        id(&have, &have_fw),
                        id(&want, &want_fw),
                        if chain.is_empty() { String::new() } else { format!(", its library of chain {chain}") }
                    ));
                    use_previous_engine(ctx, &chain);
                }
                previous_engine::Verdict::Refused(why) => {
                    ctx.log(&format!(
                        "boot-only: the framework on disk was built by '{}', this app is '{}' -- it cannot be booted with its own engine ({why}), so it is not booted; run a build",
                        id(&have, &have_fw),
                        id(&want, &want_fw)
                    ));
                    boot_only_consume(
                        ctx,
                        "the framework was not built by this version of the app, so a build has to come first",
                    );
                    return 3;
                }
            }
        }
    }
    // Signed ad hoc for export only (no .p12 at the build): iOS refuses to map such a framework from Documents on a device, so it is never dlopen'd here. Export it, or sign it again.
    if framework_is_export_only(ctx) {
        ctx.log("boot-only: [RED] the framework was signed ad hoc for export only (no .p12 when it was built): it is not booted here -- Export it as its own app (the installer re-signs it), or import your .p12 and sign it again to play inside iBuilder");
        boot_only_consume(
            ctx,
            "the framework is signed for export only, so it cannot be booted here",
        );
        return 3;
    }
    // C-8.1.1: Signed ad hoc under transient JIT (CS_DEBUGGED): re-check JIT at boot so launching later without JIT gives a clear message instead of failing dlopen.
    if let Some(msg) = crate::sys::boot::jit_boot_refusal(
        framework_requires_jit(ctx),
        crate::sys::boot::process_has_jit(),
    ) {
        ctx.log(&format!("boot-only: [RED] {msg}"));
        boot_only_consume(
            ctx,
            "the framework was signed ad hoc under JIT and JIT is not active",
        );
        return 3;
    }
    ctx.log(&format!(
        "stage 5 boot-only: a process that ran no stage of the chain boots {framework}"
    ));
    ctx.log(&format!(
        "  modules='{modules}' profile={profile} romfs={}",
        ctx.cfg.get_or("romfs", "")
    ));
    release_memory("before-boot", &*ctx.log, &*ctx.mem);
    // A framework built before stage 3 could translate (or a stage 3 that did not finish) leaves a game with no library: build it here, in this launch that rewrote nothing, rather than boot
    // a game that draws nothing. A library that cannot be built refuses the boot (review r4 §4.1: its result was not looked at, and the guest started with no library).
    // Fast-boot partial packs (or packs built under earlier split/DLC/AIR settings) are playable as-is and must not be rebuilt here because ExeFS is removed after build.
    let built = ensure_shaders_for_boot(ctx);
    // A pause or cancel asked for during that stage 3 ends it early with no library (`Ok(None)`, or an error the stop caused): the game is not booted either (review r4 follow-up H1: it
    // was, with no library, rc 0, the request consumed). Looked at before the error, as `chain::timed_stage` does.
    if ctx.cancelled() {
        let kind = ctx.stop_kind();
        ctx.log(&format!(
            "[stop] stage 5 boot-only: a {} was asked for during stage 3 (the shader library{}): the game is not booted",
            crate::stop::name(kind),
            match &built {
                Ok(Some(_)) => " was there",
                Ok(None) => " is not finished",
                Err(_) => " could not be finished",
            }
        ));
        if kind == crate::stop::PAUSE {
            ctx.log("[stop] boot-only: the request stays: a later launch or tap continues the library from where it stopped, then boots");
        } else {
            boot_only_consume(ctx, "the boot was cancelled during stage 3");
        }
        if fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log("the run ended (marker cleared): stopped by the user, this run was not killed");
        }
        mem_line("chain-end", &*ctx.log, &*ctx.mem);
        return if kind == crate::stop::PAUSE {
            crate::chain::RC_PAUSED
        } else {
            crate::chain::RC_CANCELLED
        };
    }
    if let Err(e) = built {
        let why = format!("failed (no library: {e})");
        ctx.log(&format!("stage 5 boot-only REFUSED: [RED] the game has no shader library and this launch could not build it ({why}): it would draw nothing, so it is not booted -- tap Play to try again, rebuild it, or send the log"));
        ctx.status.insert("shaders".into(), why);
        ctx.timing.result = "failed (shaders)".into();
        // not a boot that died: a later launch must not start it by itself again (it would be refused the same way); the framework stays, and a tap tries the library again
        boot_only_consume(
            ctx,
            "the shader library could not be built, so the game was not booted",
        );
        if fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log(
                "the run ended (marker cleared): the boot was refused, this run was not killed",
            );
        }
        mem_line("chain-end", &*ctx.log, &*ctx.mem);
        return crate::chain::RC_NO_SHADER_LIBRARY;
    }
    if let Some(tid) = ctx.title_id()
        && launcher_stale(ctx, &tid)
    {
        write_launcher_settings(ctx, &flat); // none yet, or written by an app with another settings catalogue
    }
    prepare_boot(ctx);
    write_stage(&ctx.docs, 5, 5, BOOT_STAGE_TEXT, Some(&*ctx.log));
    // The request STAYS, as `attempted`, until the boot has come back: a boot that dies in its first second leaves it for the next tap, instead of a launch with nothing to resume.
    boot_only_mark_attempted(ctx);
    let (rc, guest) = run_boot(ctx, Path::new(&framework), &flat, &modules).unwrap_or((3, -1));
    let cancelled = rc == crate::sys::boot::STAGE_CANCELLED; // its request is consumed already
    ctx.log(&format!(
        "stage 5 boot-only returned {rc}, the guest returned {guest} {BOOT_RETURN_NOTE}"
    ));
    if cancelled || note_boot_result(ctx, rc) {
    } else if rc == 0 {
        boot_only_consume(ctx, "the boot came back");
    } else {
        ctx.log(&format!("boot-only: the boot did not run (stage {rc}); the request stays, attempted -- a tap boots again without a rebuild"));
    }
    if fs::remove_file(ctx.docs.running()).is_ok() {
        ctx.log(
            "the boot came back: interrupted-run marker cleared (this run did not end by a kill)",
        );
    }
    mem_line("chain-end", &*ctx.log, &*ctx.mem);
    match rc {
        0 => 0,
        _ if cancelled => crate::chain::RC_CANCELLED,
        _ => crate::chain::RC_FAILED,
    }
}

/// What the chain does at its end with a built and signed framework (`PIPELINE_BOOT=1`): the player starts the game (trap 49): a build ends in the library, with the game ready. The boot also
/// needs a process that built nothing -- right after Grizzy's 13-minute build the guest stalled before its first frame (0 fps, a black screen), while a fresh launch played at 60 fps. Unless
/// `boot_after_build=1` (the harness), stage 5 is not started; if the memory left is below `boot_floor_mib` the boot is handed to the next launch (`gameapp.boot-only`); otherwise it runs here.
pub fn boot_after_build(ctx: &mut Ctx, framework: &Path, flat: &Path) {
    // the framework was just built by this app: its marker names the active host, never a `previous` left by a boot-only of this process (review of 16f4fa1, bug 5)
    crate::sys::boot::set_marker_host(None);
    let avail = ctx.mem.mem().available;
    let floor = crate::util::mib_bytes(ctx.cfg.int_or("boot_floor_mib", 2500));
    let modules = ctx.cfg.get_or("modules", "main subsdk0 sdk").to_string();
    if ctx.cfg.get_or("boot_after_build", "0") != "1" {
        ctx.log("stage 5 not started: the game is built and signed; it starts when you tap Play (boot_after_build=0)");
        release_memory("build-done", &*ctx.log, &*ctx.mem);
        if fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log("the chain finished (marker cleared): the run ends here, and the boot is its own launch");
        }
    } else if avail > 0 && avail < floor {
        let text = format!(
            "boot {} in a fresh process (in-process boot refused: {:.0} MiB available < {} MiB)\n",
            framework.display(),
            avail as f64 / 1048576.0,
            floor / 1048576
        );
        let written = crate::util::write_atomic(&ctx.docs.boot_only(), text.as_bytes());
        ctx.log(&format!("stage 5 boot NOT STARTED IN THIS PROCESS: {:.0} MiB available for the guest, below the {} MiB floor", avail as f64 / 1048576.0, floor / 1048576));
        ctx.log("  the guest commits about 2 GB of its alias region before the first frames (measured: \"alias region mapped up to +1.00 ... +2.01 GB\" around \">>> nnMain\"), so this process cannot host it with what is left");
        ctx.log(&format!("  the framework is built and SIGNED ({}): this run did all the work, and the guest is the one that needs the machine", framework.display()));
        match written {
            Ok(()) => ctx.log("  wrote Documents/gameapp.boot-only: close the app and reopen it -- the next launch boots it in a process that has rewritten nothing (~3.3 GiB free) and starts by itself"),
            Err(e) => ctx.log(&format!("  could not write {}: {e} -- the next launch will NOT boot it by itself; tap Play to boot the framework that is already built", ctx.docs.boot_only().display())),
        }
        release_memory("at-refusal", &*ctx.log, &*ctx.mem);
        if fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log("the chain finished (marker cleared): the run ends here, and the boot is its own launch");
        }
    } else {
        let seconds = ctx.cfg.int_or("boot_seconds", 45);
        ctx.log(&format!(
            "stage 5 boot (in-process): boot({}, {}, '{modules}', {}, {}, {seconds})",
            framework.display(),
            flat.display(),
            ctx.cfg.get_or("profile", ""),
            ctx.cfg.get_or("romfs", "")
        ));
        release_memory("before-boot", &*ctx.log, &*ctx.mem);
        prepare_boot(ctx);
        write_stage(&ctx.docs, 5, 5, BOOT_STAGE_TEXT, Some(&*ctx.log));
        let (rc, guest) = run_boot(ctx, framework, flat, &modules).unwrap_or((3, -1));
        // The boot RETURNING is the only in-process evidence of an end that let the chain finish. A run whose process is killed while the guest runs (jetsam, watchdog) never gets here, so the
        // interrupted-run marker must STILL BE THERE: the next launch has to say "the guest was running when this process ended, and here is how much memory it had", not start the chain over
        // (trap 18).
        ctx.log(&format!(
            "stage 5 boot returned {rc}, the guest returned {guest} {BOOT_RETURN_NOTE_IN_PROCESS}"
        ));
        note_boot_result(ctx, rc);
        if fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log("the boot came back: interrupted-run marker cleared (this run did not end by a kill)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_two_program_manifest(docs: &Path) -> (PathBuf, PathBuf) {
        let extract = docs.join("extract");
        let p0_flat = extract.join("flat_multi/p0");
        let p1_flat = extract.join("flat_multi/p1");
        fs::create_dir_all(&p0_flat).unwrap();
        fs::create_dir_all(&p1_flat).unwrap();
        fs::write(p0_flat.join("main.patched.bin"), b"p0").unwrap();
        fs::write(p1_flat.join("main.patched.bin"), b"p1").unwrap();
        fs::write(p1_flat.join("sdk.patched.bin"), b"sdk").unwrap();
        let tsv = extract.join(crate::assemble::PROGRAMS_TSV);
        let content = format!(
            "# programs\n0\texe=/host\targ={}\tcwd={}\tDM_EMBED_TAG=p0\tDM_ROMFS=/r0\tDM_PROFILE=/g0\n1\texe=/host\targ={}\tcwd={}\tDM_EMBED_TAG=p1\tDM_PROGRAM=1\tDM_ROMFS=/r1\tDM_PROFILE=/g1\tDM_JIT_SERVE=/jit1\n",
            p0_flat.display(),
            p0_flat.display(),
            p1_flat.display(),
            p1_flat.display(),
        );
        fs::write(&tsv, content).unwrap();
        (p0_flat, p1_flat)
    }

    #[test]
    fn stale_paths_of_every_program_are_rebased_in_the_file() {
        const OLD: &str =
            "/var/mobile/Containers/Data/Application/11111111-1111-1111-1111-111111111111";
        const NOW: &str =
            "/private/var/mobile/Containers/Data/Application/22222222-2222-2222-2222-222222222222";
        let text = format!(
            "# programs\n0\targ={OLD}/Documents/extract/flat\tDM_EMBED_TAG=p0\n1\tDM_ROMFS={OLD}/Documents/extract/program/1/RomFS.img\tDM_PROGRAM=1\n"
        );
        let want = text.replace(OLD, NOW);
        assert_eq!(
            rebase_programs_text(&text, Some(NOW), None).as_deref(),
            Some(want.as_str())
        );
        assert_eq!(rebase_programs_text(&want, Some(NOW), None), None);
        assert_eq!(rebase_programs_text(&text, None, None), None);
    }

    /// C-3.3 and C-3.5: a program started from the sheet (no parameter) gets the one its profile describes; one the menu handed over is kept.
    #[test]
    fn the_started_programs_profile_gives_its_launch_parameter_and_the_invalidate_wait() {
        assert_eq!(
            launch_param_bytes("lang8 f32:0.5 u32:0x10 hex:2d72", "fr").unwrap(),
            b"fr\0\0\0\0\0\0\x00\x00\x00\x3f\x10\0\0\0-r"
        );
        assert_eq!(launch_param_bytes("lang8 what", "fr"), None);
        let d = crate::testutil::TempDir::new("boot-launch-param");
        let docs = d.path();
        write_two_program_manifest(docs);
        let sib = docs.join("sib.tsv");
        fs::write(
            &sib,
            "title_id\t010049900F546002\nlaunch_param\tlang8 f32:0.5 f32:1\n",
        )
        .unwrap();
        let tsv = docs.join("extract").join(crate::assemble::PROGRAMS_TSV);
        let text = fs::read_to_string(&tsv).unwrap();
        assert!(text.contains("DM_PROFILE=/g1"), "{text}");
        fs::write(
            &tsv,
            text.replace("DM_PROFILE=/g1", &format!("DM_PROFILE={}", sib.display())),
        )
        .unwrap();
        let lp = docs.join(LAUNCH_PARAM_BIN);
        let boot = |payload: &[u8]| {
            let mut raw = 1i32.to_le_bytes().to_vec();
            raw.extend_from_slice(payload);
            fs::write(docs.join(PROGRAM_BIN), &raw).unwrap();
            let ctx = crate::ctx::Ctx::builder(docs).build();
            ctx.env.set("DM_LANG", "en-US");
            set_programs_env(&ctx).unwrap();
            set_active_profile_env(&ctx);
            assert_eq!(
                ctx.env.get(DM_LAUNCH_PARAM_ENV).as_deref(),
                Some(lp.to_string_lossy().as_ref())
            );
            fs::read(&lp).unwrap()
        };
        assert_eq!(boot(b""), b"en-US\0\0\0\x00\x00\x00\x3f\x00\x00\x80\x3f");
        assert_eq!(boot(b"FROMMENU"), b"FROMMENU");
        // program 0, whose profile has neither row: nothing is set
        let own = docs.join("profile.tsv");
        fs::write(
            &own,
            "title_id\t010049900F546000\ninvalidate_wait\t0\nlaunch_param\t\n",
        )
        .unwrap();
        let ctx_of = |p: &Path| {
            let ctx = crate::ctx::Ctx::builder(docs)
                .config(crate::config::Config::parse(&format!(
                    "profile={}\n",
                    p.display()
                )))
                .build();
            set_active_profile_env(&ctx);
            ctx
        };
        let ctx = ctx_of(&own);
        assert!(ctx.env.get(DM_LAUNCH_PARAM_ENV).is_none());
        assert!(ctx.env.get("DM_NVN_INVALIDATE_WAIT").is_none());
        for v in ["1", "on"] {
            fs::write(&own, format!("invalidate_wait\t{v}\n")).unwrap();
            assert_eq!(
                ctx_of(&own).env.get("DM_NVN_INVALIDATE_WAIT").as_deref(),
                Some("1")
            );
        }
        // « 40 » is judged on the program that starts, not on the menu of its collection
        fs::write(
            &own,
            "title_id\t010049900F546000\npresent_interval\t1\nfps_target\t0\n",
        )
        .unwrap();
        fs::write(&sib, "title_id\t010049900F546002\nfps_target\t60\n").unwrap();
        for (started, want) in [(None, "40"), (Some(&sib), "60")] {
            let ctx = ctx_of(&own);
            ctx.env.set("DM_FPS_TARGET", "40");
            if let Some(p) = started {
                ctx.env.set("DM_PROFILE", &p.to_string_lossy());
            }
            apply_fps40_generic(&ctx);
            assert_eq!(ctx.env.get("DM_FPS_TARGET").as_deref(), Some(want));
        }
        // a table's own id is not a number the host reads (0x204 for this one); a rendered profile's is
        for (row, want) in [
            ("010049900F546002", Some("0x010049900F546002")),
            ("0400965017338001 # Jamboree TV", Some("0x0400965017338001")),
            ("0x010049900F546000", None),
            ("", None),
        ] {
            fs::write(&own, format!("program_id\t{row}\n")).unwrap();
            assert_eq!(
                ctx_of(&own).env.get(PROGRAM_ID_ENV).as_deref(),
                want,
                "{row}"
            );
        }
    }

    #[test]
    fn program_bin_switches_program_and_launch_param_once() {
        let docs =
            std::env::temp_dir().join(format!("ibuilder-boot-program-bin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&docs);
        fs::create_dir_all(&docs).unwrap();
        let (_, p1_flat) = write_two_program_manifest(&docs);

        // 1) No program.bin: boots program 0, sets DM_EXEC_OUT, removes stale launch_param.bin
        let lp = docs.join(LAUNCH_PARAM_BIN);
        fs::write(&lp, b"stale").unwrap();
        let ctx0 = crate::ctx::Ctx::builder(&docs).build();
        assert!(set_programs_env(&ctx0).is_some());
        assert_eq!(ctx0.env.get(DM_PROGRAM_ENV).as_deref(), Some("0"));
        assert_eq!(
            ctx0.env.get(crate::assemble::DM_EMBED_TAG_ENV).as_deref(),
            Some("p0")
        );
        assert_eq!(
            ctx0.env.get(DM_EXEC_OUT_ENV).as_deref(),
            Some(docs.join(PROGRAM_BIN).to_string_lossy().as_ref())
        );
        assert!(ctx0.env.get(DM_LAUNCH_PARAM_ENV).is_none());
        assert!(!lp.exists());

        // 2) program.bin selecting program 1 with 8-byte payload: consumed once, selects p1 env & flat
        let mut raw = 1i32.to_le_bytes().to_vec();
        raw.extend_from_slice(b"SM64DATA");
        let rec = docs.join(PROGRAM_BIN);
        fs::write(&rec, &raw).unwrap();
        let ctx1 = crate::ctx::Ctx::builder(&docs).build();
        assert!(set_programs_env(&ctx1).is_some());
        assert!(!rec.exists(), "program.bin must be consumed once");
        assert_eq!(ctx1.env.get(DM_PROGRAM_ENV).as_deref(), Some("1"));
        assert_eq!(
            ctx1.env.get(crate::assemble::DM_EMBED_TAG_ENV).as_deref(),
            Some("p1")
        );
        assert_eq!(ctx1.env.get("DM_ROMFS").as_deref(), Some("/r1"));
        assert_eq!(ctx1.env.get("DM_PROFILE").as_deref(), Some("/g1"));
        assert!(
            ctx1.env.get(crate::jit::SERVE_ENV).is_none(),
            "no image at /jit1 nor beside the program: the host would stop on it"
        );
        assert_eq!(
            ctx1.env.get(DM_LAUNCH_PARAM_ENV).as_deref(),
            Some(lp.to_string_lossy().as_ref())
        );
        assert_eq!(fs::read(&lp).unwrap(), b"SM64DATA");
        let (resolved_flat, resolved_mods) =
            resolve_program_boot(&ctx1, &docs.join("extract/flat"), "main");
        assert_eq!(resolved_flat, p1_flat);
        assert_eq!(resolved_mods, "main sdk");

        // 3) Invalid program index (99): consumed and falls back to program 0 without payload
        let mut bad = 99i32.to_le_bytes().to_vec();
        bad.extend_from_slice(b"BAD");
        fs::write(&rec, &bad).unwrap();
        let ctx2 = crate::ctx::Ctx::builder(&docs).build();
        assert!(set_programs_env(&ctx2).is_some());
        assert!(!rec.exists());
        assert_eq!(ctx2.env.get(DM_PROGRAM_ENV).as_deref(), Some("0"));
        assert_eq!(
            ctx2.env.get(crate::assemble::DM_EMBED_TAG_ENV).as_deref(),
            Some("p0")
        );
        assert!(ctx2.env.get(DM_LAUNCH_PARAM_ENV).is_none());

        let _ = fs::remove_dir_all(&docs);
    }

    fn ctx_for_title(docs: &Path, tid: &str) -> Ctx {
        let prof_dir = docs.join("profiles").join(tid);
        fs::create_dir_all(&prof_dir).unwrap();
        let prof = prof_dir.join("game.tsv");
        fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
        crate::ctx::Ctx::builder(docs)
            .config(crate::config::Config::parse(&format!(
                "profile={}\n",
                prof.display()
            )))
            .build()
    }

    #[test]
    fn program_bin_of_another_game_is_ignored_and_owner_follows_the_boot() {
        let d = crate::testutil::TempDir::new("boot-program-owner");
        let docs = d.path();
        write_two_program_manifest(docs);
        let rec = docs.join(PROGRAM_BIN);
        let owner = docs.join(PROGRAM_OWNER);
        let (a, b) = ("0100000000010000", "0100000000020000");

        // game A boots: owner = A
        let ctx_a = ctx_for_title(docs, a);
        assert!(set_programs_env(&ctx_a).is_some());
        assert_eq!(fs::read_to_string(&owner).unwrap(), a);
        // A asks for program 1, then game B boots: A's request is dropped
        fs::write(&rec, 1i32.to_le_bytes()).unwrap();
        let ctx_b = ctx_for_title(docs, b);
        assert!(set_programs_env(&ctx_b).is_some());
        assert!(!rec.exists());
        assert_eq!(ctx_b.env.get(DM_PROGRAM_ENV).as_deref(), Some("0"));
        assert_eq!(fs::read_to_string(&owner).unwrap(), b);
        // B asks for program 1 and boots again: taken
        fs::write(&rec, 1i32.to_le_bytes()).unwrap();
        let ctx_b2 = ctx_for_title(docs, b);
        set_programs_env(&ctx_b2);
        assert_eq!(ctx_b2.env.get(DM_PROGRAM_ENV).as_deref(), Some("1"));
        // a manual pick (the app removes the owner): taken by whichever game boots
        fs::remove_file(&owner).unwrap();
        fs::write(&rec, 1i32.to_le_bytes()).unwrap();
        let ctx_a2 = ctx_for_title(docs, a);
        set_programs_env(&ctx_a2);
        assert_eq!(ctx_a2.env.get(DM_PROGRAM_ENV).as_deref(), Some("1"));
    }

    #[test]
    fn a_program_without_modules_boots_program_0_and_stale_paths_are_rerooted() {
        let d = crate::testutil::TempDir::new("boot-program-missing");
        let docs = d.path();
        let (_, p1_flat) = write_two_program_manifest(docs);
        let tsv = docs.join("extract").join(crate::assemble::PROGRAMS_TSV);
        // a reinstall moved the container: the rows' absolute paths are stale, flat_multi/p1 is still there
        let text = fs::read_to_string(&tsv)
            .unwrap()
            .replace(&docs.display().to_string(), "/old/container");
        fs::write(&tsv, text).unwrap();
        let rec = docs.join(PROGRAM_BIN);
        fs::write(&rec, 1i32.to_le_bytes()).unwrap();
        let ctx = crate::ctx::Ctx::builder(docs).build();
        set_programs_env(&ctx);
        assert_eq!(ctx.env.get(DM_PROGRAM_ENV).as_deref(), Some("1"));
        let (flat, mods) = resolve_program_boot(&ctx, &docs.join("extract/flat"), "main");
        assert_eq!(flat, p1_flat);
        assert_eq!(mods, "main sdk");

        // program 1's folder is gone: the request is refused, program 0 boots
        fs::remove_dir_all(&p1_flat).unwrap();
        fs::write(&rec, 1i32.to_le_bytes()).unwrap();
        let ctx = crate::ctx::Ctx::builder(docs).build();
        set_programs_env(&ctx);
        assert_eq!(ctx.env.get(DM_PROGRAM_ENV).as_deref(), Some("0"));
        assert!(!rec.exists());

        // DM_PROGRAM set by hand to the missing program: the env goes back to program 0's
        ctx.env.set(DM_PROGRAM_ENV, "1");
        ctx.env.set(crate::assemble::DM_EMBED_TAG_ENV, "p1");
        ctx.env.set("DM_ROMFS", "/r1");
        let (flat, mods) = resolve_program_boot(&ctx, &docs.join("extract/flat"), "main");
        assert_eq!(flat, docs.join("extract/flat"));
        assert_eq!(mods, "main");
        assert_eq!(ctx.env.get(DM_PROGRAM_ENV).as_deref(), Some("0"));
        assert_eq!(
            ctx.env.get(crate::assemble::DM_EMBED_TAG_ENV).as_deref(),
            Some("p0")
        );
        assert_eq!(ctx.env.get("DM_ROMFS").as_deref(), Some("/r0"));
    }

    #[test]
    fn sibling_env_paths_are_rerooted_after_container_move() {
        let d = crate::testutil::TempDir::new("boot-program-reroot-env");
        let docs = d.path();
        let (_, _) = write_two_program_manifest(docs);
        let sib_romfs = docs.join("extract/program/1/RomFS.img");
        fs::create_dir_all(sib_romfs.parent().unwrap()).unwrap();
        fs::write(&sib_romfs, b"ROMFS").unwrap();
        let sib_jit = docs.join("extract/flat_multi/p1/jit");
        fs::create_dir_all(&sib_jit).unwrap();
        fs::write(sib_jit.join("jit.tsv"), "layout\t0x1\t0x1\t0x1\n").unwrap();
        let bundle = docs.join("new-bundle");
        let sib_prof = bundle.join("dm/games/010049900F546001/game.tsv");
        fs::create_dir_all(sib_prof.parent().unwrap()).unwrap();
        fs::write(&sib_prof, "title_id\t010049900F546001\n").unwrap();

        let tsv = docs.join("extract").join(crate::assemble::PROGRAMS_TSV);
        let text = fs::read_to_string(&tsv)
            .unwrap()
            .replace("DM_ROMFS=/r1", "DM_ROMFS=/old/container/extract/program/1/RomFS.img")
            .replace(
                "DM_PROFILE=/g1",
                "DM_PROFILE=/old/bundle/dm/games/010049900F546001/game.tsv\tDM_JIT_SERVE=/old/container/extract/flat_multi/p1/jit\tDM_VK_CAPTURE=/old/container/games/010049900F546001/vk_capture\tDM_MSL_DIR=/old/container/shaders/010049900F546000/b-cc",
            );
        fs::write(&tsv, text).unwrap();
        fs::write(docs.join(PROGRAM_BIN), 1i32.to_le_bytes()).unwrap();

        let ctx = crate::ctx::Ctx::builder(docs).bundle(&bundle).build();
        ctx.env.set("DM_MSL_DIR", "/live/shaders/b-cc");
        set_programs_env(&ctx);
        assert_eq!(ctx.env.get(DM_PROGRAM_ENV).as_deref(), Some("1"));
        assert_eq!(
            ctx.env.get("DM_ROMFS").as_deref(),
            Some(sib_romfs.to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.env.get("DM_PROFILE").as_deref(),
            Some(sib_prof.to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.env.get(crate::jit::SERVE_ENV).as_deref(),
            Some(sib_jit.to_string_lossy().as_ref())
        );
        let expected_vk = docs.join("games/010049900F546001/vk_capture");
        assert_eq!(
            ctx.env.get("DM_VK_CAPTURE").as_deref(),
            Some(expected_vk.to_string_lossy().as_ref())
        );
        assert!(expected_vk.is_dir());
        assert_eq!(
            ctx.env.get("DM_MSL_DIR").as_deref(),
            Some("/live/shaders/b-cc")
        );
        // the last staging removed the image and failed: the game starts without it
        fs::remove_file(sib_jit.join("jit.tsv")).unwrap();
        fs::write(docs.join(PROGRAM_BIN), 1i32.to_le_bytes()).unwrap();
        let ctx = crate::ctx::Ctx::builder(docs).bundle(&bundle).build();
        set_programs_env(&ctx);
        assert_eq!(ctx.env.get(DM_PROGRAM_ENV).as_deref(), Some("1"));
        assert!(ctx.env.get(crate::jit::SERVE_ENV).is_none());
    }

    #[test]
    fn a_sibling_program_loads_only_its_profiles_modules() {
        let d = crate::testutil::TempDir::new("boot-program-listed");
        let docs = d.path();
        let (_, p1_flat) = write_two_program_manifest(docs);
        // Super Mario 64 staged with every ExeFS module: subsdk0 is Nintendo's Vulkan driver
        for m in ["subsdk0", "subsdk1", "subsdk2"] {
            fs::write(p1_flat.join(format!("{m}.patched.bin")), m).unwrap();
        }
        let prof_dir = docs.join("bundle-moved/dm/games/010049900F546001");
        fs::create_dir_all(&prof_dir).unwrap();
        let prof = prof_dir.join("game.tsv");
        fs::write(&prof, "title_id\t010049900F546001\nmodules\tmain sdk\n").unwrap();
        let tsv = docs.join("extract").join(crate::assemble::PROGRAMS_TSV);
        let text = fs::read_to_string(&tsv)
            .unwrap()
            .replace("DM_PROFILE=/g1", &format!("DM_PROFILE={}", prof.display()));
        fs::write(&tsv, text).unwrap();
        fs::write(docs.join(PROGRAM_BIN), 1i32.to_le_bytes()).unwrap();
        let ctx = crate::ctx::Ctx::builder(docs).build();
        set_programs_env(&ctx);
        let (flat, mods) = resolve_program_boot(&ctx, &docs.join("extract/flat"), "main");
        assert_eq!(flat, p1_flat);
        assert_eq!(mods, "main sdk");

        // a profile without a modules row: every module, as before
        fs::write(&prof, "title_id\t010049900F546001\n").unwrap();
        let (_, mods) = resolve_program_boot(&ctx, &docs.join("extract/flat"), "main");
        assert_eq!(mods, "main sdk subsdk0 subsdk1 subsdk2");

        assert_eq!(
            crate::assemble::keep_listed_modules(
                vec!["main".into(), "sdk".into()],
                Some(&["rtld".to_string(), "sdk".to_string()])
            ),
            vec!["main".to_string(), "sdk".to_string()],
            "a row without main keeps what is there"
        );
    }
}
