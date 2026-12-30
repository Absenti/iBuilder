//! c1_guard.py's overflow- and narrowing-safe interval arithmetic over the integer temporaries of one shader's MSL (tokenizer + recursive descent), exactly as the Python evaluates them.
//! Python integers are unbounded: here they are i128 and any intermediate overflow past i128 falls outside every MSL integer type's range (so `_fit` yields the target type's full range or UNBOUNDED, identical to Python).
use crate::text::*;
use std::collections::HashMap;

pub type Val = Option<i128>;
pub type Iv = (Val, Val);
pub const UNBOUNDED: Iv = (None, None);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Bool,
    Char,
    UChar,
    Short,
    UShort,
    Int,
    UInt,
    Long,
    ULong,
}

type TIv = (Val, Val, Option<Kind>);
const TUNBOUNDED: TIv = (None, None, None);

const SAFE_UNTYPED_LO: i128 = 0;
const SAFE_UNTYPED_HI: i128 = (1i128 << 31) - 1;

impl Kind {
    fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "bool" => Kind::Bool,
            "char" => Kind::Char,
            "uchar" => Kind::UChar,
            "short" => Kind::Short,
            "ushort" => Kind::UShort,
            "int" => Kind::Int,
            "uint" => Kind::UInt,
            "long" => Kind::Long,
            "ulong" => Kind::ULong,
            _ => return None,
        })
    }

    fn range(self) -> (i128, i128) {
        match self {
            Kind::Bool => (0, 1),
            Kind::Char => (-(1i128 << 7), (1i128 << 7) - 1),
            Kind::UChar => (0, (1i128 << 8) - 1),
            Kind::Short => (-(1i128 << 15), (1i128 << 15) - 1),
            Kind::UShort => (0, (1i128 << 16) - 1),
            Kind::Int => (-(1i128 << 31), (1i128 << 31) - 1),
            Kind::UInt => (0, (1i128 << 32) - 1),
            Kind::Long => (-(1i128 << 63), (1i128 << 63) - 1),
            Kind::ULong => (0, (1i128 << 64) - 1),
        }
    }

    fn bits(self) -> i128 {
        match self {
            Kind::Long | Kind::ULong => 64,
            _ => 32,
        }
    }

    fn rank(self) -> Option<u8> {
        match self {
            Kind::Int => Some(0),
            Kind::UInt => Some(1),
            Kind::Long => Some(2),
            Kind::ULong => Some(3),
            _ => None,
        }
    }
}

fn promote(kind: Option<Kind>) -> Option<Kind> {
    kind.map(|k| if k.rank().is_some() { k } else { Kind::Int })
}

fn common_type(a: Option<Kind>, b: Option<Kind>) -> Option<Kind> {
    let (Some(pa), Some(pb)) = (promote(a), promote(b)) else {
        return None;
    };
    if pa.rank().unwrap() >= pb.rank().unwrap() {
        Some(pa)
    } else {
        Some(pb)
    }
}

fn full_range(kind: Option<Kind>) -> TIv {
    match kind {
        Some(k) => {
            let (tlo, thi) = k.range();
            (Some(tlo), Some(thi), Some(k))
        }
        None => TUNBOUNDED,
    }
}

