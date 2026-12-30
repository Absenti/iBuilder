//! dmsh_rewrite.per_vertex: the translator's per-vertex attribute reads of a pixel shader (`dm_pv<L>_<v>` flat inputs at user(locn<64 + 3L + v>), Ampere's LDTRAM) as one
//! `vertex_value<float4>` at user(locn<L>) and `.get(vertex_index::...)` on each read. [`per_vertex_prim`] is the way back, for the GPUs before Apple10 (`finish/pvm.rs`).
use crate::text::*;
use crate::{PostError, failed};
use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::LazyLock;

/// PER_VERTEX_BASE: the translator's Declarations.PerVertexLocationBase
pub const BASE: u64 = 64;

/// METAL4: in a source that needs MSL 4.0
pub const METAL4: &str = "vertex_value<";

const VERTEX_INDEX: [&str; 3] = ["first", "second", "third"];

static RE_VV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\n    vertex_value<float4> dm_pv(\d+) \[\[user\(locn(\d+)\)\]\];")
        .expect("static regex")
});
static RE_GET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\.dm_pv(\d+)\.get\(vertex_index::(first|second|third)\)").expect("static regex")
});

/// `dmsh_rewrite.per_vertex_prim`: the inverse of [`per_vertex`]: a source's `vertex_value<float4>` as flat per-primitive inputs `float4 dm_pv<L>_<0|1|2> [[user(locn<64 + 3L + v>), flat]]`
/// (MSL 3.2), which the mesh shader of `finish/pvm.rs` writes. `None`: the source reads no per-vertex value. With the text, the sorted attribute locations.
pub fn per_vertex_prim(msl: &str) -> Result<Option<(String, Vec<u32>)>, String> {
    if !contains(msl, METAL4) {
        return Ok(None);
    }
    let mut locs: Vec<u32> = Vec::new();
    for m in RE_VV.captures_iter(msl) {
        let l = m[1].parse::<u32>().unwrap_or(u32::MAX);
        if l == u32::MAX || m[2].parse() != Ok(l) {
            return Err(format!(
                "per-vertex vertex_value dm_pv{l} at user(locn{})",
                &m[2]
            ));
        }
        locs.push(l);
    }
    if locs.is_empty() {
        return Ok(None);
    }
    locs.sort_unstable();
    locs.dedup();
    let out = RE_VV.replace_all(msl, |m: &Captures| {
        let l: u64 = m[1].parse().unwrap_or(0);
        (0..3)
            .map(|v| {
                format!(
                    "\n    float4 dm_pv{l}_{v} [[user(locn{}), flat]];",
                    BASE + 3 * l + v
                )
            })
            .collect::<String>()
    });
    let out = RE_GET.replace_all(&out, |m: &Captures| {
        let v = VERTEX_INDEX.iter().position(|x| *x == &m[2]).unwrap_or(0);
        format!(".dm_pv{}_{v}", &m[1])
    });
    if contains(&out, METAL4) {
        return Err("per_vertex_prim left vertex_value behind".into());
    }
    Ok(Some((out.into_owned(), locs)))
}

struct M<'a> {
    start: usize,
    end: usize,
    l: &'a str,
    v: &'a str,
    loc: &'a str,
}

/// PER_VERTEX_IN `\n    float4 dm_pv(\d+)_([012]) \[\[user\(locn(\d+)\)(?:, flat)?\]\];` at `p`
fn per_vertex_in(src: &str, p: usize) -> Option<M<'_>> {
    let mut c = Cur::at(src, p);
    if !c.lit("\n    float4 dm_pv") {
        return None;
    }
    let l = c.digits()?;
    if !c.lit("_") {
        return None;
    }
    let vpos = c.i;
    if !matches!(c.peek(), Some(b'0' | b'1' | b'2')) {
        return None;
    }
    c.i += 1;
    if !c.lit(" [[user(locn") {
        return None;
    }
    let loc = c.digits()?;
    if !c.lit(")") {
        return None;
    }
    c.lit(", flat");
    if !c.lit("]];") {
        return None;
    }
    Some(M {
        start: p,
        end: c.i,
        l,
        v: &src[vpos..vpos + 1],
        loc,
    })
}

