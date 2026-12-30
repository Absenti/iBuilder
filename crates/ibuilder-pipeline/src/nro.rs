//! The NRO modules a game loads at run time (`nn::ro::LoadModule`): port of `dm/tools/nro_collect.py`.
//!
//! The game's NRR files (RomFS `.nrr/*.nrr`) list the SHA-256 of every NRO it may load; the engine maps the NROs `nro.tsv` lists and finds the one a
//! `LoadModule` call hands it by its SHA-256 and size. This module finds them in the RomFS — loose `.nro` files, `.nrolz` (NERD Hagi LZ4),
//! `.nro.zs`/`.nro.zst` (Zstandard, dictionaries from `Pack/ZsDic.pack.zs` included), `.snro`/`.nro.szs` (Yaz0), and `.dtz` (zlib Hovercraft archives) — and
//! writes `<dir>/nro<i>.nro` plus `<dir>/nro.tsv` (`# name\tsha256\tsize\tnrr\twhere`, rows in hash order).

use crate::adapters::RomfsFile;
use flate2::read::ZlibDecoder;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

/// The name of the table the engine reads in the module folder.
pub const NRO_TSV: &str = "nro.tsv";

/// The header line `nro_collect.py` writes.
pub const NRO_TSV_HEADER: &str = "# name\tsha256\tsize\tnrr\twhere";

/// Zstandard frame magic.
pub const ZSTD_MAGIC: &[u8; 4] = b"\x28\xb5\x2f\xfd";
/// Zstandard dictionary magic.
pub const ZDICT_MAGIC: &[u8; 4] = b"\x37\xa4\x30\xec";
/// Yaz0 stream magic.
pub const YAZ0_MAGIC: &[u8; 4] = b"Yaz0";
/// Super Smash Bros. Ultimate `data.arc` header magic (`0xABCDEF9876543210` LE).
pub const SMASH_ARC_MAGIC: &[u8; 8] = &0xABCD_EF98_7654_3210u64.to_le_bytes();

const LZ4_MAX_RATIO: usize = 255;
const YAZ0_MAX_RATIO: usize = 91;
const MAX_NRO_SIZE: usize = 1 << 30;
const MAX_COMPRESSED_FILE: u64 = 512 << 20;
const MAX_SMASH_TABLE_SIZE: usize = 256 << 20;

/// Optional zstd decompressor callback: `(frame, optional_raw_dict) -> Result<Option<decompressed>, err>`.
/// Returning `Ok(None)` signals that no zstd decoder is available in this build.
pub type ZstdFn<'a> =
    &'a dyn Fn(&[u8], Option<&[u8]>) -> std::result::Result<Option<Vec<u8>>, String>;

/// The SHA-256 hashes an NRR file registers (empty when `d` is not an NRR). Version 1 (`d[5] == 1`, the Switch 2's) has its table at 0x4c0, version 0 at 0x340.
pub fn nrr_hashes(d: &[u8]) -> Vec<[u8; 32]> {
    if d.len() < 8 || &d[..4] != b"NRR0" {
        return Vec::new();
    }
    let at = if d[5] == 1 { 0x4c0 } else { 0x340 };
    let Some(h) = d.get(at..at + 8) else {
        return Vec::new();
    };
    let off = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
    let cnt = u32::from_le_bytes(h[4..].try_into().unwrap()) as usize;
    (0..cnt)
        .map_while(|i| {
            let o = off.checked_add(i.checked_mul(32)?)?;
            d.get(o..o.checked_add(32)?).map(|s| s.try_into().unwrap())
        })
        .collect()
}

/// An NRO header's total size (`head` holds at least its first 0x40 bytes), or `None` when the bytes are not one.
pub fn nro_size(head: &[u8]) -> Option<u64> {
    if head.len() < 0x40 || &head[0x10..0x14] != b"NRO0" {
        return None;
    }
    let n = u32::from_le_bytes(head[0x18..0x1c].try_into().unwrap()) as u64;
    (0x40 < n && n < 1 << 30).then_some(n)
}

/// Return the zstd dictionary ID named in a frame header, or 0 when absent or truncated.
pub fn zs_dict_id(data: &[u8]) -> u32 {
    if data.len() <= 5 || &data[..4] != ZSTD_MAGIC {
        return 0;
    }
    let fhd = data[4];
    let size = [0usize, 1, 2, 4][(fhd & 3) as usize];
    let offset = 6 - (((fhd >> 5) & 1) as usize);
    if size == 0 || offset + size > data.len() {
        return 0;
    }
    let mut buf = [0u8; 4];
    buf[..size].copy_from_slice(&data[offset..offset + size]);
    u32::from_le_bytes(buf)
}

/// Extract `{dict_id: raw_dict}` from a SARC archive of `*.zsdic` files (`Pack/ZsDic.pack.zs`).
pub fn sarc_zs_dicts(data: &[u8]) -> std::result::Result<HashMap<u32, Vec<u8>>, String> {
    if data.len() < 0x14 || &data[..4] != b"SARC" {
        return Err("not a SARC archive".into());
    }
    let le = match &data[6..8] {
        b"\xff\xfe" => true,
        b"\xfe\xff" => false,
        bom => {
            return Err(format!(
                "invalid SARC byte-order mark {:02x}{:02x}",
                bom[0], bom[1]
            ));
        }
    };
    let rd16 = |o: usize| -> u16 {
        let b: [u8; 2] = data[o..o + 2].try_into().unwrap();
        if le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let rd32 = |o: usize| -> u32 {
        let b: [u8; 4] = data[o..o + 4].try_into().unwrap();
        if le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let hdr_sz = rd16(4) as usize;
    let data_off = rd32(12) as usize;
    if hdr_sz < 0x14 || hdr_sz + 12 > data.len() || &data[hdr_sz..hdr_sz + 4] != b"SFAT" {
        return Err("invalid SARC SFAT header".into());
    }
    let count = rd16(hdr_sz + 6) as usize;
    let names = hdr_sz
        .checked_add(12)
        .and_then(|v| v.checked_add(count.checked_mul(16)?))
        .and_then(|v| v.checked_add(8))
        .ok_or_else(|| "SARC entry count overflow".to_string())?;
    if !(names <= data_off && data_off <= data.len()) {
        return Err(format!(
            "SARC data at {data_off:#x}, entries end at {names:#x}, archive len {:#x}",
            data.len()
        ));
    }
    let mut out = HashMap::new();
    let payload_len = data.len() - data_off;
    for i in 0..count {
        let e = hdr_sz + 12 + 16 * i;
        let start = rd32(e + 8) as usize;
        let end = rd32(e + 12) as usize;
        if !(start <= end && end <= payload_len) {
            return Err(format!(
                "SARC member {i} ({start:#x}..{end:#x}) outside payload ({payload_len:#x})"
            ));
        }
        let member = &data[data_off + start..data_off + end];
        if member.len() >= 8 && &member[..4] == ZDICT_MAGIC {
            let id = u32::from_le_bytes(member[4..8].try_into().unwrap());
            out.insert(id, member.to_vec());
        }
    }
    Ok(out)
}

/// Decode one raw LZ4 block into `expected_size` bytes with ratio-based bomb protection.
pub fn lz4_block(src: &[u8], expected_size: usize) -> std::result::Result<Vec<u8>, String> {
    if expected_size == 0 {
        return if src.is_empty() {
            Ok(Vec::new())
        } else {
            Err("non-empty LZ4 block for zero output".into())
        };
    }
    if expected_size >= MAX_NRO_SIZE {
        return Err(format!("LZ4 block size {expected_size:#x} exceeds limit"));
    }
    if src.is_empty() || expected_size > src.len().saturating_mul(LZ4_MAX_RATIO) {
        return Err(format!(
            "LZ4 block of {} bytes would expand to {expected_size} (exceeds {LZ4_MAX_RATIO}:1)",
            src.len()
        ));
    }
    let mut out = Vec::with_capacity(expected_size);
    let mut si = 0usize;
    while si < src.len() {
        let token = src[si];
        si += 1;
        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                if si >= src.len() {
                    return Err("truncated LZ4 literal length".into());
                }
                let b = src[si];
                si += 1;
                lit_len = lit_len
                    .checked_add(b as usize)
                    .ok_or_else(|| "LZ4 literal length overflow".to_string())?;
                if b != 255 {
                    break;
                }
            }
        }
        let lit_end = si
            .checked_add(lit_len)
            .ok_or_else(|| "LZ4 literal end overflow".to_string())?;
        if lit_end > src.len() {
            return Err("truncated LZ4 literals".into());
        }
        if out.len().saturating_add(lit_len) > expected_size {
            return Err("LZ4 literals exceed expected size".into());
        }
        out.extend_from_slice(&src[si..lit_end]);
        si = lit_end;
        if si == src.len() {
            break;
        }
        if si + 2 > src.len() {
            return Err("truncated LZ4 match offset".into());
        }
        let offset = u16::from_le_bytes([src[si], src[si + 1]]) as usize;
        si += 2;
        if offset == 0 || offset > out.len() {
            return Err(format!(
                "invalid LZ4 match offset {offset} at output {}",
                out.len()
            ));
        }
        let mut match_len = (token & 0x0f) as usize + 4;
        if (token & 0x0f) == 15 {
            loop {
                if si >= src.len() {
                    return Err("truncated LZ4 match length".into());
                }
                let b = src[si];
                si += 1;
                match_len = match_len
                    .checked_add(b as usize)
                    .ok_or_else(|| "LZ4 match length overflow".to_string())?;
                if b != 255 {
                    break;
                }
            }
        }
        if out.len().saturating_add(match_len) > expected_size {
            return Err("LZ4 match exceeds expected size".into());
        }
        let start = out.len() - offset;
        for i in 0..match_len {
            let b = out[start + (i % offset)];
            out.push(b);
        }
    }
    if out.len() != expected_size {
        return Err(format!(
            "LZ4 decoded {:#x} bytes, expected {expected_size:#x}",
            out.len()
        ));
    }
    Ok(out)
}

/// Decode one Yaz0 stream with ratio-based bomb protection.
pub fn yaz0_decompress(data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if data.len() < 16 || &data[..4] != YAZ0_MAGIC {
        return Err("not a Yaz0 stream".into());
    }
    let size = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    if size == 0 {
        return Ok(Vec::new());
    }
    if size >= MAX_NRO_SIZE {
        return Err(format!("Yaz0 size {size:#x} exceeds limit"));
    }
    if size > (data.len() - 16).saturating_mul(YAZ0_MAX_RATIO) {
        return Err(format!(
            "Yaz0 stream of {} bytes would expand to {size} (exceeds {YAZ0_MAX_RATIO}:1)",
            data.len()
        ));
    }
    let mut out = Vec::with_capacity(size);
    let mut si = 16usize;
    while out.len() < size {
        if si >= data.len() {
            return Err(format!(
                "truncated Yaz0 stream at {:#x}/{size:#x}",
                out.len()
            ));
        }
        let mut hdr = data[si];
        si += 1;
        for _ in 0..8 {
            if out.len() >= size {
                break;
            }
            if hdr & 0x80 != 0 {
                if si >= data.len() {
                    return Err(format!(
                        "truncated Yaz0 literal at {:#x}/{size:#x}",
                        out.len()
                    ));
                }
                out.push(data[si]);
                si += 1;
            } else {
                if si + 2 > data.len() {
                    return Err(format!(
                        "truncated Yaz0 back-reference at {:#x}/{size:#x}",
                        out.len()
                    ));
                }
                let (b1, b2) = (data[si], data[si + 1]);
                si += 2;
                let dist = ((((b1 & 0x0f) as usize) << 8) | (b2 as usize)) + 1;
                let ln = if (b1 >> 4) != 0 {
                    (b1 >> 4) as usize + 2
                } else {
                    if si >= data.len() {
                        return Err(format!(
                            "truncated Yaz0 extended length at {:#x}/{size:#x}",
                            out.len()
                        ));
                    }
                    let ext = data[si] as usize + 0x12;
                    si += 1;
                    ext
                };
                if dist > out.len() {
                    return Err(format!(
                        "Yaz0 back-reference distance {dist} past output {}",
                        out.len()
                    ));
                }
                if out.len().saturating_add(ln) > size {
                    return Err(format!("Yaz0 decoded past expected size {size:#x}"));
                }
                let start = out.len() - dist;
                for i in 0..ln {
                    let b = out[start + (i % dist)];
                    out.push(b);
                }
            }
            hdr <<= 1;
        }
    }
    if out.len() != size {
        return Err(format!(
            "Yaz0 decoded {:#x} bytes, expected {size:#x}",
            out.len()
        ));
    }
    Ok(out)
}

