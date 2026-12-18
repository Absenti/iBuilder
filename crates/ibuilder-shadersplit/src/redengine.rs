//! REDengine 3's shader caches (The Witcher 3: Wild Hunt, nxnative a4c82979): `shadernx.cache` (`rdhs_shaders`: records of one zstd frame each, ended by an index and an `RDHS` footer) and
//! `staticshadernx.cache` (`fzlc_shaders`: an `FZLC` header and a table of chunks whose joined zstd frames hold the GLSLC outputs). Read through the file's source, a record or a chunk at a time.
//! REDengine 4's Switch 2 caches (2b67b381, `rdhs_nvn2_shaders`): version 10 material and version 8 static RDHS caches of NVN2 stages; [`cache_kind`] is the `.cache` branch of
//! `scan_file_in` that tells the three apart by their footers.

use crate::bytes::*;
use crate::ctl::{CTL_MAGIC, NVN2_KEY_CTL, St, check, nvn2_ctl, nvn2_stage};
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::{Ctx, Shader};
use crate::source::Source;
use crate::zstd::ZSTD_MAGIC;

pub const RDHS: &[u8] = b"RDHS";
pub const FZLC: &[u8] = b"FZLC";

fn io(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

/// `RDHS + struct.pack('<I', 5)`: REDengine 3 Switch 2 shader cache (material or static)
pub const RDHS_SWITCH2: [u8; 8] = *b"RDHS\x05\0\0\0";
/// `RDHS + struct.pack('<I', 10)`: the footer's last 8 bytes of a REDengine 4 material cache
pub const RDHS_MATERIAL: [u8; 8] = *b"RDHS\x0a\0\0\0";
/// `RDHS + struct.pack('<I', 8)`: bytes -16..-8 of a REDengine 4 static cache
pub const RDHS_STATIC: [u8; 8] = *b"RDHS\x08\0\0\0";

/// What the `.cache` branch of `scan_file_in` makes of a file
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheKind {
    /// not an RDHS cache: the scan goes on
    No,
    /// REDengine 3 texture cache (`HCXT` at -8..-4): skip without reading
    Skip,
    /// REDengine 3 Switch 2 (`RDHS` v5, `rdhs_switch2_shaders`): NVN2 stages, no pairs
    Switch2,
    /// REDengine 4 (`rdhs_nvn2_shaders(d, label, static)`): its shaders, no pairs
    Nvn2 { static_: bool },
    /// REDengine 3 (`rdhs_shaders`)
    Rdhs3,
}

/// The branch of `scan_file_in` for byte 8 = 1 (a REDengine 3 record's flag) or a name ending in `.cache`: the footer distinguishes the RDHS revisions from each other and from unrelated
/// caches (the last 48 bytes: `HCXT` skip, `RDHS_SWITCH2`, `RDHS_MATERIAL` at -8, or `RDHS_STATIC` at -16; else REDengine 3's `RDHS` at -8 when byte 8 is 1 or the file is `shadernx.cache`)
pub fn cache_kind(src: &dyn Source, head: &[u8], rel: &str) -> Res<CacheKind> {
    let flag = sl(head, 8, 9) == [1];
    let is_cache = rel.to_lowercase().ends_with(".cache");
    if !(flag || is_cache) {
        return Ok(CacheKind::No);
    }
    let size = src.len();
    let tail = src.read(size.saturating_sub(48), 48).map_err(io)?;
    let t = tail.len();
    if rel.ends_with(".cache") && t >= 8 && &tail[t - 8..t - 4] == b"HCXT" {
        return Ok(CacheKind::Skip);
    }
    let material = t >= 8 && tail[t - 8..] == RDHS_MATERIAL;
    let static_ = t >= 16 && tail[t - 16..t - 8] == RDHS_STATIC;
    if t >= 8 && tail[t - 8..] == RDHS_SWITCH2 {
        return Ok(CacheKind::Switch2);
    }
    if material || static_ {
        if t < if material { 48 } else { 32 } {
            red!("/{rel}: truncated RDHS footer");
        }
        return Ok(CacheKind::Nvn2 { static_: !material });
    }
    let base = rel.rsplit('/').next().unwrap_or(rel);
    if t >= 8 && &tail[t - 8..t - 4] == RDHS && (flag || base == "shadernx.cache") {
        return Ok(CacheKind::Rdhs3);
    }
    Ok(CacheKind::No)
}

fn rdhs_nvn2_payload<'a>(
    d: &'a [u8],
    payload: usize,
    end: usize,
    wh: &str,
) -> Res<(usize, St, &'a [u8], &'a [u8])> {
    let code_at = payload + 0x30;
    if code_at > end {
        red!("{wh}: truncated shader descriptor");
    }
    let (nk, nc) = (
        u32le(d, payload + 8)? as usize,
        u32le(d, payload + 12)? as usize,
    );
    let entries = u32le(d, payload + 0x2c)? as usize;
    let total_expected = nk
        .checked_add(nc)
        .and_then(|s| entries.checked_mul(3).and_then(|m| s.checked_add(m)));
    if nc < NVN2_KEY_CTL || nk < 4 || total_expected != Some(end - code_at) {
        red!("{wh}: inconsistent payload, code, control or metadata lengths");
    }
    let c = code_at + nk;
    let (code, ctl) = (&d[code_at..c], &d[c..c + nc]);
    if !nvn2_ctl(ctl) || u32le(ctl, 0x30)? as usize != nc {
        red!("{wh}: invalid NVN2 control section");
    }
    let Some(st) = nvn2_stage(ctl, code) else {
        red!("{wh}: unrecognized NVN2 shader stage");
    };
    if matches!(st, St::Vs | St::Hs | St::Ds | St::Gs | St::Ps) && nk < 0x80 {
        red!("{wh}: truncated NVN2 graphics header");
    }
    if let Some(why) = check(st, ctl, code)? {
        red!("{wh}: {why}");
    }
    Ok((c, st, ctl, code))
}

