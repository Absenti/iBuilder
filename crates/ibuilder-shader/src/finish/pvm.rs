//! `dmsh_pvm.py`: a vertex shader as a Metal mesh shader (`<key>_bm`) that passes per-vertex attributes in per-primitive outputs, for the GPUs before Apple10.
//!
//! MSL 4.0's `vertex_value<T>` (Ampere's LDTRAM, `pervertex.rs`) is right on `MTLGPUFamilyApple10` only (A19, M5): an earlier GPU compiles it without a word and reads garbage. There the
//! host pairs the pixel shader's MSL 3.2 library (`<key>_bpv`, [`crate::pervertex::per_vertex_prim`]) with this one: a mesh shader that runs the vertex shader's pulling body once for each
//! corner of a triangle and writes the values of all three vertices into per-primitive outputs at `user(locn<64 + 3L + v>)`. A native mesh shader writes them itself ([`mesh_variant`]).
use super::abi;
use super::pyjson::J;
use super::vin::{drop_entries, pull_variant};
use crate::pervertex::BASE;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).expect("static regex"));
    };
}

/// Metal's limit on a mesh threadgroup's output (vertices and primitives)
const MESH_BYTES: i64 = 32768;
/// Metal's limit on the scalars of the vertex and primitive outputs together
const MESH_SCALARS: i64 = 124;
/// threadgroup staging kept to 16 KB
const TG_BUDGET: i64 = 16384;
const DRAW_SLOT: i64 = abi::PVM_DRAW_SLOT;

re!(RE_OUT_STRUCT, r"(?s)\nstruct main0_out\n\{\n(.*?)\n\};");
// a member line of struct main0_out: type, name, optional array bound (before or after the attributes: SPIRV-Cross puts [[clip_distance]] before [N])
re!(
    RE_OUT_MEM,
    r"^\s*(\w+?)([234]?)\s+(\w+)(?:\s*\[(\d+)\])?\s*((?:\[\[[^\]]+\]\]\s*)+)(?:\[(\d+)\]\s*)?;\s*$"
);
re!(RE_USER_LOC, r"\[\[user\(locn(\d+)\)");
re!(RE_PARAM, r"^(?:(.+?) (\w+) \[\[(\w+)(?:\((\d+)\))?\]\])$");

fn scalar_bytes(t: &str) -> Option<i64> {
    match t {
        "float" | "int" | "uint" => Some(4),
        "half" | "short" | "ushort" => Some(2),
        _ => None,
    }
}

fn builtin_v(a: &str) -> Option<&'static str> {
    Some(match a {
        "vertex_id" => "dm_vid",
        "instance_id" => "dm_iid",
        "base_instance" => "dm_bi",
        "base_vertex" => "dm_bv",
        _ => return None,
    })
}

