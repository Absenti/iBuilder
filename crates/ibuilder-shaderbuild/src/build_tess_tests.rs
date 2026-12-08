//! The AIR path's hull and domain shaders against the MSL path's on the GPU (macOS): Bayonetta 3's unique hull and domain
//! shaders (ibuilder-air `tests/fixtures/tess`: the SPIR-V the AIR emitter takes, the reference `<key>_b.metal` and
//! `<key>_b.json` of the shader chain) go through `try_emit_air_for_shader` as the build runs it, then both libraries run
//! as `nvn_tess.inc` runs them, on the same inputs and the same argument-buffer resources: the hull writes the same factors,
//! control points and patch outputs, the domain's capture entry the same outputs for every corner of the patches' lists.
use super::{air_ineligible_reason, try_emit_air_for_shader};
#[cfg(target_os = "macos")]
use ibuilder_air::{OracleTessBuf, OracleTessRun, oracle_run_tess, oracle_verify_pso};
use serde_json::{Value, json};

/// The real games' shaders of these tests, from the folder `IBUILDER_TESS_FIXTURES` names: `<key>.spv` (the SPIR-V the AIR
/// emitter takes), `<key>_b.metal` and `<key>_b.json` (the shader chain's MSL and reflection). They are a game's shaders,
/// transformed, so the repository does not carry them (README, scripts/check-forbidden-files.sh): unset, the tests say so and
/// pass. The synthetic hull and domain of ibuilder-air's tess.rs tests are always run.
/// Returns the hull keys and the domain keys (by the reflection's stage).
fn fixture_keys(test: &str) -> Option<(Vec<String>, Vec<String>)> {
    let Some(dir) = fixtures_dir() else {
        eprintln!(
            "{test}: SKIP: IBUILDER_TESS_FIXTURES is not set (a folder of <key>.spv, <key>_b.metal, <key>_b.json of real hull/domain shaders)"
        );
        return None;
    };
    let (mut hs, mut ds) = (Vec::new(), Vec::new());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("IBUILDER_TESS_FIXTURES={dir}: {e}"))
        .filter_map(|e| {
            e.ok()?
                .file_name()
                .to_str()?
                .strip_suffix(".spv")
                .map(str::to_string)
        })
        .collect();
    names.sort();
    for key in names {
        match fixture(&key).refl["stage"].as_str() {
            Some("hs") => hs.push(key),
            Some("ds") => ds.push(key),
            _ => {}
        }
    }
    assert!(
        !hs.is_empty() || !ds.is_empty(),
        "IBUILDER_TESS_FIXTURES={dir}: no hull or domain shader"
    );
    Some((hs, ds))
}

fn fixtures_dir() -> Option<String> {
    std::env::var("IBUILDER_TESS_FIXTURES").ok()
}

struct Fixture {
    spv: Vec<u8>,
    metal: String,
    refl: Value,
}

fn fixture(key: &str) -> Fixture {
    let dir = fixtures_dir().unwrap();
    let rd = |ext: &str| {
        std::fs::read(format!("{dir}/{key}{ext}"))
            .unwrap_or_else(|e| panic!("{dir}/{key}{ext}: {e}"))
    };
    Fixture {
        spv: rd(".spv"),
        metal: String::from_utf8(rd("_b.metal")).unwrap(),
        refl: serde_json::from_slice(&rd("_b.json")).unwrap(),
    }
}

/// The `.metallib` the build writes for the shader
#[cfg(target_os = "macos")]
fn emit(key: &str, stage: &str, f: &Fixture) -> Vec<u8> {
    let mut outs = vec![(format!("{key}_b.metal"), f.metal.as_bytes().to_vec())];
    try_emit_air_for_shader(key, stage, &f.spv, &[], Some(&f.refl), &mut outs, None)
        .unwrap_or_else(|e| panic!("{key}: AIR refused: {e}"));
    assert_eq!(outs[0].0, format!("{key}_b.metallib"));
    outs.swap_remove(0).1
}

#[cfg(target_os = "macos")]
struct Rng(u32);
#[cfg(target_os = "macos")]
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn float(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.next() >> 8) as f32 / 16_777_216.0 * (hi - lo)
    }
}