/// `rdhs_switch2_shaders(d, label)`: REDengine 3 Switch 2 (`RDHS` v5): material cache (repeated index offset, zlib payloads) or static cache (raw payloads, 28-byte footer).
pub fn rdhs_switch2_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    if d.len() < 16 {
        field_ok(d, 0, 16, label)?;
    }
    let index = u64le(d, d.len() - 16)?;
    let material = d.len() >= 32 && index == u64le(d, d.len() - 32)?;
    let (end, count) = if material {
        if index == 0 || index > (d.len() - 32) as u64 {
            red!("{label}: invalid material index offset {index:#x}");
        }
        (index as usize, 0usize)
    } else {
        if d.len() < 28 {
            field_ok(d, 0, 28, label)?;
        }
        let end = d.len() - 28;
        field_ok(d, end, 4, label)?;
        let count = u32le(d, end)? as usize;
        if count > end / 20 {
            red!("{label}: invalid static shader count {count}");
        }
        (end, count)
    };
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < end {
        let wh = format!("{label} RDHS record at {at:#x}");
        if material {
            let pos = at + 17;
            if pos > end {
                red!("{wh}: truncated material record header");
            }
            let flag = d[at + 8];
            let raw = u32le(d, at + 9)? as usize;
            let size = u32le(d, at + 13)? as usize;
            if flag != 1 || size == 0 || size > end - pos {
                red!("{wh}: invalid compressed record flag {flag} or length {size}");
            }
            let slice = &d[pos..pos + size];
            let body = if let Ok(z) =
                crate::inflate::run(slice, crate::inflate::Wrap::Zlib, Some(raw + 1))
                && z.eof
                && z.used == slice.len()
                && z.out.len() == raw
            {
                z.out
            } else {
                let z = crate::zlibx::decompress(slice, Some(raw + 1))
                    .map_err(|e| Failure::Red(format!("{wh}: invalid zlib stream ({e})")))?;
                if !z.eof || z.used != slice.len() || z.out.len() != raw {
                    red!("{wh}: zlib stream does not match the declared lengths");
                }
                z.out
            };
            let (_, st, ctl, code) = rdhs_nvn2_payload(&body, 0, raw, &wh)?;
            out.push(Shader::new(format!("{label}#RDHS5@{at:#x}"), st, ctl, code));
            at = pos + size;
        } else {
            let pos = at + 20;
            if pos > end {
                red!("{wh}: truncated static record header");
            }
            let size = u32le(d, at + 16)? as usize;
            if size > end - pos {
                red!("{wh}: payload runs past the static footer");
            }
            let (_, st, ctl, code) = rdhs_nvn2_payload(d, pos, pos + size, &wh)?;
            out.push(Shader::new(format!("{label}#RDHS5@{at:#x}"), st, ctl, code));
            at = pos + size;
        }
    }
    if !material && out.len() != count {
        red!(
            "{label}: read {} static shaders, expected {count}",
            out.len()
        );
    }
    Ok(out)
}

