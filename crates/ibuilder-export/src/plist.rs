//! A small property-list reader and writer: what the exporter needs to rewrite an app's `Info.plist`.
//!
//! Reads the XML form and the binary form (`bplist00`, what Xcode writes into an iOS app), writes the XML form with
//! the key order kept (a dictionary is a list of pairs). Nothing else: no streaming, no `NSKeyedArchiver`, no UIDs.
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Dict(Vec<(String, Value)>),
    Array(Vec<Value>),
    String(String),
    Integer(i64),
    Real(f64),
    Bool(bool),
    Data(Vec<u8>),
    /// ISO-8601 text as the XML form spells it (`2026-11-29T10:00:00Z`)
    Date(String),
}

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "plist: {}", self.0)
    }
}
impl std::error::Error for Error {}

fn err<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error(s.into()))
}

impl Value {
    pub fn parse(bytes: &[u8]) -> Result<Value, Error> {
        if bytes.starts_with(b"bplist00") {
            parse_binary(bytes)
        } else {
            parse_xml(bytes)
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// Insert or replace a key of a dictionary (a no-op on anything else).
    pub fn set(&mut self, key: &str, value: Value) {
        if let Value::Dict(d) = self {
            match d.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value,
                None => d.push((key.to_string(), value)),
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        if let Value::Dict(d) = self {
            let i = d.iter().position(|(k, _)| k == key)?;
            return Some(d.remove(i).1);
        }
        None
    }

    pub fn dict() -> Value {
        Value::Dict(Vec::new())
    }

    pub fn to_xml(&self) -> Vec<u8> {
        let mut out = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n",
        );
        write_xml(self, 0, &mut out);
        out.push_str("</plist>\n");
        out.into_bytes()
    }
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' && c != '\r' => {} // not representable in XML 1.0
            c => o.push(c),
        }
    }
    o
}

