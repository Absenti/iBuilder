//! Per-vertex attributes on the GPUs before Apple10 (nxnative a659a750, `dmsh_pvm.py`): the part of the build driver.
//!
//! A pixel shader that reads its attributes as the triangle's vertices hold them (Ampere's LDTRAM: Resident Evil 4, Dragon's Dogma 2) becomes MSL's `vertex_value<T>`, which only an Apple10 GPU
//! (A19, M5) reads right. For the others the finisher also gives `<pixel key>_bpv`, and this module, once every shader is finished, `<vertex key>_bm`: the vertex shader as a mesh shader that
//! passes those attributes (`finish/pvm.rs`), with `pvm` in the vertex shader's reflection. A native mesh shader gets one too, its own text whose primitives pass them (`mesh_variant`). A game with no such pixel shader gets no file, no byte and no other digest.
//!
//! `_bm` stays Metal text, as the geometry shaders do: the AIR emitter writes no `[[mesh]]` functions. The host compiles the ones a draw asks for. `_bpv` is a pixel shader with flat inputs, a
//! `.metallib` as any other.
use crate::cache::Stored;
use crate::jobs::{CTL_MAGIC, find, is_nvn2};
use crate::library::Source;
use ibuilder_shader::finish::pvm::{mesh_variant, select_locs, variant};
use ibuilder_shader::finish::pyjson::J;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// The device models whose GPU is known to be Apple10 or later: iPhone18,x (A19) and after, iPad17,1 to 17,4 (M5). Any other name, a Mac's included, gets the libraries: made for nothing they cost
/// space, missing they cost the picture.
pub fn reads_per_vertex(model: &str) -> bool {
    let numbers = |prefix: &str| -> Option<(u32, u32)> {
        let (a, b) = model.strip_prefix(prefix)?.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    numbers("iPhone").is_some_and(|(a, _)| a >= 18)
        || numbers("iPad").is_some_and(|(a, b)| a == 17 && (1..=4).contains(&b))
}

/// What `BuildOptions::new` sets `pv_fallback` to: `IBUILDER_PV_FALLBACK` (0 / 1) when it says so, else whether this device's GPU may need the libraries
pub fn fallback_wanted() -> bool {
    match ibuilder_pipeline::env::rust_option("IBUILDER_PV_FALLBACK")
        .as_deref()
        .map(str::trim)
    {
        Some("0" | "off" | "no" | "false") => false,
        Some("1" | "on" | "yes" | "true") => true,
        _ => !ibuilder_pipeline::sys::machine_model().is_some_and(|m| reads_per_vertex(&m)),
    }
}

/// What a shader's record is to this module
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Vertex,
    /// an NVN2 mesh shader
    Mesh,
    /// a pixel shader with an LDTRAM instruction
    PerVertexPixel,
    Other,
}

/// Whether a shader may write 64-bit atomics to an image (SUATOM, SURED with a U64 size: the visibility buffers of Dragon's Dogma 2 and Requiem), from its code: what the AIR option
/// `air_opt` decides. The older encoding (NVN1) is taken for one with any atomic on an image: one shader more costs a new translation, one less an entry of the other option
pub fn wide_atomics(rec: &[u8]) -> bool {
    let Some(ci) = find(rec, &CTL_MAGIC, 0x38) else {
        return false;
    };
    let (code, ctl) = (&rec[0x38..ci], &rec[ci..]);
    if is_nvn2(ctl) {
        // the handle in a constant buffer, or in a register; the size in bits 73 to 75
        code.as_chunks::<16>().0.iter().any(|i| {
            matches!(
                u16::from_le_bytes([i[0], i[1]]) & 0xfff,
                0x593 | 0x59f | 0x394 | 0x3a0
            ) && (i[9] >> 1) & 7 == 2
        })
    } else {
        code.as_chunks::<8>().0.iter().any(|i| i[7] >> 1 == 0x75)
    }
}

