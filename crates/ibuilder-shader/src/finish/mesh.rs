//! `dmsh_mesh.py`: passthrough geometry as one Metal mesh shader (`<vertex key>_<geometry key>_m3`, the pair-level `mesh_finish` of `dmsh_build.py`).
//!
//! `compose(vs_src, gs_src, reads)` takes the vertex shader's library source (`<key>_b.metal`), the lean passthrough kernel (`<geometry key>_bl3.metal`, `geometry.lean`) and the capture
//! words the kernel reads (`geometry.capture_reads` of its json) and returns the mesh library's MSL. The Python's `ValueError`s are `MeshErr::Value(message)` (the build logs
//! `[RED] mesh <vk> <gk>: <message>` and counts the pair as "not composed"); an exception it does not catch (`TypeError`, `IndexError`) is `MeshErr::Crash` (the Python's build stops).
use super::vin::pull_variant;
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).expect("static regex"));
    };
}

/// triangles a threadgroup takes, fewer when their vertices exceed the mesh output limit (`prims_for`)
pub const PRIMS: i64 = 32;
/// Metal's limit on a mesh threadgroup's output: vertices and primitives
pub const MESH_BYTES: i64 = 32768;
/// argument-table slots the vertex stage leaves free in a pulling pipeline
pub const DRAW_SLOT: i64 = 12;
pub const GS_SLOT: i64 = 13;
/// vertex table slots a run record holds (= nvn_geometry.inc geo_mesh_rec)
pub const RUN_SLOTS: i64 = 31;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshErr {
    /// a `ValueError`
    Value(String),
    /// any other Python exception: the Python build stops
    Crash(String),
}

impl std::fmt::Display for MeshErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MeshErr::Value(m) | MeshErr::Crash(m) => f.write_str(m),
        }
    }
}

fn value<T>(m: impl Into<String>) -> Result<T, MeshErr> {
    Err(MeshErr::Value(m.into()))
}

re!(RE_OUT_STRUCT, r"(?s)struct main0_out\s*\{(.*?)\};");
re!(
    RE_OUT_MEMBER,
    r"^\s*(\w+?)([234]?) \w+(?: \[(\d+)\])?(?: \[\[.*\]\])?\s*$"
);

fn scalar_bytes(t: &str) -> Option<i64> {
    match t {
        "float" | "int" | "uint" => Some(4),
        "half" | "short" | "ushort" => Some(2),
        _ => None,
    }
}

/// `out_bytes(src)`: the bytes of one vertex the mesh writes: the members of `main0_out`, packed as Metal counts the mesh output
pub fn out_bytes(src: &str) -> Result<i64, MeshErr> {
    let Some(m) = RE_OUT_STRUCT.captures(src) else {
        return value("mesh: no main0_out");
    };
    let mut n = 0i64;
    for ln in m[1].split(';') {
        let a = RE_OUT_MEMBER.captures(ln);
        if super::pycompat::strip(ln).is_empty() {
            continue;
        }
        let Some(a) = a else {
            return value(format!(
                "mesh: vertex output member {}",
                super::pycompat::strip(ln)
            ));
        };
        let Some(sz) = scalar_bytes(&a[1]) else {
            return value(format!(
                "mesh: vertex output member {}",
                super::pycompat::strip(ln)
            ));
        };
        let k = if a[2].is_empty() {
            1
        } else {
            a[2].parse::<i64>().unwrap_or(1)
        };
        let c = a
            .get(3)
            .map(|g| g.as_str().parse::<i64>().unwrap_or(1))
            .unwrap_or(1);
        n += sz * k * c;
    }
    Ok(n)
}

/// `prims_for(vbytes)`: the most triangles (32, 16, ... 1) whose vertices and primitives fit one mesh threadgroup
pub fn prims_for(vbytes: i64) -> Result<i64, MeshErr> {
    for p in [32, 16, 8, 4, 2, 1] {
        if 3 * p * vbytes + 4 * p <= MESH_BYTES {
            return Ok(p);
        }
    }
    value(format!(
        "mesh: one triangle of {vbytes}-byte vertices exceeds the mesh output limit"
    ))
}

