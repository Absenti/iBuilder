//! Shared `control.nacp` title table reader (Switch Format0 uncompressed and Switch 21.0.0+
//! Format1 raw-deflate compressed).
//!
//! Layout (`nn::ns::ApplicationControlProperty`, 0x4000 bytes total):
//! * `0x0000..0x3000`: Title area.
//!   * Format0 (`TitlesDataFormat` at `0x3215` is `0` or unset): up to 16 `ApplicationTitle`
//!     entries of `0x300` bytes (`0x200` UTF-8 NUL-padded name + `0x100` publisher).
//!   * Format1 (`TitlesDataFormat` at `0x3215` is `1`, or a valid Format1 deflate stream
//!     inflating to exactly `0x6000` bytes): `u16` LE `data_size` at `0x0..0x2`, followed by
//!     `data_size` bytes (at most `0x2FFE`) of raw deflate inflating to 32 x `0x300` = `0x6000`
//!     bytes (adding slots 16 Polish and 17 Thai).
//!
//! Single implementation shared by `ibuilder-profile`, `ibuilder-pipeline` and `hc-vfs` so no
//! caller misreads Format1 compressed bytes as UTF-8.

use std::path::Path;

pub const TITLE_ENTRY_SIZE: usize = 0x300;
pub const TITLE_NAME_SIZE: usize = 0x200;
pub const FORMAT0_TITLE_LEN: usize = 16 * TITLE_ENTRY_SIZE; // 0x3000
pub const FORMAT1_TITLE_LEN: usize = 32 * TITLE_ENTRY_SIZE; // 0x6000
pub const FORMAT1_MAX_COMPRESSED: usize = FORMAT0_TITLE_LEN - 2; // 0x2FFE
pub const TITLES_DATA_FORMAT_OFFSET: usize = 0x3215;
pub const FORMAT_COMPRESSED: u8 = 1;

/// Horizon's `nn::ns::ApplicationTitle` entry order (matches `SupportedLanguageFlag` bits 0..17
/// and `ibuilder-ffi/src/launcher.rs`).
pub const LANGUAGES: [&str; 18] = [
    "en-US",   // 0  AmericanEnglish
    "en-GB",   // 1  BritishEnglish
    "ja",      // 2  Japanese
    "fr",      // 3  French
    "de",      // 4  German
    "es-419",  // 5  LatinAmericanSpanish
    "es",      // 6  Spanish
    "it",      // 7  Italian
    "nl",      // 8  Dutch
    "fr-CA",   // 9  CanadianFrench
    "pt",      // 10 Portuguese
    "ru",      // 11 Russian
    "ko",      // 12 Korean
    "zh-Hant", // 13 TraditionalChinese
    "zh-Hans", // 14 SimplifiedChinese
    "pt-BR",   // 15 BrazilianPortuguese
    "pl",      // 16 Polish (21.0.0+, Format1)
    "th",      // 17 Thai (21.0.0+, Format1)
];

