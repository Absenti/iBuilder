//! Compression wrappers no reader of the engine opens, each decoded whole or refused: Nintendo's Yay0 and MIO0 (Nintendo 64 / GameCube) and LZ10 / LZ11 (GBA / DS), XZ (LZMA2), Snappy (framed
//! and raw), Brotli, SEGA's PRS, and TT Games' LZ2K chunks (also ZIPX, for `ttdat.rs`).
//!
//! **How a wrapper is recognised.** Yay0, MIO0, XZ, framed Snappy and LZ2K start with a magic: [`signed`] / [`open_signed`], wherever the scan looks for one (a file, an archive's member, the
//! carving fallback). LZ10 / LZ11 and raw Snappy only start with a size: [`open_file`] tries them on a whole file and keeps the result only when the stream decodes to exactly the size it
//! declares and takes the whole file. Brotli and PRS say nothing about themselves: they are tried only on a file whose name says so (`.br`, `.brotli`, `.prs`).
//!
//! Nothing here reports an error to the split: what does not decode is left as it was, so a file the readers handled before is handled the same way. Every decoder takes the most it may
//! produce (`cap`) and never allocates on the word of a header alone.

use crate::archive::NEST;
use crate::bytes::{starts, u32be, u32le};
use crate::inflate::MAX_DECODED;

pub const YAY0: &[u8] = b"Yay0";
pub const MIO0: &[u8] = b"MIO0";
pub const XZ: &[u8] = b"\xfd7zXZ\0";
pub const SNAPPY: &[u8] = b"\xff\x06\0\0sNaPpY";
pub const LZ2K: &[u8] = b"LZ2K";

/// a decoded stream and the bytes of input it took
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub out: Vec<u8>,
    pub used: usize,
}

/// why a stream was refused
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// not such a stream, cut or damaged
    Bad,
    /// it expands past the cap
    Cap,
}

use Refused::{Bad, Cap};

type R<T> = Result<T, Refused>;

/// Does the data start with the magic of a wrapper this module opens?
pub fn signed(d: &[u8]) -> bool {
    [YAY0, MIO0, XZ, SNAPPY, LZ2K].iter().any(|m| starts(d, m))
}

/// Open the stream at the start of `d` by its magic (bytes after it are left: see [`Opened::used`])
pub fn open_signed(d: &[u8], cap: usize) -> R<Opened> {
    if starts(d, YAY0) || starts(d, MIO0) {
        yay0_mio0(d, cap)
    } else if starts(d, XZ) {
        xz(d, cap)
    } else if starts(d, SNAPPY) {
        snappy_frames(d, cap)
    } else if starts(d, LZ2K) {
        lz2k_chunks(d, cap)
    } else {
        Err(Bad)
    }
}

/// Does the file's name announce a wrapper that has no magic?
pub fn named(rel: &str) -> bool {
    matches!(ext(rel).as_str(), "br" | "brotli" | "prs")
}

