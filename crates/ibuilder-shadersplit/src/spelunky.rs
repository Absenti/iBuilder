//! Mossmouth's Spelunky 2: the Switch shader members of the archive embedded in main: `spelunky_assets.py` and `spelunky_shaders` of `shader_split.py` (nxnative 2b67b381), with the part of
//! `nso_code.py` it needs (`eh_frame_hdr`, `fde_ranges` and the FDE table, as of 2b67b381: devkitA64's MOD0 pointing straight at `.eh_frame`, and a header without a search table).
//!
//! The archive follows the PLT, in the largest gap between unwind ranges; its index is a run of records {u32 stored length, u32 name length, the name (a 64-byte-block ChaCha-derived
//! hash of the path, NUL-padded), u8 flag, the payload}, ended by two zero words, and its key mixes every stored length. A shader path (`spel2:/Data/ShadersNX/<name>.nvn`, NUL-delimited
//! in main) finds its record by its hash; a flagged payload is XORed with a key stream and is one zstd frame. A member is {u32 code length, the code area, u32 control length, the control
//! section (pixel members may append reflection after the section's own length, +0x20)}.

use crate::bytes::{field_ok, span, u32le};
use crate::ctl::{St, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;
use crate::zstd::Zstd;
use std::collections::HashMap;

pub const PREFIX: &[u8] = b"spel2:/Data/ShadersNX/";
pub const SHADER_LIMIT: usize = 16 << 20;
const MASK64: u128 = (1 << 64) - 1;

/// What `shader_members` / `nso_code` raise: a `ValueError` (which `spelunky_shaders` turns into its red line) or another exception (which ends main's scan in the Python)
enum Raise {
    Value(String),
    Other(Failure),
}

impl From<Failure> for Raise {
    fn from(f: Failure) -> Raise {
        Raise::Other(f)
    }
}

type R<T> = Result<T, Raise>;

fn index_error() -> Raise {
    Raise::Other(Failure::Red("IndexError: index out of range".into()))
}

fn byte(d: &[u8], o: i128) -> R<u8> {
    usize::try_from(o)
        .ok()
        .and_then(|o| d.get(o).copied())
        .ok_or_else(index_error)
}

fn unpack<const N: usize>(d: &[u8], o: i128) -> R<[u8; N]> {
    usize::try_from(o)
        .ok()
        .and_then(|o| d.get(o..o.checked_add(N)?))
        .map(|b| b.try_into().unwrap())
        .ok_or_else(|| {
            Raise::Other(Failure::Red(format!(
                "struct.error: unpack_from requires a buffer of at least {} bytes for unpacking {N} bytes at offset {o} (actual buffer size is {})",
                o + N as i128,
                d.len()
            )))
        })
}

fn u32_at(d: &[u8], o: i128) -> R<i128> {
    Ok(u32::from_le_bytes(unpack::<4>(d, o)?) as i128)
}

// ---- nso_code.py ------------------------------------------------------------------------------------------------------------------

/// `eh_frame_hdr(img)`: (eh_frame_hdr offset, its end) from the MOD0 header
fn eh_frame_hdr(img: &[u8]) -> R<(i128, i128)> {
    let m0 = u32_at(img, 4)?;
    if byte(img, m0).is_err() || img.get(m0 as usize..m0 as usize + 4) != Some(&b"MOD0"[..]) {
        return Err(Raise::Other(Failure::Red("AssertionError: no MOD0".into())));
    }
    let a = i32::from_le_bytes(unpack::<4>(img, m0 + 16)?) as i128;
    let b = i32::from_le_bytes(unpack::<4>(img, m0 + 20)?) as i128;
    Ok((m0 + a, m0 + b))
}

/// `_uleb(img, o)`
fn uleb(img: &[u8], mut o: i128) -> R<(i128, i128)> {
    let (mut r, mut sh) = (0i128, 0u32);
    loop {
        let b = byte(img, o)?;
        o += 1;
        if sh < 120 {
            r |= ((b & 0x7f) as i128) << sh;
        }
        sh += 7;
        if b & 0x80 == 0 {
            return Ok((r, o));
        }
    }
}

/// `_read(img, o, enc, ehs)`: (value, size) of a pointer in the DWARF encoding `enc`
fn read_enc(img: &[u8], o: i128, enc: u8, ehs: i128) -> R<(i128, i128)> {
    let (fmt, app) = (enc & 0xf, enc & 0x70);
    let (mut v, sz) = match fmt {
        0x1 => {
            let (v, end) = uleb(img, o)?;
            (v, end - o)
        }
        0x2 => (u16::from_le_bytes(unpack::<2>(img, o)?) as i128, 2),
        0x3 => (u32::from_le_bytes(unpack::<4>(img, o)?) as i128, 4),
        0xA => (i16::from_le_bytes(unpack::<2>(img, o)?) as i128, 2),
        0xB => (i32::from_le_bytes(unpack::<4>(img, o)?) as i128, 4),
        0x0 | 0x4 => (u64::from_le_bytes(unpack::<8>(img, o)?) as i128, 8),
        0xC => (i64::from_le_bytes(unpack::<8>(img, o)?) as i128, 8),
        _ => {
            return Err(Raise::Value(format!("pointer encoding {enc:#x} at {o:#x}")));
        }
    };
    if app == 0x10 {
        v += o;
    } else if app == 0x30 {
        v += ehs;
    }
    Ok((v, sz))
}

/// `_cie_encodings(img, cie, ehs)[0]`: the CIE's FDE pointer encoding (0 when it gives none)
fn cie_encoding(img: &[u8], cie: i128, ehs: i128) -> R<u8> {
    let ver = byte(img, cie + 8)?;
    let mut p = cie + 9;
    let ps = usize::try_from(p).map_err(|_| index_error())?;
    let Some(z) = img.get(ps..).and_then(|t| memchr::memchr(0, t)) else {
        return Err(Raise::Value("subsection not found".into()));
    };
    let aug = &img[ps..ps + z];
    p += aug.len() as i128 + 1;
    if ver >= 4 {
        p += 2;
    }
    p = uleb(img, p)?.1;
    while byte(img, p)? & 0x80 != 0 {
        p += 1;
    }
    p += 1;
    p = if ver == 1 { p + 1 } else { uleb(img, p)?.1 };
    let mut enc = 0u8;
    if aug.first() == Some(&b'z') {
        p = uleb(img, p)?.1;
        for &ch in &aug[1..] {
            match ch {
                b'R' => {
                    enc = byte(img, p)?;
                    p += 1;
                }
                b'P' => {
                    let pe = byte(img, p)?;
                    p += 1;
                    p += read_enc(img, p, pe, ehs)?.1;
                }
                b'L' => p += 1,
                _ => {}
            }
        }
    }
    Ok(enc)
}

/// `_frame_entries(img, o, ehs)`: [(function start, FDE offset)] from the raw `.eh_frame` records up to its terminator
fn frame_entries(img: &[u8], mut o: i128, ehs: i128) -> R<Vec<(i128, i128)>> {
    let mut cies: HashMap<i128, u8> = HashMap::new();
    let mut out = Vec::new();
    let entry_has_code = img.iter().take(4).any(|&b| b != 0);
    let n = img.len() as i128;
    while o + 8 <= n {
        let length = u32_at(img, o)?;
        let cid = u32_at(img, o + 4)?;
        let end = o + 4 + length;
        if length < 4 || length == 0xFFFF_FFFF || end > n {
            break;
        }
        if cid == 0 {
            cies.insert(o, cie_encoding(img, o, ehs)?);
        } else if let Some(&enc) = cies.get(&(o + 4 - cid))
            && enc != 0xff
        {
            let field = o + 8;
            let (pc, size) = read_enc(img, field, enc, ehs)?;
            let (span, _) = read_enc(img, field + size, enc & 0xf, ehs)?;
            if span > 0 && 0 <= pc && pc < n && pc != field && (pc != 0 || entry_has_code) {
                out.push((pc, o));
            }
        }
        o = end;
    }
    Ok(out)
}

/// `fde_table(img)`: from the header's search table, or the raw `.eh_frame` records
fn fde_table(img: &[u8]) -> R<Vec<(i128, i128)>> {
    let (ehs, ehe) = eh_frame_hdr(img)?;
    if ehs == ehe && ehs != u32_at(img, 4)? {
        return frame_entries(img, ehs, ehs);
    }
    if ehe - ehs < 4 || byte(img, ehs)? != 1 {
        return Ok(vec![]);
    }
    let (penc, cenc, tenc) = (
        byte(img, ehs + 1)?,
        byte(img, ehs + 2)?,
        byte(img, ehs + 3)?,
    );
    let mut o = ehs + 4;
    if cenc == 0xff || tenc == 0xff || tenc == 0 {
        return if penc == 0xff {
            Ok(vec![])
        } else {
            frame_entries(img, read_enc(img, o, penc, ehs)?.0, ehs)
        };
    }
    if penc != 0xff {
        o += read_enc(img, o, penc, ehs)?.1;
    }
    let (n, s) = read_enc(img, o, cenc, ehs)?;
    o += s;
    let mut out = Vec::new();
    let mut k = 0;
    while k < n {
        let (a, s) = read_enc(img, o, tenc, ehs)?;
        o += s;
        let (f, s) = read_enc(img, o, tenc, ehs)?;
        o += s;
        out.push((a, f));
        k += 1;
    }
    Ok(out)
}

/// `fde_ranges(img)`: sorted [(start, end)] of every function the FDEs describe
fn fde_ranges(img: &[u8]) -> R<Vec<(i128, i128)>> {
    let (ehs, _) = eh_frame_hdr(img)?;
    let mut cies: HashMap<i128, u8> = HashMap::new();
    let mut out = Vec::new();
    for (_, f) in fde_table(img)? {
        let cptr = f + 4;
        let cie = cptr - u32_at(img, cptr)?;
        let enc = match cies.get(&cie) {
            Some(&e) => e,
            None => {
                let e = cie_encoding(img, cie, ehs)?;
                cies.insert(cie, e);
                e
            }
        };
        let (st, s) = read_enc(img, f + 8, enc, ehs)?;
        let (ln, _) = read_enc(img, f + 8 + s, enc & 0xf, ehs)?;
        out.push((st, st + ln));
    }
    out.sort();
    Ok(out)
}

// ---- spelunky_assets.py ------------------------------------------------------------------------------------------------------------------

/// `sorted(set(SHADER_PATH.findall(image)))`: `(?<=\0)spel2:/Data/ShadersNX/[A-Za-z0-9_]+\.nvn(?=\0)`
pub fn shader_paths(image: &[u8]) -> Vec<Vec<u8>> {
    let mut out = std::collections::BTreeSet::new();
    for p in memchr::memmem::find_iter(image, PREFIX) {
        if p == 0 || image[p - 1] != 0 {
            continue;
        }
        let s = p + PREFIX.len();
        let n = image[s..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
            .count();
        if n > 0 && image[s + n..].starts_with(b".nvn\0") {
            out.insert(image[p..s + n + 4].to_vec());
        }
    }
    out.into_iter().collect()
}

fn rotate64(v: u64, n: u32) -> u64 {
    v.rotate_left(n)
}

/// `mix_size(key, size)`
pub fn mix_size(key: u64, size: u64) -> u64 {
    let mut v = key ^ size;
    v ^= rotate64(v, 39) ^ rotate64(v, 17);
    v = v.wrapping_mul(0x9E6C63D0676A9A99);
    v ^= (v >> 23) ^ (v >> 51);
    v = v.wrapping_mul(0x9E6D62D06F6A9A9B);
    key ^ v ^ (v >> 23) ^ (v >> 51)
}

/// `chacha(state, double_rounds)`: the rounds alone, with no feed-forward of the input
pub fn chacha(state: &[u8; 64], double_rounds: usize) -> [u8; 64] {
    let mut w = [0u32; 16];
    for (i, x) in w.iter_mut().enumerate() {
        *x = u32::from_le_bytes(state[4 * i..4 * i + 4].try_into().unwrap());
    }
    for _ in 0..double_rounds {
        for stride in 0..2 {
            for column in 0..4 {
                let ix = |row: usize| 4 * row + (column + row * stride) % 4;
                let (a, b, c, d) = (ix(0), ix(1), ix(2), ix(3));
                w[a] = w[a].wrapping_add(w[b]);
                w[d] = (w[d] ^ w[a]).rotate_left(16);
                w[c] = w[c].wrapping_add(w[d]);
                w[b] = (w[b] ^ w[c]).rotate_left(12);
                w[a] = w[a].wrapping_add(w[b]);
                w[d] = (w[d] ^ w[a]).rotate_left(8);
                w[c] = w[c].wrapping_add(w[d]);
                w[b] = (w[b] ^ w[c]).rotate_left(7);
            }
        }
    }
    let mut out = [0u8; 64];
    for (i, x) in w.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_le_bytes());
    }
    out
}