/// `_params(s)`
fn params_of(s: &str) -> Vec<String> {
    let (mut out, mut depth, mut cur) = (Vec::new(), 0i32, String::new());
    for ch in s.chars() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            _ => {}
        }
        if ch == ',' && depth == 0 {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// `_entry(src, name)`: (start, end, the parameters) of `vertex main0_out <name>(...)`
fn entry_of(src: &str, name: &str) -> Option<(usize, usize, String)> {
    let r = super::rx::cached(&format!(r"\nvertex main0_out {name}\(([^\n]*)\)\n\{{\n")).ok()?;
    let c = r.captures(src)?;
    let w = c.get(0)?;
    Some((w.start(), w.end(), c[1].to_string()))
}

struct Member {
    base: String,
    width: i64,
    name: String,
    arr: i64,
    attrs: String,
    loc: Option<u32>,
    psize: bool,
    layer: bool,
    vp: bool,
}

impl Member {
    fn ty(&self) -> String {
        if self.width > 1 {
            format!("{}{}", self.base, self.width)
        } else {
            self.base.clone()
        }
    }
    fn scalars(&self) -> i64 {
        self.width * self.arr.max(1)
    }
    /// a vertex output of the mesh shader: neither the point size (a triangle has none) nor what a mesh shader writes for each primitive
    fn per_vertex(&self) -> bool {
        !self.psize && !self.layer && !self.vp
    }
}

/// `_parse_main0_out(msl)`: where the struct stands, and its members
fn parse_out(msl: &str) -> Result<(usize, usize, Vec<Member>), String> {
    let Some(c) = RE_OUT_STRUCT.captures(msl) else {
        return Err("pvm: no main0_out".into());
    };
    let whole = c.get(0).unwrap();
    let mut members = Vec::new();
    for raw in c[1].split('\n') {
        if raw.trim().is_empty() {
            continue;
        }
        let bad = || format!("pvm: output member not understood: {}", raw.trim());
        let m = RE_OUT_MEM.captures(raw).ok_or_else(bad)?;
        if scalar_bytes(&m[1]).is_none() {
            return Err(bad());
        }
        let attrs = m[5].to_string();
        let arr = match m.get(4).or_else(|| m.get(6)) {
            Some(a) => a.as_str().parse::<i64>().map_err(|_| bad())?,
            None => 0,
        };
        let loc = match RE_USER_LOC.captures(&attrs) {
            Some(l) => Some(l[1].parse::<u32>().map_err(|_| bad())?),
            None => None,
        };
        members.push(Member {
            base: m[1].to_string(),
            width: m[2].parse().unwrap_or(1),
            name: m[3].to_string(),
            arr,
            psize: attrs.contains("[[point_size]]"),
            layer: attrs.contains("[[render_target_array_index]]"),
            vp: attrs.contains("[[viewport_array_index]]"),
            attrs: attrs.trim().to_string(),
            loc,
        });
    }
    Ok((whole.start(), whole.end(), members))
}

/// `_pack_u4(expr, base, width)`: a vertex output's bits as uint4 (the lanes it has not: 0, 0, 1.0f)
fn pack_u4(e: &str, base: &str, width: i64) -> String {
    let (bits, wide) = match base {
        "float" | "int" | "uint" => (true, e.to_string()),
        "half" => (
            true,
            match width {
                1 => format!("float({e})"),
                w => format!("float{w}({e})"),
            },
        ),
        _ => (false, e.to_string()),
    };
    let u = |n: i64| {
        let t = if n == 1 {
            "uint".to_string()
        } else {
            format!("uint{n}")
        };
        if bits {
            format!("as_type<{t}>({wide})")
        } else {
            format!("{t}({wide})")
        }
    };
    match width {
        4 => u(4),
        3 => format!("uint4({}, 0x3f800000u)", u(3)),
        2 => format!("uint4({}, 0u, 0x3f800000u)", u(2)),
        _ => format!("uint4({}, 0u, 0u, 0x3f800000u)", u(1)),
    }
}

/// `_prims_for(vbytes, pbytes, nlocs, p_extra)`: the triangles a threadgroup takes within Metal's mesh output and the staging budget
fn prims_for(vbytes: i64, pbytes: i64, nlocs: i64, p_extra: i64) -> Result<i64, String> {
    let tg_per_v = 16 * nlocs + 1 + 4 * p_extra;
    [32, 16, 8, 4, 2, 1]
        .into_iter()
        .find(|p| 3 * p * vbytes + p * pbytes <= MESH_BYTES && 3 * p * tg_per_v <= TG_BUDGET)
        .ok_or_else(|| {
            format!("pvm: one triangle ({vbytes}B vert, {pbytes}B prim) exceeds Metal mesh limits")
        })
}

/// `select_locs(msl, game_locs, pair_locs)`: the widest list of attribute locations this vertex shader can pass within Metal's 124 scalars: those of every pixel shader of the game, else those of the
/// pixel shaders it is paired with, else those it writes
pub fn select_locs(
    msl: &str,
    game: &BTreeSet<u32>,
    pair: &BTreeSet<u32>,
) -> Result<Vec<u32>, String> {
    if game.is_empty() {
        return Ok(Vec::new());
    }
    let (_, _, members) = parse_out(msl)?;
    let v_scalars: i64 = members
        .iter()
        .filter(|m| m.per_vertex())
        .map(Member::scalars)
        .sum();
    let p_extra = members.iter().filter(|m| m.layer || m.vp).count() as i64;
    let budget = (MESH_SCALARS - v_scalars - p_extra).div_euclid(12);
    if budget <= 0 {
        return Ok(Vec::new());
    }
    let budget = budget as usize;
    if game.len() <= budget {
        return Ok(game.iter().copied().collect());
    }
    if !pair.is_empty() && pair.len() <= budget {
        return Ok(pair.iter().copied().collect());
    }
    let written: BTreeSet<u32> = members
        .iter()
        .filter(|m| m.arr == 0)
        .filter_map(|m| m.loc)
        .filter(|l| game.contains(l))
        .collect();
    let of = if written.is_empty() { game } else { &written };
    Ok(of.iter().copied().take(budget).collect())
}

/// `variant(vs_src, pv_locs)`: the mesh library's MSL and what the reflection says of it (`pvm`), or why there is none
pub fn variant(vs_src: &str, pv_locs: &[u32]) -> Result<(String, J), String> {
    let locs: Vec<u32> = pv_locs
        .iter()
        .copied()
        .collect::<BTreeSet<u32>>()
        .into_iter()
        .collect();
    if locs.is_empty() {
        return Err("no per-vertex locations".into());
    }
    if locs.iter().any(|l| *l >= 32) {
        return Err("per-vertex location out of 0..31 range".into());
    }

    let (mut src, has_pull, want): (String, bool, Vec<&str>) = match pull_variant(vs_src) {
        Ok((s, info)) => {
            let z = info.get("entry_z").is_some_and(J::is_truthy);
            (
                s,
                true,
                if z {
                    vec!["main0", "main0_z"]
                } else {
                    vec!["main0"]
                },
            )
        }
        Err(e) if e == "no stage input" => {
            let s = drop_entries(vs_src, &["main0", "main0_z"]);
            let want: Vec<&str> = ["main0", "main0_z"]
                .into_iter()
                .filter(|e| entry_of(&s, e).is_some())
                .collect();
            if want.is_empty() {
                return Err("no main0 entry".into());
            }
            (s, false, want)
        }
        Err(e) => return Err(format!("no pulling entry: {e}")),
    };
    let taken = || format!("buffer {DRAW_SLOT} is taken");
    if src.contains(&format!("[[buffer({DRAW_SLOT})]]")) {
        return Err(taken());
    }

    let (st_a, st_b, members) = parse_out(&src)?;
    let vmem: Vec<&Member> = members.iter().filter(|m| m.per_vertex()).collect();
    let layer = members.iter().find(|m| m.layer);
    let vp = members.iter().find(|m| m.vp);
    let nl = locs.len() as i64;
    let p_extra = layer.is_some() as i64 + vp.is_some() as i64;
    let scalars = vmem.iter().map(|m| m.scalars()).sum::<i64>() + 12 * nl + p_extra;
    if scalars > MESH_SCALARS {
        return Err(format!(
            "mesh scalar count {scalars} exceeds Metal limit {MESH_SCALARS}"
        ));
    }
    let v_bytes: i64 = vmem
        .iter()
        .map(|m| m.scalars() * scalar_bytes(&m.base).unwrap_or(4))
        .sum();
    let p = prims_for(v_bytes, 4 + 4 * p_extra + 48 * nl, nl, p_extra)?;
    let corners = 3 * p;

    // the wide-line entries dmsh_pull adds are not for a mesh library
    if let Some(cut) = src.find("\nstatic inline main0_in dm_wl_in(") {
        src.truncate(cut);
        src.push('\n');
    }

    // main0_out as a plain struct, which dm_vs_<entry> returns; dm_pv_vout holds the mesh vertex's attributes, dm_pv_prim the primitive's
    let mut plain = Vec::new();
    for m in &members {
        let arr = if m.arr != 0 {
            format!("[{}]", m.arr)
        } else {
            String::new()
        };
        plain.push(format!("    {} {}{arr};", m.ty(), m.name));
    }
    let mut vout = Vec::new();
    for m in &vmem {
        vout.push(if m.arr != 0 {
            format!("    {} {} {} [{}];", m.ty(), m.name, m.attrs, m.arr)
        } else {
            format!("    {} {} {};", m.ty(), m.name, m.attrs)
        });
    }
    let mut prim = vec!["    bool dm_culled [[primitive_culled]];".to_string()];
    if layer.is_some() {
        prim.push("    uint dm_layer [[render_target_array_index]];".into());
    }
    if vp.is_some() {
        prim.push("    uint dm_vp [[viewport_array_index]];".into());
    }
    for l in &locs {
        for v in 0..3u64 {
            prim.push(format!(
                "    float4 dm_pv{l}_{v} [[user(locn{})]];",
                BASE + 3 * u64::from(*l) + v
            ));
        }
    }
    let structs = format!(
        "\nstruct main0_out\n{{\n{}\n}};\nstruct dm_pv_vout\n{{\n{}\n}};\nstruct dm_pv_prim\n{{\n{}\n}};\nstruct dm_pv_draw\n{{\n    device const uchar* ib;\n    device const uint* ind;\n    uint itype;\n    uint prim;\n    uint first;\n    uint count;\n    int base_vertex;\n    uint base_instance;\n    uint restart;\n    uint ri;\n}};",
        plain.join("\n"),
        vout.join("\n"),
        prim.join("\n")
    );
    let tail = src.get(st_b..).unwrap_or("").to_string();
    src.truncate(st_a.min(src.len()));
    src.push_str(&structs);
    src.push_str(&tail);

    let mut entries: Vec<(&str, Vec<String>)> = Vec::new();
    let mut res: Option<Vec<String>> = None;
    for name in want {
        let Some((a, b, params)) = entry_of(&src, name) else {
            if name == "main0" {
                return Err("main0 signature not recognized".into());
            }
            continue;
        };
        let (mut args, mut fparams, mut rparams) = (Vec::new(), Vec::new(), Vec::new());
        for prm in params_of(&params) {
            let Some(c) = RE_PARAM.captures(&prm) else {
                return Err(format!("vertex parameter not recognized: {prm}"));
            };
            fparams.push(format!("{} {}", &c[1], &c[2]));
            match &c[3] {
                k if builtin_v(k).is_some() => args.push(builtin_v(k).unwrap().to_string()),
                k @ ("buffer" | "texture" | "sampler") => {
                    if k == "buffer"
                        && c.get(4).and_then(|n| n.as_str().parse::<i64>().ok()) == Some(DRAW_SLOT)
                    {
                        return Err(taken());
                    }
                    args.push(c[2].to_string());
                    rparams.push(prm.clone());
                }
                _ => return Err(format!("unsupported vertex parameter: {prm}")),
            }
        }
        if res.as_ref().is_some_and(|r| *r != rparams) {
            return Err("main0 and main0_z differ in resource parameters".into());
        }
        res = Some(rparams);
        src = format!(
            "{}\nstatic inline main0_out dm_vs_{name}({})\n{{\n{}",
            &src[..a],
            fparams.join(", "),
            &src[b..]
        );
        entries.push((name, args));
    }
    if entries.is_empty() {
        return Err("no vertex entries".into());
    }

    let copy: Vec<String> = vmem
        .iter()
        .map(|m| {
            let n = &m.name;
            if m.arr != 0 {
                format!("        for (uint dm_k = 0u; dm_k < {}u; dm_k++) dm_vo.{n}[dm_k] = dm_o.{n}[dm_k];", m.arr)
            } else {
                format!("        dm_vo.{n} = dm_o.{n};")
            }
        })
        .collect();
    let copy = copy.join("\n");

    // each location in main0_out; one the shader does not write reads (0, 0, 0, 1)
    let mut by_loc: BTreeMap<u32, (&Member, Option<i64>)> = BTreeMap::new();
    for m in &members {
        let Some(l) = m.loc else { continue };
        if m.arr != 0 {
            for k in 0..m.arr {
                by_loc.insert(l.saturating_add(k as u32), (m, Some(k)));
            }
        } else {
            by_loc.insert(l, (m, None));
        }
    }
    let (mut decls, mut stores, mut inits) = (Vec::new(), Vec::new(), vec!["dm_c0".to_string()]);
    for l in &locs {
        decls.push(format!("    threadgroup uint4 dm_s{l}[{corners}];"));
        let v = match by_loc.get(l) {
            Some((m, k)) => {
                let e = match k {
                    Some(k) => format!("dm_o.{}[{k}]", m.name),
                    None => format!("dm_o.{}", m.name),
                };
                pack_u4(&e, &m.base, m.width)
            }
            None => "uint4(0u, 0u, 0u, 0x3f800000u)".into(),
        };
        stores.push(format!("        dm_s{l}[dm_t] = {v};"));
    }
    for (m, arr) in [(layer, "dm_slayer"), (vp, "dm_svp")] {
        if let Some(m) = m {
            decls.push(format!("    threadgroup uint {arr}[{corners}];"));
            stores.push(format!("        {arr}[dm_t] = uint(dm_o.{});", m.name));
            inits.push(format!("{arr}[dm_b]"));
        }
    }
    for l in &locs {
        inits.push(format!("as_type<float4>(dm_s{l}[dm_b])"));
        inits.push(format!("as_type<float4>(dm_s{l}[dm_b + 1u])"));
        inits.push(format!("as_type<float4>(dm_s{l}[dm_b + 2u])"));
    }
    let (decls, stores, inits) = (decls.join("\n"), stores.join("\n"), inits.join(", "));
    let res = res
        .filter(|r| !r.is_empty())
        .map(|r| format!(", {}", r.join(", ")))
        .unwrap_or_default();

    let mut out = src;
    out.push('\n');
    let mut fns = Vec::new();
    for (name, args) in &entries {
        let mut f = String::new();
        let mname = if *name == "main0" {
            "dm_pvm"
        } else {
            "dm_pvm_z"
        };
        let args = args.join(", ");
        let _ = write!(
            f,
            r"
[[mesh]] void {mname}(metal::mesh<dm_pv_vout, dm_pv_prim, {corners}, {p}, metal::topology::triangle> dm_m{res},
    constant dm_pv_draw& dm_d [[buffer({DRAW_SLOT})]],
    uint dm_t [[thread_index_in_threadgroup]], uint3 dm_tg [[threadgroup_position_in_grid]])
{{
{decls}
    threadgroup uchar dm_cut[{corners}];
    uint dm_cnt = dm_d.ind ? dm_d.ind[0] : dm_d.count;
    uint dm_first = dm_d.ind ? dm_d.ind[2] : dm_d.first;
    int dm_bv_i = dm_d.ind ? (dm_d.itype != 0u ? int(dm_d.ind[3]) : 0) : dm_d.base_vertex;
    uint dm_bi = dm_d.ind ? (dm_d.itype != 0u ? dm_d.ind[4] : dm_d.ind[3]) : dm_d.base_instance;
    uint dm_nprims = dm_d.prim == 4u ? dm_cnt / 3u
                   : (dm_d.prim == 5u || dm_d.prim == 6u) ? (dm_cnt >= 2u ? dm_cnt - 2u : 0u)
                   : (dm_cnt / 4u) * 2u;
    uint dm_p0 = dm_tg.x * {p}u;
    uint dm_np = dm_p0 < dm_nprims ? min({p}u, dm_nprims - dm_p0) : 0u;
    if (dm_t < dm_np * 3u)
    {{
        uint dm_tri = dm_p0 + dm_t / 3u;
        uint dm_c = dm_t - (dm_t / 3u) * 3u;
        uint dm_pos = dm_d.prim == 4u ? (dm_tri * 3u + dm_c)
                    : dm_d.prim == 5u ? ((dm_tri & 1u) != 0u ? (dm_tri + (dm_c == 0u ? 0u : 3u - dm_c)) : (dm_tri + dm_c))
                    : dm_d.prim == 6u ? (dm_c == 0u ? 0u : dm_tri + dm_c)
                    : ((dm_tri >> 1u) * 4u + (dm_c == 0u ? 0u : (dm_tri & 1u) + dm_c));
        uint dm_i = dm_first + dm_pos;
        uint dm_raw = dm_d.itype == 0u ? dm_i
                    : dm_d.itype == 1u ? uint(dm_d.ib[dm_i])
                    : dm_d.itype == 2u ? uint(((device const ushort*)dm_d.ib)[dm_i])
                    : ((device const uint*)dm_d.ib)[dm_i];
        bool dm_r = dm_d.itype != 0u && dm_d.restart != 0u && dm_raw == dm_d.ri;
        dm_cut[dm_t] = uchar(dm_r);
        uint dm_vid = dm_r ? 0u : (dm_raw + uint(dm_bv_i));
        uint dm_bv = dm_d.itype != 0u ? uint(dm_bv_i) : dm_first;
        uint dm_iid = dm_bi + dm_tg.y;
        (void)dm_vid; (void)dm_bv; (void)dm_iid;
        main0_out dm_o = dm_r ? main0_out{{}} : dm_vs_{name}({args});
        dm_pv_vout dm_vo{{}};
{copy}
        dm_m.set_vertex(dm_t, dm_vo);
{stores}
    }}
    if (dm_t == 0u) dm_m.set_primitive_count(dm_np);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (dm_t < dm_np)
    {{
        uint dm_b = dm_t * 3u;
        bool dm_c0 = (dm_cut[dm_b] | dm_cut[dm_b + 1u] | dm_cut[dm_b + 2u]) != 0u;
        dm_m.set_index(dm_b, dm_b);
        dm_m.set_index(dm_b + 1u, dm_b + 1u);
        dm_m.set_index(dm_b + 2u, dm_b + 2u);
        dm_m.set_primitive(dm_t, dm_pv_prim{{{inits}}});
    }}
}}"
        );
        fns.push(f);
    }
    out.push_str(&fns.join("\n"));
    out.push('\n');
    let raw = crate::steps::raw_noinline(&out, "ms");
    let cached = crate::steps::raw_cache_by_value(&raw);
    let out = crate::steps::sparse_storage_inline(&cached, "ms").into_owned();
    let info = J::obj()
        .with("entry", "dm_pvm")
        .with(
            "entry_z",
            if entries.iter().any(|(n, _)| *n == "main0_z") {
                J::from("dm_pvm_z")
            } else {
                J::Null
            },
        )
        .with("prims", p)
        .with("locs", J::Arr(locs.iter().map(|l| J::from(*l)).collect()))
        .with("pull", has_pull)
        .with("slot", DRAW_SLOT);
    Ok((out, info))
}

// ---------- a native mesh shader (dmsh_meshstage.py) ----------
// Its primitives and their vertices are in the stage memory once the body has run: each primitive writes its three vertices' values of the locations LDTRAM pixel shaders read.
// The patterns take a text without its indentation too (minify.rs).
re!(
    RE_MESH_T,
    r"\nusing dm_mesh_t = metal::mesh<dm_vertex_t, (dm_prim_t|void), (\d+), (\d+), metal::topology::(\w+)>;\n"
);
re!(
    RE_VLOOP,
    r"(?s)\n *for \(uint n = ([\w.]+); n < \d+u; n \+= (\d+)u\)\n *\{\n *uint b = ([^;\n]+);\n *dm_vertex_t v;\n(.*?)\n *dm_out\.set_vertex\(n, v\);\n"
);
re!(
    RE_ILOOP,
    r"\n *for \(uint n = [\w.]+; n < np \* 3u; n \+= \d+u\)\n *\{\n *uint at = (\d+)u \+ n;\n *dm_out\.set_index\(n, \((\w+)\[at >> 2\] >> \(\(at & 3u\) \* 8u\)\) & 0xffu\);\n"
);
re!(
    RE_FIELD,
    r" *(?:float|uint)([234]?) (\w+) \[\[([^\]]+)\]\];\n"
);
re!(RE_SETP, r"\n *dm_out\.set_primitive\(n, p\);\n");
re!(RE_LOCN, r"user\(locn(\d+)\)");
re!(RE_VSET, r"(?m)^ *v\.(\w+) = ([^\n]+);$");
re!(RE_N, r"\bn\b");

/// a value of `width` components as a float4: 0, 0, 0, 1 for those it has not
fn wide4(width: i64, v: &str) -> String {
    match width {
        1 => format!("float4({v}, 0.0, 0.0, 1.0)"),
        2 => format!("float4({v}, 0.0, 1.0)"),
        3 => format!("float4({v}, 1.0)"),
        _ => v.to_string(),
    }
}

/// `_fields(msl, name)`: a field of the struct, its width and its location
fn stage_fields(msl: &str, name: &str) -> Result<Vec<(String, i64, Option<u32>)>, String> {
    let head = format!("\nstruct {name} {{\n");
    let body = msl
        .find(&head)
        .and_then(|a| msl.get(a + head.len()..))
        .and_then(|r| r.split_once("};\n"))
        .map(|(b, _)| b)
        .ok_or_else(|| format!("pvm: no {name}"))?;
    let bad = || format!("pvm: {name} not understood");
    let mut got = Vec::new();
    for f in RE_FIELD.captures_iter(body) {
        let loc = match RE_LOCN.captures(&f[3]) {
            Some(l) => Some(l[1].parse::<u32>().map_err(|_| bad())?),
            None => None,
        };
        got.push((f[2].to_string(), f[1].parse().unwrap_or(1), loc));
    }
    if got.len() != body.matches('\n').count() {
        return Err(bad());
    }
    Ok(got)
}

/// `re.split(r'(?=\[\[(?:mesh|object)\]\] void )', text)`
fn stage_parts(text: &str) -> Vec<&str> {
    let mut at: Vec<usize> = ["[[mesh]] void ", "[[object]] void "]
        .iter()
        .flat_map(|m| text.match_indices(m).map(|(i, _)| i))
        .collect();
    at.sort_unstable();
    let (mut out, mut from) = (Vec::new(), 0);
    for i in at {
        out.push(&text[from..i]);
        from = i;
    }
    out.push(&text[from..]);
    out
}

/// `mesh_variant(msl, game_locs, pair_locs)`: a mesh shader's finished text whose primitives also carry their vertices' values, for the pixel shaders' `<key>_bpv` (the entries keep their names),
/// and its `pvm`; or why there is none. The locations are the game's when Metal's limits leave room for them all, else its own pixel shaders'
pub fn mesh_variant(
    msl: &str,
    game: &BTreeSet<u32>,
    pair: &BTreeSet<u32>,
) -> Result<(String, J), String> {
    let t = RE_MESH_T.captures(msl).ok_or("no mesh stage")?;
    let whole = t.get(0).unwrap();
    if &t[4] != "triangle" {
        return Err(format!("its primitives are {}s", &t[4]));
    }
    let num = |s: &str| s.parse::<i64>().map_err(|_| "no mesh stage".to_string());
    let (max_v, max_p) = (num(&t[2])?, num(&t[3])?);
    let vert = stage_fields(msl, "dm_vertex_t")?;
    let prim = if &t[1] == "dm_prim_t" {
        stage_fields(msl, "dm_prim_t")?
    } else {
        Vec::new()
    };
    let sum = |f: &[(String, i64, Option<u32>)]| f.iter().map(|x| x.1).sum::<i64>();
    let (vs, ps) = (sum(&vert), sum(&prim));
    let fits = |n: usize| {
        let own = ps + 12 * n as i64;
        vs + own <= MESH_SCALARS
            && max_v
                .saturating_mul(vs * 4)
                .saturating_add(max_p.saturating_mul(own * 4))
                <= MESH_BYTES
    };
    // the last: the game's that it writes, for a shader learned in play, whose pairs nothing knows
    let written: BTreeSet<u32> = vert
        .iter()
        .chain(&prim)
        .filter_map(|x| x.2)
        .filter(|l| game.contains(l))
        .collect();
    let locs: Vec<u32> = [game, pair, &written]
        .into_iter()
        .find(|l| !l.is_empty() && fits(l.len()))
        .ok_or("no room for them in a Metal mesh's outputs")?
        .iter()
        .copied()
        .collect();
    if locs.iter().any(|l| *l >= 32) {
        return Err("per-vertex location out of 0..31 range".into());
    }
    let mut fields = String::new();
    for l in &locs {
        for k in 0..3u64 {
            let _ = writeln!(
                fields,
                "    float4 dm_pv{l}_{k} [[user(locn{})]];",
                BASE + 3 * u64::from(*l) + k
            );
        }
    }
    let of = |f: &[(String, i64, Option<u32>)]| -> BTreeMap<u32, (String, i64)> {
        f.iter()
            .filter_map(|(n, w, l)| l.map(|l| (l, (n.clone(), *w))))
            .collect()
    };
    let (vof, pof) = (of(&vert), of(&prim));
    let mut out = String::with_capacity(msl.len() + 4096);
    if prim.is_empty() {
        out.push_str(&msl[..whole.start()]);
        let _ = write!(out, "\nstruct dm_prim_t {{\n{fields}}};");
    } else {
        let at = msl
            .find("\nstruct dm_prim_t {\n")
            .and_then(|a| Some(a + msl.get(a..)?.find("};\n")?))
            .filter(|at| *at <= whole.start())
            .ok_or("mesh stage not recognized")?;
        out.push_str(&msl[..at]);
        out.push_str(&fields);
        out.push_str(&msl[at..whole.start()]);
    }
    let _ = write!(
        out,
        "\nusing dm_mesh_t = metal::mesh<dm_vertex_t, dm_prim_t, {max_v}, {max_p}, metal::topology::triangle>;\n"
    );
    // the parts from one entry to the next: each mesh entry has one loop over its vertices, one over its indices, and one over its primitives when they have outputs of their own
    let mut done = 0;
    for body in stage_parts(&msl[whole.end()..]) {
        if !body.starts_with("[[mesh]]") {
            out.push_str(body);
            continue;
        }
        let odd = || "mesh entry not recognized".to_string();
        let v = RE_VLOOP.captures(body).ok_or_else(odd)?;
        let ix = RE_ILOOP.captures(body).ok_or_else(odd)?;
        let ix_at = ix.get(0).unwrap().start();
        let sp = RE_SETP.find(body).map(|m| m.start());
        if prim.is_empty() == sp.is_some() || sp.is_some_and(|s| s > ix_at) {
            return Err(odd());
        }
        let sets: BTreeMap<String, String> = RE_VSET
            .captures_iter(&v[4])
            .map(|m| (m[1].to_string(), m[2].to_string()))
            .collect();
        let mut lines = String::new();
        for l in &locs {
            let Some((n, w)) = pof.get(l) else { continue };
            for k in 0..3 {
                let _ = writeln!(
                    lines,
                    "        p.dm_pv{l}_{k} = {};",
                    wide4(*w, &format!("p.{n}"))
                );
            }
        }
        let block = RE_N.replace_all(&v[3], "i");
        for k in 0..3 {
            let _ = writeln!(
                lines,
                "        {{\n            uint at = {}u + n * 3u + {k}u, i = min(({}[at >> 2] >> ((at & 3u) * 8u)) & 0xffu, {}u), b = {block};",
                &ix[1],
                &ix[2],
                max_v - 1
            );
            for l in locs.iter().filter(|l| !pof.contains_key(l)) {
                let value = vof
                    .get(l)
                    .and_then(|(n, w)| sets.get(n).map(|v| wide4(*w, v)))
                    .unwrap_or_else(|| "float4(0.0, 0.0, 0.0, 1.0)".into());
                let _ = writeln!(lines, "            p.dm_pv{l}_{k} = {value};");
            }
            lines.push_str("        }\n");
        }
        match sp {
            Some(s) => {
                out.push_str(&body[..=s]);
                out.push_str(&lines);
                out.push_str(&body[s + 1..]);
            }
            None => {
                out.push_str(&body[..=ix_at]);
                let _ = write!(
                    out,
                    "    for (uint n = {}; n < np; n += {}u)\n    {{\n        dm_prim_t p;\n{lines}        dm_out.set_primitive(n, p);\n    }}\n",
                    &v[1], &v[2]
                );
                out.push_str(&body[ix_at + 1..]);
            }
        }
        done += 1;
    }
    if done != 2 {
        return Err(format!("{done} mesh entries"));
    }
    let info = J::obj()
        .with("entry", "main0")
        .with("entry_z", "main0_z")
        .with("locs", J::Arr(locs.iter().map(|l| J::from(*l)).collect()))
        .with("mesh", true);
    Ok((out, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A build with the minifier may hold only the minified source: every fixture that makes a mesh library plain makes the same one minified
    #[test]
    fn a_minified_vertex_shader_gives_the_same_mesh_library() {
        use crate::minify::minify_msl;
        let data = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/finish_cases.json"
        ))
        .unwrap();
        let cases: serde_json::Value = serde_json::from_slice(&data).unwrap();
        let mut made = 0;
        for x in cases["vlib"].as_array().unwrap() {
            let msl = x["msl"].as_str().unwrap();
            let Ok((plain, info)) = variant(msl, &[1, 3]) else {
                continue;
            };
            let (small, small_info) = variant(&minify_msl(msl), &[1, 3]).expect("made minified");
            assert_eq!(minify_msl(&small), minify_msl(&plain));
            assert_eq!(small_info.dump(), info.dump());
            made += 1;
        }
        assert!(made > 20, "{made}");
    }
}
