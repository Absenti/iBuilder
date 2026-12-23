//! Stage 3 for games that ship no NVN shader binary and draw through the host's GL or Vulkan layer (`dm/gfx/gl/hle_gl.m`, `dm/gfx/vk/hle_vk.m`): when the NVN split finds
//! no shader, [`ShaderBackend::build_layer`] (ibuilder-glvk) translates the game's GLSL / SPIR-V instead, and the pack holds `vk/` or `gl/` (the table and the MSL of
//! each Metal function) in place of `b-<chain>.img`. `pack.txt` says `layer <api> <layer version>`; the host finds the folder through `DM_MSL_DIR` (set at boot by
//! `shaderpack::set_shader_pack`). The hooks here keep `shaders.rs` to a few calls.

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

/// A layer pack made by this backend's layer version (the split and DLC checks of the pack are `stale_split` / `stale_dlc`, run before)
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
        Ok(Some(r)) => r,
        Ok(None) => {
            rmtree(&tmp);
            return Ok(None);
        }
        Err(e) => {
            let msg = format!("the GL / Vulkan layer library could not be made: {e}");
            ctx.log(&format!("stage 3 shaders: [RED] {msg}"));
            rmtree(&tmp);
            return Err(msg);
        }
    };
    for l in &r.lines {
        ctx.log(&format!("stage 3 shaders: {l}"));
    }
    if r.api == "vk" && r.shaders == 0 {
        // a game that makes its shaders while it runs (Super Mario Galaxy): the boot captures them when this folder is there (`profile::set_game_env`), whatever the profile
        // carries, and what it holds then makes this library stale (`shaders::captures_stale`)
        let _ = fs::create_dir_all(&vk_cap_dir);
    }
    let romfs_fp = crate::shaders::file_fingerprint(romfs);
    let main_fp = crate::shaders::file_fingerprint(main_nso);
    let mut info = format!(
        "game\t{tid}\nchain\t{chain}\nmade\ton this device, {}\nshaders\t{}\nsplit\t{split_ver}\ndlc\t{dlc_sig}\nlayer\t{} {version}\n",
        utc_now_iso(),
        r.shaders,
        r.api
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
        info.push_str(&format!("air_emitted\t{}\n", r.air));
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
        "stage 3 shaders: Documents/shaders/{tid} holds the game's {} layer library ({} shaders, Metal source{}): the host's {} layer reads it",
        r.api,
        r.shaders,
        if r.air > 0 {
            format!(", {} as AIR", r.air)
        } else {
            String::new()
        },
        if r.api == "vk" { "Vulkan" } else { "GL" }
    ));
    Ok(Some(pack.to_path_buf()))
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
