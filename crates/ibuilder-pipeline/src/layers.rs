//! Stage 3 for games that ship no NVN shader binary and draw through the host's GL or Vulkan layer: when the NVN split finds no shader,
//! [`ShaderBackend::build_layer`] (ibuilder-glvk) translates the game's GLSL / SPIR-V, and the pack holds `vk/` or `gl/` in place of `b-<chain>.img`.
//! `pack.txt` says `layer <api> <layer version>`; the host finds the folder through `DM_MSL_DIR`.
//!
//! A collection has one pack and one `DM_MSL_DIR` for all its programs, but the engine makes a library per program from its own files: they are made one by one
//! and joined in the pack ([`add_programs`]), beside the NVN library when there is one.

use crate::adapters::{LayerRequest, ShaderBackend, ShaderTools};
use crate::ctx::Ctx;
use crate::shaders::install_pack;
use crate::util::{is_file, read_text, rmtree, utc_now_iso};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The layer folders and their tables, as the host opens them (`<DM_MSL_DIR>/vk/vk_shaders.tsv`, `<DM_MSL_DIR>/gl/gl_shaders.tsv`)
pub const LAYER_TABLES: [(&str, &str); 2] =
    [("vk", "vk/vk_shaders.tsv"), ("gl", "gl/gl_shaders.tsv")];

/// The layer whose table the pack holds. A pack with an NVN shader map is the NVN library's, whatever else it holds: the `gl/` beside it is an NVN game's
/// captured OpenGL shaders (crate::glcapture), not a layer library.
pub fn layer_of(pack: &Path) -> Option<&'static str> {
    if crate::tsv::map_has_rows(&pack.join("shader_map.tsv")) {
        return None;
    }
    LAYER_TABLES
        .iter()
        .find(|(_, t)| is_file(&pack.join(t)))
        .map(|(a, _)| *a)
}

fn pack_layer_line(pack: &Path) -> Option<String> {
    let t = read_text(&pack.join("pack.txt")).ok()?;
    t.lines()
        .find_map(|l| l.strip_prefix("layer\t").map(|s| s.to_string()))
}

/// A layer pack made by this backend's layer version (the split and DLC checks of the pack are `shaders::split_verdict` / `stale_dlc`, run before)
pub fn current(pack: &Path, version: &str) -> Option<&'static str> {
    let api = layer_of(pack)?;
    (pack_layer_line(pack)? == format!("{api} {version}")).then_some(api)
}

/// The `.none` marker's line that says which layer version tried too (none from a backend without layers, `-`)
pub fn none_line(version: &str) -> String {
    if version == "-" {
        String::new()
    } else {
        format!("layers {version}\n")
    }
}

/// A `.none` marker written before this backend could try the GL / Vulkan layers (or by another layer version): the game is split again
pub fn none_marker_misses_layers(text: &str, version: &str) -> bool {
    version != "-" && !text.contains(&none_line(version))
}

/// The profile says the game draws through the host's Vulkan or GL layer (`graphics vulkan` / `gl`) whatever else it ships: Mewgenics carries NVN shaders its engine never asks for, and
/// the split built a library of those (C-4.5). The layer's folder (`vk`, `gl`); `None` from a backend without layers, which can only do the split.
pub fn named_by_profile(ctx: &Ctx, tid: &str, version: &str) -> Option<&'static str> {
    if version == "-" {
        return None;
    }
    let g = crate::tsv::Game::load(&crate::profile::table_dir(ctx, tid)?).ok()?;
    match g.get_or("graphics", "").as_str() {
        "vulkan" => Some("vk"),
        "gl" => Some("gl"),
        _ => None,
    }
}

/// Whether the pack holds `api`'s layer library (a collection's may hold both)
pub fn holds(pack: &Path, api: &str) -> bool {
    layer_of(pack).is_some()
        && LAYER_TABLES
            .iter()
            .any(|(a, t)| *a == api && is_file(&pack.join(t)))
}

/// A program of a collection, for its layer library
pub struct Program {
    pub title_id: String,
    pub romfs: PathBuf,
    pub main_nso: PathBuf,
    pub dlc: Vec<PathBuf>,
}

/// The programs of a collection beside its launcher, as stage 1 extracted them (`extract/program/<n>/`); empty for a game of one program
pub fn other_programs(ctx: &Ctx) -> Vec<Program> {
    let extract = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    crate::assemble::discover_extracted_siblings(&extract, ctx.title_id().as_deref())
        .into_iter()
        .filter_map(|s| {
            Some(Program {
                title_id: s.title_id,
                romfs: s.romfs?,
                main_nso: s.exe_dir.join("main"),
                dlc: Vec::new(),
            })
        })
        .collect()
}