/// Inflate a raw deflate stream; `Some` only when the stream ends (final block completed) within
/// `max_out` bytes of output. Mirrors `zlib.decompressobj(-15).decompress(data, max_out)` followed
/// by an `eof` check.
pub fn inflate_raw(input: &[u8], max_out: usize) -> Option<Vec<u8>> {
    struct Bits<'a> {
        d: &'a [u8],
        pos: usize,
        bit: u32,
        cnt: u32,
    }
    impl Bits<'_> {
        fn need(&mut self, n: u32) -> Option<u32> {
            while self.cnt < n {
                let b = *self.d.get(self.pos)? as u32;
                self.pos = self.pos.checked_add(1)?;
                self.bit |= b << self.cnt;
                self.cnt += 8;
            }
            let v = self.bit & ((1u32 << n) - 1);
            self.bit >>= n;
            self.cnt -= n;
            Some(v)
        }
    }
    struct Huff {
        count: [u16; 16],
        symbol: Vec<u16>,
    }
    fn build(lengths: &[u8]) -> Option<Huff> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        let mut left: i32 = 1;
        for &n in &count[1..16] {
            left <<= 1;
            left -= n as i32;
            if left < 0 {
                return None; // over-subscribed
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Some(Huff { count, symbol })
    }
    fn decode(b: &mut Bits, h: &Huff) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.need(1)? as i32;
            let count = h.count[len] as i32;
            if code - count < first {
                return h.symbol.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
    const LBASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEXT: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DBASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DEXT: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    fn codes(b: &mut Bits, out: &mut Vec<u8>, max: usize, lit: &Huff, dist: &Huff) -> Option<()> {
        loop {
            let sym = decode(b, lit)?;
            if sym < 256 {
                if out.len() >= max {
                    return None;
                }
                out.push(sym as u8);
            } else if sym == 256 {
                return Some(());
            } else {
                let s = (sym - 257) as usize;
                if s >= 29 {
                    return None;
                }
                let len = LBASE[s] as usize + b.need(LEXT[s] as u32)? as usize;
                let ds = decode(b, dist)? as usize;
                if ds >= 30 {
                    return None;
                }
                let d = DBASE[ds] as usize + b.need(DEXT[ds] as u32)? as usize;
                if d == 0 || d > out.len() || out.len().checked_add(len).is_none_or(|n| n > max) {
                    return None;
                }
                for _ in 0..len {
                    let c = out[out.len() - d];
                    out.push(c);
                }
            }
        }
    }

    let mut b = Bits {
        d: input,
        pos: 0,
        bit: 0,
        cnt: 0,
    };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = b.need(1)?;
        match b.need(2)? {
            0 => {
                b.bit = 0;
                b.cnt = 0;
                let p2 = b.pos.checked_add(2)?;
                let p4 = b.pos.checked_add(4)?;
                let len = u16::from_le_bytes(input.get(b.pos..p2)?.try_into().ok()?) as usize;
                let nlen = u16::from_le_bytes(input.get(p2..p4)?.try_into().ok()?) as usize;
                if len != (!nlen & 0xffff) {
                    return None;
                }
                b.pos = p4;
                if out.len().checked_add(len).is_none_or(|n| n > max_out) {
                    return None;
                }
                let end = b.pos.checked_add(len)?;
                out.extend_from_slice(input.get(b.pos..end)?);
                b.pos = end;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                let lit = build(&l)?;
                let dist = build(&[5u8; 30])?;
                codes(&mut b, &mut out, max_out, &lit, &dist)?;
            }
            2 => {
                let nlen = b.need(5)? as usize + 257;
                let ndist = b.need(5)? as usize + 1;
                let ncode = b.need(4)? as usize + 4;
                if nlen > 286 || ndist > 30 {
                    return None;
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut lengths = [0u8; 320];
                for &o in ORDER.iter().take(ncode) {
                    lengths[o] = b.need(3)? as u8;
                }
                let lencode = build(&lengths[..19])?;
                let mut idx = 0;
                let mut ll = [0u8; 320];
                while idx < nlen + ndist {
                    let sym = decode(&mut b, &lencode)?;
                    if sym < 16 {
                        ll[idx] = sym as u8;
                        idx += 1;
                    } else {
                        let (val, rep) = match sym {
                            16 => {
                                if idx == 0 {
                                    return None;
                                }
                                (ll[idx - 1], 3 + b.need(2)? as usize)
                            }
                            17 => (0, 3 + b.need(3)? as usize),
                            _ => (0, 11 + b.need(7)? as usize),
                        };
                        if idx + rep > nlen + ndist {
                            return None;
                        }
                        ll[idx..idx + rep].fill(val);
                        idx += rep;
                    }
                }
                if ll[256] == 0 {
                    return None;
                }
                let lit = build(&ll[..nlen])?;
                let dist = build(&ll[nlen..nlen + ndist])?;
                codes(&mut b, &mut out, max_out, &lit, &dist)?;
            }
            _ => return None,
        }
        if last == 1 {
            return Some(out);
        }
    }
}

/// Matches Python's whitespace check (`ibuilder-profile`'s `pyutil::is_py_space`).
fn is_py_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{1f}'
            | ' '
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// Python's `str.isprintable()`, approximated (matches `ibuilder-profile`'s `pyutil::py_isprintable`).
pub fn is_printable(s: &str) -> bool {
    s.chars().all(|c| {
        if c == ' ' {
            return true;
        }
        let u = c as u32;
        !(c.is_control()
            || c.is_whitespace()
            || is_py_space(c)
            || matches!(
                u,
                0xAD | 0x600..=0x605
                    | 0x61C
                    | 0x6DD
                    | 0x70F
                    | 0x180E
                    | 0x200B..=0x200F
                    | 0x202A..=0x202E
                    | 0x2060..=0x2064
                    | 0x2066..=0x206F
                    | 0xFEFF
                    | 0xFFF9..=0xFFFB
            )
            || matches!(u, 0xD800..=0xDFFF | 0xE000..=0xF8FF | 0xFDD0..=0xFDEF | 0xF0000..=0x10FFFF)
            || (u & 0xFFFE) == 0xFFFE)
    })
}

/// Decode the NACP title area into contiguous `TITLE_ENTRY_SIZE`-byte language entries.
///
/// When `TitlesDataFormat` (`0x3215`) is `1`, decompression MUST succeed and produce exactly
/// `FORMAT1_TITLE_LEN` (`0x6000`) bytes; a damaged or truncated Format1 payload returns `None`
/// instead of leaking compressed bytes as raw text. When the flag is `0` or absent, a valid
/// Format1 stream inflating to `0x6000` bytes is still accepted (for older dumps or fixtures that
/// omit the flag), otherwise the uncompressed prefix up to `FORMAT0_TITLE_LEN` (`0x3000`) is used.
pub fn decode_title_table(nacp: &[u8]) -> Option<Vec<u8>> {
    if nacp.is_empty() {
        return None;
    }
    let flagged_compressed = nacp.get(TITLES_DATA_FORMAT_OFFSET) == Some(&FORMAT_COMPRESSED);
    if nacp.len() >= 2 {
        let size = u16::from_le_bytes([nacp[0], nacp[1]]) as usize;
        if (1..=FORMAT1_MAX_COMPRESSED).contains(&size)
            && let Some(end) = 2usize.checked_add(size)
            && end <= nacp.len()
            && let Some(z) = inflate_raw(&nacp[2..end], FORMAT1_TITLE_LEN + 1)
            && z.len() == FORMAT1_TITLE_LEN
        {
            return Some(z);
        }
    }
    if flagged_compressed {
        return None;
    }
    let len = nacp.len().min(FORMAT0_TITLE_LEN);
    if len < TITLE_ENTRY_SIZE {
        return None;
    }
    Some(nacp[..len].to_vec())
}

/// `titles(path)` on raw bytes: one item per entry in its NACP order: `Some("")` for an empty
/// entry, `None` for one that is not printable UTF-8, `Some(title)` otherwise.
pub fn titles_from_bytes(nacp: &[u8]) -> Vec<Option<String>> {
    let Some(t) = decode_title_table(nacp) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..t.len() / TITLE_ENTRY_SIZE {
        let n = &t[i * TITLE_ENTRY_SIZE..i * TITLE_ENTRY_SIZE + TITLE_NAME_SIZE];
        let n = n.split(|&c| c == 0).next().unwrap_or(&[]);
        if n.is_empty() {
            out.push(Some(String::new()));
            continue;
        }
        out.push(match std::str::from_utf8(n) {
            Ok(s) if is_printable(s) => Some(s.to_string()),
            _ => None,
        });
    }
    out
}

/// `titles(path)` from disk; a missing file returns an empty list.
pub fn titles_from_path(path: &Path) -> std::io::Result<Vec<Option<String>>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    Ok(titles_from_bytes(&std::fs::read(path)?))
}