#[cfg(target_os = "macos")]
fn f32_words(n: usize, rng: &mut Rng, lo: f32, hi: f32) -> Vec<u8> {
    (0..n)
        .flat_map(|_| rng.float(lo, hi).to_le_bytes())
        .collect()
}

#[cfg(target_os = "macos")]
fn half_to_f32(h: u16) -> f32 {
    let (s, e, m) = (
        (h >> 15) as u32,
        ((h >> 10) & 0x1f) as i32,
        (h & 0x3ff) as u32,
    );
    let v = if e == 0 {
        m as f32 / 1024.0 * 2f32.powi(-14)
    } else if e == 31 {
        if m == 0 { f32::INFINITY } else { f32::NAN }
    } else {
        (1.0 + m as f32 / 1024.0) * 2f32.powi(e - 15)
    };
    if s == 1 { -v } else { v }
}

/// Two GPU results agree: bit-equal, or close floats (relaxed math: the AIR and the MSL compilers schedule the same
/// arithmetic differently)
#[cfg(target_os = "macos")]
fn close(a: f32, b: f32, tol: f32) -> bool {
    a.to_bits() == b.to_bits()
        || (a.is_nan() && b.is_nan())
        || (a - b).abs() <= tol * b.abs().max(1.0)
}

#[cfg(target_os = "macos")]
fn compare_words(what: &str, got: &[u8], want: &[u8], tol: f32) -> usize {
    assert_eq!(got.len(), want.len());
    let mut written = 0;
    for (i, (g, w)) in got
        .as_chunks::<4>()
        .0
        .iter()
        .zip(want.as_chunks::<4>().0)
        .enumerate()
    {
        let (g, w) = (u32::from_le_bytes(*g), u32::from_le_bytes(*w));
        assert!(
            close(f32::from_bits(g), f32::from_bits(w), tol),
            "{what}: word {i}: AIR {g:#x} ({}) MSL {w:#x} ({})",
            f32::from_bits(g),
            f32::from_bits(w)
        );
        if w != SENTINEL {
            written += 1;
        }
    }
    written
}

#[cfg(target_os = "macos")]
const SENTINEL: u32 = 0x7fc0_dead;

#[cfg(target_os = "macos")]
fn sentinel(bytes: usize) -> Vec<u8> {
    (0..bytes / 4)
        .flat_map(|_| SENTINEL.to_le_bytes())
        .collect()
}

