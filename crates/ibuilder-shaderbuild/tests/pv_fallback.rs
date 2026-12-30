//! Per-vertex attributes (Ampere's LDTRAM) on the GPUs before Apple10, end to end: the real finisher over a made-up NVN2 game (a translator and a SPIRV-Cross that answer prepared texts).
//! What a game with such a pixel shader gets (`<key>_bpv`, `<key>_bm`, the two reflections), that any other game and an Apple10 device get not one byte of it, and the shaders learned in play.
#![cfg(feature = "f2-finish")]
mod synth;

use ibuilder_shader::romfs::Image;
use ibuilder_shader::tools::ToolRun;
use ibuilder_shaderbuild::finish::Finisher;
use ibuilder_shaderbuild::finish_adapter::RustFinisher;
use ibuilder_shaderbuild::live::{LiveEntry, LiveOut, ids, live_translate};
use ibuilder_shaderbuild::tools::FnTools;
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, BuildReport, build};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use synth::{CHAIN, scratch};

/// A shader of the game: its stage (`vs` / `ps`), the attributes it writes, or reads per vertex, and a number that makes its code its own
#[derive(Clone)]
struct Sh {
    stage: &'static str,
    locs: Vec<u32>,
    salt: u8,
}

fn sh(stage: &'static str, locs: &[u32], salt: u8) -> Sh {
    Sh {
        stage,
        locs: locs.to_vec(),
        salt,
    }
}

impl Sh {
    fn entry(&self) -> LiveEntry {
        let vs = self.stage == "vs";
        let mut code = vec![0u8; 0x80];
        code[..4].copy_from_slice(&(0x62u32 | if vs { 1 } else { 5 } << 10).to_le_bytes());
        code[0x10] = self.salt;
        // one LDTRAM for each attribute read, then EXIT
        let ops = if vs { 0 } else { self.locs.len() };
        for op in std::iter::repeat_n(0x73adu16, ops).chain([0x794d]) {
            code.extend(op.to_le_bytes());
            code.extend([0u8; 14]);
        }
        let mut ctl = vec![0u8; ids::NVN2_KEY_CTL];
        ctl[..4].copy_from_slice(&ids::CTL_MAGIC);
        ctl[4..8].copy_from_slice(&0xc9u32.to_le_bytes());
        for at in [0x38, 0x40, 0x44] {
            ctl[at..at + 4].copy_from_slice(&(code.len() as u32).to_le_bytes());
        }
        let key = ids::skey(&ctl, &code, (0, 0));
        LiveEntry { key, ctl, code }
    }

    fn key(&self) -> String {
        self.entry().key
    }

    /// what SPIRV-Cross writes for it
    fn msl(&self) -> String {
        let head = "#include <metal_stdlib>\n#include <simd/simd.h>\n\nusing namespace metal;\n\n";
        let body = |f: &dyn Fn(&u32) -> String| self.locs.iter().map(f).collect::<String>();
        if self.stage == "vs" {
            return format!(
                "{head}struct main0_out\n{{\n{}    float4 gl_Position [[position]];\n}};\n\nstruct main0_in\n{{\n    float4 m_1 [[attribute(0)]];\n}};\n\n\
                 vertex main0_out main0(main0_in in [[stage_in]])\n{{\n    main0_out out = {{}};\n    out.gl_Position = in.m_1;\n{}    return out;\n}}\n",
                body(&|l| format!("    float4 m_{l} [[user(locn{l})]];\n")),
                body(&|l| format!("    out.m_{l} = in.m_1 * {}.0;\n", l + 2)),
            );
        }
        format!(
            "{head}struct main0_out\n{{\n    float4 m_0 [[color(0)]];\n}};\n\nstruct main0_in\n{{\n    float4 m_9 [[user(locn9)]];{}\n}};\n\n\
             fragment main0_out main0(main0_in in [[stage_in]])\n{{\n    main0_out out = {{}};\n    out.m_0 = in.m_9 * {}.0;\n{}    return out;\n}}\n",
            body(&|l| (0..3)
                .map(|v| format!(
                    "\n    float4 dm_pv{l}_{v} [[user(locn{}), flat]];",
                    64 + 3 * l + v
                ))
                .collect()),
            self.salt,
            body(&|l| format!("    out.m_0 += (in.dm_pv{l}_0 + in.dm_pv{l}_1) - in.dm_pv{l}_2;\n")),
        )
    }
}