fn ext(rel: &str) -> String {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    base.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// The most a file may expand to (what the scan allows a Yaz0 or zstd file, under [`MAX_DECODED`])
fn file_cap(n: usize) -> usize {
    (16usize << 20).max(n.saturating_mul(256)).min(MAX_DECODED)
}

/// What is in a whole file that is one of these wrappers, or `None` when it is not one (the file is then read as it is). Wrappers in wrappers are opened too. `worth` tells the data
/// of the two PRS variants apart: they take the same bytes and differ only in the lengths of their longest copies.
pub fn open_file(d: &[u8], rel: &str, worth: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let cap = file_cap(d.len());
    let mut cur = open_one(d, rel, cap, worth)?;
    for _ in 1..NEST {
        if !signed(&cur) {
            break;
        }
        match open_signed(&cur, cap) {
            Ok(o) => cur = o.out,
            Err(_) => break,
        }
    }
    Some(cur)
}

fn open_one(d: &[u8], rel: &str, cap: usize, worth: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    if signed(d) {
        return open_signed(d, cap).ok().map(|o| o.out);
    }
    match ext(rel).as_str() {
        "br" | "brotli" => {
            if let Ok(v) = brotli(d, cap) {
                return Some(v);
            }
        }
        "prs" => {
            let v = [false, true].map(|modern| prs(d, modern, cap).ok());
            let [legacy, modern] = v;
            return match (legacy, modern) {
                (Some(_), Some(m)) if worth(&m) => Some(m),
                (Some(l), _) => Some(l),
                (None, m) => m,
            };
        }
        _ => {}
    }
    // `LZ77` before the LZ10 / LZ11 header: some DS and Wii archives
    let lz = if starts(d, b"LZ77") { &d[4..] } else { d };
    if let Ok(o) = lz10_lz11(lz, cap)
        && is_padding(&lz[o.used..])
    {
        return Some(o.out);
    }
    snappy_whole(d, cap)
}

/// the bytes that round a stream to a word: zeros, or 0xff (some LZ10 / LZ11 packers end on one)
fn is_padding(tail: &[u8]) -> bool {
    tail.len() < 16 && [0, 0xff].iter().any(|p| tail.iter().all(|b| b == p))
}

/// `n` bytes from `dist` back, one after the other (a copy may overlap what it writes)
fn copy_back(out: &mut Vec<u8>, dist: usize, n: usize) -> R<()> {
    if dist == 0 || dist > out.len() {
        return Err(Bad);
    }
    let st = out.len() - dist;
    if dist >= n {
        out.extend_from_within(st..st + n);
    } else {
        for k in 0..n {
            let b = out[st + k];
            out.push(b);
        }
    }
    Ok(())
}

/// the output buffer of a stream that declares `size` bytes
fn buffer(size: usize, cap: usize) -> R<Vec<u8>> {
    if size > cap {
        return Err(Cap);
    }
    Ok(Vec::with_capacity(size.min(4 << 20)))
}

// ---- Nintendo: Yay0, MIO0, LZ10, LZ11 -------------------------------------------------------------------------------------------------

/// Yay0 and MIO0: a 16-byte big-endian header (magic, decoded size, where the copies are, where the bytes are), then the flag bits, highest first: 1 a byte as it is, 0 a copy (4 bits of length,
/// 12 of distance). A Yay0 copy of length 0 takes its length from one more byte.
pub fn yay0_mio0(d: &[u8], cap: usize) -> R<Opened> {
    let long = starts(d, YAY0);
    let word = |o: usize| u32be(d, o).map(|v| v as usize).map_err(|_| Bad);
    let (size, mut link, mut lit) = (word(4)?, word(8)?, word(12)?);
    let (mut pos, flags_end) = (16usize, link.min(lit));
    if size == 0 || flags_end < 16 || link.max(lit) > d.len() {
        return Err(Bad);
    }
    let mut out = buffer(size, cap)?;
    let (mut bits, mut left) = (0u8, 0u32);
    while out.len() < size {
        if left == 0 {
            if pos >= flags_end {
                return Err(Bad);
            }
            bits = d[pos];
            pos += 1;
            left = 8;
        }
        let byte = bits & 0x80 != 0;
        bits <<= 1;
        left -= 1;
        if byte {
            out.push(*d.get(lit).ok_or(Bad)?);
            lit += 1;
            continue;
        }
        let v = d
            .get(link..link + 2)
            .map(|b| (b[0] as usize) << 8 | b[1] as usize)
            .ok_or(Bad)?;
        link += 2;
        let mut n = v >> 12;
        if !long {
            n += 3;
        } else if n != 0 {
            n += 2;
        } else {
            n = *d.get(lit).ok_or(Bad)? as usize + 0x12;
            lit += 1;
        }
        let n = n.min(size - out.len());
        copy_back(&mut out, (v & 0xfff) + 1, n)?;
    }
    Ok(Opened {
        out,
        used: lit.max(link).max(pos),
    })
}

/// LZ10 / LZ11: the type byte, 24 bits of decoded size (0: 32 more bits), then groups of a flag byte (highest bit first, 1 a copy) and eight items. A copy may not pass the decoded size.
pub fn lz10_lz11(d: &[u8], cap: usize) -> R<Opened> {
    let head = d.get(..4).ok_or(Bad)?;
    let eleven = match head[0] {
        0x10 => false,
        0x11 => true,
        _ => return Err(Bad),
    };
    let mut pos = 4usize;
    let mut size = (u32le(d, 0).map_err(|_| Bad)? >> 8) as usize;
    if size == 0 {
        size = u32le(d, 4).map_err(|_| Bad)? as usize;
        pos = 8;
    }
    // the smallest a stream of that size can be: an LZ10 item of 2 bytes gives 18 at most, an LZ11 one of 4 gives 65,808; and nine bytes always hold eight
    let most = d.len().saturating_mul(if eleven { 65_808 / 4 } else { 9 });
    if size < 16 || size > most || d.len() > size + size / 8 + 32 {
        return Err(Bad);
    }
    let mut out = buffer(size, cap)?;
    let mut next = || {
        let b = d.get(pos).copied().ok_or(Bad);
        pos += 1;
        b.map(|b| b as usize)
    };
    'groups: while out.len() < size {
        let flags = next()?;
        for i in (0..8).rev() {
            if out.len() == size {
                if flags & ((1 << (i + 1)) - 1) != 0 {
                    return Err(Bad); // flags of items that are not there
                }
                break 'groups;
            }
            if flags >> i & 1 == 0 {
                out.push(next()? as u8);
                continue;
            }
            let a = next()?;
            let b = next()?;
            let (n, dist) = match (eleven, a >> 4) {
                (true, 0) => {
                    let c = next()?;
                    (((a & 15) << 4 | b >> 4) + 0x11, (b & 15) << 8 | c)
                }
                (true, 1) => {
                    let (c, e) = (next()?, next()?);
                    (
                        ((a & 15) << 12 | b << 4 | c >> 4) + 0x111,
                        (c & 15) << 8 | e,
                    )
                }
                (true, n) => (n + 1, (a & 15) << 8 | b),
                (false, n) => (n + 3, (a & 15) << 8 | b),
            };
            if n > size - out.len() {
                return Err(Bad);
            }
            copy_back(&mut out, dist + 1, n)?;
        }
    }
    Ok(Opened { out, used: pos })
}