/// What [`add_programs`] put in the pack
#[derive(Debug, Default)]
pub struct Added {
    /// a layer library was added
    pub layers: bool,
    pub shaders: usize,
    pub air: usize,
    /// a program's library could not be made
    pub failed: bool,
}

/// The layer libraries of `programs`, each made from its own files (and the captures of its own game folder), joined in the pack folder `into`. A program that draws with
/// NVN adds nothing. One whose library cannot be made costs its own, never the build: its host translates what it draws while it runs. `Err`: the build was cancelled.
#[allow(clippy::too_many_arguments)]
pub fn add_programs(
    ctx: &Ctx,
    backend: &Arc<dyn ShaderBackend>,
    tools: &ShaderTools,
    programs: &[Program],
    work: &Path,
    jobs: usize,
    into: &Path,
) -> Result<Added, String> {
    let mut added = Added::default();
    let version = backend.layer_version();
    if version == "-" {
        return Ok(added);
    }
    for p in programs {
        // the backend stops for a cancel only inside a library; asked between two, none more is started
        if ctx.stop_kind() == crate::stop::CANCEL {
            return Err("cancelled".into());
        }
        let tid = &p.title_id;
        let dir = work.join(tid);
        rmtree(&dir);
        let out = dir.join("out");
        if let Err(e) = fs::create_dir_all(&out) {
            ctx.log(&format!("stage 3 shaders: [RED] {}: {e}", out.display()));
            added.failed = true;
            continue;
        }
        let captures = ctx.docs.game_dir(tid).join("vk_capture");
        drop_capture_leftovers(ctx, &captures);
        let req = LayerRequest {
            named: named_by_profile(ctx, tid, &version),
            romfs: &p.romfs,
            main_nso: &p.main_nso,
            dlc: &p.dlc,
            vk_capture: captures.is_dir().then_some(captures.as_path()),
            out_dir: &out,
            work: &dir.join("work"),
            jobs,
            tools,
            air: crate::shaderpack::air_emit_wanted(ctx),
        };
        match backend.build_layer(&req, &*ctx.log) {
            Ok(None) => {}
            Ok(Some(r)) => {
                for l in &r.lines {
                    ctx.log(&format!("stage 3 shaders: program {tid}: {l}"));
                }
                if r.api == "vk" && r.shaders == 0 {
                    // shaders made while it runs: the boot of this program captures them when this folder is there (`assemble` puts `DM_VK_CAPTURE` in its row)
                    let _ = fs::create_dir_all(&captures);
                }
                match join(&out, into) {
                    Ok(()) => {
                        added.layers = true;
                        added.shaders += r.shaders;
                        added.air += r.air;
                    }
                    Err(e) => {
                        ctx.log(&format!(
                            "stage 3 shaders: [RED] program {tid}: its {} library could not be added: {e}",
                            r.api
                        ));
                        added.failed = true;
                    }
                }
            }
            Err(e) if ctx.stop_kind() == crate::stop::CANCEL => {
                rmtree(&dir);
                return Err(e.to_string());
            }
            Err(e) => {
                ctx.log(&format!(
                    "stage 3 shaders: [RED] program {tid}: its GL / Vulkan library could not be made: {e}"
                ));
                added.failed = true;
            }
        }
        rmtree(&dir);
    }
    Ok(added)
}