fn write_xml(v: &Value, depth: usize, out: &mut String) {
    let pad = "\t".repeat(depth);
    match v {
        Value::Dict(d) => {
            if d.is_empty() {
                out.push_str(&format!("{pad}<dict/>\n"));
                return;
            }
            out.push_str(&format!("{pad}<dict>\n"));
            for (k, val) in d {
                out.push_str(&format!("{pad}\t<key>{}</key>\n", esc(k)));
                write_xml(val, depth + 1, out);
            }
            out.push_str(&format!("{pad}</dict>\n"));
        }
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str(&format!("{pad}<array/>\n"));
                return;
            }
            out.push_str(&format!("{pad}<array>\n"));
            for val in a {
                write_xml(val, depth + 1, out);
            }
            out.push_str(&format!("{pad}</array>\n"));
        }
        Value::String(s) => out.push_str(&format!("{pad}<string>{}</string>\n", esc(s))),
        Value::Integer(i) => out.push_str(&format!("{pad}<integer>{i}</integer>\n")),
        Value::Real(r) => out.push_str(&format!("{pad}<real>{r}</real>\n")),
        Value::Bool(true) => out.push_str(&format!("{pad}<true/>\n")),
        Value::Bool(false) => out.push_str(&format!("{pad}<false/>\n")),
        Value::Data(d) => out.push_str(&format!("{pad}<data>{}</data>\n", base64_encode(d))),
        Value::Date(s) => out.push_str(&format!("{pad}<date>{}</date>\n", esc(s))),
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(d: &[u8]) -> String {
    let mut o = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        o.push(B64[(n >> 18) as usize & 63] as char);
        o.push(B64[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        o.push(if c.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    o
}

pub fn base64_decode(s: &str) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return err("bad base64 in <data>"),
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

// ---- XML reader --------------------------------------------------------------------------------------------------

struct Xml<'a> {
    s: &'a str,
    i: usize,
}

#[derive(Debug, PartialEq)]
enum Tok {
    Open(String),
    SelfClose(String),
    Close(String),
    Text(String),
    Eof,
}

impl<'a> Xml<'a> {
    fn next(&mut self) -> Result<Tok, Error> {
        loop {
            let rest = &self.s[self.i..];
            if rest.is_empty() {
                return Ok(Tok::Eof);
            }
            if let Some(r) = rest.strip_prefix("<?") {
                let e = r
                    .find("?>")
                    .ok_or_else(|| Error("unterminated <?".into()))?;
                self.i += 2 + e + 2;
                continue;
            }
            if let Some(r) = rest.strip_prefix("<!--") {
                let e = r
                    .find("-->")
                    .ok_or_else(|| Error("unterminated comment".into()))?;
                self.i += 4 + e + 3;
                continue;
            }
            if rest.starts_with("<!") {
                // DOCTYPE, possibly with an internal subset in [...]
                let mut depth = 0;
                let mut j = 0;
                for (k, c) in rest.char_indices() {
                    match c {
                        '[' => depth += 1,
                        ']' => depth -= 1,
                        '>' if depth <= 0 => {
                            j = k + 1;
                            break;
                        }
                        _ => {}
                    }
                }
                if j == 0 {
                    return err("unterminated <!");
                }
                self.i += j;
                continue;
            }
            if rest.starts_with('<') {
                let e = rest
                    .find('>')
                    .ok_or_else(|| Error("unterminated tag".into()))?;
                let inner = &rest[1..e];
                self.i += e + 1;
                if let Some(n) = inner.strip_prefix('/') {
                    return Ok(Tok::Close(n.trim().to_string()));
                }
                let (body, selfc) = match inner.strip_suffix('/') {
                    Some(b) => (b, true),
                    None => (inner, false),
                };
                let name = body.split_whitespace().next().unwrap_or("").to_string();
                return Ok(if selfc {
                    Tok::SelfClose(name)
                } else {
                    Tok::Open(name)
                });
            }
            let e = rest.find('<').unwrap_or(rest.len());
            let text = &rest[..e];
            self.i += e;
            if text.trim().is_empty() {
                continue;
            }
            return Ok(Tok::Text(unescape(text)?));
        }
    }

    /// The text of a leaf element up to its closing tag (empty when none).
    /// Reads raw text directly so whitespace-only values (e.g. `<string> </string>`) are preserved,
    /// while skipping XML comments inside the leaf without discarding surrounding text/whitespace.
    fn leaf(&mut self, name: &str) -> Result<String, Error> {
        let mut text = String::new();
        loop {
            let rest = &self.s[self.i..];
            if rest.is_empty() {
                return err(format!("unexpected end of XML inside <{name}>"));
            }
            if let Some(after) = rest.strip_prefix("<!--") {
                let end = after
                    .find("-->")
                    .ok_or_else(|| Error("unterminated XML comment".into()))?;
                self.i += 4 + end + 3;
                continue;
            }
            if rest.starts_with('<') {
                match self.next()? {
                    Tok::Close(n) if n == name => return Ok(text),
                    t => return err(format!("unexpected {t:?} inside <{name}>")),
                }
            } else {
                let e = rest.find('<').unwrap_or(rest.len());
                text.push_str(&unescape(&rest[..e])?);
                self.i += e;
            }
        }
    }

    fn value(&mut self, first: Tok) -> Result<Value, Error> {
        self.value_at(first, 0)
    }

    fn value_at(&mut self, first: Tok, depth: usize) -> Result<Value, Error> {
        if depth > 64 {
            return err("plist XML nesting exceeds 64 levels");
        }
        match first {
            Tok::SelfClose(n) => match n.as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                "dict" => Ok(Value::Dict(vec![])),
                "array" => Ok(Value::Array(vec![])),
                "string" => Ok(Value::String(String::new())),
                "data" => Ok(Value::Data(vec![])),
                _ => err(format!("unexpected <{n}/>")),
            },
            Tok::Open(n) => match n.as_str() {
                "string" => Ok(Value::String(self.leaf("string")?)),
                "integer" => {
                    let t = self.leaf("integer")?;
                    t.trim()
                        .parse::<i64>()
                        .map(Value::Integer)
                        .or_else(|_| err(format!("bad integer {t:?}")))
                }
                "real" => {
                    let t = self.leaf("real")?;
                    t.trim()
                        .parse::<f64>()
                        .map(Value::Real)
                        .or_else(|_| err(format!("bad real {t:?}")))
                }
                "date" => Ok(Value::Date(self.leaf("date")?.trim().to_string())),
                "data" => Ok(Value::Data(base64_decode(&self.leaf("data")?)?)),
                "true" | "false" => {
                    self.leaf(&n)?;
                    Ok(Value::Bool(n == "true"))
                }
                "array" => {
                    let mut items = vec![];
                    loop {
                        match self.next()? {
                            Tok::Close(c) if c == "array" => return Ok(Value::Array(items)),
                            t => items.push(self.value_at(t, depth + 1)?),
                        }
                    }
                }
                "dict" => {
                    let mut items = vec![];
                    loop {
                        match self.next()? {
                            Tok::Close(c) if c == "dict" => return Ok(Value::Dict(items)),
                            Tok::Open(k) if k == "key" => {
                                let key = self.leaf("key")?;
                                let t = self.next()?;
                                items.push((key, self.value_at(t, depth + 1)?));
                            }
                            t => return err(format!("expected <key> in a <dict>, found {t:?}")),
                        }
                    }
                }
                _ => err(format!("unexpected <{n}>")),
            },
            t => err(format!("expected a value, found {t:?}")),
        }
    }
}

fn unescape(s: &str) -> Result<String, Error> {
    if !s.contains('&') {
        return Ok(s.to_string());
    }
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        o.push_str(&rest[..p]);
        let e = rest[p..]
            .find(';')
            .ok_or_else(|| Error("unterminated entity".into()))?;
        let ent = &rest[p + 1..p + e];
        match ent {
            "amp" => o.push('&'),
            "lt" => o.push('<'),
            "gt" => o.push('>'),
            "quot" => o.push('"'),
            "apos" => o.push('\''),
            n if n.starts_with("#x") => o.push(
                u32::from_str_radix(&n[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| Error(format!("bad entity &{n};")))?,
            ),
            n if n.starts_with('#') => o.push(
                n[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| Error(format!("bad entity &{n};")))?,
            ),
            n => return err(format!("unknown entity &{n};")),
        }
        rest = &rest[p + e + 1..];
    }
    o.push_str(rest);
    Ok(o)
}

fn parse_xml(bytes: &[u8]) -> Result<Value, Error> {
    let s = std::str::from_utf8(bytes).map_err(|e| Error(format!("not UTF-8: {e}")))?;
    let mut x = Xml { s, i: 0 };
    match x.next()? {
        Tok::Open(n) if n == "plist" => {}
        t => return err(format!("expected <plist>, found {t:?}")),
    }
    let t = x.next()?;
    let v = x.value(t)?;
    match x.next()? {
        Tok::Close(n) if n == "plist" => Ok(v),
        t => err(format!("expected </plist>, found {t:?}")),
    }
}

// ---- binary reader -----------------------------------------------------------------------------------------------

fn be_uint(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, &x| a << 8 | x as u64)
}