// ---- XZ --------------------------------------------------------------------------------------------------------------------------------

/// an XZ variable-length integer
fn vli(d: &[u8], pos: &mut usize) -> R<u64> {
    let mut v = 0u64;
    for i in 0..9 {
        let b = *d.get(*pos).ok_or(Bad)?;
        *pos += 1;
        v |= ((b & 0x7f) as u64) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(Bad)
}

/// (bytes the first XZ stream takes, bytes it decodes to), read from its block and LZMA2 chunk headers: `lzma-rs` checks no limit while it decodes a block
fn xz_extent(d: &[u8], cap: usize) -> R<(usize, usize)> {
    let check = match d.get(7).ok_or(Bad)? {
        0 => 0,
        1 => 4,
        4 => 8,
        10 => 32,
        _ => return Err(Bad),
    };
    let at = |o: usize| d.get(o).map(|&b| b as usize).ok_or(Bad);
    let (mut pos, mut total) = (12usize, 0usize);
    loop {
        let h = at(pos)?;
        if h == 0 {
            break;
        }
        let start = pos;
        let header_end = pos + (h + 1) * 4;
        if header_end > d.len() {
            return Err(Bad);
        }
        let body_end = header_end - 4;
        let mut hp = start + 1;
        let flags = at(hp)?;
        hp += 1;
        if flags & 0x3c != 0 {
            return Err(Bad);
        }
        let num_filters = (flags & 0x03) + 1;
        if flags & 0x40 != 0 {
            vli(&d[..body_end], &mut hp)?;
        }
        if flags & 0x80 != 0 {
            let unpacked = vli(&d[..body_end], &mut hp)?;
            if unpacked > (cap - total) as u64 {
                return Err(Cap);
            }
        }
        for _ in 0..num_filters {
            let filter_id = vli(&d[..body_end], &mut hp)?;
            let prop_size = vli(&d[..body_end], &mut hp)?;
            if prop_size > (body_end - hp) as u64 {
                return Err(Bad);
            }
            if filter_id != 0x21 || prop_size != 1 {
                return Err(Bad);
            }
            // the LZMA2 dictionary size, 40 at most; not a memory limit: `lzma-rs` allocates none, it reads back in its own output, which `cap` bounds
            if d[hp] > 40 {
                return Err(Bad);
            }
            hp += 1;
        }
        if d[hp..body_end].iter().any(|&b| b != 0) {
            return Err(Bad);
        }
        pos = header_end;
        loop {
            let s = at(pos)?;
            let (head, packed, raw) = match s {
                0 => {
                    pos += 1;
                    break;
                }
                1 | 2 => {
                    let n = (at(pos + 1)? << 8 | at(pos + 2)?) + 1;
                    (3, n, n)
                }
                0x80.. => {
                    let raw = ((s & 0x1f) << 16 | at(pos + 1)? << 8 | at(pos + 2)?) + 1;
                    let packed = (at(pos + 3)? << 8 | at(pos + 4)?) + 1;
                    (if s >= 0xc0 { 6 } else { 5 }, packed, raw)
                }
                _ => return Err(Bad),
            };
            pos += head + packed;
            if raw > cap - total {
                return Err(Cap);
            }
            total += raw;
        }
        pos += (4 - (pos - start) % 4) % 4 + check;
    }
    let index = pos;
    pos += 1;
    for _ in 0..vli(d, &mut pos)? {
        vli(d, &mut pos)?;
        vli(d, &mut pos)?;
    }
    pos += (4 - (pos - index) % 4) % 4 + 4 + 12;
    if pos > d.len() {
        return Err(Bad);
    }
    Ok((pos, total))
}

/// One XZ stream (its checks verified; the branch filters of executables and SHA-256 checks are refused)
pub fn xz(d: &[u8], cap: usize) -> R<Opened> {
    if !starts(d, XZ) {
        return Err(Bad);
    }
    let (used, total) = xz_extent(d, cap)?;
    let mut out = Vec::new();
    lzma_rs::xz_decompress(&mut &d[..used], &mut out).map_err(|_| Bad)?;
    if out.len() != total {
        return Err(Bad);
    }
    Ok(Opened { out, used })
}

// ---- Snappy ----------------------------------------------------------------------------------------------------------------------------

/// A raw Snappy block that takes all of `d`: the decoded size (a varint), then literals and copies
pub fn snappy_raw(d: &[u8], cap: usize) -> R<Vec<u8>> {
    let (mut pos, mut size) = (0usize, 0u64);
    for i in 0.. {
        let b = *d.get(pos).ok_or(Bad)?;
        pos += 1;
        size |= ((b & 0x7f) as u64) << (7 * i);
        if b & 0x80 == 0 {
            break;
        }
        if i == 4 {
            return Err(Bad);
        }
    }
    let size = size as usize;
    // three bytes give 64 at most
    if size > (d.len() - pos).saturating_mul(22) {
        return Err(Bad);
    }
    let mut out = buffer(size, cap)?;
    while pos < d.len() {
        let tag = d[pos] as usize;
        pos += 1;
        let mut little = |n: usize| -> R<usize> {
            let b = d.get(pos..pos + n).ok_or(Bad)?;
            pos += n;
            Ok(b.iter().rev().fold(0, |a, &b| a << 8 | b as usize))
        };
        let (n, dist) = match tag & 3 {
            0 => {
                let n = tag >> 2;
                let n = if n < 60 { n } else { little(n - 59)? } + 1;
                (n, 0)
            }
            1 => ((tag >> 2 & 7) + 4, (tag >> 5) << 8 | little(1)?),
            2 => ((tag >> 2) + 1, little(2)?),
            _ => ((tag >> 2) + 1, little(4)?),
        };
        if n > size - out.len() {
            return Err(Bad);
        }
        if tag & 3 == 0 {
            out.extend_from_slice(d.get(pos..pos + n).ok_or(Bad)?);
            pos += n;
        } else {
            copy_back(&mut out, dist, n)?;
        }
    }
    if out.len() != size {
        return Err(Bad);
    }
    Ok(out)
}

/// a whole file that is one raw Snappy block of some size, which must also save something
fn snappy_whole(d: &[u8], cap: usize) -> Option<Vec<u8>> {
    let v = snappy_raw(d, cap).ok()?;
    (v.len() >= 64 && v.len() > d.len()).then_some(v)
}

/// CRC-32C, masked as the Snappy framing stores it
fn crc32c_masked(d: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    c >> 1 ^ 0x82f6_3b78
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let c = !d
        .iter()
        .fold(!0u32, |c, &b| TABLE[(c as u8 ^ b) as usize] ^ c >> 8);
    c.rotate_right(15).wrapping_add(0xa282_ead8)
}

/// Framed Snappy: the identifier, then chunks of at most 64 KiB, each with its checksum. The stream ends where no whole chunk follows.
pub fn snappy_frames(d: &[u8], cap: usize) -> R<Opened> {
    if !starts(d, SNAPPY) {
        return Err(Bad);
    }
    let (mut out, mut pos) = (Vec::new(), SNAPPY.len());
    while let Some(h) = d.get(pos..pos + 4) {
        let n = (u32le(h, 0).map_err(|_| Bad)? >> 8) as usize;
        let Some(body) = d.get(pos + 4..pos + 4 + n) else {
            break;
        };
        match h[0] {
            0 | 1 => {
                let Some((sum, data)) = body.split_first_chunk::<4>() else {
                    break;
                };
                let raw;
                let v = if h[0] == 1 {
                    data
                } else {
                    match snappy_raw(data, 1 << 16) {
                        Ok(v) => raw = v,
                        Err(_) => break,
                    }
                    &raw[..]
                };
                if v.len() > 1 << 16 || crc32c_masked(v) != u32::from_le_bytes(*sum) {
                    break;
                }
                if out.len() + v.len() > cap {
                    return Err(Cap);
                }
                out.extend_from_slice(v);
            }
            0xff if body == &SNAPPY[4..] => {}
            0x80..=0xfe => {} // padding and chunks a reader may skip
            _ => break,
        }
        pos += 4 + n;
    }
    if out.is_empty() {
        return Err(Bad);
    }
    Ok(Opened { out, used: pos })
}

// ---- Brotli ----------------------------------------------------------------------------------------------------------------------------

/// A whole Brotli stream
pub fn brotli(d: &[u8], cap: usize) -> R<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    brotli_decompressor::Decompressor::new(d, 64 << 10)
        .take(cap as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| Bad)?;
    if out.len() > cap {
        return Err(Cap);
    }
    if out.is_empty() {
        return Err(Bad);
    }
    Ok(out)
}

