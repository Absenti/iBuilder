//! dmsh_rewrite.blend_zero: NVIDIA's "zero times anything is zero" blend rule as a call before each `return out;` of main0.
use crate::templates as t;
use crate::text::*;
use crate::{PostError, side};
use std::borrow::Cow;

/// `^\s*(\w+)\s+(\w+)\s*\[\[color\((\d+)\)\]\];` per line -> (type, name, index)
pub fn color_members(body: &str) -> Vec<(&str, &str, u32)> {
    let mut out = Vec::new();
    for (a, e) in lines(body) {
        let l = &body[a..e];
        let b = l.as_bytes();
        let i = skip_space(b, 0);
        let t1 = word_end(b, i);
        if t1 == i {
            continue;
        }
        let j = skip_space(b, t1);
        if j == t1 {
            continue;
        }
        let n1 = word_end(b, j);
        if n1 == j {
            continue;
        }
        let k = skip_space(b, n1);
        if !starts(b, k, "[[color(") {
            continue;
        }
        let d0 = k + 8;
        let d1 = digits_end(b, d0);
        if d1 == d0 || !starts(b, d1, ")]];") {
            continue;
        }
        // an index no u32 holds is no colour output
        let Ok(index) = l[d0..d1].parse() else {
            continue;
        };
        out.push((&l[i..t1], &l[j..n1], index));
    }
    out
}

/// `struct main0_out\s*\{(.*?)\};` -> the group
pub fn out_struct(src: &str) -> Option<&str> {
    let b = src.as_bytes();
    let needle = b"struct main0_out";
    let mut from = 0;
    while let Some(p) = find_b(b, needle, from) {
        from = p + 1;
        let q = skip_space(b, p + needle.len());
        if q < b.len() && b[q] == b'{' {
            let e = find_b(b, b"};", q + 1)?;
            return Some(&src[q + 1..e]);
        }
    }
    None
}

/// -> (msl, number of returns guarded); Unchanged (0) as in the Python
pub fn blend_zero(src: &str) -> Result<(Cow<'_, str>, u32), PostError> {
    let cols: Vec<(&str, u32)> = match out_struct(src) {
        Some(g) => color_members(g)
            .into_iter()
            .filter(|(ty, _, _)| *ty == "float4")
            .map(|(_, n, c)| (n, c))
            .collect(),
        None => Vec::new(),
    };
    if cols.is_empty()
        || contains(src, "dm_blend0(")
        || contains(src, "[[buffer(28)]]")
        || side::body(src).is_some()
    {
        return Ok((Cow::Borrowed(src), 0));
    }
    let e = match side::entry(src, "main0") {
        Ok(Some(e)) => e,
        _ => return Ok((Cow::Borrowed(src), 0)),
    };
    if e.ret != "main0_out" {
        return Ok((Cow::Borrowed(src), 0));
    }
    let body = &src[e.head..e.end];
    let bb = body.as_bytes();
    // n = len(re.findall(r'\breturn\b', body))
    let mut n = 0u32;
    let mut from = 0;
    while let Some(p) = find_b(bb, b"return", from) {
        from = p + 1;
        if !in_word(bb, p) && !(p + 6 < bb.len() && is_word(bb[p + 6])) {
            n += 1;
        }
    }
    // re.subn(r'^([ \t]*)return out;$', ..., flags=re.M)
    let mut nb = String::with_capacity(body.len() + 64);
    let mut k = 0u32;
    let mut at = 0;
    for (a, e2) in lines(body) {
        let l = &body[a..e2];
        let ind_len = l.bytes().take_while(|&c| c == b' ' || c == b'\t').count();
        if &l[ind_len..] == "return out;" {
            nb.push_str(&body[at..a]);
            let ind = &l[..ind_len];
            nb.push_str(ind);
            nb.push_str("dm_blend0(out, dm_blend);\n");
            nb.push_str(ind);
            nb.push_str("return out;");
            at = e2;
            k += 1;
        }
    }
    nb.push_str(&body[at..]);
    if k == 0 || k != n {
        return Ok((Cow::Borrowed(src), 0));
    }
    let mut cols_txt = String::new();
    for (nm, c) in &cols {
        cols_txt.push_str(&format!(
            "    dm_o.{nm} = dm_rop(dm_bz(dm_o.{nm}, m >> {}u), r >> {}u);\n",
            t::BLEND_ZERO_BITS * c,
            t::BLEND_ROUND_BITS * c
        ));
    }
    let mut out = String::with_capacity(src.len() + 1500);
    out.push_str(&src[..e.start]);
    out.push_str(t::BLEND_ZERO_PRE);
    out.push_str(&cols_txt);
    out.push_str(t::BLEND_ZERO_POST);
    out.push('\n');
    out.push_str(&src[e.start..e.head - 1]);
    if !e.params.is_empty() {
        out.push_str(", ");
    }
    out.push_str(t::BLEND_ZERO_PARAM);
    out.push(')');
    out.push_str(&nb);
    out.push_str(&src[e.end..]);
    Ok((Cow::Owned(out), k))
}

fn mask_comments(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
        } else if i + 1 < bytes.len()
            && bytes[i] == b'/'
            && bytes[i + 1] == b'*'
            // `/\*.*?\*/` (re.S) needs its `*/`: an unterminated `/*` is no match and stays as it is
            && memchr::memmem::find(&bytes[i + 2..], b"*/").is_some()
        {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < bytes.len() {
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    out.push(b' ');
                    out.push(b' ');
                    i += 2;
                    break;
                }
                out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| body.to_string())
}

fn is_pure_out_call(name: &str) -> bool {
    matches!(
        name,
        "as_type"
            | "static_cast"
            | "float"
            | "float2"
            | "float3"
            | "float4"
            | "half"
            | "half2"
            | "half3"
            | "half4"
            | "int"
            | "int2"
            | "int3"
            | "int4"
            | "uint"
            | "uint2"
            | "uint3"
            | "uint4"
            | "short"
            | "short2"
            | "short3"
            | "short4"
            | "ushort"
            | "ushort2"
            | "ushort3"
            | "ushort4"
            | "bool"
            | "bool2"
            | "bool3"
            | "bool4"
    )
}

fn pure_out_rhs(rhs: &str) -> bool {
    use std::sync::OnceLock;
    if rhs.contains("++") || rhs.contains("--") {
        return false;
    }
    let rb = rhs.as_bytes();
    for (idx, &ch) in rb.iter().enumerate() {
        if ch == b'=' {
            let prev = idx.checked_sub(1).map(|p| rb[p]).unwrap_or(0);
            let next = rb.get(idx + 1).copied().unwrap_or(0);
            if next != b'=' && !matches!(prev, b'!' | b'=' | b'<' | b'>') {
                return false;
            }
        }
    }
    static CALL_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = CALL_RE.get_or_init(|| {
        regex::Regex::new(r"\b([A-Za-z_]\w*)\s*(?:<[A-Za-z0-9_ ,]+>)?\s*\(").unwrap()
    });
    re.captures_iter(rhs)
        .all(|c| c.get(1).is_some_and(|m| is_pure_out_call(m.as_str())))
}

fn is_dead_output_stmt(s: &str) -> bool {
    use std::sync::OnceLock;
    if s == "dm_blend0(out, dm_blend);" {
        return true;
    }
    static OUT_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = OUT_RE
        .get_or_init(|| regex::Regex::new(r"^out\.\w+(?:\.[xyzw]{1,4})? = ([^;\n]+);$").unwrap());
    re.captures(s)
        .and_then(|c| c.get(1))
        .is_some_and(|m| pure_out_rhs(m.as_str()))
}