fn parse_binary(d: &[u8]) -> Result<Value, Error> {
    if d.len() < 8 + 32 {
        return err("binary plist too short");
    }
    let t = &d[d.len() - 32..];
    let off_size = t[6] as usize;
    let ref_size = t[7] as usize;
    let n = be_uint(&t[8..16]) as usize;
    let top = be_uint(&t[16..24]) as usize;
    let table = be_uint(&t[24..32]) as usize;
    if !(1..=8).contains(&off_size) || !(1..=8).contains(&ref_size) || n == 0 || top >= n {
        return err("bad binary plist trailer");
    }
    if table
        .checked_add(
            n.checked_mul(off_size)
                .ok_or_else(|| Error("overflow".into()))?,
        )
        .is_none_or(|e| e > d.len() - 32)
    {
        return err("offset table outside the file");
    }
    let r = Bin {
        d,
        off_size,
        ref_size,
        n,
        table,
    };
    let mut budget: usize = 100_000;
    let mut byte_budget: usize = 64 * 1024 * 1024;
    r.object(top, 0, &mut budget, &mut byte_budget)
}

struct Bin<'a> {
    d: &'a [u8],
    off_size: usize,
    ref_size: usize,
    n: usize,
    table: usize,
}

impl Bin<'_> {
    fn offset(&self, idx: usize) -> Result<usize, Error> {
        if idx >= self.n {
            return err("object reference out of range");
        }
        let at = self.table + idx * self.off_size;
        Ok(be_uint(&self.d[at..at + self.off_size]) as usize)
    }

    fn slice(&self, at: usize, len: usize) -> Result<&[u8], Error> {
        at.checked_add(len)
            .and_then(|e| self.d.get(at..e))
            .ok_or_else(|| Error("object runs past the end".into()))
    }

    /// (marker nibble, length, data start)
    fn head(&self, at: usize) -> Result<(u8, usize, usize), Error> {
        let m = *self
            .d
            .get(at)
            .ok_or_else(|| Error("object offset outside the file".into()))?;
        let (hi, lo) = (m >> 4, (m & 0xF) as usize);
        if hi == 0 || hi == 1 || hi == 2 || hi == 3 || lo != 0xF {
            return Ok((hi, lo, at + 1));
        }
        // the length follows as an integer object
        let im = *self
            .d
            .get(at + 1)
            .ok_or_else(|| Error("truncated length".into()))?;
        if im >> 4 != 1 {
            return err("bad length marker");
        }
        let sz = 1usize << (im & 0xF);
        if sz > 8 {
            return err("length integer wider than 64 bits");
        }
        let v = be_uint(self.slice(at + 2, sz)?) as usize;
        Ok((hi, v, at + 2 + sz))
    }

    fn charge_bytes(byte_budget: &mut usize, n: usize) -> Result<(), Error> {
        if *byte_budget < n {
            return err("binary plist exceeds maximum decoded byte budget");
        }
        *byte_budget -= n;
        Ok(())
    }

    fn object(
        &self,
        idx: usize,
        depth: usize,
        budget: &mut usize,
        byte_budget: &mut usize,
    ) -> Result<Value, Error> {
        if depth > 64 {
            return err("binary plist nested too deep");
        }
        if *budget == 0 {
            return err("binary plist exceeds maximum object budget");
        }
        *budget -= 1;
        let at = self.offset(idx)?;
        let (hi, lo, start) = self.head(at)?;
        Ok(match hi {
            0 => match lo {
                8 => Value::Bool(false),
                9 => Value::Bool(true),
                _ => return err("unsupported simple object"),
            },
            1 => {
                let sz = 1usize << lo;
                if sz > 8 {
                    return err("integer wider than 64 bits");
                }
                let raw = be_uint(self.slice(start, sz)?);
                Value::Integer(raw as i64)
            }
            2 => {
                let sz = 1usize << lo;
                let b = self.slice(start, sz)?;
                Value::Real(match sz {
                    4 => f32::from_bits(be_uint(b) as u32) as f64,
                    8 => f64::from_bits(be_uint(b)),
                    _ => return err("bad real size"),
                })
            }
            3 => {
                let secs = f64::from_bits(be_uint(self.slice(start, 8)?));
                Value::Date(iso_from_apple_epoch(secs)?)
            }
            4 => {
                Self::charge_bytes(byte_budget, lo)?;
                Value::Data(self.slice(start, lo)?.to_vec())
            }
            5 => {
                Self::charge_bytes(byte_budget, lo)?;
                Value::String(String::from_utf8_lossy(self.slice(start, lo)?).into_owned())
            }
            6 => {
                let nbytes = lo.checked_mul(2).ok_or_else(|| Error("overflow".into()))?;
                Self::charge_bytes(byte_budget, nbytes)?;
                let b = self.slice(start, nbytes)?;
                let u: Vec<u16> = b
                    .chunks(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                Value::String(String::from_utf16_lossy(&u))
            }
            0xA => {
                let refs = self.slice(
                    start,
                    lo.checked_mul(self.ref_size)
                        .ok_or_else(|| Error("overflow".into()))?,
                )?;
                let mut items = Vec::with_capacity(lo);
                for c in refs.chunks(self.ref_size) {
                    items.push(self.object(be_uint(c) as usize, depth + 1, budget, byte_budget)?);
                }
                Value::Array(items)
            }
            0xD => {
                let refs = self.slice(
                    start,
                    lo.checked_mul(2 * self.ref_size)
                        .ok_or_else(|| Error("overflow".into()))?,
                )?;
                let (ks, vs) = refs.split_at(lo * self.ref_size);
                let mut items = Vec::with_capacity(lo);
                for (k, v) in ks.chunks(self.ref_size).zip(vs.chunks(self.ref_size)) {
                    let key =
                        match self.object(be_uint(k) as usize, depth + 1, budget, byte_budget)? {
                            Value::String(s) => s,
                            _ => return err("dictionary key is not a string"),
                        };
                    items.push((
                        key,
                        self.object(be_uint(v) as usize, depth + 1, budget, byte_budget)?,
                    ));
                }
                Value::Dict(items)
            }
            _ => return err(format!("unsupported object marker {hi:#x}")),
        })
    }
}