/// Moves the layer libraries of the pack folder `from` into `into`. Where `into` has one of the same API, the Metal functions and the table rows it lacks are added: a key
/// names its shader, so a row both have is the same shader (but for a Vulkan vertex stage that only one of two programs runs before a tessellation stage: its `vert:`
/// row, which says so, is the one kept). The hosts sort the rows themselves.
pub fn join(from: &Path, into: &Path) -> std::io::Result<()> {
    for (api, table) in LAYER_TABLES {
        let (new, table_new) = (from.join(api), from.join(table));
        if !is_file(&table_new) {
            continue;
        }
        let (dst, table_dst) = (into.join(api), into.join(table));
        if !is_file(&table_dst) {
            rmtree(&dst);
            fs::create_dir_all(into)?;
            fs::rename(&new, &dst)?;
            continue;
        }
        for sub in ["msl", "air"] {
            let Ok(rd) = fs::read_dir(new.join(sub)) else {
                continue;
            };
            fs::create_dir_all(dst.join(sub))?;
            for e in rd {
                let e = e?;
                let to = dst.join(sub).join(e.file_name());
                if !is_file(&to) {
                    fs::rename(e.path(), to)?;
                }
            }
        }
        // a GL row is one stage of a source; a Vulkan row one module, or one stage and entry point of a module with several (the fifth column)
        let key = |row: &str| {
            let mut c = row.split('\t');
            let shader = c.next().unwrap_or("").to_string();
            let stage = c.next().unwrap_or("").split(':').next().unwrap_or("");
            let entry = c.nth(2).filter(|_| api == "vk").unwrap_or("");
            let stage = if api == "vk" && entry.is_empty() {
                ""
            } else {
                stage
            };
            (shader, stage.to_string(), entry.to_string())
        };
        let mut rows: Vec<String> = read_text(&table_dst)?.lines().map(String::from).collect();
        let mut have: std::collections::HashMap<_, usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.starts_with('#'))
            .map(|(i, l)| (key(l), i))
            .collect();
        for row in read_text(&table_new)?.lines() {
            if row.starts_with('#') {
                continue;
            }
            match have.get(&key(row)) {
                None => {
                    have.insert(key(row), rows.len());
                    rows.push(row.to_string());
                }
                Some(&i) => {
                    let stage = |r: &str| r.split('\t').nth(1).unwrap_or("").to_string();
                    if stage(&rows[i]) == "vert" && stage(row).starts_with("vert:") {
                        rows[i] = row.to_string();
                    }
                }
            }
        }
        fs::write(&table_dst, rows.join("\n") + "\n")?;
    }
    Ok(())
}

