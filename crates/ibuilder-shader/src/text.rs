//! Scanning helpers that stand in for the regular expressions of the Python: ASCII word characters, balanced brackets, substring search.
use memchr::memmem;
use std::borrow::Cow;

#[inline]
pub fn is_word(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric()
}
/// Python `\s` on ASCII
#[inline]
pub fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}
/// whether a word character comes just before `s[i]` (dmsh_reflect.in_word)
#[inline]
pub fn in_word(s: &[u8], i: usize) -> bool {
    i > 0 && is_word(s[i - 1])
}

pub fn skip_space(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    i
}
/// end of the run of word characters starting at `i` (== i when none)
pub fn word_end(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && is_word(s[i]) {
        i += 1;
    }
    i
}
pub fn digits_end(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    i
}

/// Python `str.find(needle, from)`
pub fn find(h: &str, n: &str, from: usize) -> Option<usize> {
    if from > h.len() {
        return None;
    }
    memmem::find(&h.as_bytes()[from..], n.as_bytes()).map(|p| p + from)
}
pub fn find_b(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    if from > h.len() {
        return None;
    }
    memmem::find(&h[from..], n).map(|p| p + from)
}
pub fn contains(h: &str, n: &str) -> bool {
    memmem::find(h.as_bytes(), n.as_bytes()).is_some()
}
/// Python `str.rfind(needle, 0, end)`
pub fn rfind_before(h: &[u8], n: &[u8], end: usize) -> Option<usize> {
    memmem::rfind(&h[..end.min(h.len())], n)
}

/// `_close(src, i, o, c)` of dmsh_side: the index after the bracket closing the one opened just before `i`
pub fn close(s: &[u8], i: usize, o: u8, c: u8) -> Option<usize> {
    let mut depth = 1i32;
    let mut k = i;
    while k < s.len() {
        let p = memchr::memchr2(o, c, &s[k..])? + k;
        if s[p] == o {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(p + 1);
            }
        }
        k = p + 1;
    }
    None
}

/// `block_end(src, start)` of dmsh_rewrite: the index of the brace closing the block opened at `s[start]`; `start` itself when it is no brace
pub fn block_end(s: &[u8], start: usize) -> Option<usize> {
    if start < s.len() && s[start] != b'{' && s[start] != b'}' {
        return Some(start);
    }
    let mut depth = 0i32;
    let mut k = start;
    while k < s.len() {
        let p = memchr::memchr2(b'{', b'}', &s[k..])? + k;
        if s[p] == b'{' {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(p);
            }
        }
        k = p + 1;
    }
    None
}

/// Python `str.strip()` on ASCII whitespace
pub fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii() && is_space(c as u8))
}

/// whether `s[i..]` starts with `p`
#[inline]
pub fn starts(s: &[u8], i: usize, p: &str) -> bool {
    s.len() >= i + p.len() && &s[i..i + p.len()] == p.as_bytes()
}

/// The lines of `s` as (start, end) ranges, `end` excluding the newline (Python `splitlines` for `\n` text; a trailing newline yields no empty last line)
pub fn lines(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut v = Vec::new();
    let mut st = 0;
    while st < b.len() {
        let e = memchr::memchr(b'\n', &b[st..])
            .map(|p| p + st)
            .unwrap_or(b.len());
        v.push((st, e));
        st = e + 1;
    }
    v
}

