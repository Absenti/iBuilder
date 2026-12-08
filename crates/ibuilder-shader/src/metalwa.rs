//! `dmsh_metalwa.py` (nxnative 34a7b06, b89b2fee / f7f128a4): MSL rewrites around Apple Metal GPU compiler bugs, after KosmicKrisp's workarounds (Mesa, MIT).
//!
//! * KK3: every `spvSubgroupBallot(v)` call becomes `dm_mwa_ballot(v, lane)`, an always-inline helper that takes `simd_or(uint(v) << lane)` when the bool function constant
//!   `dm_mwa3_fc` (`DMSH_MWA_FC`) is defined and true, and `simd_ballot` otherwise; the lane ID is brought by value to every function that now needs it.
//! * KK9: every loop `break;` (never a switch's) in a function that uses subgroup operations (directly or through callees) is guarded by `if ((ulong)simd_active_threads_mask())`.
//!
//! `apply(msl)` is the Python's `apply(msl)` with its defaults (`enable = {3, 9}`, `gate = 'fc'`): the same text, the same statistics, the same `ValueError` messages (as
//! `Err(String)`). A source without subgroup operations, one already marked, or one with a vertex function is returned unchanged.
use crate::text::is_word;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::LazyLock;

pub const FC_NAME: &str = "dm_mwa3_fc";
pub const MARK: &str = "// dmsh_metalwa:";
pub const LANE: &str = "gl_SubgroupInvocationID";
const FC_KK3: i64 = crate::finish::abi::MWA_FC;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}
static SUBGROUP: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(?:simd_\w+|quad_\w+|spvSubgroup\w+|dm_mwa_ballot)\s*\("));
static ATTR: LazyLock<Regex> =
    LazyLock::new(|| re(r"__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)"));
static ENTRY_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(?:\[\[[^\]]*\]\]\s*)*(?:kernel|fragment|vertex)\b|^\[\[(?:mesh|object)\]\]\b")
});
static VERTEX_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^(?:\[\[[^\]]*\]\]\s*)*vertex\s"));
static LANE_ATTR: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(\w+)\s*\[\[thread_index_in_simdgroup\]\]"));
static LANE_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"\bgl_SubgroupInvocationID\b"));
static COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)//[^\n]*|/\*.*?\*/"));
/// `_KK9_TOK.search(s, pos)` (`\b(?:for|while|switch)\s*\(|\bdo\b(?!\s*\w)|[{}]|;|\bbreak\s*;`) as a scanner: the leftmost token at or after `pos`, (start, end)
fn kk9_tok(s: &[u8], pos: usize) -> Option<(usize, usize)> {
    use crate::text::skip_space;
    let mut i = pos;
    while i < s.len() {
        let c = s[i];
        if matches!(c, b'{' | b'}' | b';') {
            return Some((i, i + 1));
        }
        if is_word(c) && (i == 0 || !is_word(s[i - 1])) {
            for k in [&b"for"[..], b"while", b"switch"] {
                if s[i..].starts_with(k) {
                    let e = skip_space(s, i + k.len());
                    if e < s.len() && s[e] == b'(' {
                        return Some((i, e + 1));
                    }
                }
            }
            if s[i..].starts_with(b"do") && !(i + 2 < s.len() && is_word(s[i + 2])) {
                let e = skip_space(s, i + 2);
                if !(e < s.len() && is_word(s[e])) {
                    return Some((i, i + 2));
                }
            }
            if s[i..].starts_with(b"break") {
                let e = skip_space(s, i + 5);
                if e < s.len() && s[e] == b';' {
                    return Some((i, e + 1));
                }
            }
        }
        i += 1;
    }
    None
}
static LEAD_ATTR: LazyLock<Regex> = LazyLock::new(|| re(r"^\[\[[^\]]*\]\]\s*"));
static HEAD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:template\s*<[^>]*>\s*)?([^()]*?)\b(\w+)\s*\("));
static BALLOT_SIG: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?m)^inline uint4 spvSubgroupBallot\(bool value\)$"));
static USING: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^using namespace metal;\n"));

const UNBALANCED: &str = "unbalanced parentheses";

