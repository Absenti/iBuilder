//! Single-stage cover `vs_pad` padding in `live_translate` (N241):
//! - Game with `# cover: single-stage`: live vertex shaders get the cover's missing `user(locnN)`
//!   outputs (never a hardcoded max), whether the pack holds `.metal`, AIR `.metallib`, or only
//!   cover vertex `_b.json` files (including `ibuilder_libpack`-compressed entries), and the cover
//!   locations enter the CAS digest so stale unpadded entries are never served.
//! - Game without `# cover: single-stage`: byte-for-byte identical to today.
//! - Missing, truncated, or corrupt `b-<chain>.img`: falls back to unpadded without refusing.
mod synth;

use ibuilder_shader::tools::{ShaderTools, ToolRun};
use ibuilder_shaderbuild::finish::{Finished, Finisher, MemShaderInput, OwnFacts};
use ibuilder_shaderbuild::game::{Game, load_pairs};
use ibuilder_shaderbuild::library::{Source, write_image_with_origins};
use ibuilder_shaderbuild::live::{LiveEntry, ids, live_translate};
use ibuilder_shaderbuild::tools::FnTools;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use synth::{CHAIN, scratch};

const BASE_VS_MSL: &str = "\
#include <metal_stdlib>
using namespace metal;
struct main0_out
{
    float4 v0 [[user(locn0)]];
    float4 gl_Position [[position]];
};
vertex main0_out main0()
{
    main0_out out = {};
    out.v0 = float4(1.0);
    out.gl_Position = float4(0.0);
    return out;
}
";

fn nvn2_entry(sph_type: u32, salt: u8) -> LiveEntry {
    let mut ctl = vec![0u8; ids::NVN2_KEY_CTL];
    ctl[..4].copy_from_slice(&ids::CTL_MAGIC);
    ctl[4..8].copy_from_slice(&0xc9u32.to_le_bytes());
    ctl[0x38..0x3c].copy_from_slice(&0x80u32.to_le_bytes());
    ctl[0x40..0x44].copy_from_slice(&0x80u32.to_le_bytes());
    ctl[0x44..0x48].copy_from_slice(&0x90u32.to_le_bytes());
    let mut code = vec![0u8; 0x90];
    code[..4].copy_from_slice(&((sph_type << 10) | 1).to_le_bytes());
    code[0x10] = salt;
    code[0x80..0x90].fill(salt);
    let key = ids::skey(&ctl, &code, (0, 0));
    LiveEntry { key, ctl, code }
}

fn clone_entry(e: &LiveEntry) -> LiveEntry {
    LiveEntry {
        key: e.key.clone(),
        ctl: e.ctl.clone(),
        code: e.code.clone(),
    }
}

fn stub_tools() -> FnTools {
    let xlate = |argv: &[String]| -> ToolRun {
        let jobs: Value = serde_json::from_str(&fs::read_to_string(&argv[0]).unwrap()).unwrap();
        for j in jobs.as_array().unwrap() {
            let k = j["key"].as_str().unwrap();
            let dir = Path::new(&argv[1]);
            fs::write(dir.join(format!("{k}.spv")), b"spv").unwrap();
            fs::write(dir.join(format!("{k}.res.json")), b"{}").unwrap();
        }
        ToolRun::ok()
    };
    FnTools::new(
        Arc::new(xlate),
        Arc::new(|a: &[String]| {
            if a == ["--version"] {
                ToolRun {
                    rc: 0,
                    stdout: "stand-in 1\n".into(),
                    stderr: String::new(),
                }
            } else {
                ToolRun::ok()
            }
        }),
    )
}

/// Minimal finisher that mirrors `ibuilder_shader::finish::finish_partners`: it loads
/// `shader_pairs.tsv` from the live profile folder, queries `partners.locs(ps)` for paired vertex
/// shaders, runs the real `ibuilder_shader::vs::vs_pad`, and records direct-AIR `partner_locs`.
struct PadFinisher {
    pairs: HashMap<String, BTreeSet<String>>,
    calls: Arc<AtomicUsize>,
    direct_seen: Arc<Mutex<Option<BTreeSet<u32>>>>,
}