/// `rdhs_nvn2_shaders(d, label, static)`: REDengine 4's Switch 2 shader caches. Each record has a key (8 bytes for static, 16 for material), a u32 payload length, then a 0x30-byte
/// descriptor (the two GPU lengths at +8, the metadata entry count at +0x2c), the NVN2 code and control bytes, and three-byte metadata entries. The version 10 material footer points at
/// the index after the shaders; version 8 static caches put metadata before the shaders and give only their count in the footer, so the first record is found by its control section
pub fn rdhs_nvn2_shaders(d: &[u8], label: &str, static_: bool) -> Res<Vec<Shader>> {
    let (mut at, end, key_size, count);
    if static_ {
        end = d.len().saturating_sub(32);
        field_ok(d, end + 4, 4, label)?;
        let n = u32le(d, end + 4)? as usize;
        if !(0 < n && n <= end / (0x3c + NVN2_KEY_CTL + 4)) {
            red!("{label}: invalid static shader count {n}");
        }
        count = n;
        let magic = [CTL_MAGIC, [0xc9, 0, 0, 0]].concat();
        let (mut from, mut first) = (0usize, None);
        while let Some(c) = find_in(
            d,
            &magic,
            from,
            (end + magic.len()).saturating_sub(NVN2_KEY_CTL),
        ) {
            from = c + magic.len();
            let (nc, nk) = (u32le(d, c + 0x30)? as usize, u32le(d, c + 0x44)? as usize);
            let Some(start) = c.checked_sub(nk + 0x3c) else {
                continue;
            };
            if nc < NVN2_KEY_CTL || nk < 4 {
                continue;
            }
            let (size, code_len, ctl_size) = (
                u32le(d, start + 8)? as usize,
                u32le(d, start + 20)? as usize,
                u32le(d, start + 24)? as usize,
            );
            if (nk, nc) == (code_len, ctl_size)
                && c + nc <= start + 12 + size
                && start + 12 + size <= end
            {
                first = Some(start);
                break;
            }
        }
        let Some(first) = first else {
            red!("{label}: cannot find the first static shader record");
        };
        at = first;
        key_size = 8;
    } else {
        let footer = d.len().saturating_sub(48);
        field_ok(d, footer + 8, 8, label)?;
        let e = u64le(d, footer + 8)?;
        if !(0 < e && e <= footer as u64) {
            red!("{label}: invalid material index offset {e:#x}");
        }
        (at, end, key_size, count) = (0, e as usize, 16, 0);
    }
    let mut out = Vec::new();
    while at < end {
        let wh = format!("{label} RDHS record at {at:#x}");
        let payload = at + key_size + 4;
        if payload + 0x30 > end {
            red!("{wh}: truncated shader descriptor");
        }
        let size = u32le(d, payload - 4)? as usize;
        let nxt = payload + size;
        if nxt > end || size < 0x30 {
            red!("{wh}: inconsistent payload, code, control or metadata lengths");
        }
        let (c, st, ctl, code) = rdhs_nvn2_payload(d, payload, nxt, &wh)?;
        out.push(Shader::new(format!("{label}#RDHS4@{c:#x}"), st, ctl, code));
        at = nxt;
    }
    if static_ && out.len() != count {
        red!(
            "{label}: read {} static shaders, expected {count}",
            out.len()
        );
    }
    Ok(out)
}

/// `rdhs_shaders(path, label)`: from +0, records {u64 hash, u8 1, u32 raw length, u32 stored length, one zstd frame of the stored length}, each frame one whole GLSLC output, up to the
/// index the 16-byte footer {u64 index offset, 'RDHS', u32 version 3} names; the records must end exactly at the index
pub fn rdhs_shaders(cx: &Ctx<'_>, src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let size = src.len();
    if size < 16 {
        // f.seek(size - 16): a negative offset (the footer test now accepts files of 8..15 bytes)
        red!("OSError: [Errno 22] Invalid argument");
    }
    let ft = src.read(size - 16, 16).map_err(io)?;
    let (idx, ver) = (u64le(&ft, 0)?, u32le(&ft, 12)?);
    let magic = &ft[8..12];
    if magic != RDHS || ver != 3 || idx > size - 16 {
        red!(
            "{label}: footer {} version {ver}, index {idx:#x}: not a version 3 RDHS shader cache",
            crate::casc::py_bytes_repr(magic)
        );
    }
    let mut out = Vec::new();
    let (mut pos, mut n) = (0u64, 0usize);
    while pos < idx {
        let wh = format!("{label}: record {n} at {pos:#x}");
        if pos + 17 > idx {
            red!("{wh}: header runs past the index at {idx:#x}");
        }
        let h = src.read(pos + 8, 9).map_err(io)?;
        let (flag, raw, stored) = (h[0], u32le(&h, 1)? as u64, u32le(&h, 5)? as u64);
        let (start, end) = (pos + 17, pos + 17 + stored);
        let frame = if stored >= 4 && end <= idx {
            src.read(start, stored as usize).map_err(io)?
        } else {
            Vec::new()
        };
        if flag != 1 || stored < 4 || end > idx || !starts(&frame, &ZSTD_MAGIC) {
            red!("{wh}: flag {flag}, stored {stored}, not a zstd frame inside the records");
        }
        let blob = match cx.zstd.decompress(&frame, None, None) {
            Ok(b) => b,
            Err(e) => red!("{wh}: invalid zstd frame ({e})"),
        };
        if blob.len() as u64 != raw {
            red!(
                "{wh} decompresses to {} bytes, its header says {raw}",
                blob.len()
            );
        }
        let got = glslc_shaders(&blob, &format!("{label}@{pos:#x}"), false, &[])?;
        if got.is_empty() {
            red!("{wh} holds no whole GLSLC output");
        }
        out.extend(got);
        pos = end;
        n += 1;
    }
    Ok(out)
}