/// a translator that gives a module of no instruction, and a SPIRV-Cross that writes the shader's prepared text
fn tools(all: &[Sh]) -> FnTools {
    let texts: BTreeMap<String, String> = all.iter().map(|s| (s.key(), s.msl())).collect();
    let xlate = |argv: &[String]| -> ToolRun {
        let jobs: Value = serde_json::from_str(&fs::read_to_string(&argv[0]).unwrap()).unwrap();
        for j in jobs.as_array().unwrap() {
            let key = j["key"].as_str().unwrap();
            // the generator's word makes each module its own: the build asks SPIRV-Cross once for two equal ones
            let own = u32::from_str_radix(&key[..8], 16).unwrap();
            let spv: Vec<u8> = [0x0723_0203, 0x0001_0000, own, 1, 0]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            let at = Path::new(&argv[1]).join(key);
            fs::write(at.with_extension("spv"), &spv).unwrap();
            fs::write(at.with_extension("res.json"), "{}").unwrap();
        }
        ToolRun::ok()
    };
    let cross = move |argv: &[String]| -> ToolRun {
        if let Some(i) = argv.iter().position(|a| a == "--output") {
            let to = Path::new(&argv[i + 1]);
            fs::write(to, &texts[to.file_stem().unwrap().to_str().unwrap()]).unwrap();
        }
        ToolRun::ok()
    };
    FnTools::new(Arc::new(xlate), Arc::new(cross))
}

fn write_game(root: &Path, all: &[Sh]) {
    let (pkg, prof) = (root.join("pkg"), root.join("profile/G"));
    fs::create_dir_all(&pkg).unwrap();
    fs::create_dir_all(&prof).unwrap();
    let mut map = "package\tindex\tstage\tdm_ctl_sha16\tsource\n".to_string();
    for stage in ["vs", "ps"] {
        let mut bin = Vec::new();
        for (i, s) in all.iter().filter(|s| s.stage == stage).enumerate() {
            let e = s.entry();
            bin.extend(b"BTCDBTCD");
            bin.extend((0..8).map(|i| u8::from_str_radix(&e.key[2 * i..2 * i + 2], 16).unwrap()));
            bin.extend([0u8; 0x28]);
            bin.extend(&e.code);
            bin.extend(&e.ctl);
            map.push_str(&format!(
                "{stage}_main.bin\t{i}\t{stage}\t{}\tmade up\n",
                e.key
            ));
        }
        fs::write(pkg.join(format!("{stage}_main.bin")), bin).unwrap();
    }
    fs::write(prof.join("game.tsv"), "title_id\tG\n").unwrap();
    fs::write(prof.join("shader_map.tsv"), map).unwrap();
    for t in ["shader_facts.tsv", "shader_pairs.tsv", "pso_pairs.tsv"] {
        fs::write(prof.join(t), "").unwrap();
    }
}

type Files = BTreeMap<String, String>;

fn files_of(img: &[u8]) -> Files {
    let img = Image::open(img).unwrap();
    img.files
        .iter()
        .map(|f| {
            let plain = ibuilder_libpack::plain(img.bytes(f).to_vec()).unwrap();
            (f.name.clone(), String::from_utf8_lossy(&plain).into_owned())
        })
        .collect()
}

/// a build of `all` in `root`: the image, its files, the report, the log
fn make(
    root: &Path,
    all: &[Sh],
    fallback: bool,
    out: &str,
) -> (Vec<u8>, Files, BuildReport, Vec<String>) {
    write_game(root, all);
    let profile = root.join("profile");
    let mut o = BuildOptions::new(
        &root.join("pkg"),
        &profile,
        "G",
        &root.join(out),
        CHAIN,
        &root.join("cas"),
    );
    o.jobs = 2;
    o.air_emit = false;
    o.pv_fallback = fallback;
    let fin = RustFinisher::load(&profile.join("G"), "G", CHAIN, o.pulling).unwrap();
    let (t, said) = (tools(all), Mutex::new(Vec::new()));
    let log = |l: &str| said.lock().unwrap().push(l.to_string());
    let env = BuildEnv {
        tools: &t,
        finisher: &fin,
        log: &log,
        cancel: None,
    };
    let rep = build(&o, &env).unwrap();
    assert_eq!(rep.ok, all.len(), "{:?}", rep.failures);
    let img = fs::read(&rep.image).unwrap();
    let files = files_of(&img);
    (img, files, rep, said.into_inner().unwrap())
}