/// Wrap-safe conversion of mathematical interval `[lo, hi]` to MSL integer type `kind` (or `None` when unknown).
fn fit(lo: Val, hi: Val, kind: Option<Kind>) -> TIv {
    match kind {
        None => {
            if let (Some(l), Some(h)) = (lo, hi)
                && SAFE_UNTYPED_LO <= l
                && l <= h
                && h <= SAFE_UNTYPED_HI
            {
                (Some(l), Some(h), None)
            } else {
                TUNBOUNDED
            }
        }
        Some(k) => {
            let (tlo, thi) = k.range();
            if let (Some(l), Some(h)) = (lo, hi)
                && tlo <= l
                && l <= h
                && h <= thi
            {
                (Some(l), Some(h), Some(k))
            } else {
                (Some(tlo), Some(thi), Some(k))
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Bad;

type R<T> = Result<T, Bad>;

/// `TOKEN` of c1_guard.py (leading `\s*` included): -> (token text range, end) at `i`, None when nothing matches
fn token(s: &[u8], i: usize) -> Option<(usize, usize)> {
    let st = skip_space(s, i);
    if st >= s.len() {
        return None;
    }
    let c = s[st];
    // 1. hex `0[xX][0-9a-fA-F]+[uU]?`
    if c == b'0'
        && st + 2 < s.len()
        && (s[st + 1] == b'x' || s[st + 1] == b'X')
        && s[st + 2].is_ascii_hexdigit()
    {
        let mut e = st + 2;
        while e < s.len() && s[e].is_ascii_hexdigit() {
            e += 1;
        }
        if e < s.len() && (s[e] == b'u' || s[e] == b'U') {
            e += 1;
        }
        return Some((st, e));
    }
    if c.is_ascii_digit() {
        let d1 = digits_end(s, st);
        // 2. float `\d+\.\d*(?:[eE][-+]?\d+)?f?`
        if d1 < s.len() && s[d1] == b'.' {
            let mut e = digits_end(s, d1 + 1);
            if e < s.len() && (s[e] == b'e' || s[e] == b'E') {
                let mut k = e + 1;
                if k < s.len() && (s[k] == b'+' || s[k] == b'-') {
                    k += 1;
                }
                let k2 = digits_end(s, k);
                if k2 > k {
                    e = k2;
                }
            }
            if e < s.len() && s[e] == b'f' {
                e += 1;
            }
            return Some((st, e));
        }
        // 3. `\d+[uU]?`
        let mut e = d1;
        if e < s.len() && (s[e] == b'u' || s[e] == b'U') {
            e += 1;
        }
        return Some((st, e));
    }
    // 4. identifier with member chain `[A-Za-z_]\w*(?:\.\w+)*`
    if c.is_ascii_alphabetic() || c == b'_' {
        let mut e = word_end(s, st);
        loop {
            if e < s.len() && s[e] == b'.' {
                let w = word_end(s, e + 1);
                if w > e + 1 {
                    e = w;
                    continue;
                }
            }
            break;
        }
        return Some((st, e));
    }
    // 5. `\.\w+`
    if c == b'.' {
        let w = word_end(s, st + 1);
        if w > st + 1 {
            return Some((st, w));
        }
        return None;
    }
    // 6. two-character operators
    if st + 1 < s.len() {
        let two = &s[st..st + 2];
        if matches!(
            two,
            b"<<" | b">>" | b"<=" | b">=" | b"==" | b"!=" | b"&&" | b"||"
        ) {
            return Some((st, st + 2));
        }
    }
    // 7. single characters `[-+*/%&|^~!?:(),<>\[\]]`
    if matches!(
        c,
        b'-' | b'+'
            | b'*'
            | b'/'
            | b'%'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b'!'
            | b'?'
            | b':'
            | b'('
            | b')'
            | b','
            | b'<'
            | b'>'
            | b'['
            | b']'
    ) {
        return Some((st, st + 1));
    }
    None
}

/// c1_guard.tokens: `as_type<T>(` for integer/bool `T` becomes `as_type_T(`, other `as_type<...>` becomes `as_type(`, then the tokens; Err on text that does not tokenize
fn tokens(text: &str) -> R<Vec<String>> {
    let b = text.as_bytes();
    // `\bas_type<(u?(?:char|short|int|long)|bool)>\s*\(` -> `as_type_\1(`, then `\bas_type<\w+>\s*\(` -> `as_type(`
    let mut norm = String::new();
    let t: &str = if contains(text, "as_type<") {
        let mut at = 0;
        let mut from = 0;
        while let Some(p) = find_b(b, b"as_type<", from) {
            from = p + 1;
            if in_word(b, p) {
                continue;
            }
            let w0 = p + 8;
            let w1 = word_end(b, w0);
            if w1 == w0 || w1 >= b.len() || b[w1] != b'>' {
                continue;
            }
            let q = skip_space(b, w1 + 1);
            if q >= b.len() || b[q] != b'(' {
                continue;
            }
            let name = &text[w0..w1];
            norm.push_str(&text[at..p]);
            if Kind::parse(name).is_some() {
                norm.push_str("as_type_");
                norm.push_str(name);
                norm.push('(');
            } else {
                norm.push_str("as_type(");
            }
            at = q + 1;
            from = q + 1;
        }
        norm.push_str(&text[at..]);
        &norm
    } else {
        text
    };
    let s = t.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        match token(s, i) {
            Some((a, e)) => {
                out.push(t[a..e].to_string());
                i = e;
            }
            None => {
                if t[i..]
                    .trim_matches(|c: char| c.is_ascii() && is_space(c as u8))
                    .is_empty()
                {
                    break;
                }
                return Err(Bad);
            }
        }
    }
    Ok(out)
}

fn binary_level(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        _ => return None,
    })
}

pub struct Interval<'d> {
    defs: &'d HashMap<String, (String, String)>,
    memo: HashMap<String, TIv>,
    depth: u32,
    nest: u32,
    toks: Vec<String>,
    pos: usize,
}