fn builtin_v(a: &str) -> Option<&'static str> {
    match a {
        "vertex_id" => Some("dm_vid"),
        "instance_id" => Some("dm_iid"),
        "base_instance" => Some("dm_bi"),
        "base_vertex" => Some("dm_bv"),
        _ => None,
    }
}
fn builtin_g(a: &str) -> Option<&'static str> {
    match a {
        "thread_position_in_grid" => Some("uint3(dm_p0 + dm_t, 0u, 0u)"),
        "thread_index_in_simdgroup" => Some("dm_sg"),
        _ => None,
    }
}

re!(RE_PARAM, r"^(.+?) (\w+) \[\[(\w+)(?:\((\d+)\))?\]\]$");
re!(RE_THREADGROUP, r"\bthreadgroup\b|\bthreadgroup_barrier\b");
re!(
    RE_VOUT_READ,
    r"\(\*spvDescriptorSet0\.vertex_output\)\._m0\[(\w+)\]"
);
re!(
    RE_MASK_STORE,
    r"\(\*spvDescriptorSet0\.geometry_vb_output\)\._m0\[\w+\] = (\w+);"
);
re!(
    RE_IB_STORE,
    r"\n\s*\(\*spvDescriptorSet0\.geometry_ib_output\)\._m0\[\w+\] = [^;]+;"
);
re!(
    RE_LEFT,
    r"vertex_output|geometry_vb_output|geometry_ib_output|trb_data\["
);
re!(RE_ATTRS_TAIL, r" \[\[.*\]\]$");
re!(
    RE_RUN_RES,
    r"^constant (.+?)& (\w+) \[\[buffer\((\d+)\)\]\]$"
);
re!(RE_INCLUDE, r"^(?:\s*#include\b|\s*using namespace metal;)");

/// `_entry(src, kind, name)`: `\n<kind> (\w+) <name>\(([^\n]*)\)\n\{\n` -> (start, end, the parameter text)
fn entry_of(src: &str, kind: &str, name: &str) -> Result<(usize, usize, String), MeshErr> {
    let re = super::rx::cached(&format!(
        r"\n{} (\w+) {}\(([^\n]*)\)\n\{{\n",
        regex::escape(kind),
        regex::escape(name)
    ))
    .map_err(|e| MeshErr::Crash(e.to_string()))?;
    match re.captures(src) {
        Some(m) => Ok((
            m.get(0).unwrap().start(),
            m.get(0).unwrap().end(),
            m[2].to_string(),
        )),
        None => value(format!("mesh: no {kind} {name}")),
    }
}