/// The NVN split found nothing, or the profile names a layer ([`named_by_profile`]): try the layers.
/// - `Ok(Some(pack))`: the pack now holds a layer library.
/// - `Ok(None)`: not a GL / Vulkan game (caller may write `.none`).
/// - `Err(why)`: transient/backend/filesystem failure (logged; caller must NOT write `.none`).
#[allow(clippy::too_many_arguments)]
pub fn try_layers(
    ctx: &Ctx,
    backend: &Arc<dyn ShaderBackend>,
    tools: &ShaderTools,
    tid: &str,
    chain: &str,
    romfs: &Path,
    main_nso: &Path,
    dlc: &[PathBuf],
    dlc_sig: &str,
    split_ver: &str,
    record: &[(String, String)],
    work: &Path,
    jobs: usize,
    pack: &Path,
    programs_failed: &mut bool,
) -> Result<Option<PathBuf>, String> {
    let version = backend.layer_version();
    if version == "-" {
        return Ok(None);
    }
    let mut tmp = pack.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    rmtree(&tmp);
    if let Err(e) = fs::create_dir_all(&tmp) {
        let msg = format!("{}: {e}", tmp.display());
        ctx.log(&format!("stage 3 shaders: [RED] {msg}"));
        return Err(msg);
    }
    let lwork = work.join("layer");
    let vk_cap_dir = ctx.docs.game_dir(tid).join("vk_capture");
    let vk_capture = vk_cap_dir.is_dir().then_some(vk_cap_dir.as_path());
    drop_capture_leftovers(ctx, &vk_cap_dir);
    let req = LayerRequest {
        named: named_by_profile(ctx, tid, &version),
        romfs,
        main_nso,
        dlc,
        vk_capture,
        out_dir: &tmp,
        work: &lwork,
        jobs,
        tools,
        air: crate::shaderpack::air_emit_wanted(ctx),
    };
    let r = backend.build_layer(&req, &*ctx.log);
    rmtree(&lwork);
    let r = match r {
        Ok(r) => r,
        // a cancel is not a failure of the library: the caller ends the build as cancelled. A pause does not stop the backend, so an error under one is real, and said
        Err(e) if ctx.stop_kind() == crate::stop::CANCEL => {
            rmtree(&tmp);
            return Err(e.to_string());
        }
        Err(e) => {
            let msg = format!("the GL / Vulkan layer library could not be made: {e}");
            ctx.log(&format!("stage 3 shaders: [RED] {msg}"));
            rmtree(&tmp);
            return Err(msg);
        }
    };
    if let Some(r) = &r {
        for l in &r.lines {
            ctx.log(&format!("stage 3 shaders: {l}"));
        }
        if r.api == "vk" && r.shaders == 0 {
            // a game that makes its shaders while it runs (Super Mario Galaxy): the boot captures them when this folder is there (`profile::set_game_env`), whatever the profile
            // carries, and what it holds then makes this library stale (`shaders::captures_stale`)
            let _ = fs::create_dir_all(&vk_cap_dir);
        }
    }
    // a collection: what the launcher draws with says nothing of its programs
    let others = other_programs(ctx);
    let added = add_programs(ctx, backend, tools, &others, &lwork, jobs, &tmp);
    rmtree(&lwork);
    let added = match added {
        Ok(a) => a,
        Err(e) => {
            rmtree(&tmp);
            return Err(e);
        }
    };
    *programs_failed = added.failed;
    let api = match (&r, layer_of(&tmp)) {
        (Some(r), _) if !added.layers => r.api.clone(),
        (_, Some(api)) => api.to_string(), // as `current` reads it
        (_, None) => {
            rmtree(&tmp);
            return Ok(None);
        }
    };
    let shaders = r.as_ref().map_or(0, |r| r.shaders) + added.shaders;
    let air = r.as_ref().map_or(0, |r| r.air) + added.air;
    let romfs_fp = crate::shaders::file_fingerprint(romfs);
    let main_fp = crate::shaders::file_fingerprint(main_nso);
    let mut info = format!(
        "game\t{tid}\nchain\t{chain}\nmade\ton this device, {}\nshaders\t{shaders}\nsplit\t{split_ver}\ndlc\t{dlc_sig}\nlayer\t{api} {version}\n",
        utc_now_iso(),
    );
    if romfs_fp != "-" {
        info.push_str(&format!("romfs_fp\t{romfs_fp}\n"));
    }
    if main_fp != "-" {
        info.push_str(&format!("main_fp\t{main_fp}\n"));
    }
    // a collection's other programs beside the RomFS: without the row `shaders::siblings_stale` read them as new and the pack was made again at every build (C-5.10)
    let siblings_fp = crate::shaders::siblings_fingerprint(romfs);
    if siblings_fp != "-" {
        info.push_str(&format!("siblings_fp\t{siblings_fp}\n"));
    }
    let captures_fp = crate::shaders::captures_fingerprint(ctx);
    if captures_fp != "-" {
        info.push_str(&format!("captures_fp\t{captures_fp}\n"));
    }
    // built with AIR wanted: recorded as the NVN packs record it, or `shaders::stale_air_emit` sets the pack aside at every run ("built without AIR")
    if req.air {
        info.push_str("air_emit\t1\n");
        if let Some(fp) = backend.air_compiler_fp() {
            info.push_str(&format!("air_emit_fp\t{fp}\n"));
        }
        info.push_str(&format!("air_emitted\t{air}\n"));
    }
    // the split's record (which readers the game needed), as a library keeps it: the targeted re-split (`shaders::split_verdict`) reads it
    for (k, v) in record {
        info.push_str(&format!("{k}\t{v}\n"));
    }
    let done = fs::write(tmp.join("pack.txt"), info).and_then(|_| install_pack(&tmp, pack));
    if let Err(e) = done {
        rmtree(&tmp);
        let msg = format!("the layer pack could not be installed: {e}");
        ctx.log(&format!("stage 3 shaders: [RED] {msg}"));
        return Err(msg);
    }
    ctx.log(&format!(
        "stage 3 shaders: Documents/shaders/{tid} holds the game's {api} layer library ({shaders} shaders, Metal source{}): the host's {} layer reads it",
        if air > 0 {
            format!(", {air} as AIR")
        } else {
            String::new()
        },
        if api == "vk" { "Vulkan" } else { "GL" }
    ));
    Ok(Some(pack.to_path_buf()))
}