/// A cursor for hand-written patterns (the Python regexes as straight-line code): every method either matches and moves, or leaves the position alone and says no.
/// Only deterministic pieces (a maximal `\w+`, `\s*`, a literal) are offered: where a regex would backtrack, the caller says why it cannot.
#[derive(Clone, Copy)]
pub struct Cur<'a> {
    pub s: &'a str,
    pub i: usize,
}
impl<'a> Cur<'a> {
    pub fn at(s: &'a str, i: usize) -> Self {
        Cur { s, i }
    }
    #[inline]
    pub fn b(&self) -> &'a [u8] {
        self.s.as_bytes()
    }
    #[inline]
    pub fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }
    #[inline]
    pub fn at_end(&self) -> bool {
        self.i >= self.s.len()
    }
    pub fn ahead(&self, p: &str) -> bool {
        starts(self.b(), self.i, p)
    }
    /// a literal
    pub fn lit(&mut self, p: &str) -> bool {
        if starts(self.b(), self.i, p) {
            self.i += p.len();
            true
        } else {
            false
        }
    }
    /// ` *`
    pub fn spaces(&mut self) -> &'a str {
        let a = self.i;
        while self.peek() == Some(b' ') {
            self.i += 1;
        }
        &self.s[a..self.i]
    }
    /// `[ \t]*`
    pub fn ht0(&mut self) -> &'a str {
        let a = self.i;
        while matches!(self.peek(), Some(b' ') | Some(b'\t')) {
            self.i += 1;
        }
        &self.s[a..self.i]
    }
    /// `\s*`
    pub fn ws0(&mut self) -> &'a str {
        let a = self.i;
        self.i = skip_space(self.b(), self.i);
        &self.s[a..self.i]
    }
    /// `\s+`
    pub fn ws1(&mut self) -> bool {
        let a = self.i;
        self.i = skip_space(self.b(), self.i);
        self.i > a
    }
    /// `\w+` (maximal)
    pub fn word(&mut self) -> Option<&'a str> {
        let a = self.i;
        let e = word_end(self.b(), a);
        if e == a {
            None
        } else {
            self.i = e;
            Some(&self.s[a..e])
        }
    }
    /// `\d+` (maximal)
    pub fn digits(&mut self) -> Option<&'a str> {
        let a = self.i;
        let e = digits_end(self.b(), a);
        if e == a {
            None
        } else {
            self.i = e;
            Some(&self.s[a..e])
        }
    }
    /// `-?\d+`
    pub fn int(&mut self) -> Option<&'a str> {
        let a = self.i;
        let mut k = a;
        if self.b().get(k) == Some(&b'-') {
            k += 1;
        }
        let e = digits_end(self.b(), k);
        if e == k {
            None
        } else {
            self.i = e;
            Some(&self.s[a..e])
        }
    }
    /// `_\d+` followed by a non-word character (the `\b` that the Python patterns put after it); the `_` is part of the result
    pub fn tmp(&mut self) -> Option<&'a str> {
        let a = self.i;
        if self.b().get(a) != Some(&b'_') {
            return None;
        }
        let e = digits_end(self.b(), a + 1);
        if e == a + 1 || (e < self.s.len() && is_word(self.b()[e])) {
            return None;
        }
        self.i = e;
        Some(&self.s[a..e])
    }
    /// `_\d+` without a boundary test (the pattern continues with a literal)
    pub fn tmp_nb(&mut self) -> Option<&'a str> {
        let a = self.i;
        if self.b().get(a) != Some(&b'_') {
            return None;
        }
        let e = digits_end(self.b(), a + 1);
        if e == a + 1 {
            return None;
        }
        self.i = e;
        Some(&self.s[a..e])
    }
}

/// Python `re.escape`-free substring count (non-overlapping), as `str.count`
pub fn count(h: &str, n: &str) -> usize {
    if n.is_empty() {
        return h.len() + 1;
    }
    let mut c = 0;
    let mut from = 0;
    while let Some(p) = find(h, n, from) {
        c += 1;
        from = p + n.len();
    }
    c
}

/// the number of `\bNAME\b` matches (NAME starts and ends with a word character)
pub fn count_word(h: &str, name: &str) -> usize {
    let b = h.as_bytes();
    let mut c = 0;
    let mut from = 0;
    while let Some(p) = find(h, name, from) {
        let e = p + name.len();
        if !in_word(b, p) && !(e < b.len() && is_word(b[e])) {
            c += 1;
            from = e;
        } else {
            from = p + 1;
        }
    }
    c
}

// ------------------------------------------------------------------------------------------------------------------------------ the wrap, read back