/// Decompress a zlib-compressed Hovercraft `.dtz` archive, bounded to `MAX_NRO_SIZE`.
fn read_dtz(raw: &[u8]) -> Option<Vec<u8>> {
    let mut dec = ZlibDecoder::new(raw);
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match dec.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > MAX_NRO_SIZE {
                    return None;
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(_) => return None,
        }
    }
    // Reject trailing unconsumed bytes (matches `dec.eof and not dec.unused_data` in hovercraft.py)
    if dec.total_in() as usize != raw.len() {
        return None;
    }
    Some(out)
}

// ---- Super Smash Bros. Ultimate data.arc (smash_arc.py) ----

/// One current file entry in a Super Smash Bros. Ultimate `data.arc` archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmashArcEntry {
    pub path: u64,
    pub at: u64,
    pub stored: u32,
    pub size: u32,
    pub ext: u64,
}

/// Smash ARC Hash40: IEEE CRC-32 of `s` in the low 32 bits, byte length in bits 32..40.
pub fn hash40(s: &str) -> u64 {
    let mut crc = 0xffff_ffffu32;
    for &b in s.as_bytes() {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    ((!crc) as u64) | ((s.len() as u64) << 32)
}

enum SmashArcErr {
    NeedsZstd,
    Invalid(String),
    Io(std::io::Error),
}

fn rd_u32(fs: &[u8], at: u64) -> std::result::Result<u64, SmashArcErr> {
    let a = usize::try_from(at).unwrap_or(usize::MAX);
    let Some(s) = fs.get(a..a.saturating_add(4)) else {
        return Err(SmashArcErr::Invalid(format!(
            "truncated Smash ARC table at {at:#x}"
        )));
    };
    Ok(u32::from_le_bytes(s.try_into().unwrap()) as u64)
}

fn rd_u64(fs: &[u8], at: u64) -> std::result::Result<u64, SmashArcErr> {
    let a = usize::try_from(at).unwrap_or(usize::MAX);
    let Some(s) = fs.get(a..a.saturating_add(8)) else {
        return Err(SmashArcErr::Invalid(format!(
            "truncated Smash ARC table at {at:#x}"
        )));
    };
    Ok(u64::from_le_bytes(s.try_into().unwrap()))
}

fn read_range(f: &RomfsFile, start: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let mut off = start;
    let mut rem = len;
    while rem > 0 {
        let want = CHUNK.min(rem);
        let b = f.read(off, want)?;
        if b.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("{} ends at {off:#x}", f.path),
            ));
        }
        out.extend_from_slice(&b);
        off += b.len() as u64;
        rem -= b.len();
    }
    Ok(out)
}