/// The kind of a split's record (`BTCDBTCD` header of 0x38 bytes, code area, control section). Only NVN2 code has the instruction (opcode 0x3ad in the low 12 bits of a 16-byte word)
pub fn kind_of(rec: &[u8]) -> Kind {
    let Some(ci) = find(rec, &CTL_MAGIC, 0x38) else {
        return Kind::Other;
    };
    let (code, ctl) = (&rec[0x38..ci], &rec[ci..]);
    // the stage byte names compute, task, mesh and ray tracing; a short graphics control section ends before it
    if is_nvn2(ctl) && ctl.get(0x56) == Some(&7) {
        return Kind::Mesh;
    }
    if !is_nvn2(ctl) || code.len() < 0x80 || ctl.get(0x56).is_some_and(|s| (5..=8).contains(s)) {
        return Kind::Other;
    }
    let sph = u32::from_le_bytes([code[0], code[1], code[2], code[3]]);
    match (sph >> 10) & 0xf {
        1 => Kind::Vertex,
        0 if sph & 0x1f == 1 => Kind::Vertex,
        5 if code[0x80..]
            .as_chunks::<16>()
            .0
            .iter()
            .any(|i| u16::from_le_bytes([i[0], i[1]]) & 0xfff == 0x3ad) =>
        {
            Kind::PerVertexPixel
        }
        _ => Kind::Other,
    }
}

/// The locations (`per_vertex` of a pixel shader's reflection, `pvm.locs` of a vertex shader's) a reflection names under `path`
pub(crate) fn locs_in(json: &[u8], path: &[&str]) -> Vec<u32> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(json) else {
        return Vec::new();
    };
    path.iter()
        .try_fold(&v, |v, k| v.get(k))
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_u64().and_then(|n| u32::try_from(n).ok()))
        .collect()
}

#[derive(Debug, Default)]
pub struct PvmBuilt {
    /// `<vertex key>_bm.metal`
    pub files: Vec<(String, Source)>,
    /// vertex key -> its `_b.json` with `pvm`
    pub reflections: HashMap<String, Vec<u8>>,
    /// the pixel shaders with a `_bpv` library
    pub pixel: usize,
    /// outcome -> how many vertex shaders
    pub vertex: BTreeMap<&'static str, usize>,
}

impl PvmBuilt {
    /// the summary line; `None` in a game without such shaders
    pub fn line(&self) -> Option<String> {
        if self.pixel == 0 && self.vertex.is_empty() {
            return None;
        }
        let v: Vec<String> = self
            .vertex
            .iter()
            .map(|(k, n)| format!("{k} {n}"))
            .collect();
        Some(format!(
            "pre-Apple10 per-vertex libraries (<key>_bpv / <key>_bm, dmsh_pvm.py): pixel {} generated; vertex mesh {}",
            self.pixel,
            if v.is_empty() {
                "none".into()
            } else {
                v.join(", ")
            }
        ))
    }
}

/// a mesh library's name and file, and the vertex shader's reflection with it
type Made = (String, Source, Vec<u8>);