/// The signed type names spirv-cross casts to, and each one's unsigned partner
const SIGNED: [(&str, &str); 16] = [
    ("int", "uint"),
    ("int2", "uint2"),
    ("int3", "uint3"),
    ("int4", "uint4"),
    ("short", "ushort"),
    ("short2", "ushort2"),
    ("short3", "ushort3"),
    ("short4", "ushort4"),
    ("long", "ulong"),
    ("long2", "ulong2"),
    ("long3", "ulong3"),
    ("long4", "ulong4"),
    ("char", "uchar"),
    ("char2", "uchar2"),
    ("char3", "uchar3"),
    ("char4", "uchar4"),
];

/// The MSL of a module that went through `finish::spv::wrap_signed_integers`, with each signed `+`, `-`, `*`, `<<` and negation written as plain signed arithmetic again:
/// `int(uint(a) + uint(b))` reads `a + b`, `int(0u - uint(a))` reads `-a`.
///
/// For the readers of the text (rewrites looking for a shape, analyses bounding an index), never for the text that is compiled: the plain form is the one Metal's compiler may
/// fold around. Line breaks stay where they are, so a line of the answer is the same line of the source. A source without such an expression comes back as it is.
pub fn plain_signed(src: &str) -> Cow<'_, str> {
    // an unsigned cast as a first operand, or the negation's `0u - uint(..)` / `0ul - ulong(..)`
    if ![
        "(uint",
        "0u - uint",
        "(ushort",
        "(ulong",
        "0ul - ulong",
        "(uchar",
    ]
    .iter()
    .any(|p| contains(src, p))
    {
        return Cow::Borrowed(src);
    }
    unwrap_segment(src).map_or(Cow::Borrowed(src), Cow::Owned)
}

/// The index of the `)` that closes the `(` at `open`, on the same line
fn closing_paren(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'\n' => return None,
            _ => {}
        }
    }
    None
}