fn smash_arc_v1_files(
    fs: &[u8],
    file_off: u64,
    archive_size: u64,
    regions: bool,
    label: &str,
) -> std::result::Result<Vec<SmashArcEntry>, SmashArcErr> {
    if fs.len() < 0x68 {
        return Err(SmashArcErr::Invalid(format!(
            "{label}: truncated launch file system header"
        )));
    }
    let c = |i: u64| rd_u32(fs, 4 * i);
    let (size, ndir, noff, ndata, nchild, ninfo, noff2, ndata2, a, b) = (
        c(0)?,
        c(1)?,
        c(2)?,
        c(4)?,
        c(6)?,
        c(7)?,
        c(8)?,
        c(9)?,
        c(10)?,
        c(11)?,
    );
    if size != fs.len() as u64 || (a, b) != (0x10, 0x10) {
        return Err(SmashArcErr::Invalid(format!(
            "{label}: unknown uncompressed file system layout"
        )));
    }
    let nregion = fs[0x30] as u64;
    let part1 = rd_u32(fs, 0x38)?;
    let part2 = rd_u32(fs, 0x3c)?;
    let music = rd_u32(fs, 0x40)?;
    let dirs = 0x68u64
        .saturating_add(part1.saturating_mul(20))
        .saturating_add(part2.saturating_mul(4))
        .saturating_add(music.saturating_mul(16))
        .saturating_add(nregion.saturating_mul(12));
    let offsets = dirs.saturating_add(ndir.saturating_mul(0x34));
    let infos = offsets
        .saturating_add(noff.saturating_add(noff2).saturating_mul(0x1c))
        .saturating_add(nchild.saturating_mul(8));
    let data = infos.saturating_add(ninfo.saturating_mul(40));
    if data.saturating_add(ndata.saturating_add(ndata2).saturating_mul(16)) > size {
        return Err(SmashArcErr::Invalid(format!(
            "{label}: launch file system tables exceed their declared size"
        )));
    }
    let mut shared_dirs = HashMap::<u64, u64>::new();
    for di in noff..noff.saturating_add(noff2) {
        let start = rd_u32(fs, offsets + di * 0x1c + 16)?;
        let count = rd_u32(fs, offsets + di * 0x1c + 20)?;
        if start.saturating_add(count) > ndata2 {
            return Err(SmashArcErr::Invalid(format!(
                "{label}: launch shared directory range out of bounds"
            )));
        }
        for index in start..start + count {
            if shared_dirs.insert(index, di).is_some() {
                return Err(SmashArcErr::Invalid(format!(
                    "{label}: overlapping launch shared directory ranges"
                )));
            }
        }
    }
    let read_info = |idx: u64| -> std::result::Result<[u64; 10], SmashArcErr> {
        let mut r = [0u64; 10];
        for (j, slot) in r.iter_mut().enumerate() {
            *slot = rd_u32(fs, infos + 40 * idx + 4 * j as u64)?;
        }
        Ok(r)
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::<u64>::new();
    for i in 0..ninfo {
        let original = read_info(i)?;
        let mut info = original;
        let mut visited = std::collections::HashSet::new();
        visited.insert(i);
        while (info[9] & 0x0030_0000) == 0x0030_0000 {
            if info[8] >= ndata + ndata2 {
                return Err(SmashArcErr::Invalid(format!(
                    "{label}: launch redirect data index out of bounds"
                )));
            }
            let target = rd_u32(fs, data + 16 * info[8] + 12)? & 0x00ff_ffff;
            if target >= ninfo || !visited.insert(target) {
                return Err(SmashArcErr::Invalid(format!(
                    "{label}: invalid or cyclic launch file redirect"
                )));
            }
            info = read_info(target)?;
        }
        let di = info[1] >> 8;
        if di >= ndir {
            return Err(SmashArcErr::Invalid(format!(
                "{label}: launch directory index out of bounds"
            )));
        }
        let oi = rd_u32(fs, dirs + di * 0x34 + 4)? >> 8;
        let regional = info[3] >> 8;
        if regional != 0 && nregion == 0 {
            return Err(SmashArcErr::Invalid(format!(
                "{label}: launch regional file with zero regions"
            )));
        }
        let reg_count = if regions && regional != 0 { nregion } else { 1 };
        for region in 0..reg_count {
            let mut doi = if regional != 0 { oi + 1 + region } else { oi };
            let fdi = if regional != 0 {
                regional + region
            } else {
                info[8]
            };
            if doi >= noff + noff2 || fdi >= ndata + ndata2 {
                return Err(SmashArcErr::Invalid(format!(
                    "{label}: launch file data index out of bounds"
                )));
            }
            let mut off = rd_u32(fs, data + fdi * 16)?;
            let mut stored = rd_u32(fs, data + fdi * 16 + 4)?;
            let mut raw = rd_u32(fs, data + fdi * 16 + 8)?;
            let flags = rd_u32(fs, data + fdi * 16 + 12)?;
            if (flags & 0x0800_0000) != 0 {
                let shared = flags & 0x00ff_ffff;
                let Some(&sdoi) = shared_dirs.get(&shared) else {
                    return Err(SmashArcErr::Invalid(format!(
                        "{label}: launch shared data index out of bounds"
                    )));
                };
                doi = sdoi;
                off = rd_u32(fs, data + (ndata + shared) * 16)?;
                stored = rd_u32(fs, data + (ndata + shared) * 16 + 4)?;
                raw = rd_u32(fs, data + (ndata + shared) * 16 + 8)?;
            }
            let Some(at) = file_off
                .checked_add(rd_u64(fs, offsets + doi * 0x1c)?)
                .and_then(|v| v.checked_add(off.checked_mul(4)?))
            else {
                return Err(SmashArcErr::Invalid(format!(
                    "{label}: launch file data offset overflow"
                )));
            };
            if at.checked_add(stored).is_none_or(|e| e > archive_size) {
                return Err(SmashArcErr::Invalid(format!(
                    "{label}: launch file data exceeds the archive"
                )));
            }
            if stored == 0 || !seen.insert(at) {
                continue;
            }
            out.push(SmashArcEntry {
                path: original[0] | ((original[1] & 0xff) << 32),
                at,
                stored: stored as u32,
                size: raw as u32,
                ext: original[2] | ((original[3] & 0xff) << 32),
            });
        }
    }
    out.sort_by_key(|e| e.at);
    Ok(out)
}

fn smash_arc_files_inner(
    f: &RomfsFile,
    zstd: Option<ZstdFn<'_>>,
    regions: bool,
) -> std::result::Result<Option<Vec<SmashArcEntry>>, SmashArcErr> {
    if f.len < 0x38 {
        return Ok(None);
    }
    let h = f.read(0, 0x38).map_err(SmashArcErr::Io)?;
    if h.len() < 0x38 || &h[..8] != SMASH_ARC_MAGIC {
        return Ok(None);
    }
    let file_off = rd_u64(&h, 0x10)?;
    let fs_off = rd_u64(&h, 0x20)?;
    let archive_size = f.len;
    if fs_off.saturating_add(16) > archive_size {
        return Err(SmashArcErr::Invalid(format!(
            "{}: file system table offset exceeds the archive",
            f.path
        )));
    }
    let th = f.read(fs_off, 16).map_err(SmashArcErr::Io)?;
    if th.len() < 16 {
        return Err(SmashArcErr::Invalid(format!(
            "{}: truncated file system table header",
            f.path
        )));
    }
    let marker = rd_u32(&th, 0)?;
    let size = rd_u32(&th, 4)?;
    let stored = rd_u32(&th, 8)?;
    if marker != 0x10 {
        if marker < 0x68
            || marker as usize > MAX_SMASH_TABLE_SIZE
            || fs_off.saturating_add(marker) > archive_size
        {
            return Err(SmashArcErr::Invalid(format!(
                "{}: invalid uncompressed file system size",
                f.path
            )));
        }
        let fs = read_range(f, fs_off, marker as usize).map_err(SmashArcErr::Io)?;
        return smash_arc_v1_files(&fs, file_off, archive_size, regions, &f.path).map(Some);
    }
    if stored as usize > MAX_SMASH_TABLE_SIZE
        || size as usize > MAX_SMASH_TABLE_SIZE
        || fs_off.saturating_add(16).saturating_add(stored) > archive_size
    {
        return Err(SmashArcErr::Invalid(format!(
            "{}: compressed file system table exceeds bounds",
            f.path
        )));
    }
    let Some(zstd_fn) = zstd else {
        return Err(SmashArcErr::NeedsZstd);
    };
    let raw = read_range(f, fs_off + 16, stored as usize).map_err(SmashArcErr::Io)?;
    let fs = match zstd_fn(&raw, None) {
        Ok(Some(v)) => v,
        Ok(None) => return Err(SmashArcErr::NeedsZstd),
        Err(e) => {
            return Err(SmashArcErr::Invalid(format!(
                "{}: file system table zstd decode failed: {e}",
                f.path
            )));
        }
    };
    if fs.len() as u64 != size {
        return Err(SmashArcErr::Invalid(format!(
            "{}: file system table inflates to {:#x} bytes, its header says {size:#x}",
            f.path,
            fs.len()
        )));
    }
    let c = |i: u64| rd_u32(&fs, 4 * i);
    let (tsize, n_paths, n_idx, n_dirs, n_off1, n_hfold, n_info, n_sub, n_data, n_off2, n_data2) = (
        c(0)?,
        c(1)?,
        c(2)?,
        c(3)?,
        c(4)?,
        c(5)?,
        c(6)?,
        c(7)?,
        c(8)?,
        c(9)?,
        c(10)?,
    );
    let _ = c(11)?;
    let x = |i: u64| rd_u32(&fs, 0x3c + 4 * i);
    let (version, extra_dirs, extra_files, extra_f2d) = (x(0)?, x(1)?, x(2)?, x(5)?);
    let _ = x(6)?;
    if fs.len() <= 0x38 {
        return Err(SmashArcErr::Invalid(format!(
            "{}: truncated v2 file system header",
            f.path
        )));
    }
    let nreg = fs[0x38] as u64;
    let mut o = 0x58 + nreg * 12;
    let (qd, sh, sfi, soe) = (
        rd_u32(&fs, o)?,
        rd_u32(&fs, o + 4)?,
        rd_u32(&fs, o + 8)?,
        rd_u32(&fs, o + 12)?,
    );
    o = o
        .saturating_add(16)
        .saturating_add(qd.saturating_mul(12))
        .saturating_add(sh.saturating_mul(20))
        .saturating_add(sfi.saturating_mul(4))
        .saturating_add(soe.saturating_mul(16));
    let (groups, buckets) = (rd_u32(&fs, o)?, rd_u32(&fs, o + 4)?);
    o = o
        .saturating_add(8)
        .saturating_add(buckets.saturating_mul(8))
        .saturating_add(groups.saturating_mul(8));
    let p = o;
    o = o.saturating_add(n_paths.saturating_mul(32));
    let idx = o;
    o = o
        .saturating_add(n_idx.saturating_mul(8))
        .saturating_add(n_dirs.saturating_mul(8 + 0x34));
    let dof = o;
    let n_do = n_off1.saturating_add(n_off2).saturating_add(extra_dirs);
    o = o
        .saturating_add(n_do.saturating_mul(0x1c))
        .saturating_add(n_hfold.saturating_mul(8));
    let fi = o;
    let n_fi = n_info.saturating_add(n_data2).saturating_add(extra_files);
    o = o.saturating_add(n_fi.saturating_mul(16));
    let f2d = o;
    let n_f2d = n_sub.saturating_add(n_data2).saturating_add(extra_f2d);
    o = o.saturating_add(n_f2d.saturating_mul(12));
    let fd = o;
    let n_fd = n_data.saturating_add(n_data2).saturating_add(extra_files);
    o = o.saturating_add(n_fd.saturating_mul(16));
    if o > tsize || tsize > fs.len() as u64 {
        return Err(SmashArcErr::Invalid(format!(
            "{}: version {version:#x}: unexpected file system table layout (ends at {o:#x} of {tsize:#x})",
            f.path
        )));
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::<u64>::new();
    for i in 0..n_paths {
        let (cr, w) = (rd_u32(&fs, p + 32 * i)?, rd_u32(&fs, p + 32 * i + 4)?);
        let k = w >> 8;
        if k >= n_idx {
            continue;
        }
        let fii = rd_u32(&fs, idx + 8 * k + 4)?;
        if fii >= n_fi {
            continue;
        }
        let (f2d0, flags) = (
            rd_u32(&fs, fi + 16 * fii + 8)?,
            rd_u32(&fs, fi + 16 * fii + 12)?,
        );
        let n = if regions && (flags & 0x8000) != 0 {
            nreg
        } else {
            1
        };
        for f2di in f2d0..f2d0.saturating_add(n) {
            if f2di >= n_f2d {
                break;
            }
            let (doi, fdi) = (
                rd_u32(&fs, f2d + 12 * f2di)?,
                rd_u32(&fs, f2d + 12 * f2di + 4)?,
            );
            if doi >= n_do || fdi >= n_fd {
                continue;
            }
            let (off_in, csz, usz) = (
                rd_u32(&fs, fd + 16 * fdi)?,
                rd_u32(&fs, fd + 16 * fdi + 4)?,
                rd_u32(&fs, fd + 16 * fdi + 8)?,
            );
            let Some(at) = file_off
                .checked_add(rd_u64(&fs, dof + 0x1c * doi)?)
                .and_then(|v| v.checked_add(off_in.checked_mul(4)?))
            else {
                continue;
            };
            if csz == 0 || !seen.insert(at) {
                continue;
            }
            let (ec, ew) = (rd_u32(&fs, p + 32 * i + 8)?, rd_u32(&fs, p + 32 * i + 12)?);
            out.push(SmashArcEntry {
                path: cr | ((w & 0xff) << 32),
                at,
                stored: csz as u32,
                size: usz as u32,
                ext: ec | ((ew & 0xff) << 32),
            });
        }
    }
    out.sort_by_key(|e| e.at);
    Ok(Some(out))
}

/// Public entry point to inspect current entries of a Super Smash Bros. Ultimate `data.arc` file.
pub fn smash_arc_entries(
    f: &RomfsFile,
    zstd: Option<ZstdFn<'_>>,
    regions: bool,
) -> std::result::Result<Option<Vec<SmashArcEntry>>, String> {
    match smash_arc_files_inner(f, zstd, regions) {
        Ok(v) => Ok(v),
        Err(SmashArcErr::NeedsZstd) => {
            Err("zstd decoder required for compressed Smash ARC table".into())
        }
        Err(SmashArcErr::Invalid(m)) => Err(m),
        Err(SmashArcErr::Io(e)) => Err(e.to_string()),
    }
}

fn smash_arc_read(
    f: &RomfsFile,
    e: &SmashArcEntry,
    zstd: Option<ZstdFn<'_>>,
) -> std::result::Result<Vec<u8>, SmashArcErr> {
    let stored = e.stored as usize;
    if stored > MAX_NRO_SIZE
        || e.at
            .checked_add(e.stored as u64)
            .is_none_or(|end| end > f.len)
    {
        return Err(SmashArcErr::Invalid(format!(
            "{}: Smash ARC entry #{:010x} out of bounds",
            f.path, e.path
        )));
    }
    let mut d = read_range(f, e.at, stored).map_err(SmashArcErr::Io)?;
    if d.len() >= 4 && &d[..4] == ZSTD_MAGIC {
        let Some(zstd_fn) = zstd else {
            return Err(SmashArcErr::NeedsZstd);
        };
        return match zstd_fn(&d, None) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => Err(SmashArcErr::NeedsZstd),
            Err(err) => Err(SmashArcErr::Invalid(err)),
        };
    }
    d.truncate(e.size as usize);
    Ok(d)
}

/// Scan `data` for stored NROs (`NRO0` at `+0x10`) whose SHA-256 is in `want` and not yet in `found`.
fn find_stored_nros<'a>(
    data: &[u8],
    want: &BTreeMap<[u8; 32], String>,
    found: &BTreeMap<[u8; 32], FoundNro<'a>>,
) -> Vec<([u8; 32], usize, Vec<u8>)> {
    let mut hits = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let Some(rel) = data[pos..].windows(4).position(|w| w == b"NRO0") else {
            break;
        };
        let p = pos + rel;
        if let Some(off) = p.checked_sub(0x10)
            && let Some(sz) = nro_size(&data[off..])
        {
            let sz = sz as usize;
            if off.checked_add(sz).is_some_and(|end| end <= data.len()) {
                let body = &data[off..off + sz];
                let h: [u8; 32] = Sha256::digest(body).into();
                if want.contains_key(&h) && !found.contains_key(&h) {
                    hits.push((h, off, body.to_vec()));
                }
            }
        }
        pos = p + 4;
    }
    hits
}

/// One NRO found ([`collect`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NroRow {
    /// `nro<i>`: the module name (loader.c reads at most 15 characters)
    pub name: String,
    pub sha256: String,
    pub size: u64,
    /// the NRR file that registers it (its file name)
    pub nrr: String,
    /// where it was found: `<how> <RomFS path>` (e.g. `loose ...`, `lz4 ...`, `zstd ...`, `yaz0 ...`, `zlib ...+0x...`)
    pub found: String,
}

/// What [`collect`] found.
#[derive(Clone, Debug, Default)]
pub struct Collected {
    /// the hashes the NRR files register
    pub registered: usize,
    pub rows: Vec<NroRow>,
    /// the registered hashes no file held (excluding `nro_optional`): (sha256, nrr)
    pub missing: Vec<(String, String)>,
    /// registered hashes absent from the RomFS that `game.tsv` `nro_optional` marks as optional: (sha256, nrr)
    pub optional_missing: Vec<(String, String)>,
    /// RomFS files that could not be decoded (e.g. `.nro.zs`/`.nro.zst` when no zstd decoder is wired)
    pub skipped: Vec<String>,
    /// why an indexed archive, or one of its `.nro` entries, could not be read
    pub unreadable: Vec<String>,
}

/// Parse `nro_optional` SHA-256 hashes from a `game.tsv` text (space/tab-separated hex tokens, ignoring `#` comments).
pub fn optional_hashes_from_tsv(text: &str) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once('\t') else {
            continue;
        };
        if k.trim() != "nro_optional" {
            continue;
        }
        for tok in v.split_whitespace() {
            let low = tok.trim().to_ascii_lowercase();
            if !low.is_empty() {
                out.insert(low);
            }
        }
    }
    out
}

