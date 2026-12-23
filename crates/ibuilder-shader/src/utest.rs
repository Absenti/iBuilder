//! dmsh_rewrite.uniform_tests: a game uniform word tested against constants more than once (or masked with both 5 and 10 in a 4-bit bit-reversal idiom) becomes a volatile load (`dm_uword`).
use crate::templates as t;
use crate::text::*;
use crate::{PostError, failed};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

struct Read {
    end: usize,
    ty: (usize, usize),
    r: (usize, usize),
    c: u8,
}

/// `as_type<(u?int)>\((\(\*spvDescriptorSet0\.[a-z]+_c(?:[3-9]|\d\d)\)\._m0\[\d+\])\.([xyzw])\)` at `p`
fn parse_read(s: &[u8], p: usize) -> Option<Read> {
    if !starts(s, p, "as_type<") {
        return None;
    }
    let t0 = p + 8;
    let mut i = t0;
    if i < s.len() && s[i] == b'u' {
        i += 1;
    }
    if !starts(s, i, "int") {
        return None;
    }
    let t1 = i + 3;
    if !starts(s, t1, ">(") {
        return None;
    }
    let r0 = t1 + 2;
    if !starts(s, r0, "(*spvDescriptorSet0.") {
        return None;
    }
    let mut e = r0 + 20;
    let l0 = e;
    while e < s.len() && s[e].is_ascii_lowercase() {
        e += 1;
    }
    if e == l0 || !starts(s, e, "_c") {
        return None;
    }
    let n = e + 2;
    let ok = (n + 1 < s.len() && (b'3'..=b'9').contains(&s[n]) && s[n + 1] == b')')
        || (n + 2 < s.len()
            && s[n].is_ascii_digit()
            && s[n + 1].is_ascii_digit()
            && s[n + 2] == b')');
    if !ok {
        return None;
    }
    let close = if (b'3'..=b'9').contains(&s[n]) && s[n + 1] == b')' {
        n + 1
    } else {
        n + 2
    };
    if !starts(s, close, ")._m0[") {
        return None;
    }
    let d0 = close + 6;
    let d1 = digits_end(s, d0);
    if d1 == d0 || d1 >= s.len() || s[d1] != b']' {
        return None;
    }
    let r1 = d1 + 1;
    if !(r1 + 2 < s.len()
        && s[r1] == b'.'
        && matches!(s[r1 + 1], b'x' | b'y' | b'z' | b'w')
        && s[r1 + 2] == b')')
    {
        return None;
    }
    Some(Read {
        end: r1 + 3,
        ty: (t0, t1),
        r: (r0, r1),
        c: s[r1 + 1],
    })
}

/// ` [!=]= -?\d+u?(?![\w.])` at `e`
fn lookahead_const(s: &[u8], e: usize) -> bool {
    if !(e + 3 < s.len()
        && s[e] == b' '
        && (s[e + 1] == b'!' || s[e + 1] == b'=')
        && s[e + 2] == b'='
        && s[e + 3] == b' ')
    {
        return false;
    }
    let mut i = e + 4;
    if i < s.len() && s[i] == b'-' {
        i += 1;
    }
    let d1 = digits_end(s, i);
    if d1 == i {
        return false;
    }
    let mut j = d1;
    if j < s.len() && s[j] == b'u' {
        j += 1;
    }
    !(j < s.len() && (is_word(s[j]) || s[j] == b'.'))
}