// ---- SEGA: PRS -------------------------------------------------------------------------------------------------------------------------

/// PRS: command bits, lowest first, between the bytes they speak of: `1` a byte as it is, `00` + 2 bits a copy of 2 to 5 within 256 bytes, `01` a copy within 8 KiB, whose word 0 ends the
/// stream. `modern` (Phantasy Star Online 2) counts the one-byte lengths from 10 instead of 1. The end must be the file's.
pub fn prs(d: &[u8], modern: bool, cap: usize) -> R<Vec<u8>> {
    struct In<'a> {
        d: &'a [u8],
        pos: usize,
        cmd: u32,
        left: u32,
    }
    impl In<'_> {
        fn byte(&mut self) -> R<usize> {
            let b = *self.d.get(self.pos).ok_or(Bad)?;
            self.pos += 1;
            Ok(b as usize)
        }
        fn bit(&mut self) -> R<usize> {
            if self.left == 0 {
                self.cmd = self.byte()? as u32;
                self.left = 8;
            }
            let b = self.cmd & 1;
            self.cmd >>= 1;
            self.left -= 1;
            Ok(b as usize)
        }
    }
    let mut s = In {
        d,
        pos: 0,
        cmd: 0,
        left: 0,
    };
    let mut out = Vec::new();
    loop {
        if out.len() > cap {
            return Err(Cap);
        }
        if s.bit()? == 1 {
            let b = s.byte()?;
            out.push(b as u8);
            continue;
        }
        let (n, dist) = if s.bit()? == 1 {
            let v = s.byte()? | s.byte()? << 8;
            if v == 0 {
                break;
            }
            let n = match v & 7 {
                0 => s.byte()? + if modern { 10 } else { 1 },
                n => n + 2,
            };
            (n, 0x2000 - (v >> 3))
        } else {
            let n = (s.bit()? << 1 | s.bit()?) + 2;
            (n, 0x100 - s.byte()?)
        };
        copy_back(&mut out, dist, n)?;
    }
    if out.is_empty() || !is_padding(&d[s.pos..]) {
        return Err(Bad);
    }
    Ok(out)
}