/// Read `nro_optional` hashes from `<profile_dir>/game.tsv`, returning an empty set if absent.
pub fn optional_hashes_for_profile(profile_dir: &Path) -> std::collections::HashSet<String> {
    fs::read_to_string(profile_dir.join("game.tsv"))
        .map(|t| optional_hashes_from_tsv(&t))
        .unwrap_or_default()
}

impl Collected {
    /// Move missing NRR hashes listed in `nro_optional` out of `missing` into `optional_missing`.
    /// Any optional NRO that WAS present in the RomFS is already in `rows` and stays collected.
    pub fn apply_optional(&mut self, optional: &std::collections::HashSet<String>) -> usize {
        if optional.is_empty() || self.missing.is_empty() {
            return 0;
        }
        let mut kept = Vec::with_capacity(self.missing.len());
        let mut moved = 0usize;
        for (h, nrr) in self.missing.drain(..) {
            if optional.contains(&h.to_ascii_lowercase()) {
                self.optional_missing.push((h, nrr));
                moved += 1;
            } else {
                kept.push((h, nrr));
            }
        }
        self.missing = kept;
        moved
    }
}

enum FoundBody<'a> {
    Loose(&'a RomfsFile),
    Bytes(Vec<u8>),
}

struct FoundNro<'a> {
    how: &'static str,
    where_str: String,
    size: u64,
    body: FoundBody<'a>,
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

const CHUNK: usize = 1 << 20;

/// SHA-256 of the whole file, read in chunks.
fn sha_of(f: &RomfsFile) -> std::io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    let mut off = 0u64;
    while off < f.len {
        let b = f.read(off, CHUNK.min((f.len - off) as usize))?;
        if b.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("{} ends at {off:#x}", f.path),
            ));
        }
        h.update(&b);
        off += b.len() as u64;
    }
    Ok(h.finalize().into())
}

fn read_whole(f: &RomfsFile, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    if f.len > max {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(f.len as usize);
    let mut off = 0u64;
    while off < f.len {
        let b = f.read(off, CHUNK.min((f.len - off) as usize))?;
        if b.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("{} ends at {off:#x}", f.path),
            ));
        }
        out.extend_from_slice(&b);
        off += b.len() as u64;
    }
    Ok(Some(out))
}

fn copy_to(f: &RomfsFile, to: &Path) -> std::io::Result<()> {
    let mut w = std::io::BufWriter::new(fs::File::create(to)?);
    let mut off = 0u64;
    while off < f.len {
        let b = f.read(off, CHUNK.min((f.len - off) as usize))?;
        if b.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("{} ends at {off:#x}", f.path),
            ));
        }
        w.write_all(&b)?;
        off += b.len() as u64;
    }
    w.flush()
}

/// Load zstd dictionaries from `Pack/ZsDic.pack.zs` if present and a zstd decoder is available.
fn load_zs_dicts(files: &[&RomfsFile], zstd: Option<ZstdFn<'_>>) -> HashMap<u32, Vec<u8>> {
    let Some(zstd) = zstd else {
        return HashMap::new();
    };
    let Some(f) = files.iter().find(|f| {
        f.path == "Pack/ZsDic.pack.zs" || f.path.eq_ignore_ascii_case("Pack/ZsDic.pack.zs")
    }) else {
        return HashMap::new();
    };
    let Ok(Some(raw)) = read_whole(f, 64 << 20) else {
        return HashMap::new();
    };
    let Ok(Some(decompressed)) = zstd(&raw, None) else {
        return HashMap::new();
    };
    sarc_zs_dicts(&decompressed).unwrap_or_default()
}

/// Find the NROs the RomFS `files` register (loose `.nro`, `.nrolz`, `.snro`/`.nro.szs`, `.dtz`, and — when `zstd` is wired — `.nro.zs`/`.nro.zst`),
/// and write them to `out` (`nro<i>.nro`) with `out/nro.tsv`. `out` is emptied first; with no NRR, or no registered NRO found, it holds no `nro.tsv`.
pub fn collect(files: &[RomfsFile], out: &Path) -> std::io::Result<Collected> {
    collect_with_zstd(files, out, None)
}

/// [`collect`] with an optional zstd decompressor for `.nro.zs`/`.nro.zst` and `Pack/ZsDic.pack.zs`.
pub fn collect_with_zstd(
    files: &[RomfsFile],
    out: &Path,
    zstd: Option<ZstdFn<'_>>,
) -> std::io::Result<Collected> {
    if out.exists() {
        fs::remove_dir_all(out)?;
    }
    let mut c = Collected::default();
    // hash -> the first NRR (in path order) that registers it
    let mut want: BTreeMap<[u8; 32], String> = BTreeMap::new();
    let mut sorted: Vec<&RomfsFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    for f in &sorted {
        if f.path.ends_with(".nrr") && f.len < 64 << 20 {
            let d = f.read(0, f.len as usize)?;
            for h in nrr_hashes(&d) {
                want.entry(h)
                    .or_insert_with(|| base_name(&f.path).to_string());
            }
        }
    }
    c.registered = want.len();
    if want.is_empty() {
        return Ok(c);
    }

    let zdicts = load_zs_dicts(&sorted, zstd);
    let mut found: BTreeMap<[u8; 32], FoundNro<'_>> = BTreeMap::new();
    let mut big: Vec<&RomfsFile> = Vec::new();
    let mut indexed = 0usize;

    for f in &sorted {
        if indexed == 0 && found.len() == want.len() {
            break;
        }
        if f.path.ends_with(".nrr") {
            continue;
        }
        let fl = f.path.to_ascii_lowercase();

        // Hovercraft zlib-compressed title archives (.dtz)
        if fl.ends_with(".dtz") {
            if let Some(raw) = read_whole(f, MAX_COMPRESSED_FILE)?
                && let Some(data) = read_dtz(&raw)
            {
                for (h, off, body) in find_stored_nros(&data, &want, &found) {
                    let size = body.len() as u64;
                    found.entry(h).or_insert(FoundNro {
                        how: "zlib",
                        where_str: format!("{}+{off:#x}", f.path),
                        size,
                        body: FoundBody::Bytes(body),
                    });
                }
            }
            continue;
        }

        // Zstandard-compressed NROs (.nro.zs / .nro.zst), with optional Pack/ZsDic.pack.zs dict
        if (fl.ends_with(".nro.zs") || fl.ends_with(".nro.zst")) && f.len >= 8 {
            let Some(zstd_fn) = zstd else {
                c.skipped.push(f.path.clone());
                continue;
            };
            let mut matched = false;
            if let Some(raw) = read_whole(f, MAX_COMPRESSED_FILE)?
                && raw.starts_with(ZSTD_MAGIC)
            {
                let did = zs_dict_id(&raw);
                let dict = if did == 0 {
                    Some(None)
                } else {
                    zdicts.get(&did).map(|d| Some(d.as_slice()))
                };
                if let Some(dict) = dict {
                    match zstd_fn(&raw, dict) {
                        Ok(Some(body)) => {
                            if nro_size(&body) == Some(body.len() as u64) {
                                let h: [u8; 32] = Sha256::digest(&body).into();
                                if want.contains_key(&h) {
                                    let size = body.len() as u64;
                                    found.entry(h).or_insert(FoundNro {
                                        how: "zstd",
                                        where_str: f.path.clone(),
                                        size,
                                        body: FoundBody::Bytes(body),
                                    });
                                    matched = true;
                                }
                            }
                        }
                        Ok(None) => {
                            c.skipped.push(f.path.clone());
                            matched = true;
                        }
                        Err(_) => {}
                    }
                }
            }
            if !matched && f.len >= 0x40 {
                big.push(f);
            }
            continue;
        }

        // Yaz0-compressed NROs (.snro / .nro.szs)
        if (fl.ends_with(".snro") || fl.ends_with(".nro.szs")) && f.len >= 16 {
            let mut matched = false;
            if let Some(raw) = read_whole(f, MAX_COMPRESSED_FILE)?
                && raw.starts_with(YAZ0_MAGIC)
                && let Ok(body) = yaz0_decompress(&raw)
                && nro_size(&body) == Some(body.len() as u64)
            {
                let h: [u8; 32] = Sha256::digest(&body).into();
                if want.contains_key(&h) {
                    let size = body.len() as u64;
                    found.entry(h).or_insert(FoundNro {
                        how: "yaz0",
                        where_str: f.path.clone(),
                        size,
                        body: FoundBody::Bytes(body),
                    });
                    matched = true;
                }
            }
            if !matched && f.len >= 0x40 {
                big.push(f);
            }
            continue;
        }

        if f.len < 0x40 {
            continue;
        }

        // NERD's Hagi .nrolz: big-endian u32 uncompressed size followed by one raw LZ4 block
        if fl.ends_with(".nrolz") {
            if let Some(raw) = read_whole(f, MAX_COMPRESSED_FILE)? {
                let expected = u32::from_be_bytes(raw[..4].try_into().unwrap()) as usize;
                if let Ok(body) = lz4_block(&raw[4..], expected)
                    && nro_size(&body) == Some(body.len() as u64)
                {
                    let h: [u8; 32] = Sha256::digest(&body).into();
                    if want.contains_key(&h) {
                        let size = body.len() as u64;
                        found.entry(h).or_insert(FoundNro {
                            how: "lz4",
                            where_str: f.path.clone(),
                            size,
                            body: FoundBody::Bytes(body),
                        });
                    }
                }
            }
            continue;
        }

        // Loose NRO file or indexed archive (Super Smash Bros. Ultimate data.arc)
        let head = f.read(0, 0x40)?;
        if nro_size(&head) == Some(f.len) {
            let h = sha_of(f)?;
            if want.contains_key(&h) {
                found.entry(h).or_insert(FoundNro {
                    how: "loose",
                    where_str: f.path.clone(),
                    size: f.len,
                    body: FoundBody::Loose(f),
                });
            }
        } else if head.len() >= 8 && &head[..8] == SMASH_ARC_MAGIC {
            // An archive with an index (Super Smash Bros. Ultimate's data.arc): the .nro files among
            // its current files. Superseded copies registered by older releases' NRRs are left out.
            let nro_ext = hash40("nro");
            match smash_arc_files_inner(f, zstd, false) {
                Ok(Some(entries)) => {
                    let mut any_skipped = false;
                    let unreadable = c.unreadable.len();
                    for e in &entries {
                        if e.ext != nro_ext {
                            continue;
                        }
                        match smash_arc_read(f, e, zstd) {
                            Ok(body) => {
                                let h: [u8; 32] = Sha256::digest(&body).into();
                                if want.contains_key(&h) {
                                    let size = body.len() as u64;
                                    found.entry(h).or_insert(FoundNro {
                                        how: "index",
                                        where_str: format!("{}#{:010x}", f.path, e.path),
                                        size,
                                        body: FoundBody::Bytes(body),
                                    });
                                }
                            }
                            Err(SmashArcErr::NeedsZstd) => {
                                any_skipped = true;
                            }
                            Err(SmashArcErr::Invalid(why)) => {
                                c.unreadable
                                    .push(format!("{}#{:010x}: {why}", f.path, e.path));
                            }
                            Err(SmashArcErr::Io(err)) => return Err(err),
                        }
                    }
                    if any_skipped {
                        c.skipped.push(f.path.clone());
                    } else if c.unreadable.len() == unreadable {
                        indexed += 1;
                    }
                }
                Ok(None) => {}
                Err(SmashArcErr::NeedsZstd) => {
                    c.skipped.push(f.path.clone());
                }
                Err(SmashArcErr::Invalid(why)) => {
                    c.unreadable.push(format!("{}: {why}", f.path));
                }
                Err(SmashArcErr::Io(err)) => return Err(err),
            }
        } else if !head.starts_with(b"CRA.") {
            // Camelot's archive (`CRA.`) is scrambled, so no scan can find anything in it.
            big.push(f);
        }
    }

    if indexed > 0 && c.unreadable.is_empty() {
        // The NROs a game loads are the current files of its indexed archives:
        // registered hashes not among them belong to superseded copies and are left out.
        // Not when something of an index could not be read: a hash it may have held stays missing.
        want.retain(|h, _| found.contains_key(h));
    }

    // Generic scan over remaining non-CRA archives (`nro_collect.py` `big` / `scan`):
    // stored NROs (`NRO0` at +0x10) and embedded zstd frames whose decompressed body is a wanted NRO.
    if found.len() < want.len() && !big.is_empty() {
        scan_big_files(&big, &want, &zdicts, zstd, &mut found)?;
    }

    if !found.is_empty() {
        fs::create_dir_all(out)?;
    }
    let mut tsv = String::from(NRO_TSV_HEADER);
    tsv.push('\n');
    for (i, (h, item)) in found.iter().enumerate() {
        let row = NroRow {
            name: format!("nro{i}"),
            sha256: hex(h),
            size: item.size,
            nrr: want[h].clone(),
            found: format!("{} {}", item.how, item.where_str),
        };
        let dst = out.join(format!("{}.nro", row.name));
        match &item.body {
            FoundBody::Loose(f) => copy_to(f, &dst)?,
            FoundBody::Bytes(b) => fs::write(&dst, b)?,
        }
        tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            row.name, row.sha256, row.size, row.nrr, row.found
        ));
        c.rows.push(row);
    }
    c.missing = want
        .iter()
        .filter(|(h, _)| !found.contains_key(*h))
        .map(|(h, n)| (hex(h), n.clone()))
        .collect();
    if !c.rows.is_empty() {
        fs::write(out.join(NRO_TSV), tsv)?;
    }
    Ok(c)
}