/// `fzlc_shaders(path, label)`: header {'FZLC', u32 chunk count, u32 first chunk's offset}, then per chunk {u32 stored length, u32 raw length, u32 next chunk's offset}; each chunk is one
/// zstd frame, or kept as it is when its two lengths are equal (the DLC stubs). The GLSLC outputs run across chunk boundaries, so the chunks are joined before they are read
pub fn fzlc_shaders(cx: &Ctx<'_>, src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let len = src.len();
    let h = src.read(0, 12).map_err(io)?;
    field_ok(&h, 4, 8, label).map_err(|_| {
        Failure::Red(format!(
            "{label}: 0x8 bytes at 0x4 lie outside the {len:#x} bytes there are"
        ))
    })?;
    let (count, mut at) = (u32le(&h, 4)? as u64, u32le(&h, 8)? as u64);
    if 12 + 12 * count > at || at > len {
        red!("{label}: {count} chunks with data at {at:#x} in {len} bytes");
    }
    let table = src.read(12, (12 * count) as usize).map_err(io)?;
    let mut joined: Vec<u8> = Vec::new();
    for i in 0..count as usize {
        let (stored, raw, nxt) = (
            u32le(&table, 12 * i)? as u64,
            u32le(&table, 12 * i + 4)? as u64,
            u32le(&table, 12 * i + 8)? as u64,
        );
        let wh = format!("{label}: chunk {i} at {at:#x}");
        if stored == 0 {
            if raw != 0 {
                red!("{wh}: {raw} decoded bytes but no stored data");
            }
            continue;
        }
        let end = at + stored;
        if end > len || (i + 1 < count as usize && nxt != end) {
            red!("{wh}: stored {stored}, next {nxt:#x}: inconsistent");
        }
        let mut p = src.read(at, stored as usize).map_err(io)?;
        if stored != raw {
            if !starts(&p, &ZSTD_MAGIC) {
                red!("{wh}: compressed data has no zstd frame header");
            }
            p = match cx.zstd.decompress(&p, None, None) {
                Ok(b) => b,
                Err(e) => red!("{wh}: invalid zstd frame ({e})"),
            };
        }
        if p.len() as u64 != raw {
            red!(
                "{wh} decompresses to {} bytes, its entry says {raw}",
                p.len()
            );
        }
        if joined.len().saturating_add(p.len()) > crate::inflate::MAX_DECODED {
            red!("{}", crate::inflate::cap_error(crate::inflate::MAX_DECODED));
        }
        joined.extend_from_slice(&p);
        at = end;
    }
    glslc_shaders(&joined, label, false, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::*;
    use crate::source::MemSource;

    /// one record: key, payload length, 0x30-byte descriptor, code, control, 3-byte metadata entries
    fn record(d: &mut Vec<u8>, key: usize, seed: u64, st: St, nk: usize, entries: usize) {
        let (ctl, code) = nvn2(seed, st, 0x60 + 8 * (seed as usize % 3), nk);
        d.extend(lcg(seed + 7, key));
        let size = 0x30 + code.len() + ctl.len() + 3 * entries;
        d.extend_from_slice(&(size as u32).to_le_bytes());
        let mut desc = lcg(seed + 8, 0x30);
        put32(&mut desc, 8, code.len() as u32);
        put32(&mut desc, 12, ctl.len() as u32);
        put32(&mut desc, 0x2c, entries as u32);
        d.extend(desc);
        d.extend(code);
        d.extend(ctl);
        d.extend(lcg(seed + 9, 3 * entries));
    }

    fn material(recs: &[(u64, St, usize)]) -> Vec<u8> {
        let mut d = Vec::new();
        for &(seed, st, nk) in recs {
            record(&mut d, 16, seed, st, nk, seed as usize % 4);
        }
        let end = d.len() as u64;
        d.extend(lcg(99, 0x40)); // the index
        let mut footer = vec![0u8; 48];
        footer[8..16].copy_from_slice(&end.to_le_bytes());
        footer[40..48].copy_from_slice(&RDHS_MATERIAL);
        d.extend(footer);
        d
    }

    fn static_cache(recs: &[(u64, St, usize)]) -> Vec<u8> {
        let mut d = lcg(77, 0x123); // metadata before the shaders
        for &(seed, st, nk) in recs {
            record(&mut d, 8, seed, st, nk, 2);
        }
        let mut footer = vec![0u8; 32];
        put32(&mut footer, 4, recs.len() as u32);
        footer[16..24].copy_from_slice(&RDHS_STATIC);
        d.extend(footer);
        d
    }

    #[test]
    fn nvn2_caches() {
        let mut c = Check::default();
        let recs = [(1, St::Vs, 0x100), (2, St::Ps, 0x80), (3, St::Cs, 0x40)];
        let m = material(&recs);
        let s = c.run("rdhsm_ok.bin", &m, |d| {
            rdhs_nvn2_shaders(d, "/rdhsm_ok.bin", false)
        });
        assert_eq!(s.lines().count(), 3);
        let st = static_cache(&recs);
        let s = c.run("rdhss_ok.bin", &st, |d| {
            rdhs_nvn2_shaders(d, "/rdhss_ok.bin", true)
        });
        assert_eq!(s.lines().count(), 3);
        let mut bad = st.clone();
        let n = bad.len();
        put32(&mut bad, n - 28, 4); // one shader more than there are
        c.run("rdhss_count.bin", &bad, |d| {
            rdhs_nvn2_shaders(d, "/rdhss_count.bin", true)
        });
        let short = material(&[(4, St::Ps, 0x40)]); // a graphics code area under 0x80 bytes
        c.run("rdhsm_short.bin", &short, |d| {
            rdhs_nvn2_shaders(d, "/rdhsm_short.bin", false)
        });
        let mut bad = m.clone();
        put32(&mut bad, 16, 0x1234); // the first payload length
        c.run("rdhsm_len.bin", &bad, |d| {
            rdhs_nvn2_shaders(d, "/rdhsm_len.bin", false)
        });
        let mut bad = m.clone();
        let n = bad.len();
        bad[n - 40..n - 32].copy_from_slice(&(n as u64).to_le_bytes());
        c.run("rdhsm_index.bin", &bad, |d| {
            rdhs_nvn2_shaders(d, "/rdhsm_index.bin", false)
        });
        let mut none = static_cache(&[]);
        let n = none.len();
        put32(&mut none, n - 28, 1);
        c.run("rdhss_none.bin", &none, |d| {
            rdhs_nvn2_shaders(d, "/rdhss_none.bin", true)
        });
    }

    #[test]
    fn cache_kinds() {
        let kind = |name: &str, d: &[u8]| {
            dump(name, d);
            cache_kind(&MemSource(d), &d[..d.len().min(16)], name).map_err(|e| e.to_string())
        };
        let m = material(&[(1, St::Vs, 0x100)]);
        assert_eq!(
            kind("cache_m.cache", &m),
            Ok(CacheKind::Nvn2 { static_: false })
        );
        let s = static_cache(&[(1, St::Vs, 0x100)]);
        assert_eq!(
            kind("cache_s.cache", &s),
            Ok(CacheKind::Nvn2 { static_: true })
        );
        // byte 8 is 1: the branch runs whatever the name
        let mut s1 = s.clone();
        s1[8] = 1;
        assert_eq!(
            kind("cache_s1.bin", &s1),
            Ok(CacheKind::Nvn2 { static_: true })
        );
        assert_eq!(kind("cache_other.bin", &s), Ok(CacheKind::No));
        let mut tiny = vec![0u8; 12];
        tiny[4..12].copy_from_slice(&RDHS_MATERIAL);
        assert_eq!(
            kind("cache_tiny.cache", &tiny),
            Err("/cache_tiny.cache: truncated RDHS footer".into())
        );
        let mut r3 = vec![1u8; 40];
        r3[32..36].copy_from_slice(RDHS);
        r3[36..40].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(kind("cache_r3.bin", &r3), Ok(CacheKind::Rdhs3));
        r3[8] = 0;
        assert_eq!(kind("cache_r3b.cache", &r3), Ok(CacheKind::No));
        assert_eq!(kind("cache_shadernx.cache", &r3), Ok(CacheKind::No));
    }
}