// ---- TT Games: LZ2K, ZIPX --------------------------------------------------------------------------------------------------------------

/// the bits of an LZ2K stream, highest first; zeros after its end
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn get(&mut self, n: usize) -> usize {
        let mut v = 0;
        for _ in 0..n {
            let b = self.d.get(self.pos >> 3).copied().unwrap_or(0);
            v = v << 1 | (b >> (7 - (self.pos & 7)) & 1) as usize;
            self.pos += 1;
        }
        v
    }
    /// a whole byte of zeros was read past the end: the stream is cut
    fn over(&self) -> bool {
        self.pos > self.d.len() * 8 + 7
    }
}

/// a canonical prefix code (lengths 1 to 16)
struct Code {
    /// the one symbol there is, which takes no bits
    single: Option<usize>,
    count: [usize; 17],
    symbols: Vec<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> R<Code> {
        let mut count = [0usize; 17];
        for &l in lengths {
            *count.get_mut(l as usize).ok_or(Bad)? += 1;
        }
        count[0] = 0;
        let room: usize = (1..=16).map(|l| count[l] << (16 - l)).sum();
        if room == 0 || room > 1 << 16 {
            return Err(Bad);
        }
        let symbols = (1..=16u8)
            .flat_map(|l| (0..lengths.len()).filter(move |&s| lengths[s] == l))
            .map(|s| s as u16)
            .collect();
        Ok(Code {
            single: None,
            count,
            symbols,
        })
    }