/// The one binary operator of `s` outside every bracket (spirv-cross puts a space on each side): (left, operator, right). None with none, or with more than one.
fn split_binary(s: &str) -> Option<(&str, &str, &str)> {
    let b = s.as_bytes();
    let (mut depth, mut found, mut i) = (0i32, None, 0);
    while i < b.len() {
        match b[i] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b' ' if depth == 0 => {
                let end = memchr::memchr(b' ', &b[i + 1..]).map(|k| i + 1 + k)?;
                let op = &s[i + 1..end];
                if op.is_empty() || !op.bytes().all(|c| b"+-*/%<>=&|^?:!".contains(&c)) {
                    return None;
                }
                if found.is_some() {
                    return None;
                }
                found = Some((i, end));
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
    let (at, end) = found?;
    Some((&s[..at], &s[at + 1..end], &s[end + 1..]))
}

/// `x` when `s` is exactly `ty(x)`
fn cast_of<'a>(s: &'a str, ty: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(ty)?;
    if !rest.starts_with('(') || closing_paren(rest.as_bytes(), 0) != Some(rest.len() - 1) {
        return None;
    }
    Some(&rest[1..rest.len() - 1])
}

/// An operand that stays one when the text around it goes: in parentheses when it holds an operator of its own or starts with a minus, as spirv-cross writes it (`a + (-1)`)
fn operand(s: &str) -> String {
    let plain = unwrap_segment(s).unwrap_or_else(|| s.to_string());
    if split_binary(&plain).is_some() || plain.starts_with('-') {
        format!("({plain})")
    } else {
        plain
    }
}

/// The plain form of `signed_ty(inner)` when `inner` is what the wrap writes
fn lowered(inner: &str, signed_ty: &str, unsigned_ty: &str) -> Option<String> {
    let (left, op, right) = split_binary(inner)?;
    if !matches!(op, "+" | "-" | "*" | "<<") {
        return None;
    }
    let l = cast_of(left, unsigned_ty);
    let r = cast_of(right, unsigned_ty);
    // the negation: zero minus the value
    let zero = |x: &str| matches!(x, "0" | "0u" | "0ul");
    if op == "-" && zero(l.unwrap_or(left)) {
        return r.map(|r| format!("-{}", operand(r)));
    }
    if l.is_none() && (r.is_none() || op == "<<") {
        return None;
    }
    // an operand without a cast was unsigned in the module already
    let side = |cast: Option<&str>, whole: &str| match cast {
        Some(x) => operand(x),
        None => format!("{signed_ty}({whole})"),
    };
    let right = if op == "<<" {
        operand(r.unwrap_or(right))
    } else {
        side(r, right)
    };
    Some(format!("{} {op} {right}", side(l, left)))
}

/// Whether a binary expression may stand at `s[start..end]` without parentheses: a whole right-hand side, argument or index
fn stands_alone(s: &str, start: usize, end: usize) -> bool {
    let before = s[..start].trim_end_matches(' ');
    let after = s[end..].trim_start_matches(' ');
    let assigned = before.strip_suffix('=').is_some_and(|x| x.ends_with(' '));
    let opens = before.is_empty()
        || before.ends_with(['(', '[', '{', ',', '\n'])
        || before.ends_with("return")
        || assigned;
    opens && (after.is_empty() || after.starts_with([';', ')', ']', '}', ',', '\n']))
}

/// [`plain_signed`] on a piece of text: None when nothing changes
fn unwrap_segment(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = String::new();
    let (mut done, mut from) = (0, 0);
    while let Some(open) = memchr::memchr(b'(', &b[from..]).map(|k| k + from) {
        from = open + 1;
        let mut start = open;
        while start > 0 && is_word(b[start - 1]) {
            start -= 1;
        }
        let Some(&(signed_ty, unsigned_ty)) = SIGNED.iter().find(|(t, _)| *t == &s[start..open])
        else {
            continue;
        };
        let Some(close) = closing_paren(b, open) else {
            continue;
        };
        let inner = &s[open + 1..close];
        if let Some(plain) = lowered(inner, signed_ty, unsigned_ty) {
            out.push_str(&s[done..start]);
            // a negation binds as tightly as the cast it replaces
            if plain.starts_with('-') || stands_alone(s, start, close + 1) {
                out.push_str(&plain);
            } else {
                out.push('(');
                out.push_str(&plain);
                out.push(')');
            }
            done = close + 1;
            from = close + 1;
        }
    }
    if done == 0 && out.is_empty() {
        return None;
    }
    out.push_str(&s[done..]);
    Some(out)
}

#[cfg(test)]
mod plain_signed_tests {
    use super::plain_signed;

    #[test]
    fn a_wrapped_expression_reads_as_plain_arithmetic_again() {
        for (wrapped, plain) in [
            (
                "    int _91 = int(uint(as_type<int>(_86)) - uint(as_type<int>(_88)));",
                "    int _91 = as_type<int>(_86) - as_type<int>(_88);",
            ),
            (
                "    int _99 = int(uint(_97) + uint(-1));",
                "    int _99 = _97 + (-1);",
            ),
            (
                "    int _8 = int(uint(_7) << uint(3));",
                "    int _8 = _7 << 3;",
            ),
            (
                "    int _181 = int(0u - uint(_165));",
                "    int _181 = -_165;",
            ),
            (
                "    int3 _4 = int3(uint3(_1) * uint3(_2));",
                "    int3 _4 = _1 * _2;",
            ),
            (
                "    int _5 = int(uint(int(uint(_1) * uint(144))) + uint(7));",
                "    int _5 = (_1 * 144) + 7;",
            ),
            (
                "    _m0[int(uint(_3) + uint(1))] = 0u;",
                "    _m0[_3 + 1] = 0u;",
            ),
            (
                "    int _6 = int(uint(_1) + uint(2)) >> 1;",
                "    int _6 = (_1 + 2) >> 1;",
            ),
        ] {
            assert_eq!(plain_signed(wrapped), plain, "{wrapped}");
        }
        for kept in [
            "    uint _3 = uint(int(uint(_2) >> uint(2)));",
            "    bool _4 = (uint(_2) + table) < total;",
            "    int _5 = int(_4);",
            "    int _6 = int(float(_4) + 1.0);",
        ] {
            assert_eq!(plain_signed(kept), kept, "{kept}");
        }
    }
}