/// `_ssa_writes_and_addr(masked_body)` (100a5f2): `Counter(re.findall(r'\b(_\d+)\s*(?:[+\-*/%&|^]?=(?!=)|\+\+|--)', masked_body))` and
/// `set(re.findall(r'(?<![&\w])&\s*(_\d+)\b', masked_body))`
fn ssa_writes_and_addr(
    masked_body: &str,
) -> (
    std::collections::HashMap<String, usize>,
    std::collections::HashSet<String>,
) {
    use std::collections::{HashMap, HashSet};
    use std::sync::OnceLock;
    static ADDR_RE: OnceLock<regex::Regex> = OnceLock::new();
    // the findall as a scanner, as the lookahead consumes nothing (a match ends after its `=`, `++` or `--`)
    let mut writes: HashMap<String, usize> = HashMap::new();
    {
        let b = masked_body.as_bytes();
        let mut p = 0;
        while p < b.len() {
            if b[p] != b'_' || (p > 0 && (b[p - 1].is_ascii_alphanumeric() || b[p - 1] == b'_')) {
                p += 1;
                continue;
            }
            let mut d = p + 1;
            while d < b.len() && b[d].is_ascii_digit() {
                d += 1;
            }
            if d == p + 1 {
                p += 1;
                continue;
            }
            let mut q = d;
            while q < b.len() && is_space(b[q]) {
                q += 1;
            }
            let at = |i: usize| b.get(i).copied().unwrap_or(0);
            let end = if at(q) == b'=' && at(q + 1) != b'=' {
                Some(q + 1)
            } else if (b"+-*/%&|^".contains(&at(q))
                && at(q) != 0
                && at(q + 1) == b'='
                && at(q + 2) != b'=')
                || (at(q) == b'+' && at(q + 1) == b'+')
                || (at(q) == b'-' && at(q + 1) == b'-')
            {
                Some(q + 2)
            } else {
                None
            };
            match end {
                Some(e) => {
                    *writes.entry(masked_body[p..d].to_string()).or_insert(0) += 1;
                    p = e;
                }
                None => p += 1,
            }
        }
    }
    let addr_re = ADDR_RE.get_or_init(|| regex::Regex::new(r"&\s*(_\d+)\b").unwrap());
    let mb = masked_body.as_bytes();
    let mut addr = HashSet::new();
    for cap in addr_re.captures_iter(masked_body) {
        if let (Some(full), Some(var)) = (cap.get(0), cap.get(1)) {
            let prev = full.start().checked_sub(1).map(|p| mb[p]).unwrap_or(0);
            if prev != b'&' && !prev.is_ascii_alphanumeric() && prev != b'_' {
                addr.insert(var.as_str().to_string());
            }
        }
    }
    (writes, addr)
}

fn immutable_bools(masked_body: &str, full_msl: &str) -> std::collections::HashSet<String> {
    use std::collections::HashSet;
    use std::sync::OnceLock;
    static THREAD_BOOL_RE: OnceLock<regex::Regex> = OnceLock::new();
    static DECL_RE: OnceLock<regex::Regex> = OnceLock::new();

    let thread_bool_re =
        THREAD_BOOL_RE.get_or_init(|| regex::Regex::new(r"\bthread\s+bool\s*[&*]").unwrap());
    if thread_bool_re.is_match(full_msl) {
        return HashSet::new();
    }
    let decl_re = DECL_RE.get_or_init(|| regex::Regex::new(r"\bbool\s+(_\d+)\s*=").unwrap());
    let decls: HashSet<String> = decl_re
        .captures_iter(masked_body)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect();
    if decls.is_empty() {
        return HashSet::new();
    }
    let (writes, addr) = ssa_writes_and_addr(masked_body);
    decls
        .into_iter()
        .filter(|v| writes.get(v).copied() == Some(1) && !addr.contains(v))
        .collect()
}

/// `_PURE_EXPR_CALLS` (100a5f2): `_PURE_OUT_CALLS` and abs, fabs, isnan, isinf, sign
fn is_pure_expr_call(name: &str) -> bool {
    is_pure_out_call(name) || matches!(name, "abs" | "fabs" | "isnan" | "isinf" | "sign")
}

/// whether `s[i]` is an `=` that is an assignment: `(?<![=!<>])=(?!=)`
fn assign_at(b: &[u8], i: usize) -> bool {
    b[i] == b'='
        && b.get(i + 1) != Some(&b'=')
        && !matches!(
            i.checked_sub(1).map(|p| b[p]),
            Some(b'=' | b'!' | b'<' | b'>')
        )
}

fn is_ssa_name(s: &str) -> bool {
    s.len() > 1 && s.as_bytes()[0] == b'_' && s.bytes().skip(1).all(|c| c.is_ascii_digit())
}

/// `re.findall(r'\b(_\d+)\b', s)`
fn ssa_refs(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut out = Vec::new();
    let mut p = 0;
    while p < b.len() {
        if b[p] == b'_' && (p == 0 || !word(b[p - 1])) {
            let mut d = p + 1;
            while d < b.len() && b[d].is_ascii_digit() {
                d += 1;
            }
            if d > p + 1 && (d == b.len() || !word(b[d])) {
                out.push((p, d));
                p = d;
                continue;
            }
        }
        p += 1;
    }
    out
}

type Defs = std::collections::HashMap<String, String>;
type Conjs = std::collections::BTreeSet<String>;

/// `_ssa_pure_defs(masked_body, full_msl)` (100a5f2): single-assignment pure scalar temporaries `_N` -> their right-hand side, to match recomputed predicates
fn ssa_pure_defs(masked_body: &str, full_msl: &str) -> Defs {
    use std::sync::OnceLock;
    static THREAD_RE: OnceLock<regex::Regex> = OnceLock::new();
    static DECL_RE: OnceLock<regex::Regex> = OnceLock::new();
    static CALL_RE: OnceLock<regex::Regex> = OnceLock::new();
    let thread_re = THREAD_RE.get_or_init(|| {
        regex::Regex::new(r"\bthread\s+(?:bool|float|int|uint|half|short|ushort)\s*[&*]").unwrap()
    });
    if thread_re.is_match(full_msl) {
        return Defs::new();
    }
    let decl_re = DECL_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?m)^[ \t]*(?:bool|float|int|uint|half|short|ushort)\s+(_\d+)\s*=\s*([^;\n]+);$",
        )
        .unwrap()
    });
    let call_re = CALL_RE.get_or_init(|| {
        regex::Regex::new(r"\b([A-Za-z_]\w*)\s*(?:<[A-Za-z0-9_ ,]+>)?\s*\(").unwrap()
    });
    let (writes, addr) = ssa_writes_and_addr(masked_body);
    let once = |v: &str| writes.get(v).copied() == Some(1) && !addr.contains(v);
    let mut defs = Defs::new();
    for m in decl_re.captures_iter(masked_body) {
        let v = &m[1];
        let rhs = crate::finish::pycompat::strip(&m[2]);
        if !once(v) {
            continue;
        }
        let rb = rhs.as_bytes();
        if (0..rb.len()).any(|i| assign_at(rb, i)) || rhs.contains("++") || rhs.contains("--") {
            continue;
        }
        if !call_re.captures_iter(rhs).all(|c| is_pure_expr_call(&c[1])) {
            continue;
        }
        if !ssa_refs(rhs).iter().all(|&(a, b)| once(&rhs[a..b])) {
            continue;
        }
        defs.insert(v.to_string(), rhs.to_string());
    }
    defs
}