/// Compute the exact stored byte length of a single zstd frame starting at `start` in `f`
/// by walking its RFC 8878 frame header and 3-byte block headers (no decompression).
/// Returns `None` if the bytes are not a valid bounded frame (e.g. a false positive magic).
fn zstd_frame_len_in_file(f: &RomfsFile, start: u64) -> std::io::Result<Option<u64>> {
    let hdr = f.read(start, 18)?;
    if hdr.len() < 6 || &hdr[..4] != ZSTD_MAGIC {
        return Ok(None);
    }
    let fhd = hdr[4];
    // Bit 3 is reserved in RFC 8878 and must be 0.
    if (fhd & 0x08) != 0 {
        return Ok(None);
    }
    let single = ((fhd >> 5) & 1) as u64;
    let dict_bytes = [0u64, 1, 2, 4][(fhd & 3) as usize];
    let fcs_bytes = [single, 2, 4, 8][(fhd >> 6) as usize];
    let mut q = start + 5 + (1 - single) + dict_bytes + fcs_bytes;
    let checksum_bytes = 4 * ((fhd >> 2) & 1) as u64;
    let mut blocks = 0u32;
    while q < f.len && q - start <= MAX_COMPRESSED_FILE && blocks < 65_536 {
        let bh_bytes = f.read(q, 3)?;
        if bh_bytes.len() < 3 {
            return Ok(None);
        }
        let h = u32::from_le_bytes([bh_bytes[0], bh_bytes[1], bh_bytes[2], 0]);
        let last = (h & 1) != 0;
        let btype = (h >> 1) & 3;
        let bsize = (h >> 3) as u64;
        // Block type 3 is reserved; max block size is 128 KiB per RFC 8878.
        if btype == 3 || bsize > (128 << 10) {
            return Ok(None);
        }
        let stored = if btype == 1 { 1 } else { bsize };
        q = q.saturating_add(3).saturating_add(stored);
        blocks += 1;
        if last {
            let total = q.saturating_add(checksum_bytes) - start;
            if start.saturating_add(total) <= f.len && total <= MAX_COMPRESSED_FILE {
                return Ok(Some(total));
            }
            return Ok(None);
        }
    }
    Ok(None)
}

/// Scan generic RomFS files (`big`) in bounded 16 MiB chunks for stored NROs (`NRO0` at +0x10)
/// and embedded zstd frames (matching upstream `nro_collect.py` `scan`).
fn scan_big_files<'a>(
    big: &[&'a RomfsFile],
    want: &BTreeMap<[u8; 32], String>,
    zdicts: &HashMap<u32, Vec<u8>>,
    zstd: Option<ZstdFn<'_>>,
    found: &mut BTreeMap<[u8; 32], FoundNro<'a>>,
) -> std::io::Result<()> {
    const CHUNK: u64 = 16 << 20;
    const OVERLAP: u64 = 0x40;

    for &f in big {
        if found.len() == want.len() {
            break;
        }
        let mut pos = 0u64;
        while pos < f.len && found.len() < want.len() {
            let read_len = (f.len - pos).min(CHUNK + OVERLAP) as usize;
            let buf = f.read(pos, read_len)?;
            if buf.len() < 4 {
                break;
            }
            let scan_limit = if pos + (buf.len() as u64) < f.len {
                (CHUNK as usize).min(buf.len())
            } else {
                buf.len()
            };

            // 1. Stored NROs (`NRO0` at +0x10)
            let mut p = 0usize;
            while p + 4 <= buf.len() && p < scan_limit && found.len() < want.len() {
                if let Some(rel) = buf[p..].windows(4).position(|w| w == b"NRO0") {
                    let hit = p + rel;
                    if hit >= scan_limit {
                        break;
                    }
                    let abs_magic = pos + hit as u64;
                    if abs_magic >= 0x10 {
                        let off = abs_magic - 0x10;
                        let hdr = if hit >= 0x10 && hit + 0x30 <= buf.len() {
                            buf[hit - 0x10..hit + 0x30].to_vec()
                        } else {
                            f.read(off, 0x40)?
                        };
                        if let Some(sz) = nro_size(&hdr)
                            && off + sz <= f.len
                        {
                            let body = if off >= pos
                                && (off - pos) as usize + (sz as usize) <= buf.len()
                            {
                                let s = (off - pos) as usize;
                                buf[s..s + sz as usize].to_vec()
                            } else {
                                f.read(off, sz as usize)?
                            };
                            let h: [u8; 32] = Sha256::digest(&body).into();
                            if want.contains_key(&h) && !found.contains_key(&h) {
                                found.insert(
                                    h,
                                    FoundNro {
                                        how: "stored",
                                        where_str: format!("{}+{off:#x}", f.path),
                                        size: sz,
                                        body: FoundBody::Bytes(body),
                                    },
                                );
                            }
                        }
                    }
                    p = hit + 4;
                } else {
                    break;
                }
            }

            // 2. Embedded zstd frames whose decoded body is a wanted NRO
            if let Some(zstd_fn) = zstd {
                let mut p = 0usize;
                while p + 4 <= buf.len() && p < scan_limit && found.len() < want.len() {
                    if let Some(rel) = buf[p..].windows(4).position(|w| w == ZSTD_MAGIC) {
                        let hit = p + rel;
                        if hit >= scan_limit {
                            break;
                        }
                        let off = pos + hit as u64;
                        let head = if hit + 16 <= buf.len() {
                            &buf[hit..hit + 16]
                        } else {
                            &buf[hit..]
                        };
                        let did = zs_dict_id(head);
                        let dict = if did == 0 {
                            Some(None)
                        } else {
                            zdicts.get(&did).map(|d| Some(d.as_slice()))
                        };
                        if let Some(dict) = dict
                            && let Some(flen) = zstd_frame_len_in_file(f, off)?
                        {
                            let frame = f.read(off, flen as usize)?;
                            if let Ok(Some(body)) = zstd_fn(&frame, dict)
                                && nro_size(&body) == Some(body.len() as u64)
                            {
                                let h: [u8; 32] = Sha256::digest(&body).into();
                                if want.contains_key(&h) && !found.contains_key(&h) {
                                    let size = body.len() as u64;
                                    found.insert(
                                        h,
                                        FoundNro {
                                            how: "zstd",
                                            where_str: format!("{}+{off:#x}", f.path),
                                            size,
                                            body: FoundBody::Bytes(body),
                                        },
                                    );
                                }
                            }
                        }
                        p = hit + 4;
                    } else {
                        break;
                    }
                }
            }

            if pos + (buf.len() as u64) >= f.len {
                break;
            }
            pos += CHUNK;
        }
    }
    Ok(())
}

