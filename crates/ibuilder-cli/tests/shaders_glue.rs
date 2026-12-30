//! The pipeline's `ShaderBackend` over `ibuilder-shaderbuild`: what the glue itself does (the build and the live translation are tested in the shaderbuild crate against the Python).
#![cfg(feature = "shaders")]
#![allow(unused_imports)] // some imports serve only the tests that exist without `shader-finish` / `shadersplit`
use ibuilder_cli::adapters::shaders::{RustShaders, fn_tools};
use ibuilder_pipeline::adapters::{
    BuildRequest, LiveEntry, LiveRequest, ShaderBackend, ShaderTools, ToolOutput,
};
use ibuilder_pipeline::log::NullLog;
use ibuilder_shaderbuild::tools::ShaderTools as BuildTools;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[test]
fn the_pipelines_tools_get_the_program_name_first_and_the_builds_do_not() {
    let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    let t = ShaderTools {
        xlate: Arc::new(move |a: &[String]| {
            s2.lock().unwrap().push(a.to_vec());
            ToolOutput {
                rc: 3,
                stdout: "x".into(),
                stderr: "[RED] k: no".into(),
            }
        }),
        spirv_cross: Arc::new(|a: &[String]| ToolOutput {
            rc: 0,
            stdout: a.join(" "),
            stderr: String::new(),
        }),
        glslang: None,
        xlate_mem: None,
        spirv_cross_mem: None,
    };
    let b = fn_tools(&t);
    let r = b.xlate(&["jobs.json".into(), "out".into()]);
    assert_eq!(
        (r.rc, r.stdout.as_str(), r.stderr.as_str()),
        (3, "x", "[RED] k: no")
    );
    assert_eq!(
        seen.lock().unwrap()[0],
        vec!["dmsh_xlate", "jobs.json", "out"]
    );
    assert_eq!(
        b.spirv_cross(&["--version".into()]).stdout,
        "spirv-cross --version"
    );
}

#[cfg(not(feature = "shader-finish"))]
#[test]
fn without_the_finish_port_the_build_refuses_in_words_not_with_a_stand_in_library() {
    let tools = ShaderTools {
        xlate: Arc::new(|_: &[String]| ToolOutput::default()),
        spirv_cross: Arc::new(|_: &[String]| ToolOutput::default()),
        glslang: None,
        xlate_mem: None,
        spirv_cross_mem: None,
    };
    let p = Path::new("/nonexistent");
    let req = BuildRequest {
        pkg_dir: p,
        profile_dir: p,
        game_id: "g",
        out_dir: p,
        chain: ibuilder_shaderbuild::SHADER_CHAIN,
        jobs: 1,
        tables: true,
        pulling: false,
        cas: p,
        tools: &tools,
        air_emit: false,
        air_refused: &Default::default(),
    };
    let e = RustShaders
        .build(&req, &mut |_| {})
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("ibuilder_shader::finish") && e.contains("shader-finish"),
        "{e}"
    );
}

#[cfg(not(feature = "shadersplit"))]
#[test]
fn without_the_split_crate_the_split_refuses_in_words() {
    use ibuilder_pipeline::adapters::SplitRequest;
    let gate = Arc::new(ibuilder_pipeline::gate::ShaderMemoryGate::new(
        Arc::new(ibuilder_pipeline::memory::FakeMem::new(0)),
        Arc::new(NullLog),
        None,
        ibuilder_pipeline::thermal::RealClock::new(),
    ));
    let p = Path::new("/nonexistent");
    let req = SplitRequest {
        romfs: p,
        main_nso: p,
        pkg_dir: p,
        tables_dir: p,
        profile_dir: p,
        game_id: "g",
        dlc: &[],
        sibling_roms: &[],
        jobs: 1,
        memo_dir: p,
        gate: &gate,
        oodle: None,
        dlc_shaders_optional: false,
        glslc_capture: None,
        glslc_play: None,
        carve: false,
        format_readers: None,
    };
    let e = RustShaders.split(&req, &NullLog).unwrap_err().to_string();
    assert!(e.contains("ibuilder-shadersplit"), "{e}");
    assert_eq!(RustShaders.split_version(), "-");
}