fn parse_int(raw: &str) -> R<i128> {
    // int(raw, 0)
    if let Some(h) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        return i128::from_str_radix(h, 16).map_err(|_| Bad);
    }
    if raw.len() > 1 && raw.starts_with('0') && raw.bytes().any(|c| c != b'0') {
        return Err(Bad);
    } // Python: invalid literal for base 0
    raw.parse::<i128>().map_err(|_| Bad)
}

impl<'d> Interval<'d> {
    pub fn new(defs: &'d HashMap<String, (String, String)>) -> Self {
        Interval {
            defs,
            memo: HashMap::new(),
            depth: 0,
            nest: 0,
            toks: Vec::new(),
            pos: 0,
        }
    }

    fn variable(&mut self, name: &str) -> TIv {
        if let Some(v) = self.memo.get(name) {
            return *v;
        }
        if !self.defs.contains_key(name) || self.depth > 32 {
            return TUNBOUNDED;
        }
        self.memo.insert(name.to_string(), TUNBOUNDED);
        self.depth += 1;
        let (kind, text) = self.defs[name].clone();
        let (lo, hi, _) = self.eval(&text);
        self.depth -= 1;
        let value = fit(lo, hi, Kind::parse(&kind));
        self.memo.insert(name.to_string(), value);
        value
    }

    fn eval(&mut self, text: &str) -> TIv {
        let saved_nest = self.nest;
        let r = (|| -> R<TIv> {
            self.toks = tokens(text)?;
            self.pos = 0;
            self.nest = 0;
            let v = self.ternary()?;
            if self.pos != self.toks.len() {
                return Ok(TUNBOUNDED);
            }
            Ok(v)
        })();
        self.nest = saved_nest;
        r.unwrap_or(TUNBOUNDED)
    }

    pub fn expression(&mut self, text: &str) -> Iv {
        let (lo, hi, _) = self.eval(text);
        (lo, hi)
    }

    fn peek(&self) -> Option<&str> {
        self.toks.get(self.pos).map(|s| s.as_str())
    }
    fn take(&mut self, want: Option<&str>) -> R<String> {
        let t = self.toks.get(self.pos).ok_or(Bad)?.clone();
        if let Some(w) = want
            && t != w
        {
            return Err(Bad);
        }
        self.pos += 1;
        Ok(t)
    }