impl PadFinisher {
    fn load(
        prof: &Path,
        game_id: &str,
        calls: Arc<AtomicUsize>,
        direct_seen: Arc<Mutex<Option<BTreeSet<u32>>>>,
    ) -> Result<Self, String> {
        let gdir = ibuilder_shaderbuild::game::game_dir(prof, game_id);
        let game = Game::load(&gdir)?;
        let pairs = load_pairs(&game, &gdir)?;
        Ok(Self {
            pairs,
            calls,
            direct_seen,
        })
    }
}

impl Finisher for PadFinisher {
    fn fingerprint(&self) -> String {
        "live-cover-pad-finisher-1".into()
    }

    fn own_facts(&self, key: &str) -> Option<OwnFacts<'_>> {
        Some(OwnFacts {
            pairs: self.pairs.get(key),
            bf_want: false,
        })
    }

    fn try_direct_air(
        &self,
        _key: &str,
        job: &Value,
        _c1: &[u8],
        _mem: MemShaderInput<'_>,
        _need_tables: bool,
        partner_locs: Option<&BTreeSet<u32>>,
    ) -> Option<ibuilder_shader::finish::spv_direct::DirectAirPlan> {
        if job.get("stage").and_then(Value::as_str) == Some("vs") {
            *self.direct_seen.lock().unwrap() = partner_locs.cloned();
        }
        None
    }

    fn finish(
        &self,
        key: &str,
        _work: &Path,
        job: &mut Value,
        _c1: &[u8],
        _tools: &dyn ShaderTools,
        paired_locs: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let stage = job.get("stage").and_then(Value::as_str).unwrap_or("");
        if stage == "vs" {
            let (msl, pad) = if let Some(ps_set) = self.pairs.get(key) {
                let mut want = BTreeSet::new();
                for ps in ps_set {
                    if let Some(locs) = paired_locs(ps) {
                        want.extend(locs);
                    }
                }
                ibuilder_shader::vs::vs_pad(BASE_VS_MSL, &want)
            } else {
                (BASE_VS_MSL.to_string(), Vec::new())
            };
            let json = serde_json::json!({ "vs_pad": pad }).to_string();
            Finished {
                status: "ok".into(),
                outputs: vec![
                    (format!("{key}_b.metal"), msl.into_bytes()),
                    (format!("{key}_b.json"), json.into_bytes()),
                ],
                ..Finished::default()
            }
        } else {
            Finished {
                status: "ok".into(),
                outputs: vec![
                    (
                        format!("{key}_b.metal"),
                        b"fragment float4 main0() { return float4(1.0); }\n".to_vec(),
                    ),
                    (format!("{key}_b.json"), b"{}\n".to_vec()),
                ],
                ..Finished::default()
            }
        }
    }
}

fn write_pack_image(pack_dir: &Path, files: Vec<(&str, Vec<u8>)>, lib_pack: bool) {
    let items = files
        .into_iter()
        .map(|(n, b)| (n.to_string(), Source::Bytes(b)))
        .collect();
    write_image_with_origins(
        items,
        &pack_dir.join(format!("b-{CHAIN}.img")),
        None,
        lib_pack,
    )
    .unwrap();
}

fn run_live(
    entries: &[LiveEntry],
    tables: &Path,
    work: &Path,
    cas: Option<&Path>,
    air_emit: bool,
) -> (
    ibuilder_shaderbuild::live::LiveOut,
    usize,
    Option<BTreeSet<u32>>,
) {
    let tools = stub_tools();
    let calls = Arc::new(AtomicUsize::new(0));
    let direct_seen = Arc::new(Mutex::new(None));
    let c2 = Arc::clone(&calls);
    let d2 = Arc::clone(&direct_seen);
    let make = move |prof: &Path, gid: &str| -> Result<Box<dyn Finisher + '_>, String> {
        Ok(Box::new(PadFinisher::load(
            prof,
            gid,
            Arc::clone(&c2),
            Arc::clone(&d2),
        )?))
    };
    let log = |_: &str| {};
    let t: &dyn ShaderTools = &tools;
    let out = live_translate(
        entries, tables, tables, "G", work, CHAIN, t, &make, &log, cas, air_emit,
    )
    .unwrap();
    let seen = direct_seen.lock().unwrap().clone();
    (out, calls.load(Ordering::SeqCst), seen)
}