fn is_bad_display_char(c: char) -> bool {
    let u = c as u32;
    c == '\u{FFFD}'
        || matches!(u, 0xD800..=0xDFFF | 0xE000..=0xF8FF | 0xFDD0..=0xFDEF | 0xF0000..=0x10FFFF)
        || (u & 0xFFFE) == 0xFFFE
}

/// Parse one `TITLE_NAME_SIZE`-byte entry for display: requires strict UTF-8 without replacement
/// characters, surrogates, private-use code points, or noncharacters; strips control characters
/// and trims outer whitespace while keeping internal spacing (including CJK ideographic spaces).
fn clean_display_entry(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    if end == 0 {
        return None;
    }
    let s = std::str::from_utf8(&raw[..end]).ok()?;
    if s.chars().any(is_bad_display_char) {
        return None;
    }
    let cleaned: String = s.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Best display title from `control.nacp` bytes: American English (entry 0) first, else the first
/// valid entry (skipping empty, malformed UTF-8, or replacement-character entries).
pub fn display_title_from_bytes(nacp: &[u8]) -> Option<String> {
    let t = decode_title_table(nacp)?;
    (0..t.len() / TITLE_ENTRY_SIZE).find_map(|i| {
        let start = i * TITLE_ENTRY_SIZE;
        clean_display_entry(&t[start..start + TITLE_NAME_SIZE])
    })
}

/// Best display title from a `control.nacp` file on disk.
pub fn display_title_from_path(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    display_title_from_bytes(&bytes)
}

/// Latin American Spanish BCP-47 region subtags mapped to NACP slot 5 (`es-419`) before slot 6 (`es`).
const ES_LATAM_REGIONS: &[&str] = &[
    "419", "ar", "bo", "cl", "co", "cr", "cu", "do", "ec", "gt", "hn", "mx", "ni", "pa", "pe",
    "pr", "py", "sv", "us", "uy", "ve",
];

fn push_unique(out: &mut Vec<usize>, idx: usize) {
    if !out.contains(&idx) {
        out.push(idx);
    }
}

/// Ordered, deduplicated NACP title slot indices matching a list of BCP-47 preferred languages.
///
/// Always finishes with American English (`0`) and British English (`1`) so missing translations
/// fall back predictably to English before any remaining slot.
pub fn language_priority(preferred: &[&str]) -> Vec<usize> {
    let mut out = Vec::with_capacity(LANGUAGES.len());
    for raw in preferred {
        let norm = raw.trim().replace('_', "-").to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        let parts: Vec<&str> = norm.split('-').filter(|p| !p.is_empty()).collect();
        let Some(&base) = parts.first() else {
            continue;
        };
        let second = parts.get(1).copied();
        match base {
            "zh" => {
                let want_hant = matches!(second, Some("hant" | "tw" | "hk" | "mo"));
                if want_hant {
                    push_unique(&mut out, 13); // TraditionalChinese
                    push_unique(&mut out, 14); // SimplifiedChinese
                } else {
                    push_unique(&mut out, 14); // SimplifiedChinese
                    push_unique(&mut out, 13); // TraditionalChinese
                }
            }
            "en" => {
                if matches!(second, Some("gb" | "au" | "nz" | "ie")) {
                    push_unique(&mut out, 1); // BritishEnglish
                    push_unique(&mut out, 0); // AmericanEnglish
                } else {
                    push_unique(&mut out, 0); // AmericanEnglish
                    push_unique(&mut out, 1); // BritishEnglish
                }
            }
            "es" => {
                if second.is_some_and(|r| ES_LATAM_REGIONS.contains(&r)) {
                    push_unique(&mut out, 5); // LatinAmericanSpanish
                    push_unique(&mut out, 6); // Spanish
                } else {
                    push_unique(&mut out, 6); // Spanish
                    push_unique(&mut out, 5); // LatinAmericanSpanish
                }
            }
            "fr" => {
                if second == Some("ca") {
                    push_unique(&mut out, 9); // CanadianFrench
                    push_unique(&mut out, 3); // French
                } else {
                    push_unique(&mut out, 3); // French
                    push_unique(&mut out, 9); // CanadianFrench
                }
            }
            "pt" => {
                if second == Some("br") {
                    push_unique(&mut out, 15); // BrazilianPortuguese
                    push_unique(&mut out, 10); // Portuguese
                } else {
                    push_unique(&mut out, 10); // Portuguese
                    push_unique(&mut out, 15); // BrazilianPortuguese
                }
            }
            _ => {
                if let Some(i) = LANGUAGES
                    .iter()
                    .position(|c| c.eq_ignore_ascii_case(&norm))
                    .or_else(|| LANGUAGES.iter().position(|c| c.eq_ignore_ascii_case(base)))
                {
                    push_unique(&mut out, i);
                }
            }
        }
    }
    push_unique(&mut out, 0); // AmericanEnglish fallback
    push_unique(&mut out, 1); // BritishEnglish fallback
    out
}

/// Best display title from `control.nacp` bytes for the caller's preferred BCP-47 languages.
///
/// Tries [`language_priority`] first, then scans remaining decoded slots in order so a game with
/// only a non-English title still displays a clean name instead of failing.
pub fn display_title_for_languages(nacp: &[u8], preferred: &[&str]) -> Option<String> {
    let t = decode_title_table(nacp)?;
    let count = t.len() / TITLE_ENTRY_SIZE;
    let try_slot = |i: usize| -> Option<String> {
        if i >= count {
            return None;
        }
        let start = i * TITLE_ENTRY_SIZE;
        clean_display_entry(&t[start..start + TITLE_NAME_SIZE])
    };
    let mut seen = vec![false; count];
    for idx in language_priority(preferred) {
        if idx < count {
            seen[idx] = true;
            if let Some(title) = try_slot(idx) {
                return Some(title);
            }
        }
    }
    for (idx, visited) in seen.into_iter().enumerate() {
        if !visited && let Some(title) = try_slot(idx) {
            return Some(title);
        }
    }
    None
}

/// Best localized display title from a `control.nacp` file on disk.
pub fn display_title_from_path_for_languages(path: &Path, preferred: &[&str]) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    display_title_for_languages(&bytes, preferred)
}