/// Seconds since 2001-01-01T00:00:00Z as the ISO-8601 text a plist date has.
fn iso_from_apple_epoch(secs: f64) -> Result<String, Error> {
    if !secs.is_finite() {
        return err("non-finite plist date");
    }
    if secs <= (i64::MIN as f64) || secs >= ((i64::MAX - 978_307_200) as f64) {
        return err("plist date out of range");
    }
    let secs_i = secs as i64;
    let t = secs_i
        .checked_add(978_307_200)
        .ok_or_else(|| Error("plist date out of range".into()))?; // to the Unix epoch
    let (days, rem) = (t.div_euclid(86400), t.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    Ok(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    ))
}

/// Howard Hinnant's days -> civil date.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_roundtrip_and_edit() {
        let src = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.x &amp; y</string>
<key>UIFileSharingEnabled</key><true/>
<key>N</key><integer>-4</integer><key>R</key><real>1.5</real>
<key>A</key><array><string>a</string><integer>2</integer></array>
<key>D</key><data>AQID</data><key>E</key><dict/>
</dict></plist>"#;
        let mut v = Value::parse(src).unwrap();
        assert_eq!(
            v.get("CFBundleIdentifier").unwrap().as_str(),
            Some("dev.x & y")
        );
        assert_eq!(v.get("D"), Some(&Value::Data(vec![1, 2, 3])));
        v.set("CFBundleIdentifier", Value::String("new".into()));
        v.remove("N");
        let again = Value::parse(&v.to_xml()).unwrap();
        assert_eq!(again, v);
        assert!(again.get("N").is_none());
    }

    #[test]
    fn binary_plist_from_plutil() {
        // `plutil -convert binary1` of {a: "é", b: [1, true], c: {d: 2.5}} (written by hand to the spec)
        let mut d = b"bplist00".to_vec();
        let objs: Vec<Vec<u8>> = vec![
            vec![0xD3, 1, 2, 3, 4, 5, 6], // 0 dict (3 keys, 3 values): refs 1..3 keys, 4..6 values
            vec![0x51, b'a'],             // 1
            vec![0x51, b'b'],             // 2
            vec![0x51, b'c'],             // 3
            vec![0x61, 0x00, 0xE9],       // 4 utf16 "é"
            vec![0xA2, 7, 8],             // 5 array
            vec![0xD1, 9, 10],            // 6 dict {d: 2.5}
            vec![0x10, 1],                // 7 int 1
            vec![0x09],                   // 8 true
            vec![0x51, b'd'],             // 9
            [vec![0x23], 2.5f64.to_bits().to_be_bytes().to_vec()].concat(), // 10 real 2.5
        ];
        let mut offs = vec![];
        for o in &objs {
            offs.push(d.len());
            d.extend_from_slice(o);
        }
        let table = d.len();
        for o in &offs {
            d.push(*o as u8);
        }
        let mut t = [0u8; 32];
        t[6] = 1;
        t[7] = 1;
        t[8..16].copy_from_slice(&(objs.len() as u64).to_be_bytes());
        t[16..24].copy_from_slice(&0u64.to_be_bytes());
        t[24..32].copy_from_slice(&(table as u64).to_be_bytes());
        d.extend_from_slice(&t);
        let v = Value::parse(&d).unwrap();
        assert_eq!(v.get("a"), Some(&Value::String("é".into())));
        assert_eq!(
            v.get("b"),
            Some(&Value::Array(vec![Value::Integer(1), Value::Bool(true)]))
        );
        assert_eq!(v.get("c").unwrap().get("d"), Some(&Value::Real(2.5)));
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(Value::parse(b"<plist><dict><key>a</key></plist>").is_err());
        assert!(Value::parse(b"bplist00\x00").is_err());
        assert!(Value::parse(b"").is_err());
    }

    #[test]
    fn xml_preserves_whitespace_only_string_and_key() {
        let xml = b"<plist version=\"1.0\"><dict><key> </key><string>   </string><key>nl</key><string>\n</string><key>c</key><string>foo<!-- mid -->bar</string><key>cw</key><string><!-- c -->  </string></dict></plist>";
        let v = Value::parse(xml).unwrap();
        assert_eq!(v.get(" "), Some(&Value::String("   ".into())));
        assert_eq!(v.get("nl"), Some(&Value::String("\n".into())));
        assert_eq!(v.get("c"), Some(&Value::String("foobar".into())));
        assert_eq!(v.get("cw"), Some(&Value::String("  ".into())));
    }

    fn build_bplist(objs: &[Vec<u8>]) -> Vec<u8> {
        let mut d = b"bplist00".to_vec();
        let mut offs = Vec::with_capacity(objs.len());
        for o in objs {
            offs.push(d.len());
            d.extend_from_slice(o);
        }
        let table = d.len();
        for &o in &offs {
            d.extend_from_slice(&(o as u16).to_be_bytes());
        }
        let mut t = [0u8; 32];
        t[6] = 2;
        t[7] = 1;
        t[8..16].copy_from_slice(&(objs.len() as u64).to_be_bytes());
        t[16..24].copy_from_slice(&0u64.to_be_bytes());
        t[24..32].copy_from_slice(&(table as u64).to_be_bytes());
        d.extend_from_slice(&t);
        d
    }

    #[test]
    fn bplist_dag_bomb_is_stopped_by_object_budget() {
        let mut objs = Vec::new();
        for i in 0u8..25 {
            objs.push(vec![0xA2, i + 1, i + 1]);
        }
        objs.push(vec![0x09]); // leaf true
        let d = build_bplist(&objs);
        assert!(Value::parse(&d).is_err());
    }

    #[test]
    fn bplist_non_finite_date_and_wide_length_are_rejected() {
        let inf = [vec![0x33], f64::INFINITY.to_bits().to_be_bytes().to_vec()].concat();
        assert!(Value::parse(&build_bplist(&[inf])).is_err());

        let nan = [vec![0x33], f64::NAN.to_bits().to_be_bytes().to_vec()].concat();
        assert!(Value::parse(&build_bplist(&[nan])).is_err());

        let neg_huge = [vec![0x33], (-1e20f64).to_bits().to_be_bytes().to_vec()].concat();
        assert!(Value::parse(&build_bplist(&[neg_huge])).is_err());

        // Data marker 0x4F with 16-byte extended length integer (0x14)
        let mut wide = vec![0x4F, 0x14, 1];
        wide.extend_from_slice(&[0u8; 15]);
        assert!(Value::parse(&build_bplist(&[wide])).is_err());
    }
}
