//! `vk::build` against the engine's own `vk_shaders.py` (tests/fixtures/vk/expected, made by tools/make_vk_fixtures.sh through tools/oracle.py) on synthetic shaders:
//! the table and every MSL file, byte for byte and in the Python's order.
//!
//! Runs the real SPIRV-Cross: `$SPIRV_CROSS`, else `spirv-cross` on PATH; skipped with a message when neither runs. The oracle used the engine's pinned build
//! (`dm/gfx/tools/spirv_cross_bin/spirv-cross`, f11ba9f + its patch); another build may write other MSL, so point `SPIRV_CROSS` at that binary.
#![cfg(feature = "host-tools")]

use ibuilder_glvk::LayerTools;
use ibuilder_glvk::tools::ProcessLayerTools;
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vk")
}

fn tools() -> Option<ProcessLayerTools> {
    let t = ProcessLayerTools::from_env();
    let r = t.spirv_cross(&["--revision".to_string()]);
    if r.rc == 127 {
        eprintln!(
            "SKIP: no spirv-cross ({}): set SPIRV_CROSS",
            r.stderr.trim()
        );
        return None;
    }
    Some(t)
}

fn work(name: &str) -> PathBuf {
    let w = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&w);
    std::fs::create_dir_all(&w).unwrap();
    w
}

