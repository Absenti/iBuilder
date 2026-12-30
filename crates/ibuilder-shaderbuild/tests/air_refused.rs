//! A shader whose converted library Metal refused on the device (`BuildOptions::air_refused`) is kept as Metal text by the next build, alone: the others come from the cache as they were, one that is
//! the same program under another key too, and a build that is not told of it converts it again. A synthetic game: no engine, no game data.
mod synth;

use ibuilder_shader::romfs::Image;
use ibuilder_shader::tools::ShaderTools;
use ibuilder_shaderbuild::build::{AIR_FALLBACK_TSV, AIR_REFUSED};
use ibuilder_shaderbuild::finish::{Finished, Finisher, OwnFacts};
use ibuilder_shaderbuild::{BuildEnv, BuildOptions, BuildReport, build};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const GAME: &str = "0100000000000003";
const N: usize = 5;

/// An empty fragment shader
fn spirv() -> Vec<u8> {
    let ins = |op: u32, ops: &[u32]| -> Vec<u32> {
        [&[((ops.len() as u32 + 1) << 16) | op], ops].concat()
    };
    let words = [
        vec![0x0723_0203, 0x0001_0000, 0, 16, 0],
        ins(17, &[1]),                    // Capability Shader
        ins(14, &[0, 1]),                 // MemoryModel Logical GLSL450
        ins(15, &[4, 2, 0x6e69_616d, 0]), // EntryPoint Fragment %2 "main"
        ins(16, &[2, 7]),                 // OriginUpperLeft
        ins(19, &[10]),                   // void
        ins(33, &[11, 10]),               // void()
        ins(54, &[10, 2, 0, 11]),         // Function
        ins(248, &[12]),                  // Label
        ins(253, &[]),                    // Return
        ins(56, &[]),                     // FunctionEnd
    ];
    words
        .concat()
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect()
}

struct Fin;
impl Finisher for Fin {
    fn fingerprint(&self) -> String {
        "air-refused-1".into()
    }
    fn own_facts(&self, _key: &str) -> Option<OwnFacts<'_>> {
        Some(OwnFacts {
            pairs: None,
            bf_want: false,
        })
    }
    fn relabel_reflection(&self, json: &[u8], _from: &str, _to: &str) -> Option<Vec<u8>> {
        Some(json.to_vec())
    }
    fn finish(
        &self,
        key: &str,
        _work: &Path,
        _job: &mut Value,
        _c1: &[u8],
        _tools: &dyn ShaderTools,
        _paired: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        Finished {
            status: "ok".into(),
            outputs: vec![
                (
                    format!("{key}_b.metal"),
                    b"fragment void main0() {}\n".to_vec(),
                ),
                (format!("{key}_b.json"), b"{}\n".to_vec()),
            ],
            final_spv: Some(spirv()),
            ..Finished::default()
        }
    }
}

/// `N` pixel shaders of one program: the control byte nobody reads is what makes their keys
fn write_game(root: &Path) {
    synth::write_game(root, GAME, N);
    let mut bin = Vec::new();
    for i in 0..N {
        let key = synth::key_of(i);
        bin.extend(b"BTCDBTCD");
        bin.extend((0..8).map(|b| u8::from_str_radix(&key[2 * b..2 * b + 2], 16).unwrap()));
        bin.extend([0u8; 0x28]);
        bin.extend([b'x'; 0x70]);
        let mut ctl = vec![0u8; 0x800];
        ctl[..4].copy_from_slice(&[0x34, 0x12, 0x76, 0x98]);
        ctl[0x7f0] = i as u8;
        bin.extend(ctl);
    }
    fs::write(root.join("pkg/ps_main.bin"), bin).unwrap();
}

fn run(
    root: &Path,
    out: &str,
    cas: &str,
    refused: &[usize],
) -> (BuildReport, BTreeMap<String, Vec<u8>>, String) {
    let mut o = BuildOptions::new(
        &root.join("pkg"),
        &root.join("profile"),
        GAME,
        &root.join(out),
        synth::CHAIN,
        &root.join(cas),
    );
    o.jobs = 1; // the refused shader of the last case is then the first of its group
    o.follow_stop = false;
    o.air_emit = true;
    o.cache_keep = true;
    o.lib_pack = false;
    o.air_refused = refused.iter().map(|i| synth::key_of(*i)).collect();
    let tools = synth::tools(0);
    let r = build(
        &o,
        &BuildEnv {
            tools: &tools,
            finisher: &Fin,
            log: &|_| {},
            cancel: None,
        },
    )
    .unwrap();
    let bytes = fs::read(&r.image).unwrap();
    let img = Image::open(&bytes).unwrap();
    let files = img
        .files
        .iter()
        .map(|f| (f.name.clone(), img.bytes(f).to_vec()))
        .collect();
    let why = fs::read_to_string(root.join(out).join(AIR_FALLBACK_TSV)).unwrap();
    (r, files, why)
}

#[test]
fn a_refused_shader_is_kept_as_text_and_no_other_changes() {
    let root = synth::scratch("air-refused");
    write_game(&root);
    let (first, air, _) = run(&root, "out1", "cas", &[]);
    assert_eq!((first.air_emitted, first.air_fallback), (N, 0));

    let (told, text, why) = run(&root, "out2", "cas", &[1]);
    let (lib, metal) = (
        format!("{}_b.metallib", synth::key_of(1)),
        format!("{}_b.metal", synth::key_of(1)),
    );
    assert_eq!((told.air_emitted, told.air_fallback), (N - 1, 1));
    assert_eq!(
        (told.cache_hit, told.cache_miss),
        (N - 1, 1),
        "the others come from the cache"
    );
    assert_eq!(text[&metal], b"fragment void main0() {}\n");
    assert!(!text.contains_key(&lib), "one file of the shader, not two");
    let others = |m: &BTreeMap<String, Vec<u8>>| {
        let mut m = m.clone();
        m.retain(|n, _| *n != lib && *n != metal);
        m
    };
    assert_eq!(others(&air), others(&text));
    let row = format!("core\t{AIR_REFUSED}\t1\t{}", synth::key_of(1));
    assert!(why.lines().any(|l| l == row), "{why}");

    // told again: nothing to do; not told any more (another AIR compiler has no such list): converted as before
    let (again, same, _) = run(&root, "out3", "cas", &[1]);
    assert_eq!(again.cache_miss, 0);
    assert_eq!(same, text);
    let (back, all, _) = run(&root, "out4", "cas", &[]);
    assert_eq!(back.cache_miss, 0);
    assert_eq!(all, air);

    // nothing in the cache, and the refused shader is the first made of five that are the same program: its text is its own
    let (fresh, own, _) = run(&root, "out5", "cas5", &[0]);
    assert_eq!((fresh.air_emitted, fresh.air_fallback), (N - 1, 1));
    assert!(own.contains_key(&format!("{}_b.metal", synth::key_of(0))));
    let _ = fs::remove_dir_all(&root);
}