enum One {
    Built(Vec<u8>, Vec<u8>),
    Not(&'static str),
}

fn one(st: &Stored, vk: &str, game: &BTreeSet<u32>, pair: &BTreeSet<u32>) -> One {
    let read = |name: String| st.read(&name).and_then(|r| r.ok());
    // the vertex shader's own source: its `_b.metal` may be the unit, or gone for a `_b.metallib`
    let src = read(format!("{vk}_b.meshsrc")).or_else(|| read(format!("{vk}_b.metal")));
    let (Some(src), Some(json)) = (
        src.and_then(|b| String::from_utf8(b).ok()),
        read(format!("{vk}_b.json")),
    ) else {
        return One::Not("missing source");
    };
    let Ok(refl) = serde_json::from_slice::<serde_json::Value>(&json) else {
        return One::Not("missing source");
    };
    let made = match refl.get("stage").and_then(|s| s.as_str()) {
        Some("ms") => mesh_variant(&src, game, pair),
        Some("vs") => return vertex(&src, &refl, game, pair),
        _ => return One::Not("not a vertex or mesh shader"),
    };
    match made {
        Err(_) => One::Not("not generated"),
        Ok((msl, info)) => built(&refl, msl, info),
    }
}

/// The library's text, and the reflection with what it says of it
fn built(refl: &serde_json::Value, msl: String, info: J) -> One {
    let mut j = J::from_value(refl);
    j.set("pvm", info);
    One::Built(msl.into_bytes(), j.dump().into_bytes())
}

fn vertex(src: &str, refl: &serde_json::Value, game: &BTreeSet<u32>, pair: &BTreeSet<u32>) -> One {
    let locs = match select_locs(src, game, pair) {
        Err(_) => return One::Not("not generated"),
        Ok(l) if l.is_empty() => return One::Not("no scalar budget"),
        Ok(l) => l,
    };
    match variant(src, &locs) {
        Err(_) => One::Not("not generated"),
        Ok((msl, info)) => built(refl, msl, info),
    }
}

/// `pvm_finish` over the game's vertex and mesh shaders, once every shader is finished. `vs_keys`: those shaders (`kind_of`), `known`: the locations the pixel shaders of a library this build adds to read
/// (a live translation). Nothing is read or written when no shader of the build has a `_bpv` library and `known` is empty.
pub fn build_pvm_libs(
    stored: &HashMap<String, Arc<Stored>>,
    pairs: &HashMap<String, BTreeSet<String>>,
    vs_keys: &HashSet<String>,
    known: &BTreeSet<u32>,
    dir: &Path,
    pool: &rayon::ThreadPool,
    log: &(dyn Fn(&str) + Sync),
) -> PvmBuilt {
    let mut out = PvmBuilt::default();
    let ps: Vec<(&String, &Arc<Stored>)> = stored
        .iter()
        .filter(|(_, s)| {
            let bpv = |n: &str| n.ends_with("_bpv.metal") || n.ends_with("_bpv.metallib");
            s.files.iter().any(|(n, _, _)| bpv(n))
        })
        .collect();
    out.pixel = ps.len();
    if ps.is_empty() && known.is_empty() {
        return out;
    }
    let ps_locs: HashMap<&str, Vec<u32>> = pool.install(|| {
        ps.par_iter()
            .map(|(k, s)| {
                let j = s.read(&format!("{k}_b.json")).and_then(|r| r.ok());
                (
                    k.as_str(),
                    j.map(|j| locs_in(&j, &["per_vertex"])).unwrap_or_default(),
                )
            })
            .collect()
    });
    let mut game = known.clone();
    game.extend(ps_locs.values().flatten().copied());
    let mut vs: Vec<(&String, &Arc<Stored>)> = stored
        .iter()
        .filter(|(k, _)| vs_keys.contains(*k))
        .collect();
    vs.sort_by(|a, b| a.0.cmp(b.0));
    if game.is_empty() || vs.is_empty() {
        return out;
    }
    let _ = std::fs::create_dir_all(dir);
    let made: Vec<Result<Made, &'static str>> = pool.install(|| {
        vs.par_iter()
            .map(|(vk, st)| {
                let pair: BTreeSet<u32> = pairs
                    .get(*vk)
                    .into_iter()
                    .flatten()
                    .filter_map(|p| ps_locs.get(p.as_str()))
                    .flatten()
                    .copied()
                    .collect();
                match one(st, vk, &game, &pair) {
                    One::Not(why) => Err(why),
                    One::Built(msl, json) => {
                        let name = format!("{vk}_bm.metal");
                        let path = dir.join(&name);
                        if let Err(e) = std::fs::write(&path, &msl) {
                            log(&format!(
                                "[RED] {vk}: could not write its per-vertex mesh library ({e})"
                            ));
                            return Err("failed to write");
                        }
                        let len = msl.len() as u64;
                        Ok((name, Source::Range { path, off: 0, len }, json))
                    }
                }
            })
            .collect()
    });
    for ((vk, _), r) in vs.iter().zip(made) {
        match r {
            Ok((name, src, json)) => {
                out.files.push((name, src));
                out.reflections.insert((*vk).clone(), json);
                *out.vertex.entry("built").or_default() += 1;
            }
            Err(why) => *out.vertex.entry(why).or_default() += 1,
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// a split's record: `stage` in the SPH's word 0, then one 16-byte instruction for each opcode
    pub(crate) fn record(stage: u32, ops: &[u16], nvn2: bool) -> Vec<u8> {
        let mut r = vec![0u8; 0x38];
        r[..8].copy_from_slice(b"BTCDBTCD");
        let mut code = vec![0u8; 0x80];
        code[..4].copy_from_slice(&(0x62 | stage << 10).to_le_bytes());
        for op in ops {
            let mut i = [0u8; 16];
            i[..2].copy_from_slice(&op.to_le_bytes());
            code.extend_from_slice(&i);
        }
        r.extend_from_slice(&code);
        r.extend_from_slice(&CTL_MAGIC);
        r.extend_from_slice(&if nvn2 {
            [0xc9, 0, 0, 0]
        } else {
            [0x5d, 0, 0, 0]
        });
        r.extend_from_slice(&[0u8; 0x60]);
        r
    }

    #[test]
    fn only_an_ampere_pixel_shader_with_ldtram_is_one() {
        // 0x73ad: the opcode with predicate PT in the bits above it
        assert_eq!(
            kind_of(&record(5, &[0x7919, 0x73ad], true)),
            Kind::PerVertexPixel
        );
        assert_eq!(kind_of(&record(5, &[0x7919, 0x7321], true)), Kind::Other);
        assert_eq!(kind_of(&record(5, &[0x73ad], false)), Kind::Other);
        assert_eq!(kind_of(&record(1, &[0x73ad], true)), Kind::Vertex);
        assert_eq!(kind_of(&record(3, &[0x73ad], true)), Kind::Other);
        assert_eq!(kind_of(b"short"), Kind::Other);
        // a control section that ends before the stage byte, and one whose stage byte says mesh shader
        let mut r = record(5, &[0x73ad], true);
        let at = r.len() - 0x68;
        r[at + 0x56] = 7;
        assert_eq!(kind_of(&r), Kind::Mesh);
        r[at + 0x56] = 6;
        assert_eq!(kind_of(&r), Kind::Other);
        r.truncate(at + 0x48);
        assert_eq!(kind_of(&r), Kind::PerVertexPixel);
    }

    /// What `dmsh_meshstage.to_stage` writes after a mesh shader's body: position and attribute 1 of 64 vertices, 32 triangles
    const MESH: &str = r#"using namespace metal;
struct dm_vertex_t {
    float4 position [[position, invariant]];
    float4 a1 [[user(locn1)]];
};
using dm_mesh_t = metal::mesh<dm_vertex_t, void, 64, 32, metal::topology::triangle>;
struct dm_block_t { uint first; };
[[mesh]] void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_LocalInvocationID [[thread_position_in_threadgroup]], uint dm_tg [[threadgroup_position_in_grid]], dm_mesh_t dm_out, const object_data dm_block_t& dm_block [[payload]])
{
    threadgroup spvUnsafeArray<uint, 445> _23;
    for (uint i = gl_LocalInvocationID.x; i < 445u; i += 32u) _23[i] = 0u;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (gl_LocalInvocationID.x == 0u) _23[0] = dm_block.first + dm_tg;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    dm_stage_body(spvDescriptorSet0, gl_LocalInvocationID, _23);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint np = min(_23[420] >> 24, 32u);
    if (gl_LocalInvocationID.x == 0u) dm_out.set_primitive_count(np);
    for (uint n = gl_LocalInvocationID.x; n < 64u; n += 32u)
    {
        uint b = 36u + (n / 32u) * 192u + n % 32u;
        dm_vertex_t v;
        v.position = float4(as_type<float>(_23[b + 0u]), as_type<float>(_23[b + 32u]), as_type<float>(_23[b + 64u]), as_type<float>(_23[b + 96u]));
        v.a1 = float4(as_type<float>(_23[b + 128u]), as_type<float>(_23[b + 160u]), 0.0, 1.0);
        v.position.z = fma(v.position.z, 0.5, v.position.w * 0.5);
        dm_out.set_vertex(n, v);
    }
    for (uint n = gl_LocalInvocationID.x; n < np * 3u; n += 32u)
    {
        uint at = 1684u + n;
        dm_out.set_index(n, (_23[at >> 2] >> ((at & 3u) * 8u)) & 0xffu);
    }
}

[[mesh]] void main0_z(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_LocalInvocationID [[thread_position_in_threadgroup]], uint dm_tg [[threadgroup_position_in_grid]], dm_mesh_t dm_out, const object_data dm_block_t& dm_block [[payload]])
{
    threadgroup spvUnsafeArray<uint, 445> _23;
    for (uint i = gl_LocalInvocationID.x; i < 445u; i += 32u) _23[i] = 0u;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (gl_LocalInvocationID.x == 0u) _23[0] = dm_block.first + dm_tg;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    dm_stage_body(spvDescriptorSet0, gl_LocalInvocationID, _23);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint np = min(_23[420] >> 24, 32u);
    if (gl_LocalInvocationID.x == 0u) dm_out.set_primitive_count(np);
    for (uint n = gl_LocalInvocationID.x; n < 64u; n += 32u)
    {
        uint b = 36u + (n / 32u) * 192u + n % 32u;
        dm_vertex_t v;
        v.position = float4(as_type<float>(_23[b + 0u]), as_type<float>(_23[b + 32u]), as_type<float>(_23[b + 64u]), as_type<float>(_23[b + 96u]));
        v.a1 = float4(as_type<float>(_23[b + 128u]), as_type<float>(_23[b + 160u]), 0.0, 1.0);
        dm_out.set_vertex(n, v);
    }
    for (uint n = gl_LocalInvocationID.x; n < np * 3u; n += 32u)
    {
        uint at = 1684u + n;
        dm_out.set_index(n, (_23[at >> 2] >> ((at & 3u) * 8u)) & 0xffu);
    }
}

[[object]] void main0_o(object_data dm_block_t& dm_block [[payload]], mesh_grid_properties dm_grid, uint dm_otg [[threadgroup_position_in_grid]], constant uint* dm_draw [[buffer(29)]])
{
    uint b = dm_otg * 1024u;
    dm_block.first = dm_draw[1] + b;
    dm_grid.set_threadgroups_per_grid(uint3(min(dm_draw[0] - b, 1024u), 1u, 1u));
}
"#;

    #[test]
    fn a_native_mesh_shader_gets_its_own() {
        use crate::cache::{Meta, Store};
        let dir = std::env::temp_dir().join(format!("ibuilder_pvm_mesh_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cache"), "test-chain", &dir.join("stage")).unwrap();
        let entry = |k: &str, files: &[(&str, &str)]| {
            let files: Vec<(String, Vec<u8>)> = files
                .iter()
                .map(|(n, d)| (format!("{k}{n}"), d.as_bytes().to_vec()))
                .collect();
            let st = store.commit(k, &Meta::default(), &files, true).unwrap();
            (k.to_string(), Arc::new(st))
        };
        let ms = r#"{"stage": "ms"}"#;
        let stored: HashMap<String, Arc<Stored>> = [
            entry("aa", &[("_b.metal", MESH), ("_b.json", ms)]),
            entry(
                "bb",
                &[
                    (
                        "_b.metal",
                        &MESH.replace("topology::triangle", "topology::line"),
                    ),
                    ("_b.json", ms),
                ],
            ),
            entry(
                "cc",
                &[("_b.metal", MESH), ("_b.json", r#"{"stage": "ts"}"#)],
            ),
        ]
        .into();
        let keys: HashSet<String> = ["aa", "bb", "cc"].map(String::from).into();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let known = BTreeSet::from([1]);
        let to = dir.join("mesh");
        let b = build_pvm_libs(&stored, &HashMap::new(), &keys, &known, &to, &pool, &|_| {});
        assert_eq!(
            b.vertex,
            BTreeMap::from([
                ("built", 1),
                ("not a vertex or mesh shader", 1),
                ("not generated", 1)
            ])
        );
        assert_eq!(locs_in(&b.reflections["aa"], &["pvm", "locs"]), [1]);
        let out = std::fs::read_to_string(to.join("aa_bm.metal")).unwrap();
        assert_eq!(out.matches("p.dm_pv1_2 = ").count(), 2);
        assert!(out.contains("float4 dm_pv1_0 [[user(locn67)]];"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An AIR library holds a vertex shader as `_b.metallib`: its mesh library is composed from the source kept beside it. One with neither is counted, not guessed at
    #[test]
    fn a_vertex_shader_kept_as_air_gets_its_mesh_library_from_its_own_source() {
        use crate::cache::{Meta, Store};
        let msl = "#include <metal_stdlib>\nusing namespace metal;\n\nstruct main0_out\n{\n    float4 m_1 [[user(locn1)]];\n    float4 gl_Position [[position]];\n};\n\n\
                   vertex main0_out main0(uint gl_VertexIndex [[vertex_id]])\n{\n    main0_out out = {};\n    return out;\n}\n";
        let dir = std::env::temp_dir().join(format!("ibuilder_pvm_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cache"), "test-chain", &dir.join("stage")).unwrap();
        let entry = |k: &str, files: &[(&str, &str)]| {
            let files: Vec<(String, Vec<u8>)> = files
                .iter()
                .map(|(n, d)| (format!("{k}{n}"), d.as_bytes().to_vec()))
                .collect();
            (
                k.to_string(),
                Arc::new(store.commit(k, &Meta::default(), &files, true).unwrap()),
            )
        };
        let vs = r#"{"stage": "vs"}"#;
        let stored: HashMap<String, Arc<Stored>> = [
            entry(
                "aa",
                &[
                    ("_b.metallib", "MTLB"),
                    ("_b.meshsrc", msl),
                    ("_b.json", vs),
                ],
            ),
            entry("bb", &[("_b.metallib", "MTLB"), ("_b.json", vs)]),
            entry(
                "cc",
                &[
                    ("_b.metal", "x"),
                    ("_bpv.metal", "y"),
                    ("_b.json", r#"{"stage": "ps", "per_vertex": [1]}"#),
                ],
            ),
        ]
        .into();
        let keys: HashSet<String> = ["aa".to_string(), "bb".to_string()].into();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let b = build_pvm_libs(
            &stored,
            &HashMap::new(),
            &keys,
            &BTreeSet::new(),
            &dir.join("mesh"),
            &pool,
            &|_| {},
        );
        assert_eq!(
            b.vertex,
            BTreeMap::from([("built", 1), ("missing source", 1)])
        );
        assert_eq!(
            b.files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(),
            ["aa_bm.metal"]
        );
        assert_eq!(locs_in(&b.reflections["aa"], &["pvm", "locs"]), [1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_known_apple10_models_go_without_the_libraries() {
        for m in [
            "iPhone18,1",
            "iPhone18,3",
            "iPhone19,2",
            "iPad17,1",
            "iPad17,4",
        ] {
            assert!(reads_per_vertex(m), "{m}");
        }
        for m in [
            "iPhone17,1",
            "iPhone16,2",
            "iPad16,3",
            "iPad17,5",
            "iPad18,1",
            "arm64",
            "",
            "iPhone",
        ] {
            assert!(!reads_per_vertex(m), "{m}");
        }
    }
}