#[test]
fn live_entries_the_host_got_wrong_are_refused_with_the_splits_messages() {
    let dir = std::env::temp_dir().join(format!("ibsb-glue-{}", std::process::id()));
    let (tables, derived) = (dir.join("pack"), dir.join("derived"));
    std::fs::create_dir_all(&tables).unwrap();
    std::fs::create_dir_all(&derived).unwrap();
    std::fs::write(derived.join("game.tsv"), "title_id\t0x0100DFA027504000\n").unwrap();
    std::fs::write(
        tables.join("shader_map.tsv"),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\n",
    )
    .unwrap();
    let tools = ShaderTools {
        xlate: Arc::new(|_: &[String]| ToolOutput::default()),
        spirv_cross: Arc::new(|_: &[String]| ToolOutput::default()),
        glslang: None,
        xlate_mem: None,
        spirv_cross_mem: None,
    };
    let entries = vec![
        LiveEntry {
            key: "1234567890abcdef".into(),
            ctl: vec![0; 0x40],
            code: vec![0; 0x20],
        },
        LiveEntry {
            key: "fedcba0987654321".into(),
            ctl: vec![0; 0x100],
            code: vec![0; 0x40],
        },
    ];
    let work = dir.join("work");
    let r = RustShaders
        .live_translate(
            &LiveRequest {
                entries: &entries,
                pack: &tables,
                derived: &derived,
                game_id: "g",
                work: &work,
                chain: ibuilder_shaderbuild::SHADER_CHAIN,
                tools: &tools,
                cas: None,
                air_emit: false,
                refused: None,
            },
            &NullLog,
        )
        .unwrap();
    assert!(r.ok.is_empty() && r.files.is_empty());
    assert_eq!(
        r.bad["1234567890abcdef"],
        "control section of 64 bytes, code area of 32"
    );
    assert!(
        r.bad["fedcba0987654321"].starts_with("its bytes give key "),
        "{:?}",
        r.bad
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_pipelines_cache_folder_is_the_one_the_build_makes() {
    // `ibuilder_pipeline::shaderpack::shader_cache_folder` keeps `cas-<chain>.dmsb` and removes every other `cas*`: it must be the very folder the build creates, or the cache would be
    // swept at the start of each build (and the pipeline's own name must be what the build's sweep of other chains matches)
    let dir = std::env::temp_dir().join(format!("ibsb-cachename-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let chain = "6c53446391cc";
    let store = ibuilder_shaderbuild::cache::Store::open(&dir, chain, &dir.join("stage")).unwrap();
    assert_eq!(
        store.cache,
        dir.join(ibuilder_pipeline::shaderpack::shader_cache_name(chain))
    );
    assert!(store.cache.is_dir());
    // another chain's folder: the build's own sweep removes the same ones the pipeline's does
    let other = dir.join(ibuilder_pipeline::shaderpack::shader_cache_name(
        "19d183a2b462",
    ));
    std::fs::create_dir_all(other.join("ab")).unwrap();
    assert_eq!(
        ibuilder_shaderbuild::cache::Store::sweep_other_chains(&dir, chain),
        vec![ibuilder_pipeline::shaderpack::shader_cache_name(
            "19d183a2b462"
        )]
    );
    assert!(!other.exists() && store.cache.is_dir());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The GL / Vulkan layer tools: the pipeline's glslang (the app's `gameapp_glslang`) gets its program name first, as SPIRV-Cross does; without one, and without the
/// Mac's child-process fallback, every glslang call is rc 127 with `NO_GLSLANG`
#[cfg(feature = "glvk")]
#[test]
fn the_layer_tools_take_glslang_from_the_pipeline() {
    use ibuilder_cli::adapters::shaders::layer_tools;
    use ibuilder_glvk::LayerTools;
    let echo = |rc: i32| -> ibuilder_pipeline::adapters::ToolFn {
        Arc::new(move |a: &[String]| ToolOutput {
            rc,
            stdout: a.join(" "),
            stderr: String::new(),
        })
    };
    let mut t = ShaderTools {
        xlate: echo(9),
        spirv_cross: echo(0),
        glslang: Some(echo(2)),
        xlate_mem: None,
        spirv_cross_mem: None,
    };
    let l = layer_tools(&t);
    let g = l.glslang(&["-E".into(), "-S".into(), "vert".into(), "a.in".into()]);
    assert_eq!(
        (g.rc, g.stdout.as_str()),
        (2, "glslangValidator -E -S vert a.in")
    );
    assert_eq!(
        l.spirv_cross(&["--revision".into()]).stdout,
        "spirv-cross --revision"
    );
    t.glslang = None;
    let g = layer_tools(&t).glslang(&["--version".into()]);
    if cfg!(feature = "shader-host-tools") {
        assert_ne!(
            g.stdout, "glslangValidator --version",
            "the Mac's own glslangValidator, not the pipeline's"
        );
    } else {
        assert_eq!(
            (g.rc, g.stderr.as_str()),
            (127, ibuilder_glvk::tools::NO_GLSLANG)
        );
    }
}

/// A DLC whose shader archives hold an Oodle block the built-in decoder cannot read: the split says every miss is the DLC's, and goes on without it when asked.
#[cfg(feature = "shadersplit")]
#[test]
fn oodle_blocks_of_a_dlc_alone_are_told_apart_and_can_be_left_out() {
    use ibuilder_pipeline::adapters::{DLC_MISSES_ONLY, SplitRequest};
    use std::path::PathBuf;
    let games =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../ibuilder-shadersplit/tests/data/games");
    let game = games.join("ue-v11"); // every block of the game itself decodes
    let dir = std::env::temp_dir().join(format!("ibsb-glue-dlc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // the add-on: the IoStore fixture, its library's first block marked Oodle
    let dlc = dir.join("aoc");
    let mut dirs = vec![(games.join("ue-io-lib/RomFS"), dlc.clone())];
    while let Some((from, to)) = dirs.pop() {
        std::fs::create_dir_all(&to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            if e.path().is_dir() {
                dirs.push((e.path(), to.join(e.file_name())));
            } else {
                std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
            }
        }
    }
    let toc = dlc.join("Game/Content/Paks/Game-Switch_0_P.utoc");
    let mut b = std::fs::read(&toc).unwrap();
    b[144 + 24 + 20 + 11] = 3;
    std::fs::write(&toc, &b).unwrap();

    let gate = Arc::new(ibuilder_pipeline::gate::ShaderMemoryGate::new(
        Arc::new(ibuilder_pipeline::memory::FakeMem::new(0)),
        Arc::new(NullLog),
        None,
        ibuilder_pipeline::thermal::RealClock::new(),
    ));
    let dlcs: [PathBuf; 1] = [dlc];
    let split = |optional: bool| {
        let out = dir.join(format!("out-{optional}"));
        let req = SplitRequest {
            romfs: &game.join("RomFS"),
            main_nso: &game.join("main"),
            pkg_dir: &out.join("pkg"),
            tables_dir: &out.join("tables"),
            profile_dir: &game.join("profile"),
            game_id: "0100TESTTEST0000",
            dlc: &dlcs,
            sibling_roms: &[],
            jobs: 2,
            memo_dir: &out.join("memo"),
            gate: &gate,
            oodle: None,
            dlc_shaders_optional: optional,
            glslc_capture: None,
            glslc_play: None,
            carve: false,
            format_readers: None,
        };
        RustShaders.split(&req, &NullLog)
    };
    let e = split(false).unwrap_err().to_string();
    assert!(e.contains("Oodle") && e.contains(DLC_MISSES_ONLY), "{e}");
    assert!(split(true).unwrap().shaders > 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A made-up NSO whose rodata is `text`.
#[cfg(feature = "shadersplit")]
fn made_up_nso(text: &[u8]) -> Vec<u8> {
    let mut rodata = text.to_vec();
    rodata.resize(0x1000, 0);
    let mut out = vec![0u8; 0x100];
    out[..4].copy_from_slice(b"NSO0");
    out[0x20..0x24].copy_from_slice(&0x100u32.to_le_bytes());
    out[0x28..0x2c].copy_from_slice(&0x1000u32.to_le_bytes());
    out[0x30..0x34].copy_from_slice(&0x1100u32.to_le_bytes());
    out[0x34..0x38].copy_from_slice(&0x1000u32.to_le_bytes());
    out[0x64..0x68].copy_from_slice(&0x1000u32.to_le_bytes());
    out.extend_from_slice(&rodata);
    out
}

/// A made-up GLSLC output holding one pixel shader, `seed` telling it from the others.
#[cfg(feature = "shadersplit")]
fn made_up_glslc(seed: u8) -> Vec<u8> {
    let mut ctl = vec![0u8; 0x880];
    let mut code = vec![0u8; 0x100];
    ctl[..4].copy_from_slice(&ibuilder_shadersplit::ctl::CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&0x880u32.to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&0x100u32.to_le_bytes());
    code[..4].copy_from_slice(&ibuilder_shadersplit::ctl::GFX_MAGIC);
    code[0x30..0x34].copy_from_slice(&(1u32 | (5 << 10)).to_le_bytes());
    code[0x80] = seed;
    let total = 0x120 + ctl.len() + code.len();
    let mut d = vec![0u8; total];
    d[..4].copy_from_slice(&[0x91, 0x68, 0x86, 0x19]);
    d[0x44..0x48].copy_from_slice(&(total as u32).to_le_bytes());
    d[0x84..0x88].copy_from_slice(&1u32.to_le_bytes());
    d[0x88..0x8c].copy_from_slice(&0x90u32.to_le_bytes());
    let rec = 0x90;
    d[rec..rec + 4].copy_from_slice(&0x120u32.to_le_bytes());
    d[rec + 4..rec + 8].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
    d[rec + 8..rec + 12].copy_from_slice(&((0x120 + ctl.len()) as u32).to_le_bytes());
    d[rec + 12..rec + 16].copy_from_slice(&(code.len() as u32).to_le_bytes());
    d[0x120..0x120 + ctl.len()].copy_from_slice(&ctl);
    d[0x120 + ctl.len()..].copy_from_slice(&code);
    d
}

/// A collection's split reads each program from its `program/<n>/` RomFS and main into one map; one program that ends the split costs the programs, never the game.
#[cfg(feature = "shadersplit")]
#[test]
fn a_collection_is_split_with_its_programs_and_without_them_when_one_cannot_be_read() {
    use ibuilder_pipeline::adapters::SplitRequest;
    use ibuilder_pipeline::log::MemLog;
    let dir = std::env::temp_dir().join(format!("ibsb-glue-collection-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let extract = dir.join("extract");
    for (n, at) in [(0u8, extract.clone()), (1, extract.join("program/1"))] {
        std::fs::create_dir_all(at.join("romfs")).unwrap();
        std::fs::create_dir_all(at.join("ExeFS")).unwrap();
        std::fs::write(at.join("romfs/own.glslc"), made_up_glslc(n)).unwrap();
        std::fs::write(at.join("ExeFS/main"), made_up_nso(b"main")).unwrap();
    }
    let profile = dir.join("profiles");
    std::fs::create_dir_all(profile.join("0100TESTTEST0000")).unwrap();
    std::fs::write(
        profile.join("0100TESTTEST0000/game.tsv"),
        "shader_note\ttest\n",
    )
    .unwrap();
    let gate = Arc::new(ibuilder_pipeline::gate::ShaderMemoryGate::new(
        Arc::new(ibuilder_pipeline::memory::FakeMem::new(0)),
        Arc::new(NullLog),
        None,
        ibuilder_pipeline::thermal::RealClock::new(),
    ));
    let siblings = [extract.join("program/1/romfs")];
    let split = |log: &MemLog| {
        let out = dir.join("out");
        let _ = std::fs::remove_dir_all(&out);
        let req = SplitRequest {
            romfs: &extract.join("romfs"),
            main_nso: &extract.join("ExeFS/main"),
            pkg_dir: &out.join("pkg"),
            tables_dir: &out.join("tables"),
            profile_dir: &profile,
            game_id: "0100TESTTEST0000",
            dlc: &[],
            sibling_roms: &siblings,
            jobs: 1,
            memo_dir: &out.join("memo"),
            gate: &gate,
            oodle: None,
            dlc_shaders_optional: false,
            glslc_capture: None,
            glslc_play: None,
            carve: false,
            format_readers: None,
        };
        let n = RustShaders.split(&req, log).unwrap().shaders;
        let map = std::fs::read_to_string(out.join("tables/shader_map.tsv")).unwrap();
        (n, map)
    };
    let log = MemLog::default();
    let (n, map) = split(&log);
    assert_eq!(n, 2, "{map} {:?}", log.lines());
    assert!(map.contains("/1/own.glslc"), "{map}");

    std::fs::write(extract.join("program/1/ExeFS/main"), "not an NSO").unwrap();
    let log = MemLog::default();
    let (n, map) = split(&log);
    assert_eq!(n, 1, "{map}");
    assert!(
        log.lines()
            .iter()
            .any(|l| l.contains("split again without them")),
        "{:?}",
        log.lines()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A collection's other programs may be DirectArchive descriptors as the game is: stage 3 opens them too, and one that cannot be opened is said, not fatal.
#[cfg(all(feature = "shadersplit", feature = "nsp"))]
#[test]
fn the_romfs_of_a_collection_s_programs_is_prepared_with_the_game_s() {
    use ibuilder_pipeline::Ctx;
    let dir = std::env::temp_dir().join(format!("ibsb-glue-prepare-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let extract = dir.join("extract");
    std::fs::create_dir_all(extract.join("program/1")).unwrap();
    std::fs::write(extract.join("RomFS.img"), b"DMROMFS1 full image").unwrap();
    // a descriptor whose sidecar is missing: named, as the game's own would be
    let mut descriptor = b"DMROMFS2".to_vec();
    descriptor.resize(64, 0);
    std::fs::write(extract.join("program/1/RomFS.img"), &descriptor).unwrap();
    // so are the images a Switch 2 Edition's other programs lend; one kept aside is not read
    std::fs::create_dir_all(extract.join("romfs_programs")).unwrap();
    for name in ["0.img", "2.img"] {
        std::fs::write(extract.join("romfs_programs").join(name), &descriptor).unwrap();
    }
    std::fs::write(extract.join("romfs_programs/2.img.staged"), "").unwrap();
    let ctx = Ctx::builder(&dir).build();
    let said = RustShaders
        .prepare_romfs(&extract.join("RomFS.img"), &ctx.view())
        .unwrap()
        .unwrap_or_default();
    assert!(
        said.matches("[RED]").count() == 2
            && said.contains("program/1/RomFS.img")
            && said.contains("romfs_programs/0.img"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A collection whose second program alone holds an Oodle block the built-in decoder cannot read: the split says so, and the pipeline opens the game's decoder; the
/// programs are left out only once that decoder cannot be had.
#[cfg(feature = "shadersplit")]
#[test]
fn a_program_s_oodle_block_asks_for_the_game_s_decoder_before_the_programs_are_left_out() {
    use ibuilder_pipeline::adapters::{OodleDecodeFn, SplitRequest};
    use ibuilder_pipeline::log::MemLog;
    let games =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../ibuilder-shadersplit/tests/data/games");
    let dir = std::env::temp_dir().join(format!("ibsb-glue-oodle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let extract = dir.join("extract");
    for at in [extract.clone(), extract.join("program/1")] {
        std::fs::create_dir_all(at.join("romfs")).unwrap();
        std::fs::create_dir_all(at.join("ExeFS")).unwrap();
    }
    std::fs::write(extract.join("romfs/own.glslc"), made_up_glslc(1)).unwrap();
    std::fs::write(extract.join("ExeFS/main"), made_up_nso(b"main")).unwrap();
    // the second program: the IoStore fixture, its library's first block marked Oodle (its bytes are stored as they are)
    let program = extract.join("program/1");
    std::fs::copy(games.join("ue-v11/main"), program.join("ExeFS/main")).unwrap();
    let mut dirs = vec![(games.join("ue-io-lib/RomFS"), program.join("romfs"))];
    while let Some((from, to)) = dirs.pop() {
        std::fs::create_dir_all(&to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            if e.path().is_dir() {
                dirs.push((e.path(), to.join(e.file_name())));
            } else {
                std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
            }
        }
    }
    let toc = program.join("romfs/Game/Content/Paks/Game-Switch_0_P.utoc");
    let mut b = std::fs::read(&toc).unwrap();
    b[144 + 24 + 20 + 11] = 3;
    std::fs::write(&toc, &b).unwrap();
    let profile = dir.join("profiles");
    std::fs::create_dir_all(profile.join("0100TESTTEST0000")).unwrap();
    std::fs::write(
        profile.join("0100TESTTEST0000/game.tsv"),
        "shader_note\ttest\n",
    )
    .unwrap();
    let gate = Arc::new(ibuilder_pipeline::gate::ShaderMemoryGate::new(
        Arc::new(ibuilder_pipeline::memory::FakeMem::new(0)),
        Arc::new(NullLog),
        None,
        ibuilder_pipeline::thermal::RealClock::new(),
    ));
    // and the same archive as an add-on of the game, for both at once
    let addon = [program.join("romfs")];
    let siblings = [program.join("romfs")];
    let split =
        |oodle: Option<OodleDecodeFn>, dlc: &[std::path::PathBuf], optional: bool, log: &MemLog| {
            let out = dir.join("out");
            let _ = std::fs::remove_dir_all(&out);
            let req = SplitRequest {
                romfs: &extract.join("romfs"),
                main_nso: &extract.join("ExeFS/main"),
                pkg_dir: &out.join("pkg"),
                tables_dir: &out.join("tables"),
                profile_dir: &profile,
                game_id: "0100TESTTEST0000",
                dlc,
                sibling_roms: &siblings,
                jobs: 1,
                memo_dir: &out.join("memo"),
                gate: &gate,
                oodle,
                dlc_shaders_optional: optional,
                glslc_capture: None,
                glslc_play: None,
                carve: false,
                format_readers: None,
            };
            RustShaders.split(&req, log).map(|r| {
                let map = std::fs::read_to_string(out.join("tables/shader_map.tsv")).unwrap();
                (r.shaders, map)
            })
        };
    let log = MemLog::default();
    let e = split(None, &[], false, &log).unwrap_err().to_string();
    assert!(e.contains("Oodle"), "{e}");

    // the game's decoder reads it: the program's shaders are in the library
    let game: OodleDecodeFn = Arc::new(|comp: &[u8], raw: usize, _: bool| Ok(comp[..raw].to_vec()));
    let log = MemLog::default();
    let (with, map) = split(Some(game), &[], false, &log).unwrap();
    // the archives the second program alone has
    assert!(
        with > 1 && map.contains("/ue_shaders/"),
        "{map} {:?}",
        log.lines()
    );

    // it cannot be had: the game is built, the programs are left out and that is said
    let log = MemLog::default();
    let (without, map) = split(None, &[], true, &log).unwrap();
    assert!(without == 1 && !map.contains("/ue_shaders/"), "{map}");
    assert!(
        log.lines()
            .iter()
            .any(|l| l.contains("split again without them")),
        "{:?}",
        log.lines()
    );
    // an add-on's blocks too: both are left out, the game is still built
    let log = MemLog::default();
    let (both, _) = split(None, &addon, true, &log).unwrap();
    assert_eq!(both, 1, "{:?}", log.lines());
    assert!(
        log.lines()
            .iter()
            .any(|l| l.contains("without those DLC shaders")),
        "{:?}",
        log.lines()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