/// Every title of a `control.nacp`, in its order: what a name written from it can be, whatever the language.
pub fn display_titles(nacp: &[u8]) -> Vec<String> {
    let Some(t) = decode_title_table(nacp) else {
        return Vec::new();
    };
    let (entries, _) = t.as_chunks::<TITLE_ENTRY_SIZE>();
    entries
        .iter()
        .filter_map(|e| clean_display_entry(&e[..TITLE_NAME_SIZE]))
        .collect()
}

/// The name the app wrote for this `control.nacp` until 0.2.7, which read a compressed table as plain text: a few bytes of the deflate stream, often a lone replacement character, sometimes
/// one plain letter. Nobody chose a `name.txt` that says this.
pub fn title_before_0_2_8(nacp: &[u8]) -> Option<String> {
    (0..16).find_map(|i| {
        let raw = nacp.get(i * TITLE_ENTRY_SIZE..i * TITLE_ENTRY_SIZE + TITLE_NAME_SIZE)?;
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        let s: String = String::from_utf8_lossy(&raw[..end])
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_string())
    })
}

/// A cached title (`name.txt`) that is a misread table: it has the replacement character, which nobody types. Nothing else counts: emoji joiners, invisible marks and line breaks are in
/// names people wrote.
pub fn looks_corrupt_title(s: &str) -> bool {
    s.contains('\u{FFFD}')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a raw-deflate stored-block stream (uncompressed blocks of up to 65535 bytes).
    /// Zero external dependencies, valid RFC 1951 deflate.
    fn deflate_stored(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if data.is_empty() {
            out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
            return out;
        }
        let mut i = 0;
        while i < data.len() {
            let chunk = &data[i..data.len().min(i + 0xffff)];
            i += chunk.len();
            let last = u8::from(i == data.len());
            let len = chunk.len() as u16;
            out.push(last);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
        out
    }

    fn format0_nacp(entries: &[(usize, &[u8])]) -> Vec<u8> {
        let mut b = vec![0u8; 0x4000];
        for (i, bytes) in entries {
            let at = i * TITLE_ENTRY_SIZE;
            b[at..at + bytes.len()].copy_from_slice(bytes);
        }
        b
    }

    fn format1_table(entries: &[(usize, &[u8])]) -> Vec<u8> {
        let mut t = vec![0u8; FORMAT1_TITLE_LEN];
        for (i, bytes) in entries {
            let at = i * TITLE_ENTRY_SIZE;
            t[at..at + bytes.len()].copy_from_slice(bytes);
        }
        t
    }

    /// Encode a minimal fixed-Huffman raw deflate stream for a table that is mostly zeros.
    fn deflate_fixed_sparse(data: &[u8]) -> Vec<u8> {
        struct Writer {
            out: Vec<u8>,
            bit: u32,
            cnt: u32,
        }
        impl Writer {
            fn push_lsb(&mut self, val: u32, n: u32) {
                self.bit |= val << self.cnt;
                self.cnt += n;
                while self.cnt >= 8 {
                    self.out.push((self.bit & 0xff) as u8);
                    self.bit >>= 8;
                    self.cnt -= 8;
                }
            }
            fn push_msb(&mut self, val: u32, n: u32) {
                let mut rev = 0u32;
                for i in 0..n {
                    rev = (rev << 1) | ((val >> i) & 1);
                }
                self.push_lsb(rev, n);
            }
            fn lit(&mut self, sym: u16) {
                match sym {
                    0..=143 => self.push_msb(0x30 + sym as u32, 8),
                    144..=255 => self.push_msb(0x190 + (sym as u32 - 144), 9),
                    256..=279 => self.push_msb(sym as u32 - 256, 7),
                    280..=287 => self.push_msb(0xc0 + (sym as u32 - 280), 8),
                    _ => unreachable!(),
                }
            }
            fn match_dist1(&mut self, len: usize) {
                // RFC 1951 length code 285 = 258 (0 extra), or code 257+k.
                let mut rem = len;
                while rem >= 258 {
                    self.lit(285);
                    self.push_msb(0, 5); // distance code 0 -> dist 1
                    rem -= 258;
                }
                const LBASE: [usize; 29] = [
                    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67,
                    83, 99, 115, 131, 163, 195, 227, 258,
                ];
                const LEXT: [u32; 29] = [
                    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5,
                    5, 5, 0,
                ];
                while rem >= 3 {
                    let mut chosen = 0;
                    for (k, &base) in LBASE.iter().enumerate() {
                        let span = 1usize << LEXT[k];
                        if base <= rem && rem < base + span {
                            chosen = k;
                            break;
                        }
                    }
                    self.lit(257 + chosen as u16);
                    if LEXT[chosen] > 0 {
                        self.push_lsb((rem - LBASE[chosen]) as u32, LEXT[chosen]);
                    }
                    self.push_msb(0, 5); // distance 1
                    rem -= LBASE[chosen] + (rem - LBASE[chosen]);
                }
                for _ in 0..rem {
                    self.lit(0);
                }
            }
            fn finish(mut self) -> Vec<u8> {
                self.lit(256);
                if self.cnt > 0 {
                    self.out.push((self.bit & 0xff) as u8);
                }
                self.out
            }
        }
        let mut w = Writer {
            out: Vec::new(),
            bit: 0,
            cnt: 0,
        };
        w.push_lsb(1, 1); // BFINAL
        w.push_lsb(1, 2); // BTYPE = fixed Huffman
        let mut i = 0;
        while i < data.len() {
            if data[i] == 0 && i > 0 && data[i - 1] == 0 {
                let mut j = i;
                while j < data.len() && data[j] == 0 {
                    j += 1;
                }
                w.match_dist1(j - i);
                i = j;
            } else {
                w.lit(data[i] as u16);
                i += 1;
            }
        }
        w.finish()
    }

    fn format1_nacp(entries: &[(usize, &[u8])], set_flag: bool) -> Vec<u8> {
        let table = format1_table(entries);
        let z = deflate_fixed_sparse(&table);
        assert!(
            z.len() <= FORMAT1_MAX_COMPRESSED,
            "compressed fixture must fit Format1 ({})",
            z.len()
        );
        let mut b = vec![0u8; 0x4000];
        b[0..2].copy_from_slice(&(z.len() as u16).to_le_bytes());
        b[2..2 + z.len()].copy_from_slice(&z);
        if set_flag {
            b[TITLES_DATA_FORMAT_OFFSET] = FORMAT_COMPRESSED;
        }
        b
    }

    #[test]
    fn inflate_fixed_stored_and_dynamic() {
        let z = [203, 72, 205, 201, 201, 87, 200, 64, 144, 0];
        assert_eq!(inflate_raw(&z, 100).unwrap(), b"hello hello hello");
        assert!(inflate_raw(&z, 5).is_none());

        let s = deflate_stored(b"abc");
        assert_eq!(inflate_raw(&s, 10).unwrap(), b"abc");
        assert!(inflate_raw(&s[..6], 10).is_none());

        // Dynamic Huffman block with back-references
        const Z: &str = "0bc94855282ccd4cce56482aca2fcf5348cbaf50c82acd2d2856c82f4b2d5228014ae72456552aa4e4a7eb29848c2a1e553caa7854f1a8e251c5c34b31032313330b2b1b3b072717370f2f1fbf80a090b088a898b884a494b48cac9cbc82a292b28aaa9aba86a696b68eae9ebe81a191b189a999b985a595b58dad9dbd83a393b38bab9bbb87a797b78faf9f7f4060507048685878446454744c6c5c7c426252724a6a5a7a466656764e6e5e7e4161517149695979456555754d6d5d7d436353734b6b5b7b476757774f6f5fff848993264f993a6dfa8c99b366cf993b6ffe82858b162f59ba6cf98a95ab56af59bb6efd868d9b366fd9ba6dfb8e9dbb76efd9bb6fff8183870e1f397aecf88993a74e9f397beefc858b972e5fb97aedfa8d9bb76edfb97beffe83878f1e3f79faecf98b97af5ebf79fbeefd878f9f3e7ff9faedfb8f9fbf7efff9fbefff48f73f00";
        let dyn_z: Vec<u8> = (0..Z.len() / 2)
            .map(|i| u8::from_str_radix(&Z[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let mut text = b"The quick brown fox jumps over the lazy dog. ".repeat(40);
        for _ in 0..2 {
            text.extend(0..=255u8);
        }
        assert_eq!(inflate_raw(&dyn_z, text.len() + 1).unwrap(), text);
        assert!(inflate_raw(&dyn_z, text.len() - 1).is_none());
        assert!(inflate_raw(&dyn_z[..dyn_z.len() / 2], 1 << 20).is_none());
    }

    #[test]
    fn decodes_format0_and_format1_titles_including_cjk_and_polish_thai() {
        let entries: &[(usize, &[u8])] = &[
            (0, "Sample Adventure".as_bytes()),
            (2, "サンプルアドベンチャー\u{3000}谷の響き".as_bytes()),
            (13, "範例冒險：山谷迴響".as_bytes()),
            (14, "范例冒险：山谷回响".as_bytes()),
            (16, "Przykładowa Przygoda".as_bytes()),
            (17, "การผจญภัยตัวอย่าง".as_bytes()),
        ];

        // Format0 uncompressed
        let f0 = format0_nacp(&entries[..4]);
        assert_eq!(
            display_title_from_bytes(&f0).as_deref(),
            Some("Sample Adventure")
        );
        let t0 = titles_from_bytes(&f0);
        assert_eq!(t0.len(), 16);
        assert_eq!(t0[13].as_deref(), Some("範例冒險：山谷迴響"));
        assert_eq!(t0[14].as_deref(), Some("范例冒险：山谷回响"));

        // Format1 compressed with flag set AND without flag set
        for set_flag in [true, false] {
            let f1 = format1_nacp(entries, set_flag);
            assert_eq!(
                display_title_from_bytes(&f1).as_deref(),
                Some("Sample Adventure"),
                "set_flag={set_flag}"
            );
            let t1 = titles_from_bytes(&f1);
            assert_eq!(t1.len(), 32);
            assert_eq!(t1[0].as_deref(), Some("Sample Adventure"));
            assert_eq!(t1[13].as_deref(), Some("範例冒險：山谷迴響"));
            assert_eq!(t1[14].as_deref(), Some("范例冒险：山谷回响"));
            assert_eq!(t1[16].as_deref(), Some("Przykładowa Przygoda"));
            assert_eq!(t1[17].as_deref(), Some("การผจญภัยตัวอย่าง"));
            // py_isprintable treats \u{3000} as non-printable (matches dm/tools/nacp.py)
            assert!(t1[2].is_none());
        }
    }

    #[test]
    fn rejects_corrupt_compressed_invalid_utf8_and_truncated_inputs() {
        // Corrupt Format1 flagged as compressed must fail closed, never emit garbage.
        let mut corrupt = vec![0u8; 0x4000];
        let garbage = b"Not valid deflate stream \xff\xfe\x80\x81ABCDEFGH!";
        corrupt[0..2].copy_from_slice(&(garbage.len() as u16).to_le_bytes());
        corrupt[2..2 + garbage.len()].copy_from_slice(garbage);
        corrupt[TITLES_DATA_FORMAT_OFFSET] = FORMAT_COMPRESSED;
        assert_eq!(display_title_from_bytes(&corrupt), None);
        assert!(titles_from_bytes(&corrupt).is_empty());

        // Valid ASCII bytes in entry 0 with TitlesDataFormat = 1 and bogus size must also fail closed.
        let mut bogus_size = vec![0u8; 0x4000];
        bogus_size[0..2].copy_from_slice(&0xffffu16.to_le_bytes());
        bogus_size[2..10].copy_from_slice(b"DEADBEEF");
        bogus_size[TITLES_DATA_FORMAT_OFFSET] = FORMAT_COMPRESSED;
        assert_eq!(display_title_from_bytes(&bogus_size), None);

        // Size exceeding FORMAT1_MAX_COMPRESSED (0x2FFE) with flag set.
        let mut too_big = vec![0u8; 0x4000];
        too_big[0..2].copy_from_slice(&((FORMAT1_MAX_COMPRESSED + 1) as u16).to_le_bytes());
        too_big[TITLES_DATA_FORMAT_OFFSET] = FORMAT_COMPRESSED;
        assert_eq!(display_title_from_bytes(&too_big), None);

        // Size 0 with flag set.
        let mut zero_size = vec![0u8; 0x4000];
        zero_size[TITLES_DATA_FORMAT_OFFSET] = FORMAT_COMPRESSED;
        assert_eq!(display_title_from_bytes(&zero_size), None);

        // Truncated files.
        assert_eq!(display_title_from_bytes(&[]), None);
        assert_eq!(display_title_from_bytes(&[1, 0]), None);
        assert_eq!(
            display_title_from_bytes(&vec![0u8; TITLE_ENTRY_SIZE - 1]),
            None
        );

        // Invalid UTF-8 and literal U+FFFD in earlier entries fall back to later valid entry.
        let f0 = format0_nacp(&[
            (0, b"\xff\xfe\x80invalid"),
            (1, "Bad \u{FFFD} Title".as_bytes()),
            (2, "Valid Fallback".as_bytes()),
        ]);
        assert_eq!(
            display_title_from_bytes(&f0).as_deref(),
            Some("Valid Fallback")
        );

        // Empty title area.
        assert_eq!(display_title_from_bytes(&vec![0u8; 0x4000]), None);
    }

    #[test]
    fn only_the_replacement_character_marks_a_misread_title() {
        assert!(looks_corrupt_title("abc\u{FFFD}def"));
        assert!(looks_corrupt_title("\u{FFFD}"));
        for name in [
            "Sample Adventure",
            "范例冒险：山谷回响",
            "サンプルアドベンチャー\u{3000}谷の響き",
            "My Custom Name (Mod v1.2)™",
            "Family \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", // an emoji made of three
            "Super\u{00AD}Sample",
            "می\u{200C}خواهم",
            "First line\nsecond line",
        ] {
            assert!(!looks_corrupt_title(name), "{name:?}");
        }
    }

    #[test]
    fn the_name_an_earlier_version_wrote_is_known() {
        // two titles compress to less than 256 bytes: the size's high byte is the NUL that ended the old « name »
        let small = format1_nacp(&[(0, b"Sample Adventure"), (3, b"Aventure")], true);
        let size = u16::from_le_bytes([small[0], small[1]]);
        assert!(size < 256, "{size}");
        if let Some(wrong) = title_before_0_2_8(&small) {
            assert!(!display_titles(&small).contains(&wrong), "{wrong}");
        }
        // the sizes that are a plain letter gave that letter
        let mut letter = small.clone();
        letter[0..2].copy_from_slice(&[b'C', 0]);
        assert_eq!(title_before_0_2_8(&letter).as_deref(), Some("C"));
        // a plain table was read right
        let plain = format0_nacp(&[(2, "サンプル".as_bytes())]);
        assert_eq!(title_before_0_2_8(&plain).as_deref(), Some("サンプル"));
        assert_eq!(title_before_0_2_8(&[]), None);
        assert!(display_titles(&[1, 0]).is_empty());
        assert_eq!(display_titles(&small), ["Sample Adventure", "Aventure"]);
    }

    #[test]
    fn format1_compressed_with_large_multilang_table_would_have_been_garbled() {
        let entries: &[(usize, &[u8])] = &[
            (0, b"Sample Adventure: Echoes of the Valley"),
            (1, b"Sample Adventure: Echoes of the Valley"),
            (2, "サンプルアドベンチャー 谷の響き".as_bytes()),
            (3, "Aventure Exemple : Les Échos de la Vallée".as_bytes()),
            (13, "範例冒險：山谷迴響".as_bytes()),
            (14, "范例冒险：山谷回响".as_bytes()),
        ];
        let f1 = format1_nacp(entries, true);
        // Naive lossy UTF-8 reader would see replacement characters in raw deflate bytes.
        let end = f1[..TITLE_NAME_SIZE]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(TITLE_NAME_SIZE);
        let naive = String::from_utf8_lossy(&f1[..end]);
        assert!(
            naive.contains('\u{FFFD}'),
            "fixture must reproduce U+FFFD under naive lossy read: {naive:?}"
        );
        // Unified decoder returns the exact clean English title (entry 0).
        assert_eq!(
            display_title_from_bytes(&f1).as_deref(),
            Some("Sample Adventure: Echoes of the Valley")
        );
    }

    #[test]
    fn localizes_titles_from_format0_and_format1_with_fallbacks() {
        let entries: &[(usize, &[u8])] = &[
            (0, b"Sample Adventure"),
            (1, b"Sample Adventure UK"),
            (2, "サンプルアドベンチャー".as_bytes()),
            (3, "Aventure Exemple".as_bytes()),
            (5, "Aventura Ejemplo LATAM".as_bytes()),
            (6, "Aventura Ejemplo ES".as_bytes()),
            (9, "Aventure Exemple CA".as_bytes()),
            (10, "Aventura Exemplo PT".as_bytes()),
            (13, "範例冒險".as_bytes()),
            (14, "范例冒险".as_bytes()),
            (15, "Aventura Exemplo BR".as_bytes()),
            (16, "Przykładowa Przygoda".as_bytes()),
            (17, "การผจญภัยตัวอย่าง".as_bytes()),
        ];

        for nacp in [format0_nacp(&entries[..11]), format1_nacp(entries, true)] {
            assert_eq!(
                display_title_for_languages(&nacp, &["zh-Hans-CN", "en-US"]).as_deref(),
                Some("范例冒险")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["zh-SG"]).as_deref(),
                Some("范例冒险")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["zh-Hant-TW"]).as_deref(),
                Some("範例冒險")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["zh-HK"]).as_deref(),
                Some("範例冒險")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["ja-JP"]).as_deref(),
                Some("サンプルアドベンチャー")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["en-GB"]).as_deref(),
                Some("Sample Adventure UK")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["es-MX"]).as_deref(),
                Some("Aventura Ejemplo LATAM")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["es-ES"]).as_deref(),
                Some("Aventura Ejemplo ES")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["fr-CA"]).as_deref(),
                Some("Aventure Exemple CA")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["fr-FR"]).as_deref(),
                Some("Aventure Exemple")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["pt-BR"]).as_deref(),
                Some("Aventura Exemplo BR")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &["pt-PT"]).as_deref(),
                Some("Aventura Exemplo PT")
            );
            assert_eq!(
                display_title_for_languages(&nacp, &[]).as_deref(),
                Some("Sample Adventure")
            );
        }

        // Format1-only languages (Polish slot 16, Thai slot 17)
        let f1 = format1_nacp(entries, true);
        assert_eq!(
            display_title_for_languages(&f1, &["pl-PL"]).as_deref(),
            Some("Przykładowa Przygoda")
        );
        assert_eq!(
            display_title_for_languages(&f1, &["th-TH"]).as_deref(),
            Some("การผจญภัยตัวอย่าง")
        );

        // Fallback chains when Simplified Chinese is absent:
        // 1) zh-Hans -> zh-Hant -> en-US
        let hant_only = format1_nacp(&[(0, b"English"), (13, "範例冒險".as_bytes())], true);
        assert_eq!(
            display_title_for_languages(&hant_only, &["zh-Hans"]).as_deref(),
            Some("範例冒險")
        );
        // 2) zh-Hans with corrupt zh-Hans slot -> falls back to zh-Hant
        let bad_hans = format0_nacp(&[
            (0, b"English"),
            (13, "範例冒險".as_bytes()),
            (14, b"\xff\xfeinvalid"),
        ]);
        assert_eq!(
            display_title_for_languages(&bad_hans, &["zh-Hans"]).as_deref(),
            Some("範例冒險")
        );
        // 3) zh-Hans with neither Chinese -> en-US
        let en_only = format1_nacp(&[(0, b"English")], true);
        assert_eq!(
            display_title_for_languages(&en_only, &["zh-Hans"]).as_deref(),
            Some("English")
        );
        // 4) zh-Hans with only Japanese -> Japanese
        let ja_only = format1_nacp(&[(2, "日本語タイトル".as_bytes())], true);
        assert_eq!(
            display_title_for_languages(&ja_only, &["zh-Hans"]).as_deref(),
            Some("日本語タイトル")
        );
    }
}