/// `subkey(key, path, tag)`
pub fn subkey(key: u64, path: &[u8], tag: u64) -> [u8; 64] {
    let mut s0 = [0u8; 64];
    s0[..8].copy_from_slice(&key.to_le_bytes());
    s0[8..16].copy_from_slice(&(path.len() as u64).to_le_bytes());
    let mut state = chacha(&s0, 2);
    for block in path.chunks(64) {
        let mut mixed = state;
        for (i, b) in block.iter().rev().enumerate() {
            mixed[i] = state[i] ^ b;
        }
        state = chacha(&mixed, 4);
    }
    let next = chacha(&state, 4);
    let mut q = [0u8; 64];
    for i in 0..8 {
        let a = u64::from_le_bytes(state[8 * i..8 * i + 8].try_into().unwrap());
        let b = u64::from_le_bytes(next[8 * i..8 * i + 8].try_into().unwrap());
        let mut v = a.wrapping_add(b);
        if i == 0 {
            v ^= tag;
        }
        q[8 * i..8 * i + 8].copy_from_slice(&v.to_le_bytes());
    }
    chacha(&q, 4)
}

/// `transform(data, key)`: each 64-byte block XORed with the key's first bytes, reversed
pub fn transform(data: &[u8], key: &[u8; 64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for block in data.chunks(64) {
        let k = &key[..block.len()];
        out.extend(block.iter().zip(k.iter().rev()).map(|(a, b)| a ^ b));
    }
    out
}

/// `read_index(image, start, end)`: (key, {name: (flag offset, stored length)}), (0, {}) unless the records end with two zero words before `end`
/// {hashed name: (flag offset, stored length)}
type Index = HashMap<Vec<u8>, (usize, usize)>;

fn read_index(image: &[u8], mut start: i128, end: i128) -> R<(u64, Index)> {
    let mut key = 0u64;
    let mut entries: HashMap<Vec<u8>, (usize, usize)> = HashMap::new();
    while start + 8 <= end {
        let stored = u32_at(image, start)?;
        let name_size = u32_at(image, start + 4)?;
        if stored == 0 && name_size == 0 {
            return Ok((key, entries));
        }
        let name_at = start + 8;
        let flag_at = name_at + name_size;
        if stored == 0
            || !(0 < name_size && name_size <= 256)
            || flag_at + stored > end.min(image.len() as i128)
            || byte(image, flag_at)? > 1
        {
            break;
        }
        let raw = &image[name_at as usize..flag_at as usize];
        let n = raw.len() - raw.iter().rev().take_while(|&&b| b == 0).count();
        let name = raw[..n].to_vec();
        if name.is_empty() || entries.contains_key(&name) {
            break;
        }
        entries.insert(name, (flag_at as usize, stored as usize));
        key = mix_size(key, stored as u64);
        start = flag_at + stored;
    }
    Ok((0, HashMap::new()))
}

/// `shader_members(image)` with the caller's handling of each member: `each(path, data)` runs for a member before the next one is decoded, as the Python's generator interleaves them
fn shader_members(
    image: &[u8],
    zstd: &dyn Zstd,
    each: &mut dyn FnMut(&str, Vec<u8>) -> Res<()>,
) -> R<()> {
    let paths = shader_paths(image);
    if paths.is_empty() {
        return Ok(());
    }
    let (_, unwind_end) = eh_frame_hdr(image)?;
    let (mut previous_end, mut start, mut end) = (0i128, 0i128, 0i128);
    for (left, right) in fde_ranges(image)? {
        if left >= unwind_end {
            break;
        }
        if left - previous_end > end - start {
            (start, end) = (previous_end, left);
        }
        previous_end = previous_end.max(right);
    }
    let mut resolved = None;
    let mut candidate = (start + 15) & !15;
    while candidate < (start + 0x10000).min(end) {
        let (key, entries) = read_index(image, candidate, end)?;
        candidate += 16;
        if entries.len() < paths.len() {
            continue;
        }
        let hashes: Vec<Vec<u8>> = paths
            .iter()
            .map(|p| transform(p, &subkey(key, p, p.len() as u64)))
            .collect();
        if hashes.iter().all(|h| entries.contains_key(h)) {
            resolved = Some((key, entries, hashes));
            break;
        }
    }
    let Some((key, entries, hashes)) = resolved else {
        return Err(Raise::Value(
            "embedded archive index does not resolve every shader path".into(),
        ));
    };
    for (path, name) in paths.iter().zip(&hashes) {
        let (flag_at, stored) = entries[name];
        let wh = String::from_utf8_lossy(path).into_owned();
        if stored > SHADER_LIMIT {
            return Err(Raise::Value(format!("{wh}: shader member is too large")));
        }
        let mut data = image[flag_at + 1..flag_at + stored].to_vec();
        if image[flag_at] != 0 {
            let tag = (key as u128 + data.len() as u128) & MASK64;
            data = transform(&data, &subkey(key, path, tag as u64));
            data = zstd_frame(&data, zstd, &wh)?;
        }
        each(&wh, data)?;
    }
    Ok(())
}

/// `ZstdDecompressor().decompress(data, max_length=SHADER_LIMIT + 1)` and the checks after it: one whole frame, nothing after it, at most SHADER_LIMIT bytes
fn zstd_frame(data: &[u8], zstd: &dyn Zstd, wh: &str) -> R<Vec<u8>> {
    let bad_len = || Raise::Value(format!("{wh}: invalid shader zstd frame length"));
    if data.is_empty() {
        return Err(bad_len());
    }
    if data.len() < 4 || data[..4] != crate::zstd::ZSTD_MAGIC {
        return Err(Raise::Value(format!(
            "{wh}: invalid shader zstd frame (Unable to decompress Zstandard data: Unknown frame descriptor)"
        )));
    }
    let Some(n) = crate::zstd::frame_len(data, 0).filter(|&n| n <= data.len()) else {
        // a cut frame: the Python decodes what there is, then finds no frame end (a damaged block in the part that is there would be its ZstdError instead)
        return Err(bad_len());
    };
    let out = zstd
        .decompress(&data[..n], None, Some(SHADER_LIMIT + 1))
        .map_err(|e| Raise::Value(format!("{wh}: invalid shader zstd frame ({e})")))?;
    if out.len() > SHADER_LIMIT || n != data.len() {
        return Err(bad_len());
    }
    Ok(out)
}

/// `spelunky_shaders(img, label)` (call it when main holds `spel2:/Data/ShadersNX/`): every member's code area and control section; a `ValueError` of the reader is `red(f'{label}: {error}')`
pub fn spelunky_shaders(img: &[u8], label: &str, zstd: &dyn Zstd) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    let mut each = |path: &str, data: Vec<u8>| -> Res<()> {
        let wh = format!("{label}#{path}");
        field_ok(&data, 0, 4, &wh)?;
        let code_size = u32le(&data, 0)? as usize;
        field_ok(&data, 4 + code_size, 4, &wh)?;
        let stored_ctl = u32le(&data, 4 + code_size)? as usize;
        let code = span(&data, 4, code_size, &wh)?;
        let ctl = span(&data, 8 + code_size, stored_ctl, &wh)?;
        field_ok(ctl, 0x20, 4, &wh)?;
        let size = u32le(ctl, 0x20)? as usize;
        if data.len() != 8 + code_size + stored_ctl || size > stored_ctl {
            red!("{wh}: shader lengths do not fit the member");
        }
        let ctl = &ctl[..size];
        let st = glslc_stage(ctl, code)?;
        let Some(st) = st.filter(|s| matches!(s, St::Vs | St::Ps)) else {
            red!("{wh}: invalid shader stage");
        };
        if let Some(why) = check(st, ctl, code)? {
            red!("{wh}: {why}");
        }
        found.push(Shader::new(wh, st, ctl, code));
        Ok(())
    };
    match shader_members(img, zstd, &mut each) {
        Ok(()) => Ok(found),
        Err(Raise::Value(e)) => red!("{label}: {e}"),
        Err(Raise::Other(f)) => Err(f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(d: &[u8]) -> String {
        use sha2::Digest;
        crate::bytes::hex(&sha2::Sha256::digest(d))
    }

    // values from spelunky_assets.py (2b67b381) on the same inputs
    #[test]
    fn hashes_match_python() {
        assert_eq!(mix_size(0, 0x1234), 0xea596e4f3615afdb);
        assert_eq!(mix_size(0xdeadbeefcafebabe, 77), 0xdb170c07d83940);
        let k = subkey(0x1122334455667788, b"spel2:/Data/ShadersNX/a_b.nvn", 29);
        assert_eq!(
            crate::bytes::hex(&k),
            "c343078c1cb53189c81607d489bdc51903f33466a5fd00170fa1b6a5bb5cef74d4359ff0047850933e1dda6dd9fca6bb898bced0bed8dfd2c7bd4008afc66295"
        );
        let lp = [b"spel2:/Data/ShadersNX/".as_slice(), &[b'x'; 100], b".nvn"].concat();
        assert_eq!(
            sha(&subkey(5, &lp, 7)),
            "f6f7cc90585f33b5f1f1c16997edb5f4d88d82611f90468f6661eb2dd4f8a035"
        );
        let data: Vec<u8> = (0..200u8).collect();
        assert_eq!(
            sha(&transform(&data, &k)),
            "e28b347eeb9451b83461c8c90b4817e1819bbabd47b413d1bea4adca967cbd89"
        );
        let p = b"spel2:/Data/ShadersNX/a_b.nvn";
        let paths = shader_paths(&[b"\0".as_slice(), p, b"\0x\0", p, b"\0"].concat());
        assert_eq!(paths, vec![p.to_vec()]);
        assert!(shader_paths(&[b"x".as_slice(), p, b"\0"].concat()).is_empty());
    }

    fn image(n: usize, runs: &[(usize, &str)]) -> Vec<u8> {
        let mut d = vec![0u8; n];
        for &(o, h) in runs {
            for i in 0..h.len() / 2 {
                d[o + i] = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
            }
        }
        d
    }

    // a module image made up by hand (MOD0, an eh_frame_hdr search table over two FDEs, the archive between them: one stored member with reflection after its control
    // section, one zstd member), and what spelunky_shaders (2b67b381) reads from it
    #[test]
    fn members_match_python() {
        let ok = image(
            9216,
            &[
                (0x4, "10"),
                (0x10, "4d4f4430"),
                (0x20, "f02000003021"),
                (
                    0x80,
                    "3e00000021000000755fe7f3ac4867a80e3cb0eeea67e09a41e7506e5358110eaca58dc1828000000001427fbe2d55014e65359b9e1f5e7f2a545e2a729e84532d3eab1f64f83937fe4825edb7b663c73eee8e37d046b81c4677afe861927dce571463b0167e748d08000021000000cef6e8453411fe3a08a5b8afe5941806cc5b7e185f12ac0af818b87a9544000000000001000078563412",
                ),
                (0x145, "0214"),
                (0x195, "07"),
                (0x215, "8407000034127698"),
                (0x239, "8007"),
                (0x259, "07"),
                (0x91e, "01"),
                (0x999, "5245464c"),
                (0x2100, "011b033b3c0000000200000040dfffff5400000000ffffff68"),
                (
                    0x2140,
                    "1000000000000000017a520004781e011b0000001000000018000000e4deffff2000000000000000100000002c00000090feffff20",
                ),
                (
                    0x2301,
                    "7370656c323a2f446174612f536861646572734e582f625f70732e6e766e00007370656c323a2f446174612f536861646572734e582f615f76732e6e766e",
                ),
            ],
        );
        let got: Vec<String> = spelunky_shaders(&ok, "main", &crate::zstd::Ruzstd)
            .unwrap()
            .iter()
            .map(|s| {
                format!(
                    "{} {} {} {}",
                    s.label,
                    s.st.short(),
                    sha(&s.ctl),
                    sha(&s.code)
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                "main#spel2:/Data/ShadersNX/a_vs.nvn vs de75c50fe4477c99a2b3a59a046026b3180d75e04abb564e1d59206d1d72d4d0 697f5cb4334040a9a696765060c9951ef2fb50dfad8a3a98ad9bbfdf482ca5e2",
                "main#spel2:/Data/ShadersNX/b_ps.nvn ps dd5817f65a8d41fc43e0aac6c8fe72b61092d6a3606cf7626266398143b592c6 10d8a2ed737f65dbcee7d3298896b3c11cee711fefbc0d68d84e82bc09cc1c72",
            ]
        );
        let bad = image(
            9216,
            &[
                (0x4, "10"),
                (0x10, "4d4f4430"),
                (0x20, "f02000003021"),
                (
                    0x80,
                    "3e000000210000005450abbfe943466e0727f1ff9e77a20d5e2478a4082b6b91dd6e65765c3a00000001183ebd45d01db2f0260222b32cc63b2af24c9b5a6687d2d8ad9f7398d5770514453057b456a05c6ca30023b8f5bb6d373b13e33cd710b7b43b5a190c0d88080000210000007e1189b8e34dda7284ea7f41fc9ec469855031095c218a1f342624d972e6000000000001000078563412",
                ),
                (0x145, "0214"),
                (0x195, "07"),
                (0x215, "8007000034127698"),
                (0x239, "8007"),
                (0x259, "07"),
                (0x91e, "01"),
                (0x2100, "011b033b3c0000000200000040dfffff5400000000ffffff68"),
                (
                    0x2140,
                    "1000000000000000017a520004781e011b0000001000000018000000e4deffff2000000000000000100000002c00000090feffff20",
                ),
                (
                    0x2301,
                    "7370656c323a2f446174612f536861646572734e582f625f70732e6e766e00007370656c323a2f446174612f536861646572734e582f615f76732e6e766e",
                ),
            ],
        );
        assert_eq!(
            spelunky_shaders(&bad, "main", &crate::zstd::Ruzstd).unwrap_err(),
            Failure::Red("main#spel2:/Data/ShadersNX/b_ps.nvn: 0x780 bytes at 0x108 lie outside the 0x887 bytes there are".into())
        );
    }
}