fn json(files: &Files, name: &str) -> Value {
    serde_json::from_str(&files[name]).unwrap()
}

fn is_ours(name: &str) -> bool {
    name.ends_with("_bpv.metal") || name.ends_with("_bm.metal")
}

fn pv_game() -> Vec<Sh> {
    vec![
        sh("vs", &[1, 9], 1),
        sh("vs", &[2, 9], 2),
        sh("ps", &[1], 3),
        sh("ps", &[1, 2], 4),
        sh("ps", &[], 5),
    ]
}

#[test]
fn a_game_with_ldtram_gets_both_libraries_and_the_cache_gives_them_back() {
    let root = scratch("pv-both");
    let all = pv_game();
    let (img, files, _, said) = make(&root, &all, true, "out");
    for s in &all {
        let (k, j) = (s.key(), json(&files, &format!("{}_b.json", s.key())));
        let (bm, bpv) = (
            files.get(&format!("{k}_bm.metal")),
            files.get(&format!("{k}_bpv.metal")),
        );
        if s.stage == "vs" {
            assert_eq!(
                j["pvm"]["locs"],
                serde_json::json!([1, 2]),
                "every attribute of the game's pixel shaders"
            );
            assert_eq!(j["pvm"]["entry_z"], "dm_pvm_z");
            let bm = bm.unwrap();
            assert!(bm.contains("[[mesh]] void dm_pvm(") && bm.contains("[[mesh]] void dm_pvm_z("));
            assert!(bm.contains("float4 dm_pv1_0 [[user(locn67)]]") && bpv.is_none());
        } else if s.locs.is_empty() {
            assert!(bm.is_none() && bpv.is_none() && j.get("per_vertex").is_none());
        } else {
            assert_eq!(j["per_vertex"], serde_json::json!(s.locs));
            assert_eq!(j["per_vertex_lib"], true);
            assert!(files[&format!("{k}_b.metal")].contains("vertex_value<float4> dm_pv1"));
            let bpv = bpv.unwrap();
            assert!(
                !bpv.contains("vertex_value<")
                    && bpv.contains("float4 dm_pv1_2 [[user(locn69), flat]];")
            );
        }
    }
    assert!(!files.keys().any(|n| n.ends_with(".meshsrc")));
    assert!(
        said.iter()
            .any(|l| l.contains("pixel 2 generated; vertex mesh built 2")),
        "{said:?}"
    );
    // from the cache: the same library, no shader made again
    let (again, _, rep, _) = make(&root, &all, true, "out2");
    assert_eq!((rep.cache_hit, rep.cache_miss), (all.len(), 0));
    assert!(
        again == img,
        "a library from the cache is the one that was built"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_game_without_ldtram_and_an_apple10_device_get_no_library() {
    // no such pixel shader: the same library whatever the setting, from the same cache entries
    let root = scratch("pv-none");
    let all = vec![sh("vs", &[1, 9], 1), sh("ps", &[], 3), sh("ps", &[], 5)];
    let (on, files, _, said) = make(&root, &all, true, "on");
    let (off, _, rep, _) = make(&root, &all, false, "off");
    assert!(on == off && !files.keys().any(|n| is_ours(n)));
    assert_eq!(rep.cache_miss, 0, "no digest depends on the setting");
    assert!(!said.iter().any(|l| l.contains("per-vertex")), "{said:?}");
    for (n, t) in &files {
        assert!(
            !n.ends_with(".json") || !(t.contains("pvm") || t.contains("per_vertex")),
            "{n}: {t}"
        );
    }
    let _ = fs::remove_dir_all(&root);

    // an LDTRAM game for an Apple10 GPU: no library, but its pixel shaders say what they read, so that an older GPU given this pack refuses to pair them with a mesh shader
    let root = scratch("pv-apple10");
    let (_, files, _, said) = make(&root, &pv_game(), false, "out");
    assert!(!files.keys().any(|n| is_ours(n)) && !said.iter().any(|l| l.contains("per-vertex")));
    for s in pv_game() {
        let j = json(&files, &format!("{}_b.json", s.key()));
        let reads = s.stage == "ps" && !s.locs.is_empty();
        assert_eq!(
            j.get("per_vertex").cloned(),
            reads.then(|| serde_json::json!(s.locs))
        );
        assert!(j.get("pvm").is_none() && j.get("per_vertex_lib").is_none());
    }
    // the same cache, now for an older GPU: what the entries lack is made
    let (_, files, _, _) = make(&root, &pv_game(), true, "old");
    assert_eq!(files.keys().filter(|n| is_ours(n)).count(), 4);
    let _ = fs::remove_dir_all(&root);
}

fn learn(root: &Path, one: &Sh, lib: &str) -> (LiveOut, Vec<String>) {
    let all = std::slice::from_ref(one);
    let entries: Vec<LiveEntry> = all.iter().map(Sh::entry).collect();
    let tables = root.join(lib);
    for t in [
        "game.tsv",
        "shader_map.tsv",
        "shader_facts.tsv",
        "shader_pairs.tsv",
    ] {
        fs::copy(root.join("profile/G").join(t), tables.join(t)).unwrap();
    }
    let (t, said) = (tools(all), Mutex::new(Vec::new()));
    let log = |l: &str| said.lock().unwrap().push(l.to_string());
    let made = |prof: &Path, id: &str| -> Result<Box<dyn Finisher>, String> {
        Ok(Box::new(RustFinisher::load(
            &prof.join(id),
            id,
            CHAIN,
            false,
        )?))
    };
    let out = live_translate(
        &entries,
        &tables,
        &tables,
        "G",
        &root.join("live"),
        CHAIN,
        &t,
        &made,
        &log,
        None,
        false,
    )
    .unwrap();
    assert!(out.bad.is_empty(), "{:?}", out.bad);
    (out, said.into_inner().unwrap())
}

#[test]
fn a_shader_learned_in_play_works_or_says_why() {
    if !ibuilder_shaderbuild::pvmesh::fallback_wanted() {
        return; // this device's GPU needs none of it
    }
    let root = scratch("pv-live");
    make(&root, &pv_game(), true, "out");
    // a vertex shader gets the mesh library the ones of the game's library have, though no pixel shader comes with it
    let vs = sh("vs", &[1, 2, 9], 11);
    let (out, said) = learn(&root, &vs, "out");
    let j: Value = serde_json::from_slice(&out.files[&format!("{}_b.json", vs.key())]).unwrap();
    assert_eq!(j["pvm"]["locs"], serde_json::json!([1, 2]));
    assert!(out.files.contains_key(&format!("{}_bm.metal", vs.key())));
    assert!(!said.iter().any(|l| l.contains("[RED]")), "{said:?}");
    // a pixel shader whose attributes the library's vertex shaders pass
    let ps = sh("ps", &[2], 12);
    let (out, said) = learn(&root, &ps, "out");
    assert!(out.files.contains_key(&format!("{}_bpv.metal", ps.key())));
    assert!(!said.iter().any(|l| l.contains("[RED]")), "{said:?}");
    // one that reads an attribute none of them passes: translated, and the log says it
    let ps = sh("ps", &[2, 7], 13);
    let (out, said) = learn(&root, &ps, "out");
    assert!(out.files.contains_key(&format!("{}_bpv.metal", ps.key())));
    assert!(
        said.iter()
            .any(|l| l.contains("[RED]") && l.contains(&ps.key()) && l.contains("attribute 7 ")),
        "{said:?}"
    );
    let _ = fs::remove_dir_all(&root);

    // the library of a game without such shaders: a vertex shader learned in play is what it was
    let root = scratch("pv-live-none");
    make(
        &root,
        &[sh("vs", &[1, 9], 1), sh("ps", &[], 3)],
        true,
        "out",
    );
    let (out, _) = learn(&root, &vs, "out");
    assert!(!out.files.keys().any(|n| is_ours(n)));
    assert!(!String::from_utf8_lossy(&out.files[&format!("{}_b.json", vs.key())]).contains("pvm"));
    let _ = fs::remove_dir_all(&root);
}