/// The hull as nvn_tess.inc dispatches it: one threadgroup a patch of max(ps, out_cp) threads, the patch's input control
/// points as indices (buffer 24) into the vertex shader's 144-word capture records (25), {ps, np} at 29; the factors (26),
/// patch outputs (27) and output control points (28) compared
#[cfg(target_os = "macos")]
#[test]
fn gpu_hulls_match_msl() {
    let Some((hulls, _)) = fixture_keys("gpu_hulls_match_msl") else {
        return;
    };
    for key in &hulls {
        let f = fixture(key);
        let air = emit(key, "hs", &f);
        let tess = &f.refl["tess"];
        let out_cp = tess["out_cp"].as_u64().unwrap() as u32;
        let in_bytes = tess["in_bytes"].as_u64().unwrap() as u32;
        for (ps, seed) in [(3u32, 1u32), (4, 2), (1, 3), (5, 4)] {
            let np = 6u32;
            let records = 16u32;
            let mut rng = Rng(0x9e37_79b9
                ^ seed.wrapping_mul(0x85eb_ca6b)
                ^ u32::from_str_radix(&key[..8], 16).unwrap());
            let tidx: Vec<u8> = (0..np * ps)
                .flat_map(|_| (rng.next() % records).to_le_bytes())
                .collect();
            let tcap = f32_words((records * 144) as usize, &mut rng, -2.0, 2.0);
            let params: Vec<u8> = [ps, np, 0, 0]
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect();
            let bufs = || {
                vec![
                    OracleTessBuf {
                        index: 24,
                        data: tidx.clone(),
                        out: false,
                        addr_of: None,
                    },
                    OracleTessBuf {
                        index: 25,
                        data: tcap.clone(),
                        out: false,
                        addr_of: None,
                    },
                    OracleTessBuf {
                        index: 26,
                        data: sentinel((np * 12) as usize),
                        out: true,
                        addr_of: None,
                    },
                    OracleTessBuf {
                        index: 27,
                        data: sentinel((np * 32 * 16) as usize),
                        out: true,
                        addr_of: None,
                    },
                    OracleTessBuf {
                        index: 28,
                        data: sentinel((np * out_cp * 33 * 16) as usize),
                        out: true,
                        addr_of: None,
                    },
                    OracleTessBuf {
                        index: 29,
                        data: params.clone(),
                        out: false,
                        addr_of: None,
                    },
                ]
            };
            let run = OracleTessRun::Kernel {
                groups: np,
                threads: ps.max(out_cp),
                tg_mem: ps * in_bytes,
            };
            let mut want = bufs();
            oracle_run_tess(Err(&f.metal), "main0", run, &mut want, seed)
                .unwrap_or_else(|e| panic!("{key} MSL: {e}"));
            let mut got = bufs();
            oracle_run_tess(Ok(&air), "main0", run, &mut got, seed)
                .unwrap_or_else(|e| panic!("{key} AIR: {e}"));
            // the factors: halves
            let halves = |b: &[u8]| -> Vec<f32> {
                b.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| half_to_f32(u16::from_le_bytes(*c)))
                    .collect()
            };
            let (gl, wl) = (halves(&got[2].data), halves(&want[2].data));
            for (i, (g, w)) in gl.iter().zip(&wl).enumerate() {
                assert!(
                    close(*g, *w, 2e-3),
                    "{key} ps={ps}: factor {i}: AIR {g} MSL {w}"
                );
            }
            assert!(
                wl.iter()
                    .any(|x| x.to_bits() != half_to_f32(0xdead).to_bits()),
                "{key}: no factor written"
            );
            compare_words(
                &format!("{key} ps={ps} patch"),
                &got[3].data,
                &want[3].data,
                1e-4,
            );
            let n = compare_words(
                &format!("{key} ps={ps} cp"),
                &got[4].data,
                &want[4].data,
                1e-4,
            );
            assert!(
                n >= (np * out_cp * 4) as usize,
                "{key} ps={ps}: only {n} control point words written"
            );
        }
    }
}