/// Removes the captures a kill cut short. The host writes one as `<key>.spv.<pid>.tmp` and then renames it; the layer's builder takes every file that starts as SPIR-V,
/// so a cut one that stayed failed the library at every build after. No game runs while a library is built: none of them is still being written.
fn drop_capture_leftovers(ctx: &Ctx, captures: &Path) {
    let removed = fs::read_dir(captures)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
        .filter(|e| fs::remove_file(e.path()).is_ok())
        .count();
    if removed > 0 {
        ctx.log(&format!(
            "stage 3 shaders: {removed} half-written shader capture(s) removed from {}",
            captures.display()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_none_marker_from_before_the_layers_is_tried_again() {
        assert!(none_marker_misses_layers(
            "the split found 0 shaders\n",
            "abc"
        ));
        assert!(!none_marker_misses_layers("x\nlayers abc\n", "abc"));
        assert!(none_marker_misses_layers("x\nlayers old\n", "abc"));
        assert!(!none_marker_misses_layers("x\n", "-"));
    }

    /// Two programs' libraries in one pack: the first moves in, the second adds the rows and functions it lacks (a GL row is a source's stage, a Vulkan row a module).
    #[test]
    fn the_layer_libraries_of_two_programs_are_joined() {
        let d = crate::testutil::TempDir::new("pipeline-layers-join");
        let pack = d.join("pack");
        let put = |p: &str, api: &str, rows: &str| {
            let at = d.join(p).join(api);
            crate::testutil::write(
                at.join(format!("{api}_shaders.tsv")),
                format!("# head {p}\n{rows}"),
            );
            for row in rows.lines() {
                let key = row.split('\t').next().unwrap();
                crate::testutil::write(at.join(format!("msl/{key}.metal")), p);
            }
        };
        put("one", "gl", "aa\tvert\t1\n");
        put("two", "gl", "aa\tvert\t2\naa\tfrag\t2\nbb\tfrag\t2\n");
        put("three", "vk", "cc\tfrag\t3\n");
        put("four", "vk", "cc\tcomp\t4\ndd\tfrag\t4\n");
        for p in ["one", "two", "three", "four"] {
            join(&d.join(p), &pack).unwrap();
        }
        let text = |p: &str| fs::read_to_string(pack.join(p)).unwrap();
        assert_eq!(
            text("gl/gl_shaders.tsv"),
            "# head one\naa\tvert\t1\naa\tfrag\t2\nbb\tfrag\t2\n"
        );
        assert_eq!(
            text("vk/vk_shaders.tsv"),
            "# head three\ncc\tfrag\t3\ndd\tfrag\t4\n"
        );
        assert_eq!(text("gl/msl/aa.metal"), "one");
        assert_eq!(text("gl/msl/bb.metal"), "two");
        assert_eq!(text("vk/msl/dd.metal"), "four");
        assert!(holds(&pack, "gl") && holds(&pack, "vk"));
    }

    /// A Vulkan module with several entry points has a row for each, and two programs may hold different ones; of a vertex stage only one of them tessellates with,
    /// the row that says so is kept.
    #[test]
    fn a_joined_vulkan_table_keeps_every_entry_point_and_the_tessellating_vertex_row() {
        let d = crate::testutil::TempDir::new("pipeline-layers-join-entries");
        let pack = d.join("pack");
        let put = |p: &str, rows: &str| {
            crate::testutil::write(
                d.join(p).join("vk/vk_shaders.tsv"),
                format!("# head {p}\n{rows}"),
            );
        };
        // key, stage, resources, source, then the entry key and Metal key of a module with several entry points
        // (the vertex and fragment entries of `aa` may both be named main)
        put(
            "one",
            "aa\tvert\t\t/m\te1\taa_0_e1\naa\tfrag\t\t/m\te1\taa_4_e1\nbb\tvert\tu\t/v\n",
        );
        put(
            "two",
            "aa\tfrag\t\t/n\te1\taa_4_e1\naa\tfrag\t\t/n\te2\taa_4_e2\nbb\tvert:16,ab\tu\t/w\n",
        );
        put("three", "bb\tvert\tu\t/x\n");
        for p in ["one", "two", "three"] {
            join(&d.join(p), &pack).unwrap();
        }
        assert_eq!(
            fs::read_to_string(pack.join("vk/vk_shaders.tsv")).unwrap(),
            "# head one\naa\tvert\t\t/m\te1\taa_0_e1\naa\tfrag\t\t/m\te1\taa_4_e1\nbb\tvert:16,ab\tu\t/w\naa\tfrag\t\t/n\te2\taa_4_e2\n"
        );
    }

    #[test]
    fn a_layer_pack_is_current_for_its_version_only() {
        let d = std::env::temp_dir().join(format!("pipeline-layers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("vk")).unwrap();
        assert_eq!(current(&d, "v1"), None);
        fs::write(d.join("vk/vk_shaders.tsv"), "# t\n").unwrap();
        fs::write(d.join("pack.txt"), "game\tx\nlayer\tvk v1\n").unwrap();
        assert_eq!(layer_of(&d), Some("vk"));
        assert_eq!(current(&d, "v1"), Some("vk"));
        assert_eq!(current(&d, "v2"), None);
        let _ = fs::remove_dir_all(&d);
    }
}