/// `_UTEST_LEFT.search(msl, max(0, start - 16), start)`: `(?<![\w.])-?\d+u? [!=]= $` ending exactly at `start`
fn utest_left(s: &[u8], start: usize) -> bool {
    let ws = start.saturating_sub(16);
    if start < 5 {
        return false;
    }
    // the tail ` X= ` (4 chars)
    if !(s[start - 1] == b' '
        && s[start - 2] == b'='
        && (s[start - 3] == b'!' || s[start - 3] == b'=')
        && s[start - 4] == b' ')
    {
        return false;
    }
    let mut k = start - 4;
    if k > ws && s[k - 1] == b'u' {
        k -= 1;
    }
    let d_end = k;
    let mut d = d_end;
    while d > ws && s[d - 1].is_ascii_digit() {
        d -= 1;
    }
    if d == d_end {
        return false;
    }
    // a match may start at the first digit (lookbehind sees the real previous character) or at a `-` before it
    let prev = if d > 0 { Some(s[d - 1]) } else { None };
    match prev {
        None => true,
        Some(b'-') => true,
        Some(p) => !(is_word(p) || p == b'.'),
    }
}

/// ` & (5|10)u?(?![\w.])` at `e` -> Some(1) for 5, Some(2) for 10
fn bitrev_right(s: &[u8], e: usize) -> Option<u8> {
    if !starts(s, e, " & ") {
        return None;
    }
    let i = e + 3;
    let (bit, mut j) = if starts(s, i, "10") {
        (2u8, i + 2)
    } else if i < s.len() && s[i] == b'5' {
        (1u8, i + 1)
    } else {
        return None;
    };
    if j < s.len() && s[j] == b'u' {
        j += 1;
    }
    if j < s.len() && (is_word(s[j]) || s[j] == b'.') {
        return None;
    }
    Some(bit)
}

/// `(?<![\w.])(5|10)u? & ` ending exactly at `p` -> Some(1) for 5, Some(2) for 10
fn bitrev_left(s: &[u8], p: usize) -> Option<u8> {
    if p < 4 || &s[p - 3..p] != b" & " {
        return None;
    }
    let mut k = p - 3;
    if k > 0 && s[k - 1] == b'u' {
        k -= 1;
    }
    let (bit, start) = if k >= 2 && &s[k - 2..k] == b"10" {
        (2u8, k - 2)
    } else if k >= 1 && s[k - 1] == b'5' {
        (1u8, k - 1)
    } else {
        return None;
    };
    if start > 0 && (is_word(s[start - 1]) || s[start - 1] == b'.') {
        return None;
    }
    Some(bit)
}