/// `_strip_head(src)`: without its `#include` and `using namespace metal;` lines
fn strip_head(src: &str) -> String {
    src.split('\n')
        .filter(|l| !RE_INCLUDE.is_match(l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `dmsh_mesh.compose(vs_src, gs_src, reads)`
/// `dmsh_mesh.guards`: the include-guard macros a source defines (`#ifndef X` directly followed by `#define X`), in order, each once
pub fn guards(src: &str) -> Vec<String> {
    // `re.findall(r'^\s*#ifndef (\w+)\s*\n\s*#define \1\b', src, re.M)` as a scanner: an `#ifndef NAME` with only whitespace before it back to a line start, then a run of whitespace
    // holding a newline, then `#define NAME` ending at a word boundary (a match holds no other `#ifndef`, so the non-overlapping search finds every one)
    use crate::text::{is_space, is_word};
    let b = src.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(p) = crate::text::find(src, "#ifndef ", from) {
        from = p + 1;
        let mut k = p;
        while k > 0 && is_space(b[k - 1]) && b[k - 1] != b'\n' {
            k -= 1;
        }
        // `^\s*`: back over whitespace (newlines too) to a line start or the text's start
        let mut s = p;
        while s > 0 && is_space(b[s - 1]) {
            s -= 1;
        }
        if !(s == 0 || b[s - 1] == b'\n' || k == 0 || b[k - 1] == b'\n') {
            continue;
        }
        let n0 = p + 8;
        let mut n1 = n0;
        while n1 < b.len() && is_word(b[n1]) {
            n1 += 1;
        }
        if n1 == n0 {
            continue;
        }
        let mut w = n1;
        let mut nl = false;
        while w < b.len() && is_space(b[w]) {
            nl |= b[w] == b'\n';
            w += 1;
        }
        let name = &src[n0..n1];
        let d = w + 8; // after `#define `
        if nl
            && src[w..].starts_with("#define ")
            && src[d..].starts_with(name)
            && !(d + name.len() < b.len() && is_word(b[d + name.len()]))
        {
            if !out.iter().any(|m| m == name) {
                out.push(name.to_string());
            }
            from = d + name.len();
        }
    }
    out
}

pub fn compose(vs_src: &str, gs_src: &str, reads: &[i64]) -> Result<String, MeshErr> {
    if reads.is_empty() {
        return value("mesh: the kernel reads nothing");
    }
    let (pulled, info) = match pull_variant(vs_src) {
        Ok(x) => x,
        Err(why) => return value(format!("mesh: no pulling entry: {why}")),
    };
    let words = match crate::vs::output_words(&pulled) {
        Ok(w) => w.into_iter().collect::<BTreeMap<usize, String>>(),
        Err(e) => {
            return value(match e {
                crate::PostError::Failed { msg, .. } => msg,
                other => other.to_string(),
            });
        }
    };
    let entry_main = info
        .get("entry")
        .and_then(|e| e.as_str())
        .unwrap_or("main0")
        .to_string();
    let entry_z = info
        .get("entry_z")
        .and_then(|e| e.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let raw_z = reads.contains(&2) && words.contains_key(&2);
    if raw_z && entry_z.is_none() {
        return value("mesh: clip z requires main0_z");
    }
    let mut pulled = pulled.replace(" [[point_size]];", ";");
    let p_count = prims_for(out_bytes(&pulled)?)?;
    let mut entry_names = vec![entry_main.clone()];
    if let Some(z) = &entry_z {
        entry_names.push(z.clone());
    }
    let mut entries: Vec<(String, Vec<String>)> = Vec::new();
    let mut res: Option<Vec<String>> = None;
    for name in &entry_names {
        let (ms, me, ptext) = entry_of(&pulled, "vertex", name)?;
        let (mut args, mut fparams, mut rparams) = (
            Vec::<String>::new(),
            Vec::<String>::new(),
            Vec::<String>::new(),
        );
        for p in super::meshstage::params_of(&ptext) {
            let Some(a) = RE_PARAM.captures(&p) else {
                return value(format!("mesh: vertex parameter {p}"));
            };
            fparams.push(format!("{} {}", &a[1], &a[2]));
            if let Some(b) = builtin_v(&a[3]) {
                args.push(b.to_string());
            } else if &a[3] == "buffer" {
                let Some(slot) = a.get(4) else {
                    return Err(MeshErr::Crash("TypeError: int() argument must be a string, a bytes-like object or a real number, not 'NoneType'".into()));
                };
                let slot: i64 = slot.as_str().parse().unwrap_or(i64::MAX);
                if slot == DRAW_SLOT || slot == GS_SLOT {
                    return value(format!("mesh: vertex parameter {p}"));
                }
                args.push(a[2].to_string());
                rparams.push(p.clone());
            } else {
                return value(format!("mesh: vertex parameter {p}"));
            }
        }
        if let Some(r) = &res
            && *r != rparams
        {
            return value("mesh: entries differ in resources");
        }
        res = Some(rparams);
        pulled = format!(
            "{}\nstatic inline main0_out dm_vs_{name}({})\n{{\n{}",
            &pulled[..ms],
            fparams.join(", "),
            &pulled[me..]
        );
        entries.push((name.clone(), args));
    }
    let (ks, ke, gtext) = entry_of(gs_src, "kernel", "main0")?;
    let mut gargs: Vec<String> = Vec::new();
    for p in super::meshstage::params_of(&gtext) {
        let a = RE_PARAM.captures(&p);
        if let Some(b) = a.as_ref().and_then(|a| builtin_g(&a[3])) {
            gargs.push(b.to_string());
        } else if a.is_some()
            && p == "constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]]"
        {
            gargs.push("dm_gset".into());
        } else {
            return value(format!("mesh: kernel parameter {p}"));
        }
    }
    let fparams: Vec<String> = super::meshstage::params_of(&gtext)
        .iter()
        .map(|p| RE_ATTRS_TAIL.replace(p, "").into_owned())
        .collect();
    let mut body = gs_src[ke..].to_string();
    if RE_THREADGROUP.is_match(&body) {
        return value("mesh: kernel uses threadgroup memory");
    }
    body = RE_VOUT_READ
        .replace_all(&body, "dm_rec[uint(${1}) - dm_capture_base]")
        .into_owned();
    let prefix = "spvDescriptorSet0.trb_data[";
    while let Some(s) = body.find(prefix) {
        let at = s + prefix.len();
        let (mut e, mut depth) = (at, 1i32);
        let b = body.as_bytes();
        while depth != 0 {
            let Some(&c) = b.get(e) else {
                return Err(MeshErr::Crash(
                    "IndexError: string index out of range".into(),
                ));
            };
            depth += (c == b'[') as i32 - (c == b']') as i32;
            e += 1;
        }
        body = format!("{}uint({}){}", &body[..s], &body[at..e - 1], &body[e..]);
    }
    let n_mask = RE_MASK_STORE.find_iter(&body).count();
    body = RE_MASK_STORE
        .replace_all(&body, "dm_mask = as_type<uint>(${1});")
        .into_owned();
    if n_mask == 0 {
        return value("mesh: no mask store");
    }
    body = RE_IB_STORE.replace_all(&body, "").into_owned();
    if RE_LEFT.is_match(&body) {
        return value("mesh: kernel output not understood");
    }
    let mut gparams = fparams;
    gparams.extend([
        "threadgroup float* dm_rec".to_string(),
        "uint dm_capture_base".to_string(),
        "thread uint& dm_mask".to_string(),
    ]);
    let gfn = format!(
        "{}\nstatic inline void dm_gs({})\n{{\n{}",
        &gs_src[..ks],
        gparams.join(", "),
        body
    );
    let word = |w: i64| -> String {
        if let Some(e) = usize::try_from(w).ok().and_then(|w| words.get(&w)) {
            return format!("dm_o.{}", &e[4..]);
        }
        if w == 3 || w == 4 || (w >= 19 && w % 4 == 3) {
            "0x3f800000u".into()
        } else {
            "0u".into()
        }
    };
    let n = reads.len() as i64;
    let stores = reads
        .iter()
        .enumerate()
        .map(|(i, w)| format!("dm_rec[dm_t * {n}u + {i}u] = as_type<float>({});", word(*w)))
        .collect::<Vec<_>>()
        .join(" ");
    // nxnative 34a7b06 (610baa4d): each include guard the vertex part defines is undefined before the kernel's namespace, so each namespace has its own guarded helper
    let undefs: Vec<String> = guards(&pulled)
        .into_iter()
        .map(|m| format!("#undef {m}"))
        .collect();
    let mut out: Vec<String> = vec![
        "#include <metal_stdlib>".into(),
        "#include <simd/simd.h>".into(),
        "#include <metal_atomic>".into(),
        "using namespace metal;".into(),
        "namespace dm_v {".into(),
        strip_head(&pulled),
        "}".into(),
    ];
    out.extend(undefs);
    out.extend::<Vec<String>>(vec![
        "namespace dm_g {".into(), strip_head(&gfn), "}".into(), "using namespace dm_v;".into(),
        "struct dm_mesh_draw { device const uchar* ib; uint itype; uint first; uint count; int base_vertex; uint base_instance; };".into(),
        "struct dm_mesh_prim { bool culled [[primitive_culled]]; };".into(),
        format!("struct dm_mesh_rec {{ constant uchar* slot[{RUN_SLOTS}]; dm_mesh_draw d; uint group_end; uint n; }};"),
    ]);
    let Some(res) = res else {
        return value("mesh: no vertex entries");
    };
    let run_res: Vec<(String, String, i64)> = res
        .iter()
        .filter_map(|p| RE_RUN_RES.captures(p))
        .filter_map(|m| {
            let s: i64 = m[3].parse().unwrap_or(i64::MAX);
            if s < RUN_SLOTS {
                Some((m[1].to_string(), m[2].to_string(), s))
            } else {
                None
            }
        })
        .collect();
    let run_ok = run_res.len() == res.len();
    let head = format!(
        "metal::mesh<main0_out, dm_mesh_prim, {}, {p_count}, metal::topology::triangle> dm_m",
        3 * p_count
    );
    // When the kernel reads clip z (word 2), the GL entry (main0) runs main0_z first so the kernel sees the raw
    // guest gl_Position.z (as main0_gs captures it) before the GL [-w, w] -> [0, w] depth remap reaches set_vertex.
    let z_fix = if raw_z {
        let z_field = &words[&2][4..];
        let Some(w_full) = words.get(&3) else {
            return Err(MeshErr::Crash("KeyError: 3".into()));
        };
        let w_field = &w_full[4..];
        format!("\n        dm_o.{z_field} = fma(dm_o.{z_field}, 0.5, dm_o.{w_field} * 0.5);")
    } else {
        String::new()
    };
    for (name, args) in &entries {
        let sfx = format!(
            "{}{}",
            &name[5.min(name.len())..],
            if p_count == PRIMS {
                String::new()
            } else {
                format!("_p{p_count}")
            }
        );
        let is_gl = raw_z && *name == entry_main;
        let (call_name, call_args) = if is_gl {
            let zn = entry_z.as_deref().unwrap();
            let za = entries
                .iter()
                .find(|(n, _)| n == zn)
                .map(|(_, a)| a.as_slice())
                .unwrap();
            (zn, za)
        } else {
            (name.as_str(), args.as_slice())
        };
        let fix = if is_gl { z_fix.as_str() } else { "" };
        let body = format!(
            "\n    threadgroup float dm_rec[{}];\n    uint dm_p0 = dm_tg * {p_count}u, dm_np = min({p_count}u, dm_d.count / 3u - dm_p0);\n    if (dm_t < dm_np * 3u) {{\n        uint dm_i = dm_d.first + dm_p0 * 3u + dm_t;\n        uint dm_ix = dm_d.itype == 0u ? dm_i : dm_d.itype == 1u ? uint(dm_d.ib[dm_i]) : dm_d.itype == 2u ? uint(((device const ushort*)dm_d.ib)[dm_i]) : ((device const uint*)dm_d.ib)[dm_i];\n        uint dm_vid = dm_ix + uint(dm_d.base_vertex), dm_bv = uint(dm_d.base_vertex), dm_bi = dm_d.base_instance, dm_iid = dm_bi;\n        main0_out dm_o = dm_vs_{call_name}({});\n        {stores}{fix}\n        dm_m.set_vertex(dm_t, dm_o);\n    }}\n    if (dm_t == 0u) dm_m.set_primitive_count(dm_np);\n    threadgroup_barrier(mem_flags::mem_threadgroup);\n    if (dm_t < dm_np) {{\n        uint dm_mask = 0u;\n        dm_g::dm_gs({}, dm_rec, dm_p0 * {}u, dm_mask);\n        dm_m.set_index(dm_t * 3u, dm_t * 3u); dm_m.set_index(dm_t * 3u + 1u, dm_t * 3u + 1u); dm_m.set_index(dm_t * 3u + 2u, dm_t * 3u + 2u);\n        dm_m.set_primitive(dm_t, dm_mesh_prim{{(dm_mask & 1u) == 0u}});\n    }}\n}}",
            3 * p_count * n,
            call_args.join(", "),
            gargs.join(", "),
            3 * n
        );
        out.push(format!("[[mesh]] void dm_mesh{sfx}({head}, {},\n    constant dm_mesh_draw& dm_d [[buffer({DRAW_SLOT})]], constant dm_g::spvDescriptorSetBuffer0& dm_gset [[buffer({GS_SLOT})]],\n    uint dm_t [[thread_index_in_threadgroup]], uint dm_tg [[threadgroup_position_in_grid]], uint dm_sg [[thread_index_in_simdgroup]])\n{{{body}", res.join(", ")));
        if !run_ok {
            continue;
        }
        let takes: String = run_res
            .iter()
            .map(|(t, nm, s)| format!("\n    constant {t}& {nm} = *(constant {t}*)dm_r.slot[{s}];"))
            .collect();
        out.push(format!("[[mesh]] void dm_mesh_run{sfx}({head}, constant dm_mesh_rec* dm_run [[buffer({DRAW_SLOT})]],\n    uint dm_t [[thread_index_in_threadgroup]], uint dm_tgr [[threadgroup_position_in_grid]], uint dm_sg [[thread_index_in_simdgroup]])\n{{\n    uint dm_lo = 0u, dm_hi = dm_run[0].n - 1u;   // the draw this threadgroup belongs to: the first whose group_end is past it\n    while (dm_lo < dm_hi) {{ uint dm_mid = (dm_lo + dm_hi) / 2u; if (dm_run[dm_mid].group_end <= dm_tgr) dm_lo = dm_mid + 1u; else dm_hi = dm_mid; }}\n    constant dm_mesh_rec& dm_r = dm_run[dm_lo];\n    uint dm_tg = dm_tgr - (dm_lo ? dm_run[dm_lo - 1u].group_end : 0u);\n    constant dm_mesh_draw& dm_d = dm_r.d;\n    constant dm_g::spvDescriptorSetBuffer0& dm_gset = *(constant dm_g::spvDescriptorSetBuffer0*)dm_r.slot[{GS_SLOT}];{takes}{body}"));
    }
    Ok(out.join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESH_VS: &str = r#"#include <metal_stdlib>
using namespace metal;
struct main0_out
{
    float4 m_1 [[user(locn5)]];
    float4 gl_Position [[position]];
};
struct main0_in
{
    float4 m_0 [[attribute(0)]];
};
struct spvDescriptorSetBuffer0
{
    constant uint* c0 [[id(0)]];
};
vertex main0_out main0(main0_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    main0_out out = {};
    out.m_1 = in.m_0;
    out.gl_Position = in.m_0;
    out.gl_Position.z = fma(out.gl_Position.z, 0.5, out.gl_Position.w * 0.5);
    return out;
}
vertex main0_out main0_z(main0_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    main0_out out = {};
    out.m_1 = in.m_0;
    out.gl_Position = in.m_0;
    return out;
}
"#;

    const LEAN_GS: &str = r#"#include <metal_stdlib>
using namespace metal;
struct _v { float _m0[1]; };
struct _g { uint _m0[1]; };
struct spvDescriptorSetBuffer0
{
    const device _v* vertex_output [[id(0)]];
    device _g* geometry_vb_output [[id(1)]];
    constant uint* trb_data [[id(2)]];
};
kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    uint _0 = gl_GlobalInvocationID.x;
    uint _1 = spvDescriptorSet0.trb_data[_0 * 3u];
    float _2 = (*spvDescriptorSet0.vertex_output)._m0[_1];
    uint _3 = _2 > 0.0 ? 1u : 0u;
    (*spvDescriptorSet0.geometry_vb_output)._m0[_0] = _3;
}
"#;

    #[test]
    fn compose_clip_z_captures_raw_z_before_gl_remap() {
        let src = compose(MESH_VS, LEAN_GS, &[2]).expect("clip z must compose");
        for gl_name in ["dm_mesh", "dm_mesh_run"] {
            let pat = format!("[[mesh]] void {gl_name}(");
            let start = src.find(&pat).expect(gl_name);
            let body = &src[start..src[start..].find("\n}\n").unwrap() + start];
            assert!(
                body.contains("main0_out dm_o = dm_vs_main0_z("),
                "{gl_name}"
            );
            let store_at = body
                .find("dm_rec[dm_t * 1u + 0u] = as_type<float>(dm_o.gl_Position.z);")
                .expect("store");
            let fma_at = body
                .find(
                    "dm_o.gl_Position.z = fma(dm_o.gl_Position.z, 0.5, dm_o.gl_Position.w * 0.5);",
                )
                .expect("fma");
            let set_at = body
                .find("dm_m.set_vertex(dm_t, dm_o);")
                .expect("set_vertex");
            assert!(store_at < fma_at && fma_at < set_at, "{gl_name}");
        }
        for z_name in ["dm_mesh_z", "dm_mesh_run_z"] {
            let pat = format!("[[mesh]] void {z_name}(");
            let start = src.find(&pat).expect(z_name);
            let body = &src[start..src[start..].find("\n}\n").unwrap() + start];
            assert!(body.contains("main0_out dm_o = dm_vs_main0_z("), "{z_name}");
            assert!(body.contains("dm_rec[dm_t * 1u + 0u] = as_type<float>(dm_o.gl_Position.z);"));
            assert!(!body.contains("fma(dm_o.gl_Position.z"));
        }
        assert_eq!(
            compose(MESH_VS, LEAN_GS, &[]),
            Err(MeshErr::Value("mesh: the kernel reads nothing".into()))
        );
        let no_z = &MESH_VS[..MESH_VS.find("vertex main0_out main0_z(").unwrap()];
        assert_eq!(
            compose(no_z, LEAN_GS, &[2]),
            Err(MeshErr::Value("mesh: clip z requires main0_z".into()))
        );
    }
}