    fn ternary(&mut self) -> R<TIv> {
        self.nest += 1;
        if self.nest > 150 {
            return Err(Bad);
        } // Python's RecursionError, which eval() turns into TUNBOUNDED
        let r = (|| {
            let cond = self.binary(1)?;
            if self.peek() != Some("?") {
                return Ok(cond);
            }
            self.take(Some("?"))?;
            let a = self.ternary()?;
            self.take(Some(":"))?;
            let b = self.ternary()?;
            let t = common_type(a.2, b.2);
            let (al, ah, _) = fit(a.0, a.1, t);
            let (bl, bh, _) = fit(b.0, b.1, t);
            let lo = match (al, bl) {
                (Some(x), Some(y)) => Some(x.min(y)),
                _ => None,
            };
            let hi = match (ah, bh) {
                (Some(x), Some(y)) => Some(x.max(y)),
                _ => None,
            };
            Ok((lo, hi, t))
        })();
        self.nest -= 1;
        r
    }

    fn binary(&mut self, level: u8) -> R<TIv> {
        let mut left = self.unary()?;
        while let Some(op) = self.peek() {
            let Some(l) = binary_level(op) else { break };
            if l < level {
                break;
            }
            let op = self.take(None)?;
            let right = self.binary(l + 1)?;
            left = combine(&op, left, right);
        }
        Ok(left)
    }

    fn unary(&mut self) -> R<TIv> {
        match self.peek() {
            Some("-") => {
                self.take(None)?;
                let (lo, hi, kind) = self.unary()?;
                let pt = promote(kind);
                let (Some(lo), Some(hi)) = (lo, hi) else {
                    return Ok(full_range(pt));
                };
                Ok(fit(hi.checked_neg(), lo.checked_neg(), pt))
            }
            Some("+") => {
                self.take(None)?;
                let (lo, hi, kind) = self.unary()?;
                Ok(fit(lo, hi, promote(kind)))
            }
            Some("!") => {
                self.take(None)?;
                self.unary()?;
                Ok((Some(0), Some(1), Some(Kind::Bool)))
            }
            Some("~") | Some("*") => {
                self.take(None)?;
                self.unary()?;
                Ok(TUNBOUNDED)
            }
            _ => {
                let p = self.primary()?;
                self.postfix(p)
            }
        }
    }

    fn postfix(&mut self, value: TIv) -> R<TIv> {
        let mut value = value;
        while let Some(t) = self.peek() {
            if !(t == "[" || t.starts_with('.')) {
                break;
            }
            if self.take(None)? == "[" {
                self.ternary()?;
                self.take(Some("]"))?;
            }
            value = TUNBOUNDED;
        }
        Ok(value)
    }