/// `_canon_expr(expr, defs, depth)` (100a5f2): the expression with its pure temporaries written out, to depth 8
fn canon_expr(expr: &str, defs: &Defs, depth: u32) -> String {
    let expr = crate::finish::pycompat::strip(expr);
    if depth >= 8 {
        return expr.to_string();
    }
    if is_ssa_name(expr)
        && let Some(d) = defs.get(expr)
    {
        return canon_expr(d, defs, depth + 1);
    }
    if let Some(rest) = expr.strip_prefix("!!") {
        return canon_expr(rest, defs, depth + 1);
    }
    if let Some(name) = expr.strip_prefix('!')
        && is_ssa_name(name)
        && let Some(d) = defs.get(name)
    {
        let inner = crate::finish::pycompat::strip(d);
        if let Some(n2) = inner.strip_prefix('!')
            && is_ssa_name(n2)
        {
            return canon_expr(n2, defs, depth + 1);
        }
        return format!("!({})", canon_expr(inner, defs, depth + 1));
    }
    let mut out = String::with_capacity(expr.len());
    let mut at = 0;
    for (a, b) in ssa_refs(expr) {
        out.push_str(&expr[at..a]);
        let name = &expr[a..b];
        match defs.get(name) {
            Some(d) => {
                out.push('(');
                out.push_str(&canon_expr(d, defs, depth + 1));
                out.push(')');
            }
            None => out.push_str(name),
        }
        at = b;
    }
    out.push_str(&expr[at..]);
    out
}

/// `_bool_conjuncts(cond, defs, immut, depth)` (100a5f2): the canonical conjuncts an immutable condition (`_N` or `!_N`) implies; None when it is not immutable
fn bool_conjuncts(
    cond: &str,
    defs: &Defs,
    immut: &std::collections::HashSet<String>,
    depth: u32,
) -> Option<Conjs> {
    use std::sync::OnceLock;
    static PAIR_RE: OnceLock<regex::Regex> = OnceLock::new();
    if !immut.contains(cond.trim_start_matches('!')) {
        return None;
    }
    if depth < 8
        && !cond.starts_with('!')
        && let Some(d) = defs.get(cond)
    {
        let pair =
            PAIR_RE.get_or_init(|| regex::Regex::new(r"^(!?_\d+)\s*&&\s*(!?_\d+)\n?$").unwrap());
        if let Some(m) = pair.captures(d)
            && let Some(a) = bool_conjuncts(&m[1], defs, immut, depth + 1)
            && let Some(b) = bool_conjuncts(&m[2], defs, immut, depth + 1)
        {
            return Some(a.union(&b).cloned().collect());
        }
    }
    Some(std::iter::once(canon_expr(cond, defs, 0)).collect())
}

fn prev_nonempty_line(m_lines: &[&str], idx: usize) -> String {
    for j in (0..idx).rev() {
        let s = m_lines[j].trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    "{".to_string()
}

fn ends_stmt_or_block(s: &str) -> bool {
    matches!(s.bytes().last(), Some(b';' | b'{' | b'}' | b':'))
}

fn split_lines_keepends(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split_inclusive('\n').collect()
}

/// Drops dead `out.<member> = ...;` and `dm_blend0(out, dm_blend);` statements immediately before
/// `return out;` on already-discarded paths (`seedds/nxnative@acc79240`; in the chain since nxnative 2b67b381, dmsh_rewrite.py discard_outputs, called by finish() after blend_zero).
pub fn discard_outputs(src: &str) -> (Cow<'_, str>, u32) {
    use std::collections::HashSet;
    use std::sync::OnceLock;
    if !contains(src, "discard_fragment();") || side::body(src).is_some() {
        return (Cow::Borrowed(src), 0);
    }
    let Ok(Some(e)) = side::entry(src, "main0") else {
        return (Cow::Borrowed(src), 0);
    };
    if e.ret != "main0_out" {
        return (Cow::Borrowed(src), 0);
    }
    let body = &src[e.head..e.end];
    let masked = mask_comments(body);

    static GOTO_RE: OnceLock<regex::Regex> = OnceLock::new();
    static COND_RE: OnceLock<regex::Regex> = OnceLock::new();
    static CASE_RE: OnceLock<regex::Regex> = OnceLock::new();
    let goto_re = GOTO_RE.get_or_init(|| regex::Regex::new(r"\bgoto\b").unwrap());
    if goto_re.is_match(&masked) {
        return (Cow::Borrowed(src), 0);
    }
    let cond_re = COND_RE.get_or_init(|| regex::Regex::new(r"^([ \t]*)if \((!?_\d+)\)$").unwrap());
    let case_re =
        CASE_RE.get_or_init(|| regex::Regex::new(r"^[ \t]*(?:case\b[^:]*:|default\s*:)").unwrap());

    let immut = immutable_bools(&masked, src);
    let defs = ssa_pure_defs(&masked, src);
    let raw_lines = split_lines_keepends(body);
    let m_lines: Vec<&str> = masked.lines().collect();
    if raw_lines.len() != m_lines.len() {
        return (Cow::Borrowed(src), 0);
    }

    // 100a5f2: each frame also keeps the conjunct sets of its discarded conditions and the conjuncts of the enclosing `if`s (`killed_conj_sets`, `active_conjs`)
    #[derive(Clone)]
    struct Frame {
        killed_all: bool,
        killed_conds: HashSet<String>,
        killed_conj_sets: HashSet<Conjs>,
        active_conjs: Conjs,
        blk_indent: Option<String>,
        stmt_floor: usize,
    }
    let mut stack = vec![Frame {
        killed_all: false,
        killed_conds: HashSet::new(),
        killed_conj_sets: HashSet::new(),
        active_conjs: Conjs::new(),
        blk_indent: None,
        stmt_floor: 0,
    }];
    let mut drop: HashSet<usize> = HashSet::new();
    let mut k: u32 = 0;
    let mut prev_nonempty = "{".to_string();
    let mut i = 0usize;
    let n = m_lines.len();

    while i < n {
        let ml = m_lines[i];
        let mlr = ml.trim_end_matches(&[' ', '\t', '\r'][..]);
        let ms = mlr.trim();

        if let Some(dm) = cond_re.captures(mlr) {
            let ind = dm.get(1).unwrap().as_str();
            let cond = dm.get(2).unwrap().as_str();
            if i + 3 < n
                && m_lines[i + 1].trim_end_matches(&[' ', '\t', '\r'][..]) == format!("{ind}{{")
                && m_lines[i + 2].trim_end_matches(&[' ', '\t', '\r'][..])
                    == format!("{ind}    discard_fragment();")
                && m_lines[i + 3].trim_end_matches(&[' ', '\t', '\r'][..]) == format!("{ind}}}")
            {
                if immut.contains(cond.trim_start_matches('!')) {
                    let top = stack.last_mut().unwrap();
                    top.killed_conds.insert(cond.to_string());
                    if let Some(cs) = bool_conjuncts(cond, &defs, &immut, 0)
                        && !cs.is_empty()
                    {
                        top.killed_conj_sets.insert(cs);
                    }
                }
                stack.last_mut().unwrap().stmt_floor = i + 4;
                prev_nonempty = "}".to_string();
                i += 4;
                continue;
            }
            if i + 1 < n
                && m_lines[i + 1].trim_end_matches(&[' ', '\t', '\r'][..]) == format!("{ind}{{")
            {
                let top = stack.last().unwrap();
                let mut active = top.active_conjs.clone();
                if let Some(cs) = bool_conjuncts(cond, &defs, &immut, 0) {
                    active.extend(cs);
                }
                let killed = top.killed_all
                    || top.killed_conds.contains(cond)
                    || top.killed_conj_sets.iter().any(|kc| kc.is_subset(&active));
                let frame = Frame {
                    killed_all: killed,
                    killed_conds: top.killed_conds.clone(),
                    killed_conj_sets: top.killed_conj_sets.clone(),
                    active_conjs: active,
                    blk_indent: Some(format!("{ind}    ")),
                    stmt_floor: i + 2,
                };
                stack.push(frame);
                prev_nonempty = "{".to_string();
                i += 2;
                continue;
            }
        }

        if case_re.is_match(mlr) && stack.len() >= 2 {
            let parent = stack[stack.len() - 2].clone();
            let top = stack.last_mut().unwrap();
            top.killed_all = parent.killed_all;
            top.killed_conds = parent.killed_conds;
            top.killed_conj_sets = parent.killed_conj_sets;
            top.active_conjs = parent.active_conjs;
            top.blk_indent = None;
            top.stmt_floor = i + 1;
            prev_nonempty = ms.to_string();
            i += 1;
            continue;
        }

        let cur_ind = &ml[..ml.len() - ml.trim_start_matches(&[' ', '\t'][..]).len()];
        if ms == "discard_fragment();" && ends_stmt_or_block(&prev_nonempty) {
            let top = stack.last_mut().unwrap();
            if top.blk_indent.as_deref().is_none_or(|b| b == cur_ind) {
                top.killed_all = true;
                top.stmt_floor = i + 1;
                prev_nonempty = ms.to_string();
                i += 1;
                continue;
            }
        }

        if ms == "return out;"
            && stack.last().unwrap().killed_all
            && ends_stmt_or_block(&prev_nonempty)
        {
            let top = stack.last().unwrap();
            if top.blk_indent.as_deref().is_none_or(|b| b == cur_ind) {
                let mut j = i as isize - 1;
                let floor = top.stmt_floor as isize;
                let mut stripped = Vec::new();
                while j >= floor {
                    let ju = j as usize;
                    let jm = m_lines[ju];
                    let js = jm.trim();
                    if js.is_empty() {
                        break;
                    }
                    let j_ind = &jm[..jm.len() - jm.trim_start_matches(&[' ', '\t'][..]).len()];
                    if j_ind != cur_ind
                        || raw_lines[ju].contains("/*")
                        || raw_lines[ju].contains("*/")
                        || !is_dead_output_stmt(js)
                    {
                        break;
                    }
                    if !ends_stmt_or_block(&prev_nonempty_line(&m_lines, ju)) {
                        break;
                    }
                    stripped.push(ju);
                    j -= 1;
                }
                if !stripped.is_empty() {
                    drop.extend(stripped);
                    k += 1;
                }
            }
            stack.last_mut().unwrap().stmt_floor = i + 1;
            prev_nonempty = ms.to_string();
            i += 1;
            continue;
        }

        if ml.contains('{') || ml.contains('}') {
            for ch in ml.bytes() {
                if ch == b'{' {
                    let top = stack.last().unwrap();
                    let blk_ind = if ms == "{" {
                        Some(format!("{cur_ind}    "))
                    } else {
                        None
                    };
                    let frame = Frame {
                        blk_indent: blk_ind,
                        stmt_floor: i + 1,
                        ..top.clone()
                    };
                    stack.push(frame);
                } else if ch == b'}' {
                    if stack.len() == 1 {
                        return (Cow::Borrowed(src), 0);
                    }
                    stack.pop();
                    stack.last_mut().unwrap().stmt_floor = i + 1;
                }
            }
        } else if !ms.is_empty() && stack.last().unwrap().blk_indent.is_none() {
            stack.last_mut().unwrap().blk_indent = Some(cur_ind.to_string());
        }

        if !ms.is_empty() {
            prev_nonempty = ms.to_string();
        }
        i += 1;
    }

    if stack.len() != 1 || k == 0 {
        return (Cow::Borrowed(src), 0);
    }
    let mut out = String::with_capacity(src.len());
    out.push_str(&src[..e.head]);
    for (idx, ln) in raw_lines.into_iter().enumerate() {
        if !drop.contains(&idx) {
            out.push_str(ln);
        }
    }
    out.push_str(&src[e.end..]);
    (Cow::Owned(out), k)
}

fn py_rstrip(s: &str) -> &str {
    s.trim_end_matches(crate::finish::pycompat::is_py_space)
}

/// `_DISCARD_COND`: `^([ \t]*)if \((!?_\d+)\)$` -> (indent, condition)
fn discard_cond(l: &str) -> Option<(&str, &str)> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^([ \t]*)if \((!?_\d+)\)\n?$").unwrap());
    re.captures(l)
        .map(|c| (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str()))
}