/// index of the ')' matching the '(' at s[i]
fn close(s: &[u8], i: usize) -> Result<usize, String> {
    let mut d: i64 = 0;
    for (j, &c) in s.iter().enumerate().skip(i) {
        if c == b'(' {
            d += 1;
        } else if c == b')' {
            d -= 1;
            if d == 0 {
                return Ok(j);
            }
        }
    }
    Err(UNBALANCED.into())
}

/// Python `str.strip()` on SPIRV-Cross's text (ASCII whitespace)
fn strip(s: &str) -> &str {
    crate::text::strip(s)
}

/// (name, params) of a one-line function signature `<qualifiers and type> name(params)`, None for anything else
fn sig(line: &str) -> Option<(String, String)> {
    let s = strip(line);
    let mut m: String = ATTR.replace_all(s, " ").into_owned();
    while let Some(b) = LEAD_ATTR.find(&m) {
        m = m[b.end()..].to_string();
    }
    let hd = HEAD.captures(&m)?;
    let name = hd.get(2).unwrap().as_str();
    if strip(hd.get(1).unwrap().as_str()).is_empty()
        || matches!(name, "if" | "for" | "while" | "switch" | "return")
    {
        return None;
    }
    let end = hd.get(0).unwrap().end();
    let j = close(m.as_bytes(), end - 1).ok()?;
    if !strip(&m[j + 1..]).is_empty() {
        return None;
    }
    Some((name.to_string(), m[end..j].to_string()))
}

/// one top-level function of SPIRV-Cross's text: its signature line, the lines of its braces, its name and parameters, whether it is an entry point
#[derive(Clone, Debug)]
pub struct Func {
    pub sig: usize,
    pub open: usize,
    pub close: usize,
    pub name: String,
    pub params: String,
    pub entry: bool,
}

/// `functions(msl)`: SPIRV-Cross's top-level functions (signature on one line, braces alone in column 0)
pub fn functions(msl: &str) -> Vec<Func> {
    let lines: Vec<&str> = msl.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i] == "{"
            && i > 0
            && lines[i - 1]
                .trim_end_matches(|c: char| c.is_ascii() && crate::text::is_space(c as u8))
                .ends_with(')')
        {
            let s = i - 1;
            if let Some((name, params)) = sig(lines[s]) {
                let mut j = i + 1;
                while j < lines.len() && lines[j] != "}" {
                    j += 1;
                }
                let head = if s > 0 { strip(lines[s - 1]) } else { "" };
                let entry = ENTRY_RE.is_match(strip(lines[s])) || ENTRY_RE.is_match(head);
                out.push(Func {
                    sig: s,
                    open: i,
                    close: j,
                    name,
                    params,
                    entry,
                });
                i = j;
            }
        }
        i += 1;
    }
    out
}

/// SPIRV-Cross's helpers and ours are left as they are
fn helper(name: &str) -> bool {
    name.starts_with("spv") || name.starts_with("dm_mwa")
}

/// the KK_WORKAROUND_3 helper (gate 'fc')
fn helper3() -> String {
    format!(
        "constant bool {FC_NAME} [[function_constant({FC_KK3})]];   // opt-in KK3 ballot rewrite (default false; DM_NVN_METALWA=1 enables it)\n\
         // KK_WORKAROUND_3 (KosmicKrisp lower_ballot): a ballot as simd_or of the lane bit, shifted from the predicate (no select feeding the reduction)\n\
         static inline __attribute__((always_inline)) uint4 dm_mwa_ballot(bool value, uint lane)\n{{\n\
         \x20   if (is_function_constant_defined({FC_NAME}) && {FC_NAME}) return uint4(simd_or(uint(value) << lane), 0u, 0u, 0u);\n\
         \x20   simd_vote vote = simd_ballot(value);\n\
         \x20   return uint4(as_type<uint2>((simd_vote::vote_t)vote), 0u, 0u);\n}}\n"
    )
}

/// the next match of `\bNAME\s*\(` in `s` from `from`: (start, end) with end just after the '('
fn call_at(s: &str, name: &str, from: usize) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let mut at = from;
    while let Some(r) = crate::text::find(s, name, at) {
        let pre_ok = r == 0 || !is_word(b[r - 1]);
        if pre_ok {
            let e = crate::text::skip_space(b, r + name.len());
            if e < b.len() && b[e] == b'(' {
                return Some((r, e + 1));
            }
        }
        at = r + 1;
    }
    None
}

