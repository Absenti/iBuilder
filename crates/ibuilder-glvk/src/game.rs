//! A whole game: which host layer it draws with (from `main`'s imports, as `dm/games/profile_guess.py shader_sources` decides `graphics`), and its layer library
//! built from the roots the engine's NSP script passes (`build_ipa_from_nsp.py`: the RomFS, `ExeFS/main`, the DLC RomFS images).
//!
//! The decision is the part of `shader_sources` that `main` alone answers:
//! * **vulkan**: `main` imports a `vk*` function other than `vkGetInstanceProcAddr`, or imports only that loader with no `eglCreateWindowSurface` and the RomFS
//!   holds SPIR-V; and `main` does not import `nvnBootstrapLoader`;
//! * **gl**: not vulkan, `main` imports `eglCreateWindowSurface` and not `nvnBootstrapLoader`.
//!
//! Not decided here (the Python needs inputs the phone's chain does not gather): Vulkan looked up through `nn::ro` (`vk_named`), the NROs' imports (Portal: an NVN
//! game whose `main` imports EGL; this module calls it gl, and its library is the empty one of [`gl::build_for_game`]), the GL fixed-function case (`gl_fixed`: the
//! empty library too, the host draws it with its own shaders) and the run-time captures (`vk_capture`, `gl_capture`: the Mac boots the game).

use crate::walk::{self, Root};
use crate::{Api, Fatal, Layer, LayerTools, gl, vk};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const SPIRV_MAGIC: [u8; 4] = 0x07230203u32.to_le_bytes();

/// The undefined dynamic symbols of an NSO (`nso_syms.dynsyms(...)` with `defined` false)
pub fn imports(main: &Path) -> Result<BTreeSet<String>, Fatal> {
    let data = std::fs::read(main).map_err(|e| Fatal(format!("[RED] {}: {e}", main.display())))?;
    let m = ibuilder_nso::load(&data, &main.display().to_string())
        .map_err(|e| Fatal(format!("[RED] {}", e.0)))?;
    let syms = ibuilder_profile::syms::dynsyms(&m.image)
        .map_err(|e| Fatal(format!("[RED] {}: {e}", main.display())))?;
    Ok(syms
        .into_iter()
        .filter(|s| !s.defined)
        .map(|s| s.name)
        .collect())
}