fn vs_pad_of(out: &ibuilder_shaderbuild::live::LiveOut, key: &str) -> Vec<u32> {
    let raw = out
        .files
        .get(&format!("{key}_b.json"))
        .expect("vs _b.json present");
    let v: Value = serde_json::from_slice(raw).unwrap();
    v["vs_pad"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_u64().unwrap() as u32)
        .collect()
}

fn init_tables(dir: &Path, shader_pairs: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("game.tsv"), "title_id\tG\n").unwrap();
    fs::write(
        dir.join("shader_map.tsv"),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\n",
    )
    .unwrap();
    fs::write(dir.join("shader_facts.tsv"), "").unwrap();
    fs::write(dir.join("shader_pairs.tsv"), shader_pairs).unwrap();
}

fn cover_ps_msl(locs: &[u32]) -> Vec<u8> {
    let mut s = String::from("// cover pixel shader padding test\nstruct main0_in {\n");
    for l in locs {
        s.push_str(&format!("    float4 a{l} [[user(locn{l})]];\n"));
    }
    // Repeat comment so ibuilder_libpack actually LZ4-compresses this entry (>= 256 bytes).
    s.push_str("};\nfragment float4 main0(main0_in in [[stage_in]]) { return float4(0.0); }\n");
    for _ in 0..8 {
        s.push_str("// compressible padding line for libpack lz4 coverage\n");
    }
    s.into_bytes()
}