/// TESS_MSL's dm_tcount for each patch's factors, from the MSL path's own text
#[cfg(target_os = "macos")]
fn tess_counts(levels: &[u8], lmax: f32, md: u32) -> Vec<u32> {
    let t = include_str!("../../ibuilder-shader/src/finish/tess_text.rs");
    let a = t.find("pub const TESS_MSL: &str = r#####\"").unwrap()
        + "pub const TESS_MSL: &str = r#####\"".len();
    let b = a + t[a..].find("\"#####").unwrap();
    let msl = format!(
        "#include <metal_stdlib>\nusing namespace metal;\n{}\nkernel void k(device const half* L [[buffer(1)]], device uint* o [[buffer(2)]], uint i [[thread_position_in_grid]])\n{{\n    o[i] = dm_tcount(L + 6u * i, {lmax:?}f, {md}u);\n}}\n",
        &t[a..b]
    );
    let np = levels.len() / 12;
    let mut bufs = vec![
        OracleTessBuf {
            index: 1,
            data: levels.to_vec(),
            out: false,
            addr_of: None,
        },
        OracleTessBuf {
            index: 2,
            data: vec![0; np * 4],
            out: true,
            addr_of: None,
        },
    ];
    oracle_run_tess(
        Err(&msl),
        "k",
        OracleTessRun::Kernel {
            groups: np as u32,
            threads: 1,
            tg_mem: 0,
        },
        &mut bufs,
        0,
    )
    .unwrap();
    bufs[1]
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// The domain as nvn_tess.inc draws it, through its capture entry `main0_gs` (what runs when a geometry shader follows,
/// and the one entry whose outputs a test can read): vertex `v` is corner `v % 6` of list entry `v / 6`, the hull's
/// control points, patch outputs and factors in `dm_tbuf` (14) at the offsets of `dm_tinfo` (15); every output word of
/// every vertex compared. `main0` and `main0_z` must make pipelines.
#[cfg(target_os = "macos")]
#[test]
fn gpu_domains_match_msl() {
    const H: [u16; 6] = [0x3c00, 0x4100, 0x4200, 0x4440, 0x4700, 0x4500]; // 1, 2.5, 3, 4.25, 7, 5
    let Some((_, domains)) = fixture_keys("gpu_domains_match_msl") else {
        return;
    };
    for key in &domains {
        let f = fixture(key);
        let air = emit(key, "ds", &f);
        for e in ["main0", "main0_z"] {
            oracle_verify_pso(&air, e, None).unwrap_or_else(|x| panic!("{key} {e}: {x}"));
        }
        let md = f.refl["tess"]["md"].as_u64().unwrap() as u32;
        let (np, ncp, lmax) = (4u32, 3u32, 64u32);
        let mut rng = Rng(0x2545_f491 ^ u32::from_str_radix(&key[..8], 16).unwrap());
        let cp = f32_words((np * ncp * 33 * 4) as usize, &mut rng, -2.0, 2.0);
        let patch = f32_words((np * 32 * 4) as usize, &mut rng, -2.0, 2.0);
        let levels: Vec<u8> = (0..np * 6)
            .flat_map(|_| H[(rng.next() % 6) as usize].to_le_bytes())
            .collect();
        let counts = tess_counts(&levels, lmax as f32, md);
        let list: Vec<u32> = counts
            .iter()
            .enumerate()
            .flat_map(|(p, &n)| (0..n).map(move |e| (p as u32) << 12 | e))
            .collect();
        assert!(
            list.len() > 4 * np as usize,
            "{key}: degenerate patches {counts:?}"
        );
        let mut tbuf = cp;
        let patch_off = tbuf.len() as u32;
        tbuf.extend(&patch);
        let lev_off = tbuf.len() as u32;
        tbuf.extend(&levels);
        while !tbuf.len().is_multiple_of(16) {
            tbuf.push(0);
        }
        let list_off = tbuf.len() as u32;
        tbuf.extend(list.iter().flat_map(|x| x.to_le_bytes()));
        let tinfo: Vec<u8> = [0, ncp, patch_off, 0, lev_off, list_off, 0, lmax]
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        let nv = list.len() as u32 * 6;
        // dm_geometry_capture { device uint* dst; uint4 info; uint stride; short slot[144]; }: word k of vertex v at v * 144 + k
        let mut gs = vec![0u8; 336];
        for (o, w) in [(16, 0u32), (20, nv), (24, 0), (28, 1), (32, 144)] {
            gs[o..o + 4].copy_from_slice(&w.to_le_bytes());
        }
        for k in 0..144usize {
            gs[36 + 2 * k..38 + 2 * k].copy_from_slice(&(k as i16).to_le_bytes());
        }
        let bufs = || {
            vec![
                OracleTessBuf {
                    index: 14,
                    data: tbuf.clone(),
                    out: false,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: 15,
                    data: tinfo.clone(),
                    out: false,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: 13,
                    data: gs.clone(),
                    out: false,
                    addr_of: Some(3),
                },
                OracleTessBuf {
                    index: 30,
                    data: sentinel((nv * 144 * 4) as usize),
                    out: true,
                    addr_of: None,
                },
            ]
        };
        let run = OracleTessRun::Vertex { vertices: nv };
        let mut want = bufs();
        oracle_run_tess(Err(&f.metal), "main0_gs", run, &mut want, 7)
            .unwrap_or_else(|e| panic!("{key} MSL: {e}"));
        let mut got = bufs();
        oracle_run_tess(Ok(&air), "main0_gs", run, &mut got, 7)
            .unwrap_or_else(|e| panic!("{key} AIR: {e}"));
        let n = compare_words(&format!("{key} capture"), &got[3].data, &want[3].data, 2e-3);
        // every vertex wrote at least its position
        assert!(
            n >= nv as usize * 4,
            "{key}: only {n} output words for {nv} vertices"
        );
    }
}

/// Both stages take the AIR path with their reflection's tessellation facts, and keep the `.metal` with a reason of their own
/// when the facts are missing, when the MSL path could not rewrite the shape either, or when the lowering refuses it. On
/// ibuilder-air's synthetic hull and domain (tess/syn_hs.tesc, tess/syn_ds.tese), with the reflection finish writes for them.
#[test]
fn tess_fallback_reasons() {
    const SYN_HS: &[u8] = include_bytes!("../../ibuilder-air/src/tess/syn_hs.spv");
    const SYN_DS: &[u8] = include_bytes!("../../ibuilder-air/src/tess/syn_ds.spv");
    let hs_refl = json!({ "stage": "hs", "entry": "main0", "msl_entry_kind": "kernel", "bindings": [],
        "tess": { "out_cp": 3, "in_bytes": 48, "cp_slots": 33, "patch_slots": 32 } });
    let ds_refl = json!({ "stage": "ds", "entry": "main0", "entry_z": "main0_z", "entry_geometry_capture": "main0_gs",
        "msl_entry_kind": "vertex", "bindings": [],
        "tess": { "mode": "triangles", "spacing": "equal", "winding": "ccw", "md": 1, "cp_slots": 33, "patch_slots": 32 } });
    let metal = b"// the MSL path's source (not read for these stages)".to_vec();
    let emit = |stage: &str, spv: &[u8], refl: &Value| -> Result<Vec<u8>, String> {
        let mut outs = vec![("syn_b.metal".to_string(), metal.clone())];
        try_emit_air_for_shader("syn", stage, spv, &[], Some(refl), &mut outs, None)?;
        assert_eq!(outs[0].0, "syn_b.metallib");
        Ok(outs.swap_remove(0).1)
    };
    for (stage, spv, refl) in [("hs", SYN_HS, &hs_refl), ("ds", SYN_DS, &ds_refl)] {
        let job = json!({ "stage": stage });
        assert_eq!(
            air_ineligible_reason("syn", &job, Some(refl), Some(&metal)),
            None,
            "{stage}"
        );
        assert!(
            emit(stage, spv, refl).unwrap().starts_with(b"MTLB"),
            "{stage}"
        );
        let mut r = refl.clone();
        r["tess"] = json!({ "unsupported": "patch constant function" });
        assert_eq!(
            air_ineligible_reason("syn", &job, Some(&r), Some(&metal)),
            Some(format!("{stage}:msl_unsupported"))
        );
        assert_eq!(
            emit(stage, spv, &r),
            Err(format!("{stage}:msl_unsupported"))
        );
        r.as_object_mut().unwrap().remove("tess");
        assert_eq!(
            air_ineligible_reason("syn", &job, Some(&r), None),
            Some(format!("{stage}:no_tess_refl"))
        );
        assert_eq!(emit(stage, spv, &r), Err(format!("{stage}:no_tess_refl")));
        let mut r = refl.clone();
        r["tess"]["cp_slots"] = json!(32);
        assert_eq!(emit(stage, spv, &r), Err(format!("{stage}:slots")));
    }
    // the hull's output control point count is the reflection's (the engine's dispatch), the domain's mode a valid one
    let mut r = hs_refl.clone();
    r["tess"]["out_cp"] = json!(4);
    assert_eq!(emit("hs", SYN_HS, &r), Err("hs:out_cp".into()));
    let mut r = ds_refl.clone();
    r["tess"]["md"] = json!(6);
    assert_eq!(emit("ds", SYN_DS, &r), Err("ds:md".into()));
    // a hull's SPIR-V as a domain, and the reverse: the lowering's own reasons
    assert!(emit("ds", SYN_HS, &ds_refl).unwrap_err().starts_with("ds:"));
    assert!(emit("hs", SYN_DS, &hs_refl).unwrap_err().starts_with("hs:"));
    // a domain entry the AIR path does not write keeps the source
    let mut r = ds_refl.clone();
    r["entry_layer"] = json!("main0_l");
    assert_eq!(
        air_ineligible_reason("syn", &json!({ "stage": "ds" }), Some(&r), None).as_deref(),
        Some("refl:entry_layer")
    );
    // geometry shaders still keep their source
    assert_eq!(
        air_ineligible_reason("k", &json!({ "stage": "gs" }), None, None).as_deref(),
        Some("stage:gs")
    );
}