    fn primary(&mut self) -> R<TIv> {
        let t = self.take(None)?;
        if t == "(" {
            let v = self.ternary()?;
            self.take(Some(")"))?;
            return Ok(v);
        }
        let tb = t.as_bytes();
        // `0[xX][0-9a-fA-F]+[uU]?|\d+[uU]?` fullmatch
        let u = t.ends_with(['u', 'U']);
        let raw = if u { &t[..t.len() - 1] } else { &t[..] };
        let is_int = !raw.is_empty()
            && (raw.bytes().all(|c| c.is_ascii_digit())
                || (raw.len() > 2
                    && (raw.starts_with("0x") || raw.starts_with("0X"))
                    && raw[2..].bytes().all(|c| c.is_ascii_hexdigit())));
        if is_int {
            let v = parse_int(raw)?;
            if u {
                if v <= 0xffff_ffff {
                    return Ok((Some(v), Some(v), Some(Kind::UInt)));
                }
                if v <= 0xffff_ffff_ffff_ffff {
                    return Ok((Some(v), Some(v), Some(Kind::ULong)));
                }
                return Ok(TUNBOUNDED);
            }
            let is_hex_oct = raw.starts_with("0x")
                || raw.starts_with("0X")
                || (raw.len() > 1 && raw.starts_with('0'));
            if v <= 0x7fff_ffff {
                return Ok((Some(v), Some(v), Some(Kind::Int)));
            }
            if is_hex_oct && v <= 0xffff_ffff {
                return Ok((Some(v), Some(v), Some(Kind::UInt)));
            }
            if v <= 0x7fff_ffff_ffff_ffff {
                return Ok((Some(v), Some(v), Some(Kind::Long)));
            }
            if is_hex_oct && v <= 0xffff_ffff_ffff_ffff {
                return Ok((Some(v), Some(v), Some(Kind::ULong)));
            }
            return Ok(TUNBOUNDED);
        }
        // float `\d+\.\d*(?:[eE][-+]?\d+)?f?` fullmatch
        if tb[0].is_ascii_digit() {
            return Ok(TUNBOUNDED);
        }
        // identifier `[A-Za-z_]\w*(?:\.\w+)*` fullmatch
        if !(tb[0].is_ascii_alphabetic() || tb[0] == b'_') {
            return Err(Bad);
        }
        if self.peek() == Some("(") {
            self.take(None)?;
            let mut args: Vec<TIv> = Vec::new();
            if self.peek() != Some(")") {
                args.push(self.ternary()?);
                while self.peek() == Some(",") {
                    self.take(None)?;
                    args.push(self.ternary()?);
                }
            }
            self.take(Some(")"))?;
            return Ok(call(&t, &args));
        }
        // a temporary `_\d+`
        if tb[0] == b'_' && tb.len() > 1 && tb[1..].iter().all(|c| c.is_ascii_digit()) {
            let saved = (std::mem::take(&mut self.toks), self.pos);
            let v = self.variable(&t);
            self.toks = saved.0;
            self.pos = saved.1;
            return Ok(v);
        }
        if t == "true" {
            return Ok((Some(1), Some(1), Some(Kind::Bool)));
        }
        if t == "false" {
            return Ok((Some(0), Some(0), Some(Kind::Bool)));
        }
        Ok(TUNBOUNDED)
    }
}

fn combine(op: &str, a: TIv, b: TIv) -> TIv {
    let ((al, ah, at), (bl, bh, bt)) = (a, b);
    if matches!(op, "||" | "&&" | "==" | "!=" | "<" | ">" | "<=" | ">=") {
        return (Some(0), Some(1), Some(Kind::Bool));
    }
    if matches!(op, "<<" | ">>") {
        let t = promote(at);
        let bits = t.map_or(32, Kind::bits);
        let (Some(al), Some(ah), Some(bl), Some(bh)) = (al, ah, bl, bh) else {
            return full_range(t);
        };
        if bl != bh || bl < 0 || bl >= bits {
            return full_range(t);
        }
        if op == "<<" {
            if al < 0 {
                return full_range(t);
            }
            let scale = 1i128 << bl;
            return fit(al.checked_mul(scale), ah.checked_mul(scale), t);
        }
        if al < 0 && !matches!(t, Some(Kind::Int | Kind::Long)) {
            return full_range(t);
        }
        return fit(Some(al >> bl), Some(ah >> bl), t);
    }
    let t = common_type(at, bt);
    let (al, ah, _) = fit(al, ah, t);
    let (bl, bh, _) = fit(bl, bh, t);
    let fallback = full_range(t);
    match op {
        "+" => {
            let (Some(al), Some(ah), Some(bl), Some(bh)) = (al, ah, bl, bh) else {
                return fallback;
            };
            fit(al.checked_add(bl), ah.checked_add(bh), t)
        }
        "-" => {
            let (Some(al), Some(ah), Some(bl), Some(bh)) = (al, ah, bl, bh) else {
                return fallback;
            };
            fit(al.checked_sub(bh), ah.checked_sub(bl), t)
        }
        "*" => {
            let (Some(al), Some(ah), Some(bl), Some(bh)) = (al, ah, bl, bh) else {
                return fallback;
            };
            let mut p = [0i128; 4];
            for (k, (x, y)) in [(al, bl), (al, bh), (ah, bl), (ah, bh)]
                .into_iter()
                .enumerate()
            {
                match x.checked_mul(y) {
                    Some(v) => p[k] = v,
                    None => return fallback,
                }
            }
            fit(
                Some(*p.iter().min().unwrap()),
                Some(*p.iter().max().unwrap()),
                t,
            )
        }
        "/" => {
            let (Some(al), Some(ah), Some(bl), Some(bh)) = (al, ah, bl, bh) else {
                return fallback;
            };
            if bl != bh || bl <= 0 || al < 0 {
                return fallback;
            }
            fit(Some(al.div_euclid(bl)), Some(ah.div_euclid(bl)), t)
        }
        "%" => {
            let (Some(bl), Some(bh)) = (bl, bh) else {
                return fallback;
            };
            if bl != bh || bl <= 0 {
                return fallback;
            }
            if let Some(al) = al
                && al >= 0
            {
                let hi = ah.map_or(bl - 1, |h| h.min(bl - 1));
                return fit(Some(0), Some(hi), t);
            }
            fit(Some(-(bl - 1)), Some(bl - 1), t)
        }
        "&" => {
            let mut cap: Option<i128> = None;
            for (l, h) in [(al, ah), (bl, bh)] {
                if let (Some(l), Some(h)) = (l, h)
                    && l >= 0
                {
                    cap = Some(cap.map_or(h, |c| c.min(h)));
                }
            }
            match cap {
                Some(m) => fit(Some(0), Some(m), t),
                None => fallback,
            }
        }
        "|" | "^" => {
            let (Some(al), Some(ah), Some(bl), Some(bh)) = (al, ah, bl, bh) else {
                return fallback;
            };
            if al < 0 || bl < 0 {
                return fallback;
            }
            let m = ah.max(bh);
            let bits = 128 - (m as u128).leading_zeros();
            if bits >= 127 {
                return fallback;
            }
            fit(Some(0), Some((1i128 << bits) - 1), t)
        }
        _ => TUNBOUNDED,
    }
}