    fn one(symbol: usize, alphabet: usize) -> R<Code> {
        if symbol >= alphabet {
            return Err(Bad);
        }
        Ok(Code {
            single: Some(symbol),
            count: [0; 17],
            symbols: Vec::new(),
        })
    }

    fn symbol(&self, b: &mut Bits<'_>) -> R<usize> {
        if let Some(s) = self.single {
            return Ok(s);
        }
        let (mut code, mut first, mut index) = (0usize, 0usize, 0usize);
        for l in 1..=16 {
            code = code << 1 | b.get(1);
            first <<= 1;
            if code < first + self.count[l] {
                return Ok(self.symbols[index + code - first] as usize);
            }
            index += self.count[l];
            first += self.count[l];
        }
        Err(Bad)
    }

    /// a code whose lengths are written plainly: 3 bits, 7 going on in unary; after the third of the length code's own, 2 bits say how many are 0
    fn plain(b: &mut Bits<'_>, alphabet: usize, width: usize, skip_at: usize) -> R<Code> {
        let used = b.get(width);
        if used == 0 {
            return Code::one(b.get(width), alphabet);
        }
        let mut lengths = vec![0u8; alphabet];
        let mut i = 0;
        while i < used {
            let mut l = b.get(3);
            if l == 7 {
                while l <= 16 && b.get(1) == 1 {
                    l += 1;
                }
            }
            if l > 16 {
                return Err(Bad);
            }
            *lengths.get_mut(i).ok_or(Bad)? = l as u8;
            i += 1;
            if i == skip_at {
                i += b.get(2);
            }
        }
        Code::new(&lengths)
    }

    /// the code of the bytes and copy lengths, its own lengths written with `by`
    fn coded(b: &mut Bits<'_>, by: &Code) -> R<Code> {
        let used = b.get(9);
        if used == 0 {
            return Code::one(b.get(9), 510);
        }
        let mut lengths = vec![0u8; 510];
        let mut i = 0;
        while i < used {
            match by.symbol(b)? {
                0 => i += 1,
                1 => i += 3 + b.get(4),
                2 => i += 20 + b.get(9),
                s => {
                    *lengths.get_mut(i).ok_or(Bad)? = (s - 2) as u8;
                    i += 1;
                }
            }
        }
        Code::new(&lengths)
    }
}