#[test]
fn single_stage_metal_cover_pads_live_vs_and_invalidates_cas() {
    let root = scratch("live-cover-metal");
    let tables = root.join("pack");
    let cas = root.join("cas");
    let ps_cover = "aaaaaaaaaaaaaaaa";
    let vs_existing = "bbbbbbbbbbbbbbbb";
    init_tables(
        &tables,
        &format!(
            "# kind: evidence\n\
             # cover: single-stage padding pairs (for vertex output padding only; skipped by pso_offline.py and pso_prebuild)\n\
             {vs_existing}\t{ps_cover}\n"
        ),
    );
    let vs = nvn2_entry(1, 0x11);
    let ps = nvn2_entry(5, 0x22);

    // 1. Before pack image exists: falls back cleanly to unpadded and populates the shared CAS.
    let (out0, calls0, _) = run_live(
        &[clone_entry(&vs), clone_entry(&ps)],
        &tables,
        &root.join("w0"),
        Some(&cas),
        false,
    );
    assert!(out0.bad.is_empty(), "{:?}", out0.bad);
    assert_eq!(out0.ok.get(&vs.key).map(String::as_str), Some("vertex"));
    assert_eq!(out0.ok.get(&ps.key).map(String::as_str), Some("pixel"));
    assert_eq!(calls0, 2);
    assert_eq!(vs_pad_of(&out0, &vs.key), Vec::<u32>::new());

    // 2. Compressed pack with cover PS reading locn0, locn2, locn5:
    //    VS already writes locn0, so vs_pad must be [2, 5] only (not 0, not a fixed max),
    //    and CAS must NOT serve the unpadded entry from step 1 (PS is still a CAS hit).
    write_pack_image(
        &tables,
        vec![(&format!("{ps_cover}_b.metal"), cover_ps_msl(&[0, 2, 5]))],
        true,
    );
    let (out1, calls1, _) = run_live(
        &[clone_entry(&vs), clone_entry(&ps)],
        &tables,
        &root.join("w1"),
        Some(&cas),
        false,
    );
    assert!(out1.bad.is_empty(), "{:?}", out1.bad);
    assert_eq!(
        calls1, 1,
        "only VS must miss CAS; PS digest stays unchanged"
    );
    assert_eq!(vs_pad_of(&out1, &vs.key), vec![2, 5]);
    let vs_msl = String::from_utf8(out1.files[&format!("{}_b.metal", vs.key)].clone()).unwrap();
    assert!(vs_msl.contains("dm_pad2 [[user(locn2)]]"), "{vs_msl}");
    assert!(vs_msl.contains("dm_pad5 [[user(locn5)]]"), "{vs_msl}");
    assert!(!vs_msl.contains("dm_pad0"), "{vs_msl}");

    // 3. Same pack again: CAS hit for both shaders.
    let (out2, calls2, _) = run_live(
        &[clone_entry(&vs), clone_entry(&ps)],
        &tables,
        &root.join("w2"),
        Some(&cas),
        false,
    );
    assert_eq!(calls2, 0, "identical cover must hit CAS");
    assert_eq!(vs_pad_of(&out2, &vs.key), vec![2, 5]);

    // 4. Cover grows to include locn7: CAS digest changes and re-pads with [2, 5, 7].
    write_pack_image(
        &tables,
        vec![(&format!("{ps_cover}_b.metal"), cover_ps_msl(&[0, 2, 5, 7]))],
        true,
    );
    let (out3, calls3, _) = run_live(
        &[clone_entry(&vs)],
        &tables,
        &root.join("w3"),
        Some(&cas),
        false,
    );
    assert_eq!(calls3, 1, "changed cover set must invalidate CAS digest");
    assert_eq!(vs_pad_of(&out3, &vs.key), vec![2, 5, 7]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn single_stage_air_metallib_and_vs_json_fallback_pad_live_vs() {
    let root = scratch("live-cover-air");
    let tables = root.join("pack");
    let ps_cover = "1111111111111111";
    let vs1 = "2222222222222222";
    let vs2 = "3333333333333333";
    init_tables(
        &tables,
        &format!(
            "# kind: evidence\n\
             # cover: single-stage padding pairs (for vertex output padding only; skipped by pso_offline.py and pso_prebuild)\n\
             {vs1}\t{ps_cover}\n\
             {vs2}\t{ps_cover}\n"
        ),
    );
    let vs = nvn2_entry(1, 0x33);

    // Subcase A: AIR pack with only <ps>_b.metallib (no _b.metal).
    let mut mtlb = b"MTLB\x00\x00\x02\x00".to_vec();
    mtlb.extend_from_slice(
        b"air.fragment_input\0user(locn0)user(locn1)user(locn4)user(locn70)ENDT",
    );
    write_pack_image(
        &tables,
        vec![
            (&format!("{ps_cover}_b.metallib"), mtlb),
            (
                &format!("{ps_cover}_b.json"),
                b"{\"route\":\"B\"}\n".to_vec(),
            ),
        ],
        true,
    );
    let (out_air, _, direct_seen) = run_live(
        &[clone_entry(&vs)],
        &tables,
        &root.join("w_air"),
        None,
        true,
    );
    assert!(out_air.bad.is_empty(), "{:?}", out_air.bad);
    // 70: a legacy colour, past the 32 generic attributes, padded as the build pads it
    assert_eq!(vs_pad_of(&out_air, &vs.key), vec![1, 4, 70]);
    assert_eq!(
        direct_seen,
        Some(BTreeSet::from([0, 1, 4, 70])),
        "direct AIR path must also receive the cover locations"
    );

    // Subcase B: fallback when neither <ps>_b.metal nor <ps>_b.metallib is in the image:
    // union of `vs_pad` across cover vertex shaders' compressed `_b.json`.
    let pad_text = "x".repeat(400);
    let j1 = serde_json::json!({ "vs_pad": [0, 3], "pad": pad_text }).to_string();
    let j2 = serde_json::json!({ "vs_pad": [3, 6], "pad": pad_text }).to_string();
    write_pack_image(
        &tables,
        vec![
            (&format!("{vs1}_b.json"), j1.into_bytes()),
            (&format!("{vs2}_b.json"), j2.into_bytes()),
        ],
        true,
    );
    let (out_json, _, _) = run_live(
        &[clone_entry(&vs)],
        &tables,
        &root.join("w_json"),
        None,
        false,
    );
    assert!(out_json.bad.is_empty(), "{:?}", out_json.bad);
    assert_eq!(vs_pad_of(&out_json, &vs.key), vec![3, 6]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn game_without_single_stage_cover_is_byte_identical() {
    let root = scratch("live-no-cover");
    let tables_no_img = root.join("pack_no_img");
    let tables_with_img = root.join("pack_with_img");
    let ps_pair = "4444444444444444";
    let vs_pair = "5555555555555555";
    let pairs = format!("# kind: evidence\n{vs_pair}\t{ps_pair}\n");
    init_tables(&tables_no_img, &pairs);
    init_tables(&tables_with_img, &pairs);
    write_pack_image(
        &tables_with_img,
        vec![(&format!("{ps_pair}_b.metal"), cover_ps_msl(&[0, 1, 2, 3]))],
        true,
    );
    let vs = nvn2_entry(1, 0x44);

    let (a, _, _) = run_live(
        &[clone_entry(&vs)],
        &tables_no_img,
        &root.join("wa"),
        None,
        false,
    );
    let (b, _, _) = run_live(
        &[clone_entry(&vs)],
        &tables_with_img,
        &root.join("wb"),
        None,
        false,
    );
    assert!(a.bad.is_empty() && b.bad.is_empty());
    assert_eq!(vs_pad_of(&a, &vs.key), Vec::<u32>::new());
    assert_eq!(
        a.files, b.files,
        "a game without # cover: single-stage must produce byte-identical outputs"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unreadable_or_corrupt_pack_never_refuses_live_shader() {
    let root = scratch("live-corrupt-pack");
    let tables = root.join("pack");
    let ps_cover = "6666666666666666";
    let vs_existing = "7777777777777777";
    init_tables(
        &tables,
        &format!(
            "# cover: single-stage padding pairs\n\
             {vs_existing}\t{ps_cover}\n"
        ),
    );
    let vs = nvn2_entry(1, 0x55);
    let img_path = tables.join(format!("b-{CHAIN}.img"));

    // 1. Missing pack image.
    let (out, _, _) = run_live(&[clone_entry(&vs)], &tables, &root.join("w1"), None, false);
    assert!(out.bad.is_empty() && out.ok.contains_key(&vs.key));
    assert_eq!(vs_pad_of(&out, &vs.key), Vec::<u32>::new());

    // 2. Non-DMROMFS1 garbage bytes.
    fs::write(&img_path, b"not a valid romfs image").unwrap();
    let (out, _, _) = run_live(&[clone_entry(&vs)], &tables, &root.join("w2"), None, false);
    assert!(out.bad.is_empty() && out.ok.contains_key(&vs.key));
    assert_eq!(vs_pad_of(&out, &vs.key), Vec::<u32>::new());

    // 3. Valid DMROMFS1 magic with out-of-bounds index offset.
    let mut bad_head = Vec::new();
    bad_head.extend_from_slice(b"DMROMFS1");
    bad_head.extend_from_slice(&u64::MAX.to_le_bytes());
    bad_head.extend_from_slice(&64u64.to_le_bytes());
    bad_head.extend_from_slice(&2u64.to_le_bytes());
    fs::write(&img_path, &bad_head).unwrap();
    let (out, _, _) = run_live(&[clone_entry(&vs)], &tables, &root.join("w3"), None, false);
    assert!(out.bad.is_empty() && out.ok.contains_key(&vs.key));
    assert_eq!(vs_pad_of(&out, &vs.key), Vec::<u32>::new());

    // 4. Valid DMROMFS1 containing a corrupt DMLZ4 record (overwritten in place on disk).
    let marker = vec![b'X'; 48];
    write_pack_image(
        &tables,
        vec![(&format!("{ps_cover}_b.metal"), marker.clone())],
        false,
    );
    let mut raw_img = fs::read(&img_path).unwrap();
    let pos = memchr::memmem::find(&raw_img, &marker).expect("marker in image");
    let mut bad_lz4 = ibuilder_libpack::MAGIC.to_vec();
    bad_lz4.extend_from_slice(&1024u32.to_le_bytes());
    bad_lz4.extend_from_slice(&[0u8; 4]);
    bad_lz4.extend_from_slice(&[0xffu8; 32]);
    assert_eq!(bad_lz4.len(), marker.len());
    raw_img[pos..pos + bad_lz4.len()].copy_from_slice(&bad_lz4);
    fs::write(&img_path, &raw_img).unwrap();
    let (out, _, _) = run_live(&[clone_entry(&vs)], &tables, &root.join("w4"), None, false);
    assert!(out.bad.is_empty() && out.ok.contains_key(&vs.key));
    assert_eq!(vs_pad_of(&out, &vs.key), Vec::<u32>::new());

    let _ = fs::remove_dir_all(&root);
}

/// The Metal text of a shader the library holds as a converted `.metallib` that Metal refused: padded as its library says, `.metal` alone, and refused when it is not of the reflection the game uses
#[test]
fn the_text_of_a_refused_library_agrees_with_its_reflection() {
    let root = scratch("live-text");
    let (tables, learned) = (root.join("pack"), root.join("learned"));
    init_tables(&tables, "");
    fs::remove_file(tables.join("shader_pairs.tsv")).unwrap(); // a game may keep its pairs elsewhere
    fs::create_dir_all(&learned).unwrap();
    let (vs, ps) = (nvn2_entry(1, 0x31), nvn2_entry(5, 0x32));
    let run = |entries: &[&LiveEntry]| {
        let tools = stub_tools();
        let make = |prof: &Path, gid: &str| -> Result<Box<dyn Finisher + '_>, String> {
            Ok(Box::new(PadFinisher::load(
                prof,
                gid,
                Arc::default(),
                Arc::default(),
            )?))
        };
        let entries: Vec<LiveEntry> = entries.iter().map(|e| clone_entry(e)).collect();
        ibuilder_shaderbuild::live::live_text(
            &entries,
            &tables,
            &tables,
            "G",
            &root.join("w"),
            CHAIN,
            &tools,
            &make,
            &|_: &str| {},
            None,
            &learned,
        )
        .unwrap()
    };
    let refl =
        |more: &str| format!("{{\"vs_pad\": [2, 5]{more}}}\n{}", " ".repeat(400)).into_bytes();

    let out = run(&[&vs]);
    assert!(out.ok.is_empty() && out.files.is_empty());
    assert_eq!(out.bad[&vs.key], "its library has no reflection");

    // the library's own reflection, compressed as the app keeps it; the pixel shader was learned in play
    write_pack_image(
        &tables,
        vec![(
            &format!("{}_b.json", vs.key),
            refl(", \"source\": \"x\", \"pull\": {}"),
        )],
        true,
    );
    fs::write(learned.join(format!("{}_b.json", ps.key)), b"{}").unwrap();
    let out = run(&[&vs, &ps]);
    assert!(out.bad.is_empty(), "{:?}", out.bad);
    assert_eq!(out.ok[&vs.key], "vertex");
    assert_eq!(out.ok[&ps.key], "pixel");
    let names: Vec<&str> = out.files.keys().map(String::as_str).collect();
    let mut want = [format!("{}_b.metal", vs.key), format!("{}_b.metal", ps.key)];
    want.sort();
    assert_eq!(names, want, "no reflection, no library");
    let text = String::from_utf8(out.files[&format!("{}_b.metal", vs.key)].clone()).unwrap();
    for (loc, there) in [(0, true), (2, true), (3, false), (5, true)] {
        assert_eq!(
            text.contains(&format!("user(locn{loc})")),
            there,
            "locn{loc}"
        );
    }

    // a reflection the text does not agree with: the game would fill its buffers for another shader
    write_pack_image(
        &tables,
        vec![(&format!("{}_b.json", vs.key), refl(", \"bindings\": [1]"))],
        true,
    );
    let out = run(&[&vs]);
    assert!(out.ok.is_empty() && out.files.is_empty());
    assert!(out.bad[&vs.key].contains("(bindings)"), "{:?}", out.bad);
    let _ = fs::remove_dir_all(&root);
}