/// The table (but for the revision line of another spirv-cross), the MSL files, their order and their bytes against `expected`, one of the oracle's folders
fn assert_as_python(layer: &ibuilder_glvk::Layer, expected: &str) {
    let exp = fixtures().join(expected).join("vk");
    let want = std::fs::read_to_string(exp.join("vk_shaders.tsv")).unwrap();
    if layer.table != want {
        let (g, e): (Vec<&str>, Vec<&str>) =
            (layer.table.lines().collect(), want.lines().collect());
        let rev = |l: &str| l.starts_with("# spirv-cross ");
        let (gr, er) = (g.iter().find(|l| rev(l)), e.iter().find(|l| rev(l)));
        if gr != er {
            eprintln!(
                "NOTE: another spirv-cross ({gr:?}, the oracle's {er:?}): its revision line is not compared"
            );
        }
        let strip = |v: &[&str]| {
            v.iter()
                .filter(|l| !rev(l))
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(strip(&g), strip(&e), "table");
    }
    let order: Vec<String> = std::fs::read_to_string(exp.join("msl.order"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let names: Vec<String> = layer.msl.iter().map(|(n, _)| n.clone()).collect();
    assert_eq!(names, order, "the MSL files and their order");
    for (name, text) in &layer.msl {
        let e = std::fs::read_to_string(exp.join("msl").join(name)).unwrap();
        assert!(*text == e, "{name} differs from the Python's");
    }
}

#[test]
fn vk_build_is_the_python_s() {
    let Some(t) = tools() else { return };
    let f = fixtures();
    let roots = [f.join("in"), f.join("in2")];
    let w = work("vk_oracle");
    let layer = ibuilder_glvk::vk::build(&roots, &t, &w, 4).unwrap();
    assert_as_python(&layer, "expected");
    let order: Vec<String> = layer.msl.iter().map(|(n, _)| n.clone()).collect();
    assert_eq!(layer.shaders, 9);
    assert_eq!(
        layer.log[0],
        "[RED] skipped unsupported shader stages: geom 1"
    );
    // the Layer's files on disk
    let out = work("vk_oracle_out");
    layer.write(&out).unwrap();
    assert_eq!(
        std::fs::read_to_string(out.join("vk/vk_shaders.tsv")).unwrap(),
        layer.table
    );
    assert_eq!(
        std::fs::read_dir(out.join("vk/msl")).unwrap().count(),
        order.len()
    );
}

#[test]
fn jobs_do_not_change_the_output() {
    let Some(t) = tools() else { return };
    let f = fixtures();
    let roots = [f.join("in"), f.join("in2")];
    let a = ibuilder_glvk::vk::build(&roots, &t, &work("vk_jobs1"), 1).unwrap();
    let b = ibuilder_glvk::vk::build(&roots, &t, &work("vk_jobs8"), 8).unwrap();
    assert_eq!(a, b);
}

#[test]
fn red_cases() {
    let Some(t) = tools() else { return };
    let w = work("vk_red");
    // a root that does not exist
    let missing = w.join("nothing-here");
    let e = ibuilder_glvk::vk::build(std::slice::from_ref(&missing), &t, &w, 1).unwrap_err();
    assert_eq!(
        e.0,
        format!("[RED] {}: no such file or folder", missing.display())
    );
    // a folder without SPIR-V
    let empty = w.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(empty.join("x.txt"), b"hello").unwrap();
    let e = ibuilder_glvk::vk::build(std::slice::from_ref(&empty), &t, &w, 1).unwrap_err();
    assert_eq!(e.0, format!("[RED] no SPIR-V files in {}", empty.display()));
    // a SPIR-V file whose length is not whole words
    let odd = w.join("odd");
    std::fs::create_dir_all(&odd).unwrap();
    let mut b = std::fs::read(fixtures().join("in/a.vert")).unwrap();
    b.push(0);
    std::fs::write(odd.join("a.vert"), &b).unwrap();
    let e = ibuilder_glvk::vk::build(std::slice::from_ref(&odd), &t, &w, 1).unwrap_err();
    assert_eq!(
        e.0,
        format!(
            "[RED] /a.vert: SPIR-V length {} is not a multiple of 4",
            b.len()
        )
    );
}

/// Tessellation stages, modules with several entry points (the Python cuts them apart with spirv-opt) and the containers beside bare SPIR-V: the Python's own table
/// and functions (`tests/fixtures/vk/expected-more`).
#[test]
fn tessellation_entry_points_and_containers_as_the_python() {
    let Some(t) = tools() else { return };
    let f = fixtures().join("more");
    let roots = [f.join("tess"), f.join("multi"), f.join("box")];
    let layer = ibuilder_glvk::vk::build(&roots, &t, &work("vk_more"), 4).unwrap();
    assert_as_python(&layer, "expected-more");
    assert_eq!(layer.shaders, 25);
    assert_eq!(
        layer.log[0],
        "[RED] skipped unsupported shader stages: geom 2, tesc with unsupported modes or buffer layouts 2"
    );
    assert_eq!(layer.log.len(), 2, "{:?}", layer.log);
    // the control point counts of the library's control stages reach every evaluation stage, and the vertex stage that can run before one says so
    for name in ["_te3.metal", "_te4.metal", "_tv.metal"] {
        assert!(layer.msl.iter().any(|(n, _)| n.ends_with(name)), "{name}");
    }
}

/// What no library held before never stops a build: a tessellation stage Metal has nothing for, and a module with several entry points one of which does not
/// translate, have no row at all (the host translates them while the game runs). The same failure of a plain vertex shader stays one.
#[test]
fn what_no_library_held_before_is_never_red() {
    let Some(t) = tools() else { return };
    let w = work("vk_lenient");
    let root = w.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let f = fixtures();
    std::fs::copy(f.join("more/iso.tese"), root.join("iso.tese")).unwrap();
    std::fs::copy(f.join("in/a.vert"), root.join("a.vert")).unwrap();
    let layer =
        ibuilder_glvk::vk::build(std::slice::from_ref(&root), &t, &w.join("w1"), 2).unwrap();
    assert_eq!(layer.shaders, 1);
    assert!(layer.log[0].starts_with(
        "vk: 1 module(s) left to the translation while the game runs; the first: [RED] /iso.tese: spirv-cross failed:"
    ));
    // spirv-cross refuses the fragment entry alone: the whole module goes, so that the host translates it
    std::fs::remove_file(root.join("iso.tese")).unwrap();
    std::fs::copy(f.join("more/multi/same-name.spv"), root.join("two.spv")).unwrap();
    let refuse = |stage: &'static str| {
        let real = t.clone();
        ibuilder_glvk::tools::FnLayerTools {
            spirv_cross: std::sync::Arc::new(move |argv: &[String]| {
                if argv.iter().any(|a| a == "--msl") && argv.iter().any(|a| a == stage) {
                    return ibuilder_glvk::ToolRun::fail(1, "SPIRV-Cross threw an exception: no");
                }
                real.spirv_cross(argv)
            }),
            glslang: None,
        }
    };
    let layer = ibuilder_glvk::vk::build(
        std::slice::from_ref(&root),
        &refuse("frag"),
        &w.join("w2"),
        2,
    )
    .unwrap();
    assert_eq!((layer.shaders, layer.msl.len()), (1, 1), "{}", layer.table);
    assert!(!layer.table.contains("two.spv"), "{}", layer.table);
    // the plain vertex shader was translated before this: its failure is the Python's
    let e = ibuilder_glvk::vk::build(
        std::slice::from_ref(&root),
        &refuse("vert"),
        &w.join("w3"),
        2,
    )
    .unwrap_err();
    assert!(e.0.starts_with("[RED] /a.vert: spirv-cross failed:"), "{e}");
}

/// A file this machine cannot write is no property of the shader: it stops the build, whatever the module.
#[test]
fn a_failure_of_this_machine_stays_one() {
    let Some(t) = tools() else { return };
    let w = work("vk_os");
    let root = fixtures().join("more/multi");
    let full = ibuilder_glvk::tools::FnLayerTools {
        spirv_cross: std::sync::Arc::new(move |argv: &[String]| {
            if argv.iter().any(|a| a == "--msl") {
                return ibuilder_glvk::ToolRun::fail(
                    1,
                    "Failed to write file: x.metal (No space left on device)",
                );
            }
            t.spirv_cross(argv)
        }),
        glslang: None,
    };
    let e = ibuilder_glvk::vk::build(std::slice::from_ref(&root), &full, &w, 2).unwrap_err();
    assert!(e.0.starts_with("OSError: "), "{e}");
}

/// A game that only looks Vulkan's loader up is a Vulkan game when its files hold SPIR-V, bare or in a container (`spirv_inputs`); a cut `.dtz` holds none.
#[test]
fn the_containers_count_as_spir_v() {
    let f = fixtures().join("more/box");
    let w = work("vk_has");
    for name in [
        "level.lvl",
        "new.fsl",
        "old.fsl",
        "title.DTZ",
        "v6.material.bin",
        "v8.material.bin",
        "cut.dtz",
    ] {
        let one = w.join(name.replace('.', "_"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::copy(f.join(name), one.join(name)).unwrap();
        assert_eq!(
            ibuilder_glvk::vk::has_modules(&one).unwrap(),
            name != "cut.dtz",
            "{name}"
        );
    }
}

/// Pixelbite's CRAB archives (Space Marshals 3): the modules of the `.bar` files, by name, as the Python lists and translates them; the assets' archive and the damaged one
/// hold none.
#[test]
fn crab_archives_as_the_python() {
    let Some(t) = tools() else { return };
    let root = fixtures().join("bar");
    let w = work("vk_bar");
    let layer = ibuilder_glvk::vk::build(std::slice::from_ref(&root), &t, &w, 4).unwrap();
    assert_as_python(&layer, "expected-bar");
    assert_eq!(layer.shaders, 3);
    assert_eq!(
        layer.log[0],
        "[RED] skipped unsupported shader stages: duplicate stage input location 1"
    );
    for (name, holds) in [
        ("shaders_glsl.bar", true),
        ("data.bar", false),
        ("bad.bar", false),
    ] {
        let one = w.join(name.replace('.', "_"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::copy(root.join(name), one.join(name)).unwrap();
        assert_eq!(
            ibuilder_glvk::vk::has_modules(&one).unwrap(),
            holds,
            "{name}"
        );
    }
}

/// The two repairs Space Marshals 3 needs are every module's, whatever file it comes from: a helper function has no name that Metal's library could have too, and a
/// fragment shader with two inputs at one location has no row (the host translates the one the game makes of it at run time).
#[test]
fn helper_names_and_inputs_at_one_location() {
    let Some(t) = tools() else { return };
    let w = work("vk_repairs");
    // the modules of the archive, bare: each goes from its magic to the next one's
    let bar = std::fs::read(fixtures().join("bar/shaders_glsl.bar")).unwrap();
    let at: Vec<usize> = (0..bar.len() - 4)
        .filter(|&i| bar[i..i + 4] == 0x0723_0203u32.to_le_bytes())
        .collect();
    let root = w.join("root");
    std::fs::create_dir_all(&root).unwrap();
    for (name, i) in [("lit.frag", 2), ("same.frag", 3), ("split.frag", 4)] {
        std::fs::write(root.join(name), &bar[at[i]..at[i + 1]]).unwrap();
    }
    let layer = ibuilder_glvk::vk::build(std::slice::from_ref(&root), &t, &w, 1).unwrap();
    let row = |name: &str| {
        layer
            .table
            .lines()
            .find(|l| l.ends_with(name))
            .map(|l| l.split('\t').next().unwrap().to_string())
    };
    let text = |key: &str| {
        let name = format!("{key}.metal");
        layer
            .msl
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1
            .clone()
    };
    let lit = text(&row("/lit.frag").unwrap());
    assert!(lit.contains("dot(v, v)"), "{lit}");
    assert!(!lit.contains("length_squared"), "{lit}");
    assert!(!lit.contains("saturate"), "{lit}");
    assert_eq!(row("/same.frag"), None, "{}", layer.table);
    // the same location at another component is no second input there
    let split = text(&row("/split.frag").unwrap());
    assert!(split.contains("[[user(locn0_2)]]"), "{split}");
}