/// Whether any file of the root starts with the SPIR-V magic
pub fn has_spirv(root: &Path) -> Result<bool, Fatal> {
    for d in walk::walk(root)? {
        for f in &d.files {
            if f.len() >= 4 && f.head(4).map(|h| h == SPIRV_MAGIC).unwrap_or(false) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `shader_sources(...)['graphics']` for what `main` imports (see the module docs): `None` is nvn
pub fn graphics(imports: &BTreeSet<String>, spirv: bool) -> Option<Api> {
    let nvn = imports.contains("nvnBootstrapLoader");
    let egl = imports.contains("eglCreateWindowSurface");
    let vk = imports
        .iter()
        .filter(|s| {
            let b = s.as_bytes();
            b.len() > 2
                && b.starts_with(b"vk")
                && b[2].is_ascii_uppercase()
                && *s != "vkGetInstanceProcAddr"
        })
        .count();
    let vk_loader = imports.contains("vkGetInstanceProcAddr") && spirv && !egl;
    if (vk > 0 || vk_loader) && !nvn {
        return Some(Api::Vk);
    }
    if egl && !nvn {
        return Some(Api::Gl);
    }
    None
}

/// The layer library of a game whose NVN split found nothing: `Ok(None)` when `main` says it draws with NVN, else the library its layer reads (`Err`: the
/// Python's build would have stopped; a game without GLSL or SPIR-V in its files makes its shaders at run time and gets an empty library, [`gl::build_for_game`], [`vk::build_for_game`]).
pub fn build_for_game(
    romfs: &Path,
    main: &Path,
    dlc: &[PathBuf],
    tools: &dyn LayerTools,
    work: &Path,
    jobs: usize,
) -> Result<Option<Layer>, Fatal> {
    build_for_game_with_captures(romfs, main, dlc, None, tools, work, jobs)
}

/// Same as [`build_for_game`], additionally scanning an optional runtime Vulkan SPIR-V capture
/// folder (`DM_VK_CAPTURE`, e.g. `Documents/games/<tid>/vk_capture/`) as an input root for Vulkan
/// games whose shaders are generated at runtime (`vk_capture.tsv`, matching `vk_shaders.py`).
pub fn build_for_game_with_captures(
    romfs: &Path,
    main: &Path,
    dlc: &[PathBuf],
    vk_capture: Option<&Path>,
    tools: &dyn LayerTools,
    work: &Path,
    jobs: usize,
) -> Result<Option<Layer>, Fatal> {
    build_for_game_as(None, romfs, main, dlc, vk_capture, tools, work, jobs)
}

/// Same as [`build_for_game_with_captures`], for the layer the game's profile names (`graphics vulkan` / `gl`: a `main` that links several back-ends says
/// nothing by its imports; Mewgenics links NVN and Vulkan and draws with Vulkan). `None`: `main`'s imports decide.
#[allow(clippy::too_many_arguments)]
pub fn build_for_game_as(
    named: Option<Api>,
    romfs: &Path,
    main: &Path,
    dlc: &[PathBuf],
    vk_capture: Option<&Path>,
    tools: &dyn LayerTools,
    work: &Path,
    jobs: usize,
) -> Result<Option<Layer>, Fatal> {
    let api = match named {
        Some(api) => api,
        None => {
            let imp = imports(main)?;
            let mut spirv = matches!(walk::root(romfs)?, Root::Tree(_)) && has_spirv(romfs)?;
            if !spirv
                && let Some(cap) = vk_capture
                && cap.is_dir()
            {
                spirv = has_spirv(cap)?;
            }
            let Some(api) = graphics(&imp, spirv) else {
                return Ok(None);
            };
            api
        }
    };
    let mut roots = vec![romfs.to_path_buf(), main.to_path_buf()];
    roots.extend(dlc.iter().cloned());
    if matches!(api, Api::Vk)
        && let Some(cap) = vk_capture
        && cap.is_dir()
    {
        roots.push(cap.to_path_buf());
    }
    std::fs::create_dir_all(work).map_err(|e| Fatal(format!("[RED] {}: {e}", work.display())))?;
    Ok(Some(match api {
        Api::Vk => vk::build_for_game(&roots, tools, work, jobs)?,
        Api::Gl => gl::build_for_game(&roots, tools, work, jobs)?,
    }))
}

/// Reads expected SPIR-V keys from a profile's `vk_capture.tsv` and reports `(captured, expected)`
/// against `<capture_dir>/<key>.spv`.
pub fn vk_capture_coverage(tsv: &Path, capture_dir: &Path) -> (usize, usize) {
    let Ok(text) = std::fs::read_to_string(tsv) else {
        return (0, 0);
    };
    let mut expected = 0usize;
    let mut captured = 0usize;
    for raw in text.lines() {
        let key = raw.trim();
        if key.is_empty() || key.starts_with('#') {
            continue;
        }
        expected += 1;
        if capture_dir.join(format!("{key}.spv")).is_file() {
            captured += 1;
        }
    }
    (captured, expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layer_a_profile_names_is_built_whatever_main_links() {
        let d = std::env::temp_dir().join(format!("glvk-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("romfs")).unwrap();
        let tools = crate::tools::FnLayerTools {
            spirv_cross: std::sync::Arc::new(|_| crate::ToolRun::fail(1, "")),
            glslang: None,
        };
        // a main without a dynamic symbol: its imports name no layer
        let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gl/main.nso");
        let api = |named| {
            build_for_game_as(
                named,
                &d.join("romfs"),
                &main,
                &[],
                None,
                &tools,
                &d.join("work"),
                1,
            )
            .map(|l| l.map(|l| l.api))
        };
        assert!(!matches!(api(None), Ok(Some(_))));
        assert_eq!(api(Some(Api::Gl)), Ok(Some(Api::Gl)));
        // C2-C-1.20, Vulkan without SPIR-V (Super Mario Galaxy makes its own): a library with no row, which its captures fill at the next build
        let build = |cap: Option<&Path>| {
            let romfs = d.join("romfs");
            let work = d.join("work");
            build_for_game_as(Some(Api::Vk), &romfs, &main, &[], cap, &tools, &work, 1)
        };
        let l = build(None).unwrap().unwrap();
        assert_eq!((l.api, l.shaders, l.msl.len()), (Api::Vk, 0, 0));
        assert!(l.table.lines().any(|x| x == vk::RUNTIME_SPIRV));
        assert!(l.table.lines().all(|x| x.starts_with('#')));
        l.write(&d.join("out")).unwrap();
        assert!(d.join("out/vk/vk_shaders.tsv").is_file() && d.join("out/vk/msl").is_dir());
        // a capture folder still empty changes nothing; one that holds a module is translated (here by a tool that refuses it: a real error stays one)
        let cap = d.join("vk_capture");
        std::fs::create_dir_all(&cap).unwrap();
        assert_eq!(build(Some(&cap)).unwrap().unwrap().shaders, 0);
        let mut spv = SPIRV_MAGIC.to_vec();
        spv.extend([0u8; 16]);
        std::fs::write(cap.join("0011223344556677.spv"), &spv).unwrap();
        assert!(build(Some(&cap)).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_api_from_the_imports() {
        assert_eq!(
            graphics(&set(&["vkCreateInstance", "vkQueueSubmit"]), false),
            Some(Api::Vk)
        );
        assert_eq!(
            graphics(&set(&["vkCreateInstance", "nvnBootstrapLoader"]), false),
            None
        );
        // Re:ZERO: only the loader and SPIR-V; Balatro: the same loader through SDL, with EGL
        assert_eq!(
            graphics(&set(&["vkGetInstanceProcAddr"]), true),
            Some(Api::Vk)
        );
        assert_eq!(graphics(&set(&["vkGetInstanceProcAddr"]), false), None);
        assert_eq!(
            graphics(
                &set(&["vkGetInstanceProcAddr", "eglCreateWindowSurface"]),
                true
            ),
            Some(Api::Gl)
        );
        assert_eq!(
            graphics(
                &set(&["eglCreateWindowSurface", "nvnBootstrapLoader"]),
                false
            ),
            None
        );
        assert_eq!(graphics(&set(&["nvnBootstrapLoader"]), false), None);
        assert_eq!(graphics(&set(&["vkfoo"]), false), None);
    }
}