/// TT Games' LZ2K, `size` bytes: blocks of up to 65,535 symbols, each with its prefix codes, over an 8 KiB window. Written from the open specification at
/// github.com/LunaticInAHat/liblz2k (The Unlicense).
pub fn lz2k(d: &[u8], size: usize, cap: usize) -> R<Vec<u8>> {
    let mut out = buffer(size, cap)?;
    let mut b = Bits { d, pos: 0 };
    while out.len() < size {
        let symbols = b.get(16);
        if symbols == 0 || b.over() {
            return Err(Bad);
        }
        let by = Code::plain(&mut b, 19, 5, 3)?;
        let bytes = Code::coded(&mut b, &by)?;
        let dists = Code::plain(&mut b, 14, 4, usize::MAX)?;
        for _ in 0..symbols {
            if out.len() >= size {
                break;
            }
            let s = bytes.symbol(&mut b)?;
            if s < 256 {
                out.push(s as u8);
            } else {
                let dist = match dists.symbol(&mut b)? {
                    0 => 1,
                    k => 1 + (1 << (k - 1)) + b.get(k - 1),
                };
                let n = s - 253;
                if n > size - out.len() {
                    return Err(Bad);
                }
                copy_back(&mut out, dist, n)?;
            }
            if b.over() {
                return Err(Bad);
            }
        }
    }
    Ok(out)
}

/// `LZ2K` chunks, one after the other: the magic, the decoded size, the stored size (equal: the bytes as they are), the bytes
pub fn lz2k_chunks(d: &[u8], cap: usize) -> R<Opened> {
    let (mut out, mut pos) = (Vec::new(), 0usize);
    while starts(&d[pos..], LZ2K) {
        let (Ok(raw), Ok(packed)) = (u32le(d, pos + 4), u32le(d, pos + 8)) else {
            break;
        };
        let (raw, packed) = (raw as usize, packed as usize);
        let Some(data) = d.get(pos + 12..pos + 12 + packed) else {
            break;
        };
        if raw == 0 || packed == 0 {
            break;
        }
        if raw > cap - out.len() {
            return Err(Cap);
        }
        if raw == packed {
            out.extend_from_slice(data);
        } else {
            match lz2k(data, raw, cap - out.len()) {
                Ok(v) => out.extend(v),
                Err(e) if pos == 0 => return Err(e),
                Err(_) => break,
            }
        }
        pos += 12 + packed;
    }
    if out.is_empty() {
        return Err(Bad);
    }
    Ok(Opened { out, used: pos })
}

/// TT Games' ZIPX: RC4 whose key is the chunk's stored size (its four bytes), then raw Deflate unless the sizes are equal
pub fn zipx(d: &[u8], size: usize, cap: usize) -> R<Vec<u8>> {
    if size > cap {
        return Err(Cap);
    }
    let key = (d.len() as u32).to_le_bytes();
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i & 3]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    let plain: Vec<u8> = d
        .iter()
        .map(|&b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect();
    if plain.len() == size {
        return Ok(plain);
    }
    let z =
        crate::inflate::run(&plain, crate::inflate::Wrap::Raw, Some(size + 1)).map_err(|_| Bad)?;
    if !z.eof || z.out.len() != size {
        return Err(Bad);
    }
    Ok(z.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xz_extent_checks_lzma2_dictionary_property() {
        let payload = b"XZ dictionary size test payload ".repeat(16);
        let mut base = Vec::new();
        lzma_rs::xz_compress(&mut &payload[..], &mut base).unwrap();
        // lzma_rs::xz_compress writes a 12-byte block header at offset 12:
        // [0x02, flags=0x00, filter_id=0x21, prop_size=0x01, prop=22, 0, 0, 0, crc32(4)]
        assert_eq!(&base[12..17], &[2, 0, 0x21, 1, 22]);
        assert_eq!(xz(&base, payload.len()).unwrap().out, payload);

        let with_prop = |prop: u8| {
            let mut d = base.clone();
            d[16] = prop;
            let crc = crc32fast::hash(&d[12..20]);
            d[20..24].copy_from_slice(&crc.to_le_bytes());
            d
        };
        // The dictionary a stream announces costs nothing here (`lzma-rs` keeps the output, never a dictionary), so every valid size is read; prop 41 does not exist.
        for prop in [28, 29, 40] {
            assert_eq!(
                xz(&with_prop(prop), payload.len()).unwrap().out,
                payload,
                "prop {prop}"
            );
        }
        assert_eq!(xz(&with_prop(41), 1 << 30), Err(Bad));
    }
}
