//! Halley asset packs carrying Switch shaders (Wargroove) (`dm/gfx/tools/halley_pack.py`, nxnative 100a5f2).

use crate::aes::Aes128;
use crate::error::{Failure, Res};
use crate::nvn::bnsh_shaders;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use std::path::{Path, PathBuf};

pub const MAGIC: &[u8; 8] = b"HALLEYPK";
const HEADER_SIZE: usize = 40;
const MAX_INDEX: u64 = 64 << 20;

#[derive(Clone)]
pub struct HalleyJob {
    pub file: FileRef,
    pub main: PathBuf,
}

impl HalleyJob {
    pub fn identity(&self) -> Vec<String> {
        vec![format!(
            "halley:{}:{}:{}:{}",
            self.file.root,
            self.file.rel,
            self.file.loc.len(),
            self.main.display()
        )]
    }
}

fn value(msg: impl Into<String>) -> Failure {
    Failure::Red(format!("ValueError: {}", msg.into()))
}

fn read_shader_entries(
    index: &[u8],
    data_size: usize,
    typed: bool,
) -> Result<Vec<(String, usize, usize)>, String> {
    let mut pos = 0usize;
    let take = |pos: &mut usize, size: usize| -> Result<&[u8], String> {
        let Some(end) = pos.checked_add(size) else {
            return Err("truncated asset database".into());
        };
        if end > index.len() {
            return Err("truncated asset database".into());
        }
        let s = &index[*pos..end];
        *pos = end;
        Ok(s)
    };
    let count = |pos: &mut usize| -> Result<usize, String> {
        let b = take(pos, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let string = |pos: &mut usize| -> Result<&[u8], String> {
        let n = count(pos)?;
        take(pos, n)
    };

    let mut entries = Vec::new();
    let shader_kind = if typed { 5 } else { 4 };
    let n_groups = count(&mut pos)?;
    for _ in 0..n_groups {
        let kind = count(&mut pos)?;
        if typed && count(&mut pos)? != kind {
            return Err("asset database key and type differ".into());
        }
        let n_items = count(&mut pos)?;
        for _ in 0..n_items {
            let name = string(&mut pos)?;
            let location = string(&mut pos)?;
            if typed && count(&mut pos)? != 3 {
                return Err("asset metadata is not a map".into());
            }
            let n_meta = count(&mut pos)?;
            for _ in 0..n_meta {
                let _key = string(&mut pos)?;
                let value_type = if typed { count(&mut pos)? } else { 1 };
                match value_type {
                    1 => {
                        let _ = string(&mut pos)?;
                    }
                    4 => {
                        let _ = take(&mut pos, 4)?;
                    }
                    16 => {
                        let _ = take(&mut pos, 1)?;
                    }
                    other => return Err(format!("unsupported asset metadata type {other}")),
                }
            }
            if kind == shader_kind && name.ends_with(b":glsl") {
                let loc_s = std::str::from_utf8(location)
                    .map_err(|e| format!("invalid shader location: {e}"))?;
                let mut parts = loc_s.split(':');
                let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
                    return Err("invalid shader asset location".into());
                };
                let off: usize = a
                    .parse()
                    .map_err(|e| format!("invalid shader asset offset: {e}"))?;
                let size: usize = b
                    .parse()
                    .map_err(|e| format!("invalid shader asset size: {e}"))?;
                if off > data_size || size < 20 || size > data_size - off {
                    return Err("shader asset lies outside the pack".into());
                }
                let name_s = std::str::from_utf8(name)
                    .map_err(|e| format!("invalid shader asset name: {e}"))?;
                entries.push((name_s.to_string(), off, size));
            }
        }
    }
    if pos != index.len() {
        return Err("trailing bytes in asset database".into());
    }
    Ok(entries)
}

pub fn shader_entries(
    index: &[u8],
    data_size: usize,
) -> Result<Vec<(String, usize, usize)>, String> {
    match read_shader_entries(index, data_size, false) {
        Ok(v) => Ok(v),
        Err(legacy_err) => match read_shader_entries(index, data_size, true) {
            Ok(v) => Ok(v),
            Err(typed_err) => Err(format!(
                "invalid Halley asset database ({legacy_err}; {typed_err})"
            )),
        },
    }
}

fn b64_encode16(input: &[u8; 16]) -> [u8; 16] {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    // First 16 base64 chars come from the first 12 bytes (4 groups of 3 bytes -> 16 chars)
    let mut out = [0u8; 16];
    for g in 0..4 {
        let a = input[g * 3] as u32;
        let b = input[g * 3 + 1] as u32;
        let c = input[g * 3 + 2] as u32;
        let v = (a << 16) | (b << 8) | c;
        out[g * 4] = T[((v >> 18) & 63) as usize];
        out[g * 4 + 1] = T[((v >> 12) & 63) as usize];
        out[g * 4 + 2] = T[((v >> 6) & 63) as usize];
        out[g * 4 + 3] = T[(v & 63) as usize];
    }
    out
}

/// First 16 base64 bytes of the first four MT19937 words seeded by `seed`.
pub fn pack_key(seed: u32) -> [u8; 16] {
    let mut state = [0u32; 401];
    state[0] = seed;
    for i in 1..401 {
        let prev = state[i - 1];
        state[i] = 1812433253u32
            .wrapping_mul(prev ^ (prev >> 30))
            .wrapping_add(i as u32);
    }
    let mut raw = [0u8; 16];
    for i in 0..4 {
        let x = (state[i] & 0x8000_0000) | (state[i + 1] & 0x7fff_ffff);
        let mut y = state[i + 397] ^ (x >> 1) ^ if x & 1 != 0 { 0x9908_b0df } else { 0 };
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        raw[i * 4..i * 4 + 4].copy_from_slice(&y.to_le_bytes());
    }
    b64_encode16(&raw)
}

pub fn pack_seeds_from_text(code: &[u8]) -> Vec<u32> {
    let mut tail = [0u8; 12];
    tail[0..4].copy_from_slice(&0xa901_7fffu32.to_le_bytes());
    tail[4..8].copy_from_slice(&0xf900_07ffu32.to_le_bytes());
    tail[8..12].copy_from_slice(&0x321c_03e0u32.to_le_bytes());
    let mut out = Vec::new();
    for pos in memchr::memmem::find_iter(code, &tail) {
        let Some(off) = pos.checked_sub(0x1c) else {
            continue;
        };
        if !off.is_multiple_of(4) || off + 28 > code.len() {
            continue;
        }
        let w = |i: usize| -> u32 {
            u32::from_le_bytes(code[off + i * 4..off + i * 4 + 4].try_into().unwrap())
        };
        let (setup, dest, init, lo, hi, seed_arg, seed_call) =
            (w(0), w(1), w(2), w(3), w(4), w(5), w(6));
        if (setup, dest, seed_arg) != (0xd100_23a0, 0xaa08_03f3, 0xd100_23a0) {
            continue;
        }
        if init >> 26 != 0x25 || seed_call >> 26 != 0x25 {
            continue;
        }
        if (lo & 0xffe0_001f, hi & 0xffe0_001f) == (0x5280_0001, 0x72a0_0001) {
            out.push((((hi >> 5) & 0xffff) << 16) | ((lo >> 5) & 0xffff));
        }
    }
    out
}

fn pack_seeds(main_path: &Path) -> Res<Vec<u32>> {
    let m = ibuilder_nso::read(main_path).map_err(|e| Failure::Red(format!("ValueError: {e}")))?;
    let (start, size) = (m.segments[0].0 as usize, m.segments[0].1 as usize);
    let end = start.saturating_add(size).min(m.image.len());
    Ok(pack_seeds_from_text(&m.image[start..end]))
}

pub fn is_shader_record(data: &[u8], size: usize) -> bool {
    if data.len() < 20 || size < 12 {
        return false;
    }
    let mut prefix = [0u8; 12];
    prefix[0..4].copy_from_slice(&1u32.to_le_bytes());
    prefix[4..8].copy_from_slice(&3u32.to_le_bytes());
    prefix[8..12].copy_from_slice(&((size - 12) as u32).to_le_bytes());
    data[..12] == prefix && &data[12..20] == b"BNSH\0\0\0\0"
}

pub fn shader_members(src: &dyn Source, main_path: &Path) -> Res<Vec<(String, Vec<u8>)>> {
    let end = src.len();
    let hdr = src
        .read(0, HEADER_SIZE)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if hdr.len() != HEADER_SIZE {
        return Err(value("invalid Halley asset pack header"));
    }
    let iv: [u8; 16] = hdr[8..24].try_into().unwrap();
    let index_start = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
    let data_start = u64::from_le_bytes(hdr[32..40].try_into().unwrap());
    if &hdr[0..8] != MAGIC
        || index_start != HEADER_SIZE as u64
        || index_start + 8 > data_start
        || data_start > end
    {
        return Err(value("invalid Halley asset pack header"));
    }
    let sz_buf = src
        .read(HEADER_SIZE as u64, 8)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if sz_buf.len() != 8 {
        return Err(value("invalid Halley asset pack header"));
    }
    let index_size = u64::from_le_bytes(sz_buf.try_into().unwrap());
    let packed_len = data_start - (HEADER_SIZE as u64 + 8);
    if index_size > MAX_INDEX || packed_len > MAX_INDEX {
        return Err(value("Halley asset database is too large"));
    }
    let packed = src
        .read(HEADER_SIZE as u64 + 8, packed_len as usize)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let inf = crate::zlibx::decompress(&packed, Some(index_size as usize + 1))
        .map_err(|e| Failure::Red(format!("error: {e}")))?;
    if inf.out.len() as u64 != index_size || !inf.eof || inf.used != packed.len() {
        return Err(value("Halley asset database length mismatch"));
    }
    let entries = shader_entries(&inf.out, (end - data_start) as usize).map_err(value)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let mut data = src
        .read(data_start, (end - data_start) as usize)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;

    if iv.iter().any(|&b| b != 0) {
        if !data.len().is_multiple_of(16) {
            return Err(value("encrypted Halley data is not block-aligned"));
        }
        let (_, off, size) = &entries[0];
        let block = *off & !15;
        let prev: [u8; 16] = if block != 0 {
            data[block - 16..block].try_into().unwrap()
        } else {
            iv
        };
        let sample_end = (off + 20 + 15) & !15;
        if sample_end > data.len() {
            return Err(value("encrypted Halley data is truncated"));
        }
        let sample = &data[block..sample_end];
        let mut found_key = None;
        for seed in pack_seeds(main_path)? {
            let key = pack_key(seed);
            let aes = Aes128::new(&key);
            let probe = aes.cbc_decrypt(&prev, sample);
            if is_shader_record(&probe[off - block..], *size) {
                found_key = Some(key);
                break;
            }
        }
        let Some(key) = found_key else {
            return Err(value("no pack seed in main opens the Halley shader data"));
        };
        let aes = Aes128::new(&key);
        data = aes.cbc_decrypt(&iv, &data);
        let Some(&pad) = data.last() else {
            return Err(value("invalid Halley asset pack padding"));
        };
        let pad_n = pad as usize;
        if !(1..=16).contains(&pad_n)
            || pad_n > data.len()
            || !data[data.len() - pad_n..].iter().all(|&b| b == pad)
        {
            return Err(value("invalid Halley asset pack padding"));
        }
        data.truncate(data.len() - pad_n);
    }

    let mut out = Vec::with_capacity(entries.len());
    for (name, off, size) in entries {
        if off + size > data.len() {
            return Err(value(format!(
                "{name}: invalid Halley Switch shader record"
            )));
        }
        let record = data[off..off + size].to_vec();
        if !is_shader_record(&record, size) {
            return Err(value(format!(
                "{name}: invalid Halley Switch shader record"
            )));
        }
        out.push((name, record));
    }
    Ok(out)
}

pub fn run(cx: &Ctx<'_>, job: &HalleyJob) -> Result<FileResult, String> {
    match run_inner(cx, job) {
        Ok(r) => Ok(r),
        Err(Failure::Unsupported(m)) => Err(m),
        Err(e) => {
            let msg = e.to_string();
            let name = job.file.rel.as_str();
            let why = if msg
                .trim_start_matches('/')
                .starts_with(name.trim_start_matches('/'))
            {
                msg
            } else {
                format!("{name}: {msg}")
            };
            cx.print(&format!("[RED] {why} (its shaders are left out)"));
            Ok(FileResult {
                rel: job.file.rel.clone(),
                uniq: vec![],
                pairs: vec![],
                extra: crate::scan_types::Extra::Unreadable { why, count: 1 },
            })
        }
    }
}

fn run_inner(cx: &Ctx<'_>, job: &HalleyJob) -> Res<FileResult> {
    let src = job
        .file
        .loc
        .open()
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let mut found: Vec<Shader> = Vec::new();
    for (name, record) in shader_members(&src, &job.main)? {
        found.extend(bnsh_shaders(
            &record,
            12,
            &format!("/{}/{name}", job.file.rel),
        )?);
    }
    finish(cx, &job.file.rel, found, [], Trees::new())
}