fn call(name: &str, args: &[TIv]) -> TIv {
    if let Some(t) = name.strip_prefix("as_type_")
        && args.len() == 1
    {
        return Kind::parse(t).map_or(TUNBOUNDED, |k| full_range(Some(k)));
    }
    if let Some(k) = Kind::parse(name)
        && args.len() == 1
    {
        let (lo, hi, _) = args[0];
        return fit(lo, hi, Some(k));
    }
    if matches!(name, "min" | "max") && args.len() == 2 {
        let ((al, ah, at), (bl, bh, bt)) = (args[0], args[1]);
        if at.is_some() && bt.is_some() && at != bt {
            return TUNBOUNDED;
        }
        let t = at.or(bt);
        let (al, ah, _) = fit(al, ah, t);
        let (bl, bh, _) = fit(bl, bh, t);
        if name == "min" {
            let lo = match (al, bl) {
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            };
            let hi = [ah, bh].into_iter().flatten().min();
            return (lo, hi, t);
        }
        let lo = [al, bl].into_iter().flatten().max();
        let hi = match (ah, bh) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
        return (lo, hi, t);
    }
    if name == "clamp" && args.len() == 3 {
        let ((_, _, xt), (ll, lh, lt), (hl, hh, ht)) = (args[0], args[1], args[2]);
        let mut t: Option<Kind> = None;
        for k in [xt, lt, ht].into_iter().flatten() {
            match t {
                None => t = Some(k),
                Some(prev) if prev == k => {}
                Some(_) => return TUNBOUNDED,
            }
        }
        let (ll, lh, _) = fit(ll, lh, t);
        let (hl, hh, _) = fit(hl, hh, t);
        return match (lh, hl) {
            (Some(lh_v), Some(hl_v)) if lh_v <= hl_v => (ll, hh, t),
            _ => full_range(t),
        };
    }
    TUNBOUNDED
}

pub fn known(low: Val, high: Val) -> bool {
    low.is_some() && high.is_some()
}