/// The NRO names a `nro.tsv` lists (comment, blank and legacy `refused` rows skipped, as loader.c and the assembler read it); none when `dir` has no `nro.tsv`.
pub fn nro_names(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join(NRO_TSV))
        .map(|t| {
            t.lines()
                .filter(|l| {
                    !l.trim().is_empty() && !l.starts_with('#') && !l.starts_with("refused\t")
                })
                .filter_map(|l| l.split('\t').next())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::RomfsRead;
    use crate::testutil::TempDir;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::sync::Arc;

    struct Mem(Vec<u8>);
    impl RomfsRead for Mem {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let s = self.0.get(off as usize..).unwrap_or(&[]);
            let n = s.len().min(buf.len());
            buf[..n].copy_from_slice(&s[..n]);
            Ok(n)
        }
    }

    fn file(path: &str, d: Vec<u8>) -> RomfsFile {
        RomfsFile {
            path: path.into(),
            len: d.len() as u64,
            data: Arc::new(Mem(d)),
        }
    }

    fn nro(len: usize, fill: u8) -> Vec<u8> {
        let mut d = vec![fill; len];
        d[0x10..0x14].copy_from_slice(b"NRO0");
        d[0x18..0x1c].copy_from_slice(&(len as u32).to_le_bytes());
        d
    }

    fn sha(d: &[u8]) -> [u8; 32] {
        Sha256::digest(d).into()
    }

    fn nrr(version: u8, hashes: &[[u8; 32]]) -> Vec<u8> {
        let at = if version == 1 { 0x4c0 } else { 0x340 };
        let off = at + 0x10;
        let mut d = vec![0u8; off + 32 * hashes.len()];
        d[..4].copy_from_slice(b"NRR0");
        d[5] = version;
        d[at..at + 4].copy_from_slice(&(off as u32).to_le_bytes());
        d[at + 4..at + 8].copy_from_slice(&(hashes.len() as u32).to_le_bytes());
        for (i, h) in hashes.iter().enumerate() {
            d[off + 32 * i..off + 32 * i + 32].copy_from_slice(h);
        }
        d
    }

    /// Encode `src` as a valid raw LZ4 block (literal-only sequence, plus optional RLE match).
    fn lz4_encode_literals(src: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if src.len() < 15 {
            out.push((src.len() as u8) << 4);
        } else {
            out.push(0xf0);
            let mut rem = src.len() - 15;
            while rem >= 255 {
                out.push(255);
                rem -= 255;
            }
            out.push(rem as u8);
        }
        out.extend_from_slice(src);
        out
    }

    /// Encode `src` as a valid Yaz0 stream (literals + RLE back-reference for runs).
    fn yaz0_encode(src: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(YAZ0_MAGIC);
        out.extend_from_slice(&(src.len() as u32).to_be_bytes());
        out.extend_from_slice(&[0u8; 8]);
        let mut i = 0usize;
        while i < src.len() {
            let flag_pos = out.len();
            out.push(0);
            let mut flags = 0u8;
            for bit in 0..8 {
                if i >= src.len() {
                    break;
                }
                // Check for a run of >= 3 identical bytes matching src[i - 1]
                if i > 0 {
                    let prev = src[i - 1];
                    let mut run = 0usize;
                    while i + run < src.len() && src[i + run] == prev && run < 0x111 {
                        run += 1;
                    }
                    if run >= 3 {
                        // dist = 1 -> stored as 0
                        if run < 0x12 {
                            out.push(((run - 2) as u8) << 4);
                            out.push(0);
                        } else {
                            out.push(0);
                            out.push(0);
                            out.push((run - 0x12) as u8);
                        }
                        i += run;
                        continue;
                    }
                }
                flags |= 0x80 >> bit;
                out.push(src[i]);
                i += 1;
            }
            out[flag_pos] = flags;
        }
        out
    }

    /// Build a minimal little-endian SARC archive containing raw members.
    fn make_sarc(members: &[&[u8]]) -> Vec<u8> {
        let hdr_sz = 0x14usize;
        let sfat_sz = 12 + 16 * members.len();
        let sfnt_sz = 8usize;
        let data_off = hdr_sz + sfat_sz + sfnt_sz;
        let mut payload = Vec::new();
        let mut ranges = Vec::new();
        for m in members {
            let start = payload.len();
            payload.extend_from_slice(m);
            ranges.push((start as u32, payload.len() as u32));
        }
        let total = data_off + payload.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"SARC");
        out.extend_from_slice(&(hdr_sz as u16).to_le_bytes());
        out.extend_from_slice(b"\xff\xfe"); // LE BOM
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(data_off as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        // SFAT
        out.extend_from_slice(b"SFAT");
        out.extend_from_slice(&12u16.to_le_bytes());
        out.extend_from_slice(&(members.len() as u16).to_le_bytes());
        out.extend_from_slice(&0x65u32.to_le_bytes());
        for (start, end) in ranges {
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&start.to_le_bytes());
            out.extend_from_slice(&end.to_le_bytes());
        }
        // SFNT
        out.extend_from_slice(b"SFNT");
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn nrr_tables_of_both_versions_and_nro_headers_are_read() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        assert_eq!(nrr_hashes(&nrr(0, &[a, b])), vec![a, b]);
        assert_eq!(nrr_hashes(&nrr(1, &[b])), vec![b]);
        assert!(nrr_hashes(b"NRR0").is_empty());
        assert!(nrr_hashes(&[0u8; 0x400]).is_empty());
        // a count past the end of the file stops at the end
        let mut d = nrr(0, &[a]);
        d[0x344..0x348].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(nrr_hashes(&d), vec![a]);
        assert_eq!(nro_size(&nro(0x1000, 0)), Some(0x1000));
        assert_eq!(nro_size(&nro(0x1000, 0)[..0x3f]), None);
        assert_eq!(nro_size(&[0u8; 0x40]), None);
        assert_eq!(nro_size(&nro(0x40, 0)), None);
    }

    #[test]
    fn registered_loose_nros_are_collected_in_hash_order() {
        let d = TempDir::new("nro-collect");
        let out = d.join("nro");
        let (n1, n2, n3) = (nro(0x200, 0xA1), nro(0x300, 0xB2), nro(0x400, 0xC3));
        let (h1, h2, h3) = (sha(&n1), sha(&n2), sha(&n3));
        let mut first_two = [(h1, &n1), (h2, &n2)];
        first_two.sort_by_key(|(h, _)| *h);
        let files = vec![
            file(".nrr/b.nrr", nrr(0, &[h1, h3])),
            file(".nrr/a.nrr", nrr(1, &[h2])),
            file("nro/One.nro", n1.clone()),
            file("bin/two.bin", n2.clone()),
            // an NRO no NRR registers, a truncated one and a zstd one without a zstd decoder
            file("nro/other.nro", nro(0x500, 0)),
            file("nro/cut.nro", nro(0x400, 0xC3)[..0x300].to_vec()),
            file("nro/z.nro.zst", vec![0; 0x100]),
        ];
        let c = collect(&files, &out).unwrap();
        assert_eq!(c.registered, 3);
        assert_eq!(c.rows.len(), 2);
        assert_eq!(c.missing, vec![(hex(&h3), "b.nrr".to_string())]);
        assert_eq!(c.skipped, vec!["nro/z.nro.zst".to_string()]);
        let mut tsv = format!("{NRO_TSV_HEADER}\n");
        for (i, (h, body)) in first_two.iter().enumerate() {
            let (nrr, path) = if *h == h1 {
                ("b.nrr", "nro/One.nro")
            } else {
                ("a.nrr", "bin/two.bin")
            };
            tsv.push_str(&format!(
                "nro{i}\t{}\t{}\t{nrr}\tloose {path}\n",
                hex(h),
                body.len()
            ));
            assert_eq!(&fs::read(out.join(format!("nro{i}.nro"))).unwrap(), *body);
        }
        assert_eq!(fs::read_to_string(out.join(NRO_TSV)).unwrap(), tsv);
        assert_eq!(nro_names(&out), vec!["nro0", "nro1"]);

        // nothing registered: the folder is emptied and holds no table
        let c = collect(&files[2..], &out).unwrap();
        assert_eq!((c.registered, c.rows.len()), (0, 0));
        assert!(!out.join(NRO_TSV).exists());
        assert!(nro_names(&out).is_empty());
    }

    #[test]
    fn compressed_nros_lz4_yaz0_zlib_and_zstd_dict_are_collected() {
        let d = TempDir::new("nro-compressed");
        let out = d.join("nro");

        let n_lz4 = nro(0x180, 0x11);
        let n_yaz0 = nro(0x200, 0x22);
        let n_dtz = nro(0x140, 0x33);
        let n_zs = nro(0x160, 0x44);
        let n_zs_dict = nro(0x1a0, 0x55);

        let (h_lz4, h_yaz0, h_dtz, h_zs, h_zs_dict) = (
            sha(&n_lz4),
            sha(&n_yaz0),
            sha(&n_dtz),
            sha(&n_zs),
            sha(&n_zs_dict),
        );

        // .nrolz: big-endian u32 size + LZ4 block (with a match sequence too)
        let mut nrolz = (n_lz4.len() as u32).to_be_bytes().to_vec();
        nrolz.extend_from_slice(&lz4_encode_literals(&n_lz4));

        // .snro: Yaz0 stream
        let snro = yaz0_encode(&n_yaz0);

        // .dtz: zlib archive containing padding + stored NRO
        let mut dtz_plain = vec![0xEEu8; 0x30];
        dtz_plain.extend_from_slice(&n_dtz);
        dtz_plain.extend_from_slice(&[0xDDu8; 0x10]);
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&dtz_plain).unwrap();
        let dtz = enc.finish().unwrap();

        // Pack/ZsDic.pack.zs: SARC with one zstd dict (id = 0x12345678)
        let dict_id: u32 = 0x1234_5678;
        let mut raw_dict = Vec::new();
        raw_dict.extend_from_slice(ZDICT_MAGIC);
        raw_dict.extend_from_slice(&dict_id.to_le_bytes());
        raw_dict.extend_from_slice(b"DICT_BODY");
        let sarc = make_sarc(&[&raw_dict]);
        assert_eq!(sarc_zs_dicts(&sarc).unwrap().get(&dict_id), Some(&raw_dict));

        // Fake zstd frames whose headers carry ZSTD_MAGIC + fhd (+ dict_id) followed by payload:
        // plain frame (fhd = 0x20: single-segment, no dict)
        let mut zs_pack = Vec::from(*ZSTD_MAGIC);
        zs_pack.push(0x20);
        zs_pack.extend_from_slice(&sarc);

        let mut zs_plain = Vec::from(*ZSTD_MAGIC);
        zs_plain.push(0x20);
        zs_plain.extend_from_slice(&n_zs);
        assert_eq!(zs_dict_id(&zs_plain), 0);

        // dict frame (fhd = 0x23: single-segment, 4-byte dict_id at offset 5)
        let mut zs_with_dict = Vec::from(*ZSTD_MAGIC);
        zs_with_dict.push(0x23);
        zs_with_dict.extend_from_slice(&dict_id.to_le_bytes());
        zs_with_dict.extend_from_slice(&n_zs_dict);
        assert_eq!(zs_dict_id(&zs_with_dict), dict_id);

        let mock_zstd =
            |frame: &[u8], dict: Option<&[u8]>| -> std::result::Result<Option<Vec<u8>>, String> {
                if frame.len() < 5 || &frame[..4] != ZSTD_MAGIC {
                    return Err("not zstd".into());
                }
                let did = zs_dict_id(frame);
                if did == 0 {
                    assert!(dict.is_none());
                    Ok(Some(frame[5..].to_vec()))
                } else {
                    let d = dict.ok_or_else(|| "missing dict".to_string())?;
                    assert_eq!(d, raw_dict.as_slice());
                    Ok(Some(frame[9..].to_vec()))
                }
            };

        let files = vec![
            file(".nrr/v0.nrr", nrr(0, &[h_lz4, h_dtz, h_zs])),
            file(".nrr/v1.nrr", nrr(1, &[h_yaz0, h_zs_dict])),
            file("Pack/ZsDic.pack.zs", zs_pack),
            file("hagi/sunshine.nrolz", nrolz),
            file(".nro/libPorterDll.snro", snro),
            file("roms/title.dtz", dtz),
            file("nro/plain.nro.zs", zs_plain),
            file("nro/dict.nro.zst", zs_with_dict),
        ];

        let c = collect_with_zstd(&files, &out, Some(&mock_zstd)).unwrap();
        assert_eq!(c.registered, 5);
        assert_eq!(c.rows.len(), 5);
        assert!(c.missing.is_empty());
        assert!(c.skipped.is_empty());

        let by_sha: HashMap<String, &NroRow> =
            c.rows.iter().map(|r| (r.sha256.clone(), r)).collect();
        assert_eq!(by_sha[&hex(&h_lz4)].found, "lz4 hagi/sunshine.nrolz");
        assert_eq!(by_sha[&hex(&h_yaz0)].found, "yaz0 .nro/libPorterDll.snro");
        assert_eq!(by_sha[&hex(&h_dtz)].found, "zlib roms/title.dtz+0x30");
        assert_eq!(by_sha[&hex(&h_zs)].found, "zstd nro/plain.nro.zs");
        assert_eq!(by_sha[&hex(&h_zs_dict)].found, "zstd nro/dict.nro.zst");

        for (h, expected) in [
            (h_lz4, &n_lz4),
            (h_yaz0, &n_yaz0),
            (h_dtz, &n_dtz),
            (h_zs, &n_zs),
            (h_zs_dict, &n_zs_dict),
        ] {
            let row = by_sha[&hex(&h)];
            assert_eq!(
                &fs::read(out.join(format!("{}.nro", row.name))).unwrap(),
                expected
            );
        }
        assert_eq!(
            nro_names(&out),
            vec!["nro0", "nro1", "nro2", "nro3", "nro4"]
        );
    }

    #[test]
    fn lz4_block_handles_overlapping_matches_and_rejects_bombs() {
        // 1 literal 'A', then match offset=1, len=19 (token = (1<<4)|15 = 0x1f, ext = 0)
        // match_len = 15 + 4 + 0 = 19, total = 20 'A's
        let block = [0x1fu8, b'A', 1, 0, 0];
        assert_eq!(lz4_block(&block, 20).unwrap(), vec![b'A'; 20]);
        assert!(lz4_block(&block, 2000).is_err()); // bomb ratio exceeded
        assert!(lz4_block(&[0x10, b'A', 0, 0], 10).is_err()); // zero offset
    }

    fn write_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// Build a synthetic Smash ARC v1 (launch 1.0.0) uncompressed file system table, matching test_smash_arc.py.
    fn smash_launch_table(shared: bool, nregion: u8, body_len: usize) -> (Vec<u8>, usize) {
        let s = usize::from(shared);
        let dirs = 0x68 + (nregion as usize) * 12;
        let offsets = dirs + 0x34;
        let infos = offsets + (3 + s) * 0x1c;
        let data = infos + 3 * 40;
        let mut fs = vec![0u8; data + (4 + s) * 16];
        let hdr = [
            fs.len() as u32,
            1,
            3,
            3,
            4,
            0,
            0,
            3,
            s as u32,
            s as u32,
            0x10,
            0x10,
        ];
        for (i, v) in hdr.iter().enumerate() {
            write_u32(&mut fs, i * 4, *v);
        }
        fs[0x30] = nregion;
        write_u32(&mut fs, dirs + 4, 3); // offset index 0, dir path len 3
        for (i, off) in [0u64, 0x100, 0x180].iter().enumerate() {
            write_u64(&mut fs, offsets + i * 0x1c, *off);
        }
        let entries = [
            ("a.nro", "nro", 0u32, 0u32, 0u32),
            ("r.bin", "bin", 1, 1, 0),
            ("alias.nro", "nro", 0, 3, 0x0030_0000),
        ];
        for (i, (name, ext, regional, fdi, flags)) in entries.iter().enumerate() {
            let base = infos + 40 * i;
            write_u32(&mut fs, base, (hash40(name) & 0xffff_ffff) as u32);
            write_u32(&mut fs, base + 4, name.len() as u32);
            write_u32(&mut fs, base + 8, (hash40(ext) & 0xffff_ffff) as u32);
            write_u32(&mut fs, base + 12, (regional << 8) | (ext.len() as u32));
            write_u32(&mut fs, base + 32, *fdi);
            write_u32(&mut fs, base + 36, *flags);
        }
        let data_rows = [(body_len as u32, 0u32), (4, 0), (4, 0), (0, 0)];
        for (i, (size, flags)) in data_rows.iter().enumerate() {
            let base = data + 16 * i;
            write_u32(&mut fs, base + 4, *size);
            write_u32(&mut fs, base + 8, *size);
            write_u32(&mut fs, base + 12, *flags);
        }
        if shared {
            let sd = offsets + 3 * 0x1c;
            write_u64(&mut fs, sd, 0x200);
            write_u32(&mut fs, sd + 8, body_len as u32);
            write_u32(&mut fs, sd + 12, body_len as u32);
            write_u32(&mut fs, sd + 16, 0);
            write_u32(&mut fs, sd + 20, 1);
            write_u32(&mut fs, sd + 24, 0);
            write_u32(&mut fs, data + 12, 0x0b00_0000);
            let sd_data = data + 4 * 16;
            write_u32(&mut fs, sd_data + 4, body_len as u32);
            write_u32(&mut fs, sd_data + 8, body_len as u32);
            write_u32(&mut fs, sd_data + 12, 0x0b00_0000);
        }
        (fs, infos)
    }

    /// Build a synthetic Smash ARC v2+ (13.0.5) file system table containing two `.nro` entries
    /// (one stored at +0x100, one zstd-compressed at +0x200).
    fn smash_v2_table(stored_len: usize, zstd_stored_len: usize, zstd_raw_len: usize) -> Vec<u8> {
        let p = 0x58 + 12 + 16 + 8;
        let idx = p + 2 * 32;
        let dirs = idx + 2 * 8;
        let offsets = dirs + 8 + 0x34;
        let infos = offsets + 0x1c;
        let f2d = infos + 2 * 16;
        let data = f2d + 2 * 12;
        let mut fs = vec![0u8; data + 2 * 16];
        let hdr = [
            fs.len() as u32,
            2, // n_paths
            2, // n_idx
            1, // n_dirs
            1, // n_off1
            0, // n_hfold
            2, // n_info
            2, // n_sub
            2, // n_data
            0,
            0,
            0,
            0x10,
            0x10,
        ];
        for (i, v) in hdr.iter().enumerate() {
            write_u32(&mut fs, i * 4, *v);
        }
        fs[0x38] = 1; // nreg
        write_u32(&mut fs, 0x3c, 0x000d_0005); // version 13.0.5

        // Path 0 -> idx 0 -> fii 0 -> f2d 0 -> fd 0 (stored at offset 0 in dir)
        let n0 = "lua2cpp_mario.nro";
        write_u32(&mut fs, p, (hash40(n0) & 0xffff_ffff) as u32);
        write_u32(&mut fs, p + 4, n0.len() as u32);
        write_u32(&mut fs, p + 8, (hash40("nro") & 0xffff_ffff) as u32);
        write_u32(&mut fs, p + 12, 3);
        // Path 1 -> idx 1 -> fii 1 -> f2d 1 -> fd 1 (zstd at offset 0x100/4 = 0x40 in dir)
        let n1 = "lua2cpp_link.nro";
        write_u32(&mut fs, p + 32, (hash40(n1) & 0xffff_ffff) as u32);
        write_u32(&mut fs, p + 36, (1u32 << 8) | (n1.len() as u32));
        write_u32(&mut fs, p + 40, (hash40("nro") & 0xffff_ffff) as u32);
        write_u32(&mut fs, p + 44, 3);

        // path-to-info idx table
        write_u32(&mut fs, idx + 4, 0);
        write_u32(&mut fs, idx + 8 + 4, 1);
        // file infos
        write_u32(&mut fs, infos + 8, 0);
        write_u32(&mut fs, infos + 16 + 8, 1);
        // info-to-data
        write_u32(&mut fs, f2d, 0);
        write_u32(&mut fs, f2d + 4, 0);
        write_u32(&mut fs, f2d + 12, 0);
        write_u32(&mut fs, f2d + 16, 1);
        // file data
        write_u32(&mut fs, data, 0);
        write_u32(&mut fs, data + 4, stored_len as u32);
        write_u32(&mut fs, data + 8, stored_len as u32);
        write_u32(&mut fs, data + 16, 0x40); // 4 * 0x40 = 0x100 -> file_off + 0x100 = 0x200
        write_u32(&mut fs, data + 20, zstd_stored_len as u32);
        write_u32(&mut fs, data + 24, zstd_raw_len as u32);
        fs
    }

    fn build_smash_arc(
        table: &[u8],
        payload_100: &[u8],
        payload_200: &[u8],
        payload_300: &[u8],
        compressed_table: bool,
    ) -> Vec<u8> {
        let mut stored_table = Vec::new();
        if compressed_table {
            // Fake zstd frame: ZSTD_MAGIC + fhd(0x20) + raw table bytes
            let mut z = Vec::from(*ZSTD_MAGIC);
            z.push(0x20);
            z.extend_from_slice(table);
            stored_table.extend_from_slice(&0x10u32.to_le_bytes());
            stored_table.extend_from_slice(&(table.len() as u32).to_le_bytes());
            stored_table.extend_from_slice(&(z.len() as u32).to_le_bytes());
            stored_table.extend_from_slice(&((z.len() + 16) as u32).to_le_bytes());
            stored_table.extend_from_slice(&z);
        } else {
            stored_table.extend_from_slice(table);
        }
        let fs_off = 0x400usize;
        let mut blob = vec![0u8; fs_off + stored_table.len()];
        blob[..8].copy_from_slice(SMASH_ARC_MAGIC);
        write_u64(&mut blob, 0x08, 0x38);
        write_u64(&mut blob, 0x10, 0x100);
        write_u64(&mut blob, 0x20, fs_off as u64);
        blob[0x100..0x100 + payload_100.len()].copy_from_slice(payload_100);
        blob[0x200..0x200 + payload_200.len()].copy_from_slice(payload_200);
        if payload_200.len() <= 0x80 {
            blob[0x280..0x284].copy_from_slice(b"two!");
        }
        blob[0x300..0x300 + payload_300.len()].copy_from_slice(payload_300);
        blob[fs_off..].copy_from_slice(&stored_table);
        blob
    }

    #[test]
    fn smash_arc_launch_layout_and_nro_collection() {
        let body = nro(0x80, 0x77);
        let (fs, _) = smash_launch_table(false, 2, body.len());
        let arc_bytes = build_smash_arc(&fs, &body, b"one!", &body, false);
        let arc_file = file("data.arc", arc_bytes.clone());

        let first = smash_arc_entries(&arc_file, None, false).unwrap().unwrap();
        let all_regions = smash_arc_entries(&arc_file, None, true).unwrap().unwrap();
        assert_eq!(
            first.iter().map(|e| e.at).collect::<Vec<_>>(),
            vec![0x100, 0x200]
        );
        assert_eq!(
            all_regions.iter().map(|e| e.at).collect::<Vec<_>>(),
            vec![0x100, 0x200, 0x280]
        );
        assert_eq!(first[0].path, hash40("a.nro"));
        assert_eq!(first[0].ext, hash40("nro"));

        // Shared data directory redirect
        let (fs_shared, _) = smash_launch_table(true, 2, body.len());
        let arc_shared = file(
            "data.arc",
            build_smash_arc(&fs_shared, &body, b"one!", &body, false),
        );
        let ents = smash_arc_entries(&arc_shared, None, false)
            .unwrap()
            .unwrap();
        let nro_e = ents.iter().find(|e| e.ext == hash40("nro")).unwrap();
        assert_eq!(nro_e.at, 0x300);

        // Cycle & bounds rejection
        let (mut fs_cyc, infos) = smash_launch_table(false, 2, body.len());
        write_u32(&mut fs_cyc, infos + 32, 3);
        write_u32(&mut fs_cyc, infos + 36, 0x0030_0000);
        let err = smash_arc_entries(
            &file(
                "data.arc",
                build_smash_arc(&fs_cyc, &body, b"one!", &body, false),
            ),
            None,
            false,
        )
        .unwrap_err();
        assert!(err.contains("cyclic"));

        // Collection: matches current NRO hash and drops superseded older-release NRR hash
        let d = TempDir::new("nro-smash-launch");
        let out = d.join("nro");
        let h_cur = sha(&body);
        let h_superseded = [0x99u8; 32];
        let files = vec![
            file(".nrr/cross2.nrr", nrr(0, &[h_cur, h_superseded])),
            file("data.arc", arc_bytes),
        ];
        let c = collect(&files, &out).unwrap();
        assert_eq!(c.registered, 2);
        assert_eq!(c.rows.len(), 1);
        assert!(c.missing.is_empty());
        assert_eq!(c.rows[0].sha256, hex(&h_cur));
        assert_eq!(
            c.rows[0].found,
            format!("index data.arc#{:010x}", hash40("a.nro"))
        );
        assert_eq!(fs::read(out.join("nro0.nro")).unwrap(), body);
    }

    /// An entry of the index that cannot be read is listed with its reason, and the hashes not
    /// found stay missing: they are not taken for copies of an older release.
    #[test]
    fn an_unreadable_smash_arc_entry_stays_missing_with_its_reason() {
        let n_stored = nro(0x80, 0x31);
        let n_zstd = nro(0x90, 0x42);
        let mut n_zstd_frame = Vec::from(*ZSTD_MAGIC);
        n_zstd_frame.push(0x20);
        n_zstd_frame.extend_from_slice(&n_zstd);
        let table = smash_v2_table(n_stored.len(), n_zstd_frame.len(), n_zstd.len());
        let arc = file(
            "data.arc",
            build_smash_arc(&table, &n_stored, &n_zstd_frame, &[], true),
        );
        let (h_stored, h_zstd, h_old) = (sha(&n_stored), sha(&n_zstd), [0xAAu8; 32]);
        let nrr_file = file(".nrr/a.nrr", nrr(0, &[h_stored, h_zstd, h_old]));
        // the table decodes, the frame of the second NRO does not
        let zstd =
            |frame: &[u8], _: Option<&[u8]>| -> std::result::Result<Option<Vec<u8>>, String> {
                if frame[5..] == n_zstd[..] {
                    return Err("bad frame".into());
                }
                Ok(Some(frame[5..].to_vec()))
            };
        let d = TempDir::new("nro-smash-bad");
        let out = d.join("nro");
        let files = vec![nrr_file, arc];
        let c = collect_with_zstd(&files, &out, Some(&zstd)).unwrap();
        assert_eq!(c.rows.len(), 1);
        let missing: Vec<&str> = c.missing.iter().map(|m| m.0.as_str()).collect();
        let mut want = [hex(&h_zstd), hex(&h_old)];
        want.sort();
        assert_eq!(missing, want);
        assert_eq!(
            c.unreadable,
            [format!(
                "data.arc#{:010x}: bad frame",
                hash40("lua2cpp_link.nro")
            )]
        );

        // a big file that does hold it: the scan finds it there
        let mut pack = vec![0u8; 0x40];
        pack.extend_from_slice(&n_zstd);
        let files = [files, vec![file("other.pack", pack)]].concat();
        let c = collect_with_zstd(&files, &out, Some(&zstd)).unwrap();
        assert_eq!((c.rows.len(), c.missing.len()), (2, 1));

        // a table that cannot be read is listed too
        let body = nro(0x80, 0x77);
        let (mut fs_bad, _) = smash_launch_table(false, 2, body.len());
        let data = fs_bad.len() - 4 * 16;
        write_u32(&mut fs_bad, data + 4, 0x10_0000);
        let files = vec![
            file(".nrr/a.nrr", nrr(0, &[sha(&body)])),
            file(
                "data.arc",
                build_smash_arc(&fs_bad, &body, b"one!", &body, false),
            ),
        ];
        let c = collect(&files, &out).unwrap();
        assert_eq!((c.rows.len(), c.missing.len()), (0, 1));
        assert!(
            c.unreadable.len() == 1 && c.unreadable[0].starts_with("data.arc: "),
            "{:?}",
            c.unreadable
        );
    }

    #[test]
    fn smash_arc_v2_compressed_table_and_entries_collected() {
        let n_stored = nro(0x80, 0x31);
        let n_zstd = nro(0x90, 0x42);
        let mut n_zstd_frame = Vec::from(*ZSTD_MAGIC);
        n_zstd_frame.push(0x20);
        n_zstd_frame.extend_from_slice(&n_zstd);

        let table = smash_v2_table(n_stored.len(), n_zstd_frame.len(), n_zstd.len());
        let arc_bytes = build_smash_arc(&table, &n_stored, &n_zstd_frame, &[], true);

        let h_stored = sha(&n_stored);
        let h_zstd = sha(&n_zstd);
        let h_old = [0xAAu8; 32];

        let files = vec![
            file(".nrr/cross2_130004.nrr", nrr(0, &[h_stored, h_zstd, h_old])),
            file("data.arc", arc_bytes),
        ];

        // Without zstd decoder: data.arc is recorded in skipped and hashes remain missing
        let d1 = TempDir::new("nro-smash-v2-nozstd");
        let c_no = collect(&files, &d1.join("nro")).unwrap();
        assert_eq!(c_no.rows.len(), 0);
        assert_eq!(c_no.skipped, vec!["data.arc".to_string()]);
        assert_eq!(c_no.missing.len(), 3);

        // With zstd decoder: both current NROs are extracted; superseded hash is left out
        let mock_zstd =
            |frame: &[u8], _dict: Option<&[u8]>| -> std::result::Result<Option<Vec<u8>>, String> {
                if frame.len() < 5 || &frame[..4] != ZSTD_MAGIC {
                    return Err("not zstd".into());
                }
                Ok(Some(frame[5..].to_vec()))
            };
        let d2 = TempDir::new("nro-smash-v2-zstd");
        let out = d2.join("nro");
        let c = collect_with_zstd(&files, &out, Some(&mock_zstd)).unwrap();
        assert_eq!(c.registered, 3);
        assert_eq!(c.rows.len(), 2);
        assert!(c.missing.is_empty());
        assert!(c.skipped.is_empty());

        let by_sha: HashMap<String, &NroRow> =
            c.rows.iter().map(|r| (r.sha256.clone(), r)).collect();
        assert_eq!(
            by_sha[&hex(&h_stored)].found,
            format!("index data.arc#{:010x}", hash40("lua2cpp_mario.nro"))
        );
        assert_eq!(
            by_sha[&hex(&h_zstd)].found,
            format!("index data.arc#{:010x}", hash40("lua2cpp_link.nro"))
        );
        assert_eq!(
            fs::read(out.join(format!("{}.nro", by_sha[&hex(&h_stored)].name))).unwrap(),
            n_stored
        );
        assert_eq!(
            fs::read(out.join(format!("{}.nro", by_sha[&hex(&h_zstd)].name))).unwrap(),
            n_zstd
        );
    }

    #[test]
    fn nro_optional_filters_only_missing_listed_hashes_and_keeps_present_ones() {
        let d = TempDir::new("nro-optional");
        let n1 = nro(0x100, 1);
        let h1 = sha(&n1);
        let h_opt = [0xAAu8; 32];
        let h_req = [0xBBu8; 32];
        let files = vec![
            file(".nrr/a.nrr", nrr(0, &[h1, h_opt, h_req])),
            file("a.nro", n1),
        ];
        let out = d.join("out");
        let mut c = collect(&files, &out).unwrap();
        assert_eq!(c.rows.len(), 1);
        assert_eq!(c.missing.len(), 2);

        let tsv = format!(
            "title_id\t0100B05026436000\nnro_optional\t{} {} # absent profiler + present one\n",
            hex(&h_opt).to_uppercase(),
            hex(&h1)
        );
        let opt = optional_hashes_from_tsv(&tsv);
        let moved = c.apply_optional(&opt);
        assert_eq!(moved, 1);
        // Present NRO stays collected even if listed in nro_optional
        assert_eq!(c.rows.len(), 1);
        assert_eq!(c.rows[0].sha256, hex(&h1));
        // Only h_opt moved to optional_missing; h_req stays in missing
        assert_eq!(c.optional_missing, vec![(hex(&h_opt), "a.nrr".to_string())]);
        assert_eq!(c.missing, vec![(hex(&h_req), "a.nrr".to_string())]);
    }

    /// R9-M4: generic scan finds stored NROs and embedded zstd frames in arbitrary archive files,
    /// while skipping Camelot `CRA.` archives.
    #[test]
    fn generic_big_scan_finds_stored_and_embedded_zstd_nros_and_skips_cra() {
        let d = TempDir::new("nro-generic-scan");
        let n_stored = nro(0x100, 7);
        let n_zstd = nro(0x120, 9);
        let n_cra = nro(0x100, 11);
        let (h_stored, h_zstd, h_cra) = (sha(&n_stored), sha(&n_zstd), sha(&n_cra));

        // Build a minimal valid RFC 8878 single-segment raw-block zstd frame wrapping `n_zstd` (0x120 bytes):
        // magic (4) + FHD=0x60 (single_segment=1, fcs_flag=1 -> 2-byte FCS = len - 256) + 3-byte raw last block header + payload.
        let mut zframe = Vec::new();
        zframe.extend_from_slice(ZSTD_MAGIC);
        zframe.push(0x60);
        zframe.extend_from_slice(&((n_zstd.len() - 256) as u16).to_le_bytes());
        let bh: u32 = ((n_zstd.len() as u32) << 3) | (2 << 1) | 1; // last=1, type=2 (compressed)
        zframe.extend_from_slice(&bh.to_le_bytes()[..3]);
        zframe.extend(n_zstd.iter().map(|b| b ^ 0x5A));

        // Archive containing: padding + stored NRO at 0x80 + padding + zstd frame at 0x200 + trailing garbage
        let mut archive = vec![0xAAu8; 0x80];
        archive.extend_from_slice(&n_stored);
        archive.resize(0x200, 0xBB);
        archive.extend_from_slice(&zframe);
        archive.extend_from_slice(b"TRAILING_NON_ZSTD_BYTES");

        // CRA. archive containing n_cra (must be skipped)
        let mut cra = b"CRA.".to_vec();
        cra.resize(0x40, 0);
        cra.extend_from_slice(&n_cra);

        // Mock zstd decoder that strips our 10-byte raw-block zstd header and validates exact frame slice
        let mock_zstd =
            |frame: &[u8], _dict: Option<&[u8]>| -> std::result::Result<Option<Vec<u8>>, String> {
                if frame.len() < 10 || &frame[..4] != ZSTD_MAGIC {
                    return Err("not zstd".into());
                }
                if frame.len() != zframe.len() {
                    return Err(format!(
                        "trailing bytes: {} != {}",
                        frame.len(),
                        zframe.len()
                    ));
                }
                Ok(Some(frame[10..].iter().map(|b| b ^ 0x5A).collect()))
            };

        let files = vec![
            file(".nrr/g.nrr", nrr(0, &[h_stored, h_zstd, h_cra])),
            file("pack/data.bin", archive),
            file("pack/game.cra", cra),
        ];
        let out = d.join("out");
        let c = collect_with_zstd(&files, &out, Some(&mock_zstd)).unwrap();
        assert_eq!(c.registered, 3);
        assert_eq!(c.rows.len(), 2);
        assert_eq!(c.missing, vec![(hex(&h_cra), "g.nrr".to_string())]);

        let by_sha: HashMap<String, &NroRow> =
            c.rows.iter().map(|r| (r.sha256.clone(), r)).collect();
        assert_eq!(by_sha[&hex(&h_stored)].found, "stored pack/data.bin+0x80");
        assert_eq!(by_sha[&hex(&h_zstd)].found, "zstd pack/data.bin+0x200");
        assert_eq!(
            fs::read(out.join(format!("{}.nro", by_sha[&hex(&h_stored)].name))).unwrap(),
            n_stored
        );
        assert_eq!(
            fs::read(out.join(format!("{}.nro", by_sha[&hex(&h_zstd)].name))).unwrap(),
            n_zstd
        );
    }
}