/// `re.match(r'^    else\b', l)`
fn else_line(l: &str) -> bool {
    l.strip_prefix("    else").is_some_and(|r| {
        !r.bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

/// the leading spaces and tabs of a line (`l[:len(l) - len(l.lstrip(' \t'))]`)
fn lead(l: &str) -> &str {
    &l[..l.len() - l.trim_start_matches(&[' ', '\t'][..]).len()]
}

/// `_match_discarded_return_block` (100a5f2): a top-level (indent 4) discarded early return at `start`, one or more nested `if (c) {` whose bodies are only dead output
/// writes / `dm_blend0` and `return out;`, and whose conjuncts hold one of the discarded conditions' -> the line after it
fn match_discarded_return_block(
    m_lines: &[&str],
    raw_lines: &[&str],
    start: usize,
    immut: &std::collections::HashSet<String>,
    defs: &Defs,
    killed: &[Conjs],
    ret_stmt: &str,
) -> Option<usize> {
    let n = m_lines.len();
    let mut i = start;
    let mut ind = String::from("    ");
    let mut conjs = Conjs::new();
    let mut depth = 0usize;
    while i + 1 < n {
        let Some((di, cond)) = discard_cond(py_rstrip(m_lines[i])) else {
            break;
        };
        if di != ind || py_rstrip(m_lines[i + 1]) != format!("{ind}{{") {
            break;
        }
        conjs.extend(bool_conjuncts(cond, defs, immut, 0)?);
        depth += 1;
        ind.push_str("    ");
        i += 2;
    }
    if depth == 0 || !killed.iter().any(|kc| kc.is_subset(&conjs)) {
        return None;
    }
    // the inner body: optional dead output writes / dm_blend0 (only for main0_out), then `ret_stmt`
    let mut returned = false;
    while i < n {
        let ms = crate::finish::pycompat::strip(m_lines[i]);
        if ms.is_empty() {
            return None;
        }
        if ms == ret_stmt {
            if py_rstrip(m_lines[i]) != format!("{ind}{ret_stmt}") {
                return None;
            }
            i += 1;
            returned = true;
            break;
        }
        if ret_stmt != "return out;" || lead(m_lines[i]) != ind {
            return None;
        }
        if raw_lines[i].contains("/*") || raw_lines[i].contains("*/") || !is_dead_output_stmt(ms) {
            return None;
        }
        i += 1;
    }
    if !returned {
        return None;
    }
    for d in (1..=depth).rev() {
        if i >= n || py_rstrip(m_lines[i]) != format!("{}}}", "    ".repeat(d)) {
            return None;
        }
        i += 1;
    }
    let mut j = i;
    while j < n && crate::finish::pycompat::strip(m_lines[j]).is_empty() {
        j += 1;
    }
    if j < n && else_line(m_lines[j]) {
        return None;
    }
    Some(i)
}

/// `_UNIFY_SIDE_EFFECT`: image writes, atomics, raw pointers, stores into device arrays, the engine's memory helpers, barriers and `simd_is_helper_thread`
fn unify_side_effect(l: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<fancy_regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        crate::pyre::compile(concat!(
            r"\.write\s*\(|\batomic_\w+|reinterpret_cast\s*<|",
            r"\._m\d+\[[^\n;]*?(?<![=!<>])=(?!=)|",
            r"\b(?:dmsh_raw_|dmsh_sparse_|dm_atomic_|dmsh_tg_fence|threadgroup_barrier|simdgroup_barrier|simd_is_helper_thread)\w*"
        ))
    });
    re.is_match(l).unwrap_or(true)
}

/// `_UNIFY_LOOP`: `for`, `while`, or `do` keyword
fn unify_loop(l: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\b(?:for|while|do)\b").unwrap());
    re.is_match(l)
}

fn sample_is_implicit(line: &str, open_paren: usize) -> bool {
    use std::sync::OnceLock;
    static EXPLICIT_LOD: OnceLock<regex::Regex> = OnceLock::new();
    let exp =
        EXPLICIT_LOD.get_or_init(|| regex::Regex::new(r"^(?:level|gradient\w*)\s*\(").unwrap());
    let b = line.as_bytes();
    let mut depth = 0i32;
    let mut arg_start = open_paren + 1;
    for (i, &ch) in b.iter().enumerate().skip(open_paren) {
        if ch == b'(' {
            depth += 1;
        } else if ch == b')' {
            depth -= 1;
            if depth == 0 {
                return !exp.is_match(crate::finish::pycompat::strip(&line[arg_start..i]));
            }
        } else if ch == b',' && depth == 1 {
            if exp.is_match(crate::finish::pycompat::strip(&line[arg_start..i])) {
                return false;
            }
            arg_start = i + 1;
        }
    }
    true
}

fn has_helper_call(line: &str, fn_name: &str) -> bool {
    let b = line.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = line[from..].find(fn_name) {
        let start = from + rel;
        let end = start + fn_name.len();
        let left_ok = start == 0 || !is_word(b[start - 1]);
        if left_ok {
            let mut k = end;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && b[k] == b'(' {
                return true;
            }
        }
        from = start + 1;
        while from < line.len() && !line.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

fn line_has_convergent_op(line: &str, conv_helpers: &[String]) -> bool {
    use std::sync::OnceLock;
    static CONV_SIMPLE: OnceLock<regex::Regex> = OnceLock::new();
    static SAMPLE_CALL: OnceLock<regex::Regex> = OnceLock::new();
    let cs = CONV_SIMPLE.get_or_init(|| {
        regex::Regex::new(
            r"\b(?:dfdx|dfdy|fwidth|quad_\w+|spvQuad\w+)\s*\(|\.calculate_(?:clamped|unclamped)_lod\s*\(",
        )
        .unwrap()
    });
    if cs.is_match(line) {
        return true;
    }
    if line.contains(".sample") {
        let sc =
            SAMPLE_CALL.get_or_init(|| regex::Regex::new(r"\.sample(?:_compare)?\s*\(").unwrap());
        for m in sc.find_iter(line) {
            if sample_is_implicit(line, m.end() - 1) {
                return true;
            }
        }
    }
    for fn_name in conv_helpers {
        if has_helper_call(line, fn_name) {
            return true;
        }
    }
    false
}

fn convergent_helpers(full_msl: &str, main_start: usize) -> Vec<String> {
    use std::collections::BTreeSet;
    use std::sync::OnceLock;
    static HELPER_ATTR: OnceLock<regex::Regex> = OnceLock::new();
    static HELPER_SIG: OnceLock<regex::Regex> = OnceLock::new();
    let ha = HELPER_ATTR.get_or_init(|| {
        regex::Regex::new(r"__attribute__\s*\(\((?:[^()]|\([^()]*\))*\)\)").unwrap()
    });
    let hs = HELPER_SIG.get_or_init(|| regex::Regex::new(r"\b([A-Za-z_]\w*)\s*\(").unwrap());
    let prefix = mask_comments(&full_msl[..main_start]);
    let lines: Vec<&str> = prefix.lines().collect();
    let mut found = BTreeSet::new();
    let (mut i, n) = (0usize, lines.len());
    while i < n {
        if py_rstrip(lines[i]) == "{" && i > 0 {
            let cleaned = ha.replace_all(py_rstrip(lines[i - 1]), " ");
            let sig = hs.captures(&cleaned);
            let mut j = i + 1;
            while j < n && py_rstrip(lines[j]) != "}" {
                j += 1;
            }
            if let Some(sig) = sig
                && j < n
            {
                let name = &sig[1];
                if !name.starts_with("dm_")
                    && !name.starts_with("spv")
                    && (i + 1..j).any(|k| line_has_convergent_op(lines[k], &[]))
                {
                    found.insert(name.to_string());
                }
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    found.into_iter().collect()
}

#[allow(clippy::type_complexity)]
fn top_level_stmts(m_lines: &[&str]) -> Option<(Vec<(usize, usize)>, usize, usize)> {
    use std::sync::OnceLock;
    static CONT_RE: OnceLock<regex::Regex> = OnceLock::new();
    let cont_re = CONT_RE.get_or_init(|| regex::Regex::new(r"^    (?:else\b|while\s*\()").unwrap());
    let n = m_lines.len();
    let mut open_brace = 0usize;
    while open_brace < n && crate::finish::pycompat::strip(m_lines[open_brace]).is_empty() {
        open_brace += 1;
    }
    if open_brace >= n || crate::finish::pycompat::strip(m_lines[open_brace]) != "{" {
        return None;
    }
    let mut close_brace = n - 1;
    while close_brace > open_brace
        && crate::finish::pycompat::strip(m_lines[close_brace]).is_empty()
    {
        close_brace -= 1;
    }
    if close_brace <= open_brace || crate::finish::pycompat::strip(m_lines[close_brace]) != "}" {
        return None;
    }
    let mut stmts = Vec::new();
    let mut depth = 1i64;
    let mut i = open_brace + 1;
    while i < close_brace {
        if crate::finish::pycompat::strip(m_lines[i]).is_empty() {
            i += 1;
            continue;
        }
        let start = i;
        while i < close_brace {
            let ml = m_lines[i];
            for ch in ml.bytes() {
                if ch == b'{' {
                    depth += 1;
                } else if ch == b'}' {
                    depth -= 1;
                    if depth < 1 {
                        return None;
                    }
                }
            }
            i += 1;
            if depth == 1 {
                let ms = crate::finish::pycompat::strip(ml);
                if ms.ends_with(';') {
                    break;
                }
                if ms.ends_with('}') {
                    let mut j = i;
                    while j < close_brace && crate::finish::pycompat::strip(m_lines[j]).is_empty() {
                        j += 1;
                    }
                    if j < close_brace && cont_re.is_match(m_lines[j]) {
                        continue;
                    }
                    break;
                }
            }
        }
        if depth != 1 {
            return None;
        }
        stmts.push((start, i));
    }
    Some((stmts, open_brace, close_brace))
}

fn unify_body(
    body: &str,
    full_msl: &str,
    ret_kind: &str,
    main_start: usize,
) -> Option<(String, u32)> {
    use std::collections::{HashMap, HashSet};
    use std::sync::OnceLock;
    static STOP_RE: OnceLock<regex::Regex> = OnceLock::new();
    static RETURN_RE: OnceLock<regex::Regex> = OnceLock::new();
    static OUT_RE: OnceLock<regex::Regex> = OnceLock::new();
    let masked = mask_comments(body);
    let stop = STOP_RE.get_or_init(|| regex::Regex::new(r"\bgoto\b|\bdm_disc\b").unwrap());
    if stop.is_match(&masked) {
        return None;
    }
    let raw_lines = split_lines_keepends(body);
    let m_lines: Vec<&str> = masked.lines().collect();
    if raw_lines.len() != m_lines.len() {
        return None;
    }
    let n = m_lines.len();
    let (stmts, open_brace, close_brace) = top_level_stmts(&m_lines)?;
    let is_void = ret_kind == "void";
    let ret_stmt = if is_void { "return;" } else { "return out;" };
    let decl_after = if is_void {
        open_brace
    } else {
        m_lines
            .iter()
            .position(|l| py_rstrip(l) == "    main0_out out = {};")?
    };
    let immut = immutable_bools(&masked, full_msl);
    let defs = ssa_pure_defs(&masked, full_msl);
    let conv_helpers = convergent_helpers(full_msl, main_start);

    // Identify final top-level return (and optional preceding dm_blend0) for end-of-function exit placement
    let mut insert_end_at: Option<usize> = None;
    let mut has_final_ret = false;
    if let Some(&(last_s, last_e)) = stmts.last() {
        if last_e - last_s == 1 && py_rstrip(m_lines[last_s]) == format!("    {ret_stmt}") {
            insert_end_at = Some(last_s);
            has_final_ret = true;
            if !is_void && stmts.len() >= 2 {
                let (prev_s, prev_e) = stmts[stmts.len() - 2];
                if prev_e - prev_s == 1
                    && py_rstrip(m_lines[prev_s]) == "    dm_blend0(out, dm_blend);"
                {
                    insert_end_at = Some(prev_s);
                }
            }
        } else if is_void {
            insert_end_at = Some(close_brace);
        }
    }

    struct SubSeg<'a> {
        discards: Vec<(usize, usize, &'a str)>,
        disc_returns: Vec<(usize, usize)>,
        killed_conjs: Vec<Conjs>,
        last_conv_end: Option<usize>,
        out_lines: Vec<usize>,
        reaches_end: bool,
    }
    struct HSeg<'a> {
        discards: Vec<(usize, usize, &'a str)>,
        disc_returns: Vec<(usize, usize)>,
        killed_conjs: Vec<Conjs>,
        last_conv_end: Option<usize>,
        out_lines: Vec<usize>,
        loops: Vec<(usize, usize)>,
        convs: Vec<(usize, usize)>,
        sub_segs: Vec<SubSeg<'a>>,
        cur_sub: Option<SubSeg<'a>>,
        reaches_end: bool,
    }
    impl<'a> SubSeg<'a> {
        fn new() -> Self {
            Self {
                discards: Vec::new(),
                disc_returns: Vec::new(),
                killed_conjs: Vec::new(),
                last_conv_end: None,
                out_lines: Vec::new(),
                reaches_end: false,
            }
        }
    }
    impl<'a> HSeg<'a> {
        fn new() -> Self {
            Self {
                discards: Vec::new(),
                disc_returns: Vec::new(),
                killed_conjs: Vec::new(),
                last_conv_end: None,
                out_lines: Vec::new(),
                loops: Vec::new(),
                convs: Vec::new(),
                sub_segs: Vec::new(),
                cur_sub: None,
                reaches_end: false,
            }
        }
        fn flush_sub(&mut self, reaches_end: bool) {
            if let Some(mut sub) = self.cur_sub.take() {
                sub.reaches_end = reaches_end;
                self.sub_segs.push(sub);
            }
        }
    }
    let ret_re = RETURN_RE.get_or_init(|| regex::Regex::new(r"\breturn\b").unwrap());
    let out_re = OUT_RE.get_or_init(|| regex::Regex::new(r"\bout\.").unwrap());
    let mut hsegs: Vec<HSeg<'_>> = Vec::new();
    let mut hseg: Option<HSeg<'_>> = None;
    fn flush_hseg<'a>(hsegs: &mut Vec<HSeg<'a>>, hseg: &mut Option<HSeg<'a>>, reaches_end: bool) {
        if let Some(mut hs) = hseg.take() {
            hs.flush_sub(reaches_end);
            hs.reaches_end = reaches_end;
            hsegs.push(hs);
        }
    }

    let mut broke = false;
    for &(s, e) in &stmts {
        if insert_end_at.is_some_and(|end_at| s >= end_at) {
            flush_hseg(&mut hsegs, &mut hseg, true);
            broke = true;
            break;
        }
        if e - s == 4
            && let Some((di, cond)) = discard_cond(py_rstrip(m_lines[s]))
            && di == "    "
            && py_rstrip(m_lines[s + 1]) == "    {"
            && py_rstrip(m_lines[s + 2]) == "        discard_fragment();"
            && py_rstrip(m_lines[s + 3]) == "    }"
            && let Some(cs) = bool_conjuncts(cond, &defs, &immut, 0)
        {
            let cur = hseg.get_or_insert_with(HSeg::new);
            cur.discards.push((s, e, cond));
            if !cur.killed_conjs.contains(&cs) {
                cur.killed_conjs.push(cs.clone());
            }
            let sub = cur.cur_sub.get_or_insert_with(SubSeg::new);
            sub.discards.push((s, e, cond));
            if !sub.killed_conjs.contains(&cs) {
                sub.killed_conjs.push(cs);
            }
            continue;
        }
        if let Some(cur) = hseg.as_mut()
            && match_discarded_return_block(
                &m_lines,
                &raw_lines,
                s,
                &immut,
                &defs,
                &cur.killed_conjs,
                ret_stmt,
            ) == Some(e)
        {
            cur.disc_returns.push((s, e));
            if let Some(sub) = cur.cur_sub.as_mut() {
                if match_discarded_return_block(
                    &m_lines,
                    &raw_lines,
                    s,
                    &immut,
                    &defs,
                    &sub.killed_conjs,
                    ret_stmt,
                ) == Some(e)
                {
                    sub.disc_returns.push((s, e));
                } else {
                    cur.flush_sub(false);
                }
            }
            continue;
        }
        let mut is_hard_barrier = false;
        let mut has_loop = false;
        let mut has_conv = false;
        let mut stmt_out = Vec::new();
        for (idx, line) in m_lines.iter().enumerate().take(e).skip(s) {
            if line.contains("discard_fragment") || unify_side_effect(line) || ret_re.is_match(line)
            {
                is_hard_barrier = true;
                break;
            }
            if hseg.is_some() {
                if unify_loop(line) {
                    has_loop = true;
                }
                if line_has_convergent_op(line, &conv_helpers) {
                    has_conv = true;
                }
                if !is_void && out_re.is_match(line) {
                    stmt_out.push(idx);
                }
            }
        }
        if is_hard_barrier {
            flush_hseg(&mut hsegs, &mut hseg, false);
            continue;
        }
        if let Some(cur) = hseg.as_mut() {
            if has_conv {
                cur.last_conv_end = Some(e);
                cur.convs.push((s, e));
            }
            if !stmt_out.is_empty() {
                cur.out_lines.extend(&stmt_out);
            }
            if has_loop {
                cur.loops.push((s, e));
                cur.flush_sub(false);
            } else if let Some(sub) = cur.cur_sub.as_mut() {
                if has_conv {
                    sub.last_conv_end = Some(e);
                }
                if !stmt_out.is_empty() {
                    sub.out_lines.extend(&stmt_out);
                }
            }
        }
    }
    if !broke {
        flush_hseg(&mut hsegs, &mut hseg, insert_end_at.is_some());
    }

    let mut disc_by_start: HashMap<usize, (usize, &str)> = HashMap::new();
    let mut ret_by_start: HashMap<usize, usize> = HashMap::new();
    let mut replace_ret_at: HashSet<usize> = HashSet::new();
    let mut insert_early_at: HashSet<usize> = HashSet::new();
    let mut insert_end_flag = false;
    let mut wrap_starts: HashSet<usize> = HashSet::new();
    let mut live_start: Option<usize> = None;
    let mut unified = 0u32;

    for hseg in hsegs {
        if hseg.discards.is_empty() || hseg.discards[0].0 <= decl_after {
            continue;
        }
        let hazard_loops: Vec<(usize, usize)> = hseg
            .loops
            .iter()
            .copied()
            .filter(|&(ls, _)| {
                hseg.discards.iter().any(|&(_, de, _)| de <= ls)
                    && hseg.convs.iter().any(|&(_, ce)| ce > ls)
            })
            .collect();
        if !hazard_loops.is_empty() && insert_end_at.is_some() {
            let min_exit = hseg.discards[hseg.discards.len() - 1]
                .1
                .max(hseg.last_conv_end.unwrap_or(0));
            if !hseg.out_lines.iter().any(|&idx| idx < min_exit) {
                let mut w_starts: Vec<usize> = Vec::new();
                for &(ls, _) in &hazard_loops {
                    let de = hseg
                        .discards
                        .iter()
                        .filter(|&&(_, d_end, _)| d_end <= ls)
                        .map(|&(_, d_end, _)| d_end)
                        .max()
                        .unwrap();
                    if de < min_exit && w_starts.last().is_none_or(|&prev| de > prev) {
                        w_starts.push(de);
                    }
                }
                if !w_starts.is_empty() {
                    for &(a, b, cond) in &hseg.discards {
                        disc_by_start.insert(a, (b, cond));
                    }
                    for &(a, b) in &hseg.disc_returns {
                        ret_by_start.insert(a, b);
                    }
                    wrap_starts.extend(w_starts);
                    live_start = Some(min_exit);
                    unified += hseg.discards.len() as u32;
                    break;
                }
            }
        }

        for seg in hseg.sub_segs {
            if seg.discards.is_empty()
                || seg.disc_returns.is_empty()
                || seg.discards[0].0 <= decl_after
            {
                continue;
            }
            let need_defer = seg
                .last_conv_end
                .is_some_and(|lce| seg.disc_returns.iter().any(|&(rs, _)| rs < lce));
            let need_unify = seg.discards.len() >= 2;
            if !need_defer && !need_unify {
                continue;
            }
            let last_disc_end = seg.discards[seg.discards.len() - 1].1;
            let min_exit = last_disc_end.max(seg.last_conv_end.unwrap_or(0));
            let last_ret_start = seg.disc_returns[seg.disc_returns.len() - 1].0;

            if last_ret_start >= min_exit && !seg.out_lines.iter().any(|&idx| idx < last_ret_start)
            {
                for &(a, b, cond) in &seg.discards {
                    disc_by_start.insert(a, (b, cond));
                }
                for &(a, b) in &seg.disc_returns {
                    ret_by_start.insert(a, b);
                }
                replace_ret_at.insert(last_ret_start);
                unified += seg.discards.len() as u32;
            } else if need_defer
                && insert_end_at.is_none_or(|end_at| min_exit < end_at)
                && !seg.out_lines.iter().any(|&idx| idx < min_exit)
            {
                for &(a, b, cond) in &seg.discards {
                    disc_by_start.insert(a, (b, cond));
                }
                for &(a, b) in &seg.disc_returns {
                    ret_by_start.insert(a, b);
                }
                insert_early_at.insert(min_exit);
                unified += seg.discards.len() as u32;
            } else if seg.reaches_end
                && insert_end_at.is_some()
                && !seg.out_lines.iter().any(|&idx| idx < last_disc_end)
            {
                for &(a, b, cond) in &seg.discards {
                    disc_by_start.insert(a, (b, cond));
                }
                for &(a, b) in &seg.disc_returns {
                    ret_by_start.insert(a, b);
                }
                insert_end_flag = true;
                unified += seg.discards.len() as u32;
            }
        }
    }
    if unified == 0 {
        return None;
    }

    let early_exit = format!(
        "    if (dm_disc)\n    {{\n        discard_fragment();\n        {ret_stmt}\n    }}\n"
    );
    let end_exit = "    if (dm_disc)\n    {\n        discard_fragment();\n    }\n";
    let mut out = String::with_capacity(body.len() + 128);
    let mut i = 0usize;
    while i < n {
        if insert_early_at.contains(&i) {
            out.push_str(&early_exit);
        }
        if insert_end_flag && Some(i) == insert_end_at {
            out.push_str(end_exit);
        }
        if wrap_starts.contains(&i) {
            out.push_str("    if (!simd_all(dm_disc))\n    {\n");
        }
        if live_start == Some(i) {
            out.push_str("    if (!dm_disc)\n    {\n");
        }
        if live_start.is_some() && i == close_brace {
            if is_void && !has_final_ret {
                out.push_str("        return;\n");
            }
            for _ in 0..wrap_starts.len() + 1 {
                out.push_str("    }\n");
            }
            out.push_str(&format!("    discard_fragment();\n    {ret_stmt}\n"));
        }
        if i == decl_after {
            out.push_str(raw_lines[i]);
            out.push_str("    bool dm_disc = false;\n");
            i += 1;
        } else if let Some(&(end, cond)) = disc_by_start.get(&i) {
            out.push_str(&format!("    dm_disc |= ({cond});\n"));
            i = end;
        } else if let Some(&end) = ret_by_start.get(&i) {
            if replace_ret_at.contains(&i) {
                out.push_str(&early_exit);
            }
            i = end;
        } else {
            out.push_str(raw_lines[i]);
            i += 1;
        }
    }
    Some((out, unified))
}

/// `dmsh_rewrite.discard_unify` (nxnative 75505cbd + 3348825dc, #4115 / #1723 / #4513; finish() runs it after discard_outputs):
/// unifies top-level conditional discards, defers discarded early returns past subsequent implicit-LOD
/// texture samples / derivatives / quad ops, and wraps discard-before-loop-with-convergent-op segments
/// in `if (!simd_all(dm_disc))` + `if (!dm_disc)` with one trailing discard.
pub fn discard_unify(src: &str) -> (Cow<'_, str>, u32) {
    if !src.contains("discard_fragment();") || side::body(src).is_some() {
        return (Cow::Borrowed(src), 0);
    }
    let Ok(Some(e)) = side::entry(src, "main0") else {
        return (Cow::Borrowed(src), 0);
    };
    if !matches!(e.ret.as_str(), "main0_out" | "void") {
        return (Cow::Borrowed(src), 0);
    }
    match unify_body(&src[e.head..e.end], src, &e.ret, e.start) {
        Some((body, k)) if k > 0 => {
            let mut out = String::with_capacity(src.len() + 128);
            out.push_str(&src[..e.head]);
            out.push_str(&body);
            out.push_str(&src[e.end..]);
            (Cow::Owned(out), k)
        }
        _ => (Cow::Borrowed(src), 0),
    }
}

/// `_DISCARD_COMMENT.sub(' ', s)`: replaces each `//[^\n]*` or closed `/*...*/` with a single `' '`
fn strip_comments_to_space(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            out.push(b' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len()
            && bytes[i] == b'/'
            && bytes[i + 1] == b'*'
            && let Some(rel) = memchr::memmem::find(&bytes[i + 2..], b"*/")
        {
            out.push(b' ');
            i = i + 2 + rel + 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn strip_unsafe_array(mut code: String) -> String {
    use std::sync::OnceLock;
    static UNSAFE_ARR: OnceLock<regex::Regex> = OnceLock::new();
    let re = UNSAFE_ARR.get_or_init(|| {
        regex::Regex::new(r"(?:template<[^>]*>\s*)?\bstruct spvUnsafeArray\s*\{").unwrap()
    });
    while let Some(m) = re.find(&code) {
        let Some(end) = block_end(code.as_bytes(), m.end() - 1) else {
            return code;
        };
        code.replace_range(m.start()..end + 1, "");
    }
    code
}

fn writes_memory(code: &str) -> bool {
    use std::sync::OnceLock;
    static POOL_MARK: OnceLock<regex::Regex> = OnceLock::new();
    static STORE: OnceLock<regex::Regex> = OnceLock::new();
    static CONST_DEV: OnceLock<regex::Regex> = OnceLock::new();
    static DEVICE: OnceLock<regex::Regex> = OnceLock::new();
    let pm = POOL_MARK.get_or_init(|| {
        regex::Regex::new(r"(?ms)^template<typename P> [^\n]*\bdm_pool_mark\([^\n]*\n\{\n.*?^\}\n")
            .unwrap()
    });
    let st = STORE.get_or_init(|| {
        regex::Regex::new(
            r"\batomic_\w+\s*\(|\.write\s*\(|\.atomic_\w+\s*\(|\baccess::(?:write|read_write)\b",
        )
        .unwrap()
    });
    let cd = CONST_DEV
        .get_or_init(|| regex::Regex::new(r"\b(?:const\s+device|device\s+const)\b").unwrap());
    let dv = DEVICE.get_or_init(|| regex::Regex::new(r"\b(?:device|coherent)\b").unwrap());
    let stripped = strip_unsafe_array(pm.replace_all(code, "").into_owned());
    st.is_match(&stripped) || dv.is_match(&cd.replace_all(&stripped, ""))
}

/// `dmsh_rewrite.discard_late` (nxnative b8b5b5f32, #4235; finish() runs it right after discard_unify):
/// defers post-discard output writes in a single-exit `main0_out main0(...)` without memory stores or
/// subgroup/helper-lane queries to a single `if (dm_late) { discard_fragment(); return out; }` before return.
pub fn discard_late(src: &str) -> (Cow<'_, str>, u32) {
    use std::collections::HashSet;
    use std::sync::OnceLock;
    if !contains(src, "discard_fragment();") || side::body(src).is_some() {
        return (Cow::Borrowed(src), 0);
    }
    let Ok(Some(e)) = side::entry(src, "main0") else {
        return (Cow::Borrowed(src), 0);
    };
    if e.ret != "main0_out" {
        return (Cow::Borrowed(src), 0);
    }
    let body = &src[e.head..e.end];
    let masked = mask_comments(body);
    let code = strip_comments_to_space(src);

    static BODY_UNSAFE: OnceLock<regex::Regex> = OnceLock::new();
    static LANE_UNSAFE: OnceLock<regex::Regex> = OnceLock::new();
    static OUT_RE: OnceLock<regex::Regex> = OnceLock::new();
    static RET_RE: OnceLock<regex::Regex> = OnceLock::new();
    let body_unsafe =
        BODY_UNSAFE.get_or_init(|| regex::Regex::new(r"\bgoto\b|\bdm_late\b").unwrap());
    let lane_unsafe = LANE_UNSAFE.get_or_init(|| {
        regex::Regex::new(
            r"\b(?:simd_\w+|quad_(?:all|any|ballot|is_|vote)\w*|spvSubgroup\w*)\s*\(|\bsimd_is_helper_thread\b",
        )
        .unwrap()
    });
    if body_unsafe.is_match(&masked) || lane_unsafe.is_match(&code) || writes_memory(&code) {
        return (Cow::Borrowed(src), 0);
    }
    let raw = split_lines_keepends(body);
    let lines: Vec<&str> = masked.lines().collect();
    if raw.len() != lines.len() {
        return (Cow::Borrowed(src), 0);
    }
    let Some(decl) = lines
        .iter()
        .position(|l| py_rstrip(l) == "    main0_out out = {};")
    else {
        return (Cow::Borrowed(src), 0);
    };
    let calls: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("discard_fragment"))
        .map(|(i, _)| i)
        .collect();
    if calls.is_empty()
        || calls[0] < decl
        || calls
            .iter()
            .any(|&i| crate::finish::pycompat::strip(lines[i]) != "discard_fragment();")
    {
        return (Cow::Borrowed(src), 0);
    }
    let out_re = OUT_RE.get_or_init(|| regex::Regex::new(r"\bout\.").unwrap());
    if !lines[calls[0]..].iter().any(|l| out_re.is_match(l)) {
        return (Cow::Borrowed(src), 0);
    }
    if calls.iter().any(|&i| {
        lines[i + 1..]
            .iter()
            .map(|l| crate::finish::pycompat::strip(l))
            .find(|s| !s.is_empty())
            == Some("return out;")
    }) {
        return (Cow::Borrowed(src), 0);
    }
    let ret_re = RET_RE.get_or_init(|| regex::Regex::new(r"\breturn\b").unwrap());
    let rets: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| ret_re.is_match(l))
        .map(|(i, _)| i)
        .collect();
    if rets.len() != 1 || crate::finish::pycompat::strip(lines[rets[0]]) != "return out;" {
        return (Cow::Borrowed(src), 0);
    }
    let mut insert = rets[0];
    let mut prev: isize = insert as isize - 1;
    while prev >= 0 && crate::finish::pycompat::strip(lines[prev as usize]).is_empty() {
        prev -= 1;
    }
    if prev >= 0
        && crate::finish::pycompat::strip(lines[prev as usize]) == "dm_blend0(out, dm_blend);"
    {
        insert = prev as usize;
        prev -= 1;
        while prev >= 0 && crate::finish::pycompat::strip(lines[prev as usize]).is_empty() {
            prev -= 1;
        }
    }
    if prev < 0
        || !matches!(
            crate::finish::pycompat::strip(lines[prev as usize])
                .as_bytes()
                .last(),
            Some(b';' | b'{' | b'}' | b':')
        )
    {
        return (Cow::Borrowed(src), 0);
    }
    let ret_raw = raw[rets[0]];
    let lstripped = ret_raw.trim_start();
    let ind = &ret_raw[..ret_raw.len() - lstripped.len()];
    let call_set: HashSet<usize> = calls.iter().copied().collect();
    let mut out = String::with_capacity(src.len() + 128);
    out.push_str(&src[..e.head]);
    for (i, &l) in raw.iter().enumerate() {
        if i == insert {
            out.push_str(&format!(
                "{ind}if (dm_late)\n{ind}{{\n{ind}    discard_fragment();\n{ind}    return out;\n{ind}}}\n"
            ));
        }
        if call_set.contains(&i) {
            out.push_str(&l.replacen("discard_fragment();", "dm_late = true;", 1));
        } else {
            out.push_str(l);
        }
        if i == decl {
            out.push_str("    bool dm_late = false;\n");
        }
    }
    out.push_str(&src[e.end..]);
    (Cow::Owned(out), calls.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discard_outputs_strips_conditional_and_unconditional_dead_writes() {
        let src = r#"struct main0_out {
    float4 o [[color(0)]];
};
fragment main0_out main0(float x [[stage_in]], constant uint& dm_blend [[buffer(28)]])
{
    main0_out out = {};
    bool _1 = (x < 0.5);
    if (_1)
    {
        discard_fragment();
    }
    if (_1)
    {
        out.o = float4(1.0);
        dm_blend0(out, dm_blend);
        return out;
    }
    out.o = float4(0.0);
    dm_blend0(out, dm_blend);
    return out;
}
"#;
        let (out, k) = discard_outputs(src);
        assert_eq!(k, 1);
        assert!(!out.contains("out.o = float4(1.0);"));
        assert!(out.contains("out.o = float4(0.0);"));
        assert_eq!(out.matches("return out;").count(), 2);
    }

    #[test]
    fn discard_outputs_resets_at_switch_case_and_respects_impure_rhs() {
        let src = r#"struct main0_out {
    float4 o [[color(0)]];
};
fragment main0_out main0(int sel [[stage_in]])
{
    main0_out out = {};
    switch (sel)
    {
        case 0:
            discard_fragment();
            out.o = float4(1.0);
            return out;
        case 1:
            out.o = float4(2.0);
            return out;
    }
    return out;
}
"#;
        let (out, k) = discard_outputs(src);
        assert_eq!(k, 1);
        assert!(!out.contains("out.o = float4(1.0);"));
        assert!(out.contains("out.o = float4(2.0);"));

        let impure = r#"struct main0_out {
    float4 o [[color(0)]];
};
fragment main0_out main0()
{
    main0_out out = {};
    discard_fragment();
    out.o = helper_with_side_effect();
    return out;
}
"#;
        let (_, k_impure) = discard_outputs(impure);
        assert_eq!(k_impure, 0);
    }

    #[test]
    fn a_colour_index_out_of_range_is_no_output() {
        let body = "float4 a [[color(99999999999999999999)]];\nfloat4 b [[color(1)]];\n";
        assert_eq!(color_members(body), [("float4", "b", 1)]);
    }
}