/// `fname(ARGS)` -> `new(ARGS, lane)` in body; the number replaced
fn rewrite_calls(
    body: &str,
    fname: &str,
    new: &str,
    lane: &str,
) -> Result<(String, usize), String> {
    let (mut out, mut i, mut n) = (String::new(), 0usize, 0usize);
    while let Some((st, en)) = call_at(body, fname, i) {
        let j = close(body.as_bytes(), en - 1)?;
        out.push_str(&body[i..st]);
        out.push_str(new);
        out.push('(');
        out.push_str(&body[en..j]);
        out.push_str(", ");
        out.push_str(lane);
        out.push(')');
        i = j + 1;
        n += 1;
    }
    out.push_str(&body[i..]);
    Ok((out, n))
}

/// every call fname(ARGS) in body, nested ones too, with lane as a last argument
fn pass_lane(body: &str, fname: &str, lane: &str) -> Result<String, String> {
    let (mut out, mut i) = (String::new(), 0usize);
    loop {
        let Some((_, en)) = call_at(body, fname, i) else {
            out.push_str(&body[i..]);
            return Ok(out);
        };
        let j = close(body.as_bytes(), en - 1)?;
        let a = pass_lane(&body[en..j], fname, lane)?;
        out.push_str(&body[i..en]);
        out.push_str(&a);
        if !strip(&a).is_empty() {
            out.push_str(", ");
        }
        out.push_str(lane);
        out.push(')');
        i = j + 1;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Blk {
    Loop,
    Switch,
    Plain,
}

/// KK_WORKAROUND_9: every `break;` of a loop (never a switch's) in body
fn kk9(body: &str) -> Result<(String, usize), String> {
    // comments as spaces, newlines kept (byte for byte, so offsets stay those of body)
    let mut masked = body.as_bytes().to_vec();
    for m in COMMENT.find_iter(body) {
        for c in &mut masked[m.start()..m.end()] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    }
    let masked = String::from_utf8(masked).expect("ASCII spaces over UTF-8 runs");
    let mb = masked.as_bytes();
    let mut stack: Vec<Blk> = Vec::new();
    let mut pending: Option<Blk> = None;
    let mut edits: Vec<(usize, usize, &str)> = Vec::new();
    let mut pos = 0;
    while pos < masked.len() {
        let Some((ms, me)) = kk9_tok(mb, pos) else {
            break;
        };
        let tok = &masked[ms..me];
        if tok.starts_with("for") || tok.starts_with("while") || tok.starts_with("switch") {
            let j = close(mb, me - 1)?;
            pending = Some(if tok.starts_with("switch") {
                Blk::Switch
            } else {
                Blk::Loop
            });
            pos = j + 1;
            continue;
        }
        pos = me;
        if tok == "do" {
            pending = Some(Blk::Loop);
        } else if tok == "{" {
            stack.push(pending.unwrap_or(Blk::Plain));
            pending = None;
        } else if tok == "}" {
            stack.pop();
            pending = None;
        } else if tok == ";" {
            pending = None;
        } else {
            // break;
            let in_loop = pending == Some(Blk::Loop)
                || stack
                    .iter()
                    .rev()
                    .find(|k| matches!(k, Blk::Loop | Blk::Switch))
                    == Some(&Blk::Loop);
            pending = None;
            if in_loop {
                let ls = body[..ms].rfind('\n').map(|x| x + 1).unwrap_or(0);
                let le = body[me..].find('\n').map(|x| x + me).unwrap_or(body.len());
                let alone = strip(&body[ls..ms]).is_empty() && strip(&masked[me..le]).is_empty();
                let rep = if alone {
                    "if ((ulong)simd_active_threads_mask()) break;   // KK_WORKAROUND_9"
                } else {
                    "{ if ((ulong)simd_active_threads_mask()) break; }"
                };
                edits.push((ms, me, rep));
            }
        }
    }
    if edits.is_empty() {
        return Ok((body.to_string(), 0));
    }
    let mut out = String::with_capacity(body.len() + 64 * edits.len());
    let mut i = 0;
    for &(a, b, rep) in &edits {
        out.push_str(&body[i..a]);
        out.push_str(rep);
        i = b;
    }
    out.push_str(&body[i..]);
    Ok((out, edits.len()))
}

/// the lane ID parameter name already in f's parameter list, or None
fn lane_name(f: &Func) -> Option<String> {
    if f.entry
        && let Some(m) = LANE_ATTR.captures(&f.params)
    {
        return Some(m[1].to_string());
    }
    if LANE_WORD.is_match(&f.params) {
        return Some(LANE.to_string());
    }
    None
}

/// `{3: ballots rewritten, 9: breaks guarded}`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub kk3: usize,
    pub kk9: usize,
}

/// `dmsh_metalwa.apply(msl)` (enable = {3, 9}, gate = 'fc'): the rewritten source (None: unchanged) and the statistics; Err is the Python's ValueError message
pub fn apply(msl: &str) -> Result<(Option<String>, Stats), String> {
    let mut stats = Stats::default();
    if msl.contains(MARK) || VERTEX_RE.is_match(msl) || !SUBGROUP.is_match(msl) {
        return Ok((None, stats));
    }
    let lines: Vec<&str> = msl.split('\n').collect();
    let fns = functions(msl);
    let names: Vec<&str> = fns
        .iter()
        .filter(|f| !helper(&f.name))
        .map(|f| f.name.as_str())
        .collect();
    if names.len() != names.iter().collect::<BTreeSet<_>>().len() {
        return Err("dmsh_metalwa: two functions of one name (overloads are not handled)".into());
    }
    // bodies by name, the last of a name winning (a dict)
    let mut bodies: HashMap<&str, String> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for f in &fns {
        let body = lines[f.open + 1..f.close.min(lines.len())].join("\n");
        if bodies.insert(f.name.as_str(), body).is_none() {
            order.push(f.name.as_str());
        }
    }
    let mut sg: BTreeSet<&str> = order
        .iter()
        .copied()
        .filter(|n| SUBGROUP.is_match(&bodies[n]) || n.starts_with("spvSubgroup"))
        .collect();
    loop {
        let more: Vec<&str> = order
            .iter()
            .copied()
            .filter(|n| !sg.contains(n) && sg.iter().any(|m| call_at(&bodies[n], m, 0).is_some()))
            .collect();
        if more.is_empty() {
            break;
        }
        sg.extend(more);
    }
    let mut need_lane: BTreeSet<String> = BTreeSet::new();
    let mut edits: BTreeMap<usize, String> = BTreeMap::new();
    for f in &fns {
        if helper(&f.name) {
            continue;
        }
        let body = &bodies[f.name.as_str()];
        let lane = lane_name(f).unwrap_or_else(|| LANE.to_string());
        let (mut b, k) = rewrite_calls(body, "spvSubgroupBallot", "dm_mwa_ballot", &lane)?;
        stats.kk3 += k;
        if k > 0 {
            need_lane.insert(f.name.clone());
        }
        if sg.contains(f.name.as_str()) {
            let (b2, k9) = kk9(&b)?;
            b = b2;
            stats.kk9 += k9;
        }
        if &b != body {
            edits.insert(f.open, b);
        }
    }
    // a ballot in a function functions() did not parse would be left as it is: fail closed rather than build the bug
    let without_sig = BALLOT_SIG.replace_all(msl, "");
    let mut left = without_sig.matches("spvSubgroupBallot(").count() as i64;
    for f in &fns {
        if helper(&f.name) {
            left -= bodies[f.name.as_str()]
                .matches("spvSubgroupBallot(")
                .count() as i64;
        }
    }
    if left != stats.kk3 as i64 {
        return Err(format!(
            "dmsh_metalwa: {} ballot call(s) outside the functions it parses",
            left - stats.kk3 as i64
        ));
    }
    if edits.is_empty() {
        return Ok((None, stats));
    }
    // pass 2: bring the lane id to every function that now uses it (entry point: builtin; helper: by-value `uint`)
    let byname: HashMap<&str, &Func> = fns.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut todo: Vec<String> = need_lane
        .iter()
        .filter(|n| lane_name(byname[n.as_str()]).is_none())
        .cloned()
        .collect();
    let mut sig_new: BTreeMap<usize, String> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let rs = |l: &str| {
        l.trim_end_matches(|c: char| c.is_ascii() && crate::text::is_space(c as u8))
            .to_string()
    };
    while let Some(n) = todo.pop() {
        if !seen.insert(n.clone()) {
            continue;
        }
        let f = byname[n.as_str()];
        let p = strip(&f.params);
        let line = rs(lines[f.sig]);
        let cut = &line[..line.len() - 1];
        let comma = if p.is_empty() { "" } else { ", " };
        if f.entry {
            if LANE_WORD.is_match(&bodies[n.as_str()]) {
                return Err(format!(
                    "dmsh_metalwa: entry point {n} names {LANE} in its body"
                ));
            }
            sig_new.insert(
                f.sig,
                format!("{cut}{comma}uint {LANE} [[thread_index_in_simdgroup]])"),
            );
            continue;
        }
        sig_new.insert(f.sig, format!("{cut}{comma}uint {LANE})"));
        for g in &fns {
            if g.name == n {
                continue;
            }
            let gb = edits
                .get(&g.open)
                .cloned()
                .unwrap_or_else(|| bodies[g.name.as_str()].clone());
            if call_at(&gb, &n, 0).is_none() {
                continue;
            }
            let glane = lane_name(g).unwrap_or_else(|| LANE.to_string());
            edits.insert(g.open, pass_lane(&gb, &n, &glane)?);
            if lane_name(g).is_none() {
                todo.push(g.name.clone());
            }
        }
    }
    // pass 3: assemble: a new signature replaces its line; an edited body replaces the lines between its braces
    let starts: HashMap<usize, usize> = fns.iter().map(|f| (f.open, f.close)).collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len() + 8);
    let mut skip_to: usize = 0;
    for (i, l) in lines.iter().enumerate() {
        if i < skip_to {
            continue;
        }
        if let Some(s) = sig_new.get(&i) {
            out.push(s.as_str());
            continue;
        }
        if let Some(e) = edits.get(&i) {
            out.push(l);
            out.extend(e.split('\n'));
            skip_to = starts[&i];
            continue;
        }
        out.push(l);
    }
    let text = out.join("\n");
    let mut applied = Vec::new();
    if stats.kk3 > 0 {
        applied.push("KK3");
    }
    if stats.kk9 > 0 {
        applied.push("KK9");
    }
    let mut hdr = format!(
        "{MARK} {} (Metal compiler workarounds after KosmicKrisp, Mesa, MIT: docs/drivers/kosmickrisp/workarounds.rst)\n",
        applied.join(" ")
    );
    if stats.kk3 > 0 {
        hdr.push_str(&helper3());
    }
    let Some(m) = USING.find(&text) else {
        return Err("dmsh_metalwa: no `using namespace metal;`".into());
    };
    let e = m.end();
    Ok((Some(format!("{}\n{hdr}{}", &text[..e], &text[e..])), stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untouched_without_subgroups() {
        let s = "using namespace metal;\nkernel void main0()\n{\n    for (;;)\n    {\n        break;\n    }\n}\n";
        assert_eq!(apply(s).unwrap().0, None);
    }
    #[test]
    fn breaks_and_ballots() {
        let s = "#include <metal_stdlib>\nusing namespace metal;\n\ninline uint4 spvSubgroupBallot(bool value)\n{\n    simd_vote vote = simd_ballot(value);\n    return uint4(as_type<uint2>((simd_vote::vote_t)vote), 0, 0);\n}\n\nkernel void main0(uint3 gl_GlobalInvocationID [[thread_position_in_grid]])\n{\n    for (int i = 0; i < 4; i++)\n    {\n        uint4 b = spvSubgroupBallot(i > 1);\n        if (b.x != 0u)\n        {\n            break;\n        }\n    }\n}\n";
        let (t, st) = apply(s).unwrap();
        let t = t.unwrap();
        assert_eq!(st, Stats { kk3: 1, kk9: 1 });
        assert!(t.contains("dm_mwa_ballot(i > 1, gl_SubgroupInvocationID)"));
        assert!(t.contains("kernel void main0(uint3 gl_GlobalInvocationID [[thread_position_in_grid]], uint gl_SubgroupInvocationID [[thread_index_in_simdgroup]])"));
        assert!(t.contains("if ((ulong)simd_active_threads_mask()) break;   // KK_WORKAROUND_9"));
    }
}