pub fn uniform_tests(src: &str) -> Result<Cow<'_, str>, PostError> {
    if !contains(src, "spvDescriptorSet0") || !contains(src, "as_type<") {
        return Ok(Cow::Borrowed(src));
    }
    let s = src.as_bytes();
    struct F {
        start: usize,
        end: usize,
        ty: (usize, usize),
        r: (usize, usize),
        c: u8,
    }
    let mut found: Vec<F> = Vec::new();
    let mut from = 0;
    while let Some(p) = find_b(s, b"as_type<", from) {
        from = p + 1;
        let Some(rd) = parse_read(s, p) else { continue };
        // alternative A
        let a_ok =
            (p == 0 || !(is_word(s[p - 1]) || s[p - 1] == b'.')) && lookahead_const(s, rd.end);
        let take = if a_ok {
            true
        } else if p >= 3
            && (s[p - 3] == b'!' || s[p - 3] == b'=')
            && s[p - 2] == b'='
            && s[p - 1] == b' '
        {
            utest_left(s, p)
        } else {
            false
        };
        if take {
            found.push(F {
                start: p,
                end: rd.end,
                ty: rd.ty,
                r: rd.r,
                c: rd.c,
            });
            from = rd.end;
        } else if !a_ok
            && p >= 3
            && (s[p - 3] == b'!' || s[p - 3] == b'=')
            && s[p - 2] == b'='
            && s[p - 1] == b' '
        {
            // alternative B matched the regex but `parts` returned None: the match is still consumed
            from = rd.end;
        }
    }
    let mut tested: HashMap<(&str, u8), u32> = HashMap::new();
    for f in &found {
        *tested.entry((&src[f.r.0..f.r.1], f.c)).or_insert(0) += 1;
    }
    let mut reps: Vec<F> = found
        .into_iter()
        .filter(|f| tested[&(&src[f.r.0..f.r.1], f.c)] > 1)
        .collect();
    if contains(src, " & 5") || contains(src, "5 & ") {
        let mut bmasks: HashMap<(&str, u8), u8> = HashMap::new();
        let mut bfound: Vec<F> = Vec::new();
        let mut bfrom = 0;
        while let Some(p) = find_b(s, b"as_type<", bfrom) {
            bfrom = p + 1;
            let Some(rd) = parse_read(s, p) else { continue };
            let bit = bitrev_left(s, p).or_else(|| bitrev_right(s, rd.end));
            if let Some(bit) = bit {
                *bmasks.entry((&src[rd.r.0..rd.r.1], rd.c)).or_insert(0) |= bit;
                bfound.push(F {
                    start: p,
                    end: rd.end,
                    ty: rd.ty,
                    r: rd.r,
                    c: rd.c,
                });
                bfrom = rd.end;
            }
        }
        if bmasks.values().any(|&m| m == 3) {
            let seen: HashSet<(usize, usize)> = reps.iter().map(|f| (f.start, f.end)).collect();
            for f in bfound {
                if bmasks.get(&(&src[f.r.0..f.r.1], f.c)) == Some(&3)
                    && !seen.contains(&(f.start, f.end))
                {
                    reps.push(f);
                }
            }
        }
    }
    if reps.is_empty() {
        return Ok(Cow::Borrowed(src));
    }
    reps.sort_by_key(|f| f.start);
    let mut out = String::with_capacity(src.len() + 512);
    let mut at = 0;
    for f in &reps {
        out.push_str(&src[at..f.start]);
        let idx = b"xyzw".iter().position(|&x| x == f.c).unwrap();
        out.push_str(&format!(
            "as_type<{}>(dm_uword({}, {}))",
            &src[f.ty.0..f.ty.1],
            &src[f.r.0..f.r.1],
            idx
        ));
        at = f.end;
    }
    out.push_str(&src[at..]);
    if contains(&out, "DM_UWORD") {
        return Ok(Cow::Owned(out));
    }
    // `^using namespace metal;\n` (re.M)
    let needle = b"using namespace metal;\n";
    let ob = out.as_bytes();
    let mut from = 0;
    let mut pos = None;
    while let Some(p) = find_b(ob, needle, from) {
        if p == 0 || ob[p - 1] == b'\n' {
            pos = Some(p + needle.len());
            break;
        }
        from = p + 1;
    }
    let Some(h) = pos else {
        return Err(failed(
            "uniform_tests",
            "uniform tests: no \"using namespace metal;\" to put dm_uword after",
        ));
    };
    out.insert_str(h, t::UWORD);
    Ok(Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrev_uniform_masks_5_and_10_use_dm_uword() {
        let src = concat!(
            "using namespace metal;\n",
            "kernel void main0()\n{\n",
            "    uint _1 = (as_type<uint>((*spvDescriptorSet0.cs_c3)._m0[2].y) & 5u) << 1u;\n",
            "    uint _2 = (10u & as_type<uint>((*spvDescriptorSet0.cs_c3)._m0[2].y)) >> 1u;\n",
            "    uint _3 = as_type<uint>((*spvDescriptorSet0.cs_c3)._m0[2].z) & 5u;\n",
            "}\n",
        );
        let out = uniform_tests(src).unwrap();
        assert!(out.contains("DM_UWORD"));
        assert!(out.contains("as_type<uint>(dm_uword((*spvDescriptorSet0.cs_c3)._m0[2], 1)) & 5u"));
        assert!(
            out.contains("10u & as_type<uint>(dm_uword((*spvDescriptorSet0.cs_c3)._m0[2], 1))")
        );
        // .z only has & 5u, not & 10u, so untouched
        assert!(out.contains("as_type<uint>((*spvDescriptorSet0.cs_c3)._m0[2].z) & 5u"));
        // idempotent (doesn't duplicate DM_UWORD)
        assert_eq!(out.matches("#ifndef DM_UWORD").count(), 1);
    }
}
