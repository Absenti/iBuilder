//! Glacier RPKG v2 base archives (`dm/gfx/tools/rpkg.py`, nxnative `2673fc00`).
//! Only `MATE` (`ETAM`) resources contain the NVN2 material programs.

use crate::bytes::{field_ok, u32le, u64le};
use crate::ctl::{St, check, nvn2_ctl, nvn2_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;

pub const MAGIC: &[u8; 5] = b"2KPR\x01";

fn span<'a>(d: &'a [u8], off: usize, len: usize, label: &str) -> Res<&'a [u8]> {
    let end = off
        .checked_add(len)
        .ok_or_else(|| Failure::Red(format!("{label}: span overflow")))?;
    if end > d.len() {
        red!(
            "{label}: span {off:#x}..{end:#x} lies outside {:#x} bytes",
            d.len()
        );
    }
    Ok(&d[off..end])
}

pub fn material_shaders(data: &[u8], label: &str) -> Res<Vec<Shader>> {
    field_ok(data, 0, 8, label)?;
    let base = u32le(data, 0)? as usize;
    let size = u32le(data, 4)? as usize;
    let body = span(data, base, size, label)?;
    field_ok(body, 8, 8, label)?;
    let count = u32le(body, 8)? as usize;
    let table = u32le(body, 12)? as usize;
    let mut out = Vec::new();
    for i in 0..count {
        let where_s = format!("{label}#{i}");
        let rec = table
            .checked_add(i.saturating_mul(0x50))
            .ok_or_else(|| Failure::Red(format!("{where_s}: table offset overflow")))?;
        field_ok(body, rec, 0x18, &where_s)?;
        let tag = u32le(body, rec)?;
        let offset = u32le(body, rec + 16)? as usize;
        let length = u32le(body, rec + 20)? as usize;
        if tag != 0xf0f1_f2f3 {
            red!("{where_s}: invalid MATE program tag");
        }
        let program = span(body, offset, length, &where_s)?;
        field_ok(program, 0, 12, &where_s)?;
        let nk = u32le(program, 0)? as usize;
        let nc = u32le(program, 4)? as usize;
        let control = u32le(program, 8)? as usize;
        if control != 0x90usize.saturating_add(nk) || control.saturating_add(nc) != length || nk < 4
        {
            red!("{where_s}: inconsistent MATE program lengths");
        }
        let code = &program[0x90..control];
        let ctl = &program[control..];
        if !nvn2_ctl(ctl) || (u32le(ctl, 0x30)? as usize) != nc {
            red!("{where_s}: invalid MATE NVN2 control section");
        }
        let Some(stage) = nvn2_stage(ctl, code) else {
            red!("{where_s}: invalid MATE shader stage or header");
        };
        if matches!(stage, St::Vs | St::Ps | St::Hs | St::Ds | St::Gs) && nk < 0x80 {
            red!("{where_s}: invalid MATE shader stage or header");
        }
        if let Some(why) = check(stage, ctl, code)? {
            red!("{where_s}: {why}");
        }
        out.push(Shader {
            label: where_s,
            st: stage,
            ctl: ctl.to_vec(),
            code: code.to_vec(),
        });
    }
    Ok(out)
}

pub fn shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let size = src.len();
    if size < 25 {
        red!("{label}: invalid RPKG index sizes");
    }
    let hdr = src.read(13, 12).map_err(io)?;
    if hdr.len() < 12 {
        red!("{label}: invalid RPKG index sizes");
    }
    let count = u32le(&hdr, 0)? as u64;
    let index_size = u32le(&hdr, 4)? as u64;
    let meta_size = u32le(&hdr, 8)? as u64;
    if index_size != 20 * count
        || meta_size < 24 * count
        || 25u64.saturating_add(index_size).saturating_add(meta_size) > size
    {
        red!("{label}: invalid RPKG index sizes");
    }
    let index = src.read(25, index_size as usize).map_err(io)?;
    let meta = src.read(25 + index_size, meta_size as usize).map_err(io)?;
    let data_start = 25 + index_size + meta_size;
    let mut pos = 0usize;
    let mut out = Vec::new();
    for i in 0..(count as usize) {
        let base = i * 20;
        let key = u64le(&index, base)?;
        let offset = u64le(&index, base + 8)?;
        let packed = u32le(&index, base + 16)? as u64;
        field_ok(&meta, pos, 24, label)?;
        let kind = &meta[pos..pos + 4];
        let refs = u32le(&meta, pos + 4)? as usize;
        let raw = u32le(&meta, pos + 12)? as u64;
        pos = pos
            .checked_add(24)
            .and_then(|p| p.checked_add(refs))
            .ok_or_else(|| Failure::Red(format!("{label}: inconsistent RPKG metadata length")))?;
        if kind != b"ETAM" {
            continue;
        }
        let where_s = format!("{label}#{key:016x}.MATE");
        let stored = if packed != 0 { packed } else { raw };
        if offset < data_start || offset.saturating_add(stored) > size {
            red!("{where_s}: material lies outside RPKG data");
        }
        let bytes = src.read(offset, stored as usize).map_err(io)?;
        let data = if packed != 0 {
            const LZ4_MAX_RATIO: u64 = 255;
            if raw > 0
                && (bytes.is_empty() || raw > LZ4_MAX_RATIO.saturating_mul(bytes.len() as u64))
            {
                red!(
                    "{where_s}: an LZ4 block of {} bytes that would expand to {raw} (exceeds {LZ4_MAX_RATIO} to 1)",
                    bytes.len()
                );
            }
            let out = crate::uepak::lz4_block(&bytes, raw as usize)
                .map_err(|e| Failure::Red(format!("{where_s}: {e}")))?;
            if out.len() != raw as usize {
                red!(
                    "{where_s}: LZ4 decoded {:#x} bytes, expected {:#x}",
                    out.len(),
                    raw
                );
            }
            out
        } else {
            bytes
        };
        out.extend(material_shaders(&data, &where_s)?);
    }
    if pos != meta_size as usize {
        red!("{label}: inconsistent RPKG metadata length");
    }
    Ok(out)
}