pub fn per_vertex(src: &str) -> Result<Cow<'_, str>, PostError> {
    let b = src.as_bytes();
    let mut found: Vec<M> = Vec::new();
    let mut from = 0;
    while let Some(p) = find_b(b, b"\n    float4 dm_pv", from) {
        match per_vertex_in(src, p) {
            Some(m) => {
                from = m.end;
                found.push(m);
            }
            None => from = p + 1,
        }
    }
    if found.is_empty() {
        return Ok(Cow::Borrowed(src));
    }
    let num = |s: &str| -> u64 { s.parse::<u64>().unwrap_or(u64::MAX) };
    for m in &found {
        if num(m.loc)
            != BASE
                .saturating_add(3u64.saturating_mul(num(m.l)))
                .saturating_add(num(m.v))
        {
            return Err(failed(
                "per_vertex",
                format!(
                    "per-vertex input dm_pv{}_{} at user(locn{}), not at the translator's location",
                    m.l, m.v, m.loc
                ),
            ));
        }
    }
    let mut locs: Vec<u64> = found.iter().map(|m| num(m.l)).collect();
    locs.sort_unstable();
    locs.dedup();
    // st = re.search(r'\nstruct main0_in\n\{(\n.*?)\n\};', msl, re.S)
    let head = "\nstruct main0_in\n{\n";
    let Some(h) = find(src, head, 0) else {
        return Err(failed("per_vertex", "per-vertex inputs outside main0_in"));
    };
    let g0 = h + head.len() - 1; // group 1 starts at the newline after the brace
    let Some(g1) = find(src, "\n};", g0 + 1) else {
        return Err(failed("per_vertex", "per-vertex inputs outside main0_in"));
    };
    if !found.iter().all(|m| g0 <= m.start && m.start < g1) {
        return Err(failed("per_vertex", "per-vertex inputs outside main0_in"));
    }
    let group = &src[g0..g1];
    if let Some(l) = locs
        .iter()
        .find(|l| contains(group, &format!("[[user(locn{l})")))
    {
        return Err(failed(
            "per_vertex",
            format!("attribute {l} read both per vertex and as an ordinary input"),
        ));
    }
    let mut out = String::with_capacity(src.len());
    out.push_str(&src[..found[0].start]);
    for l in &locs {
        out.push_str(&format!(
            "\n    vertex_value<float4> dm_pv{l} [[user(locn{l})]];"
        ));
    }
    for w in found.windows(2) {
        out.push_str(&src[w[0].end..w[1].start]);
    }
    out.push_str(&src[found[found.len() - 1].end..]);
    // re.sub(r'\.dm_pv(\d+)_([012])\b', ...)
    let ob = out.as_bytes();
    let mut res = String::with_capacity(out.len() + 64);
    let (mut at, mut from) = (0, 0);
    while let Some(p) = find_b(ob, b".dm_pv", from) {
        from = p + 1;
        let mut c = Cur::at(&out, p + 6);
        let Some(l) = c.digits() else { continue };
        if !c.lit("_") {
            continue;
        }
        let Some(&v) = ob.get(c.i) else { continue };
        if !matches!(v, b'0' | b'1' | b'2') {
            continue;
        }
        c.i += 1;
        if c.i < ob.len() && is_word(ob[c.i]) {
            continue;
        }
        res.push_str(&out[at..p]);
        res.push_str(&format!(
            ".dm_pv{l}.get(vertex_index::{})",
            VERTEX_INDEX[(v - b'0') as usize]
        ));
        at = c.i;
        from = at;
    }
    res.push_str(&out[at..]);
    Ok(Cow::Owned(res))
}
