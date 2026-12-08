//! Team Ninja `databin` / `patchbin` indexed streams (`ktgl_databin_shaders`, nxnative 100a5f2).

use crate::bytes::{contains, field_ok, u32le, u64le};
use crate::ctl::GLSLC_MAGIC;
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;
use std::collections::HashSet;

pub const KTGL_DATABIN: &[u8; 16] = b"\x01\0\0\0\x18\0\0\0\x01\0\0\0\0\0\0\0";
pub const KTGL_TDPACK: &[u8; 8] = b"tdpack\0\0";

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

pub fn ktgl_databin_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let total_len = src.len();
    let hdr = src.read(0, 0x20).map_err(ioerr)?;
    field_ok(&hdr, 0x10, 8, label)?;
    let start = u32le(&hdr, 0x10)? as u64;
    let length = u32le(&hdr, 0x14)? as u64;
    let Some(end) = start.checked_add(length) else {
        red!("{label}: invalid databin index range");
    };
    if start != 0x20 || end > total_len || length < 16 {
        red!("{label}: invalid databin index range");
    }
    // Read the index section (from start..end); offsets inside are file-relative (`start` = 0x20).
    let idx = src.read(start, length as usize).map_err(ioerr)?;
    let idx_at = |file_off: usize, n: usize, wh: &str| -> Res<&[u8]> {
        let rel = file_off
            .checked_sub(start as usize)
            .ok_or_else(|| Failure::Red(format!("{wh}: invalid databin record offset")))?;
        field_ok(&idx, rel, n, wh)?;
        Ok(&idx[rel..rel + n])
    };

    let count = u32le(&idx, 0)? as usize;
    let map_offset = u32le(&idx, 4)? as usize;
    let count_again = u32le(&idx, 8)? as usize;
    if count == 0
        || count != count_again
        || map_offset != 16 + count * 4
        || (map_offset as u64) > length
    {
        red!("{label}: invalid databin record table");
    }
    let table_end = (start as usize) + map_offset;
    let mut field_offset = 0usize;
    if count > 1 {
        let pair = idx_at(start as usize + 16, 8, label)?;
        let first = u32le(pair, 0)?;
        let second = u32le(pair, 4)?;
        if second.wrapping_sub(first) == 24 {
            field_offset = 8;
        }
    }
    let aligned = (end + 0xffff) & !0xffff;
    let payload = if aligned <= total_len {
        let pad_len = (aligned - end) as usize;
        let pad = src.read(end, pad_len).map_err(ioerr)?;
        if pad.iter().all(|&b| b == 0) {
            aligned
        } else {
            end
        }
    } else {
        end
    };

    let mut found = Vec::new();
    let mut seen: HashSet<(u64, u64, u64)> = HashSet::new();
    let end_usize = end as usize;
    for i in 1..count {
        let rec_bytes = idx_at(start as usize + 16 + i * 4, 4, label)?;
        let record = u32le(rec_bytes, 0)? as usize;
        let where_str = format!("{label}#{i}");
        if record < table_end || record + field_offset + 16 > end_usize {
            red!("{where_str}: invalid databin record offset");
        }
        if field_offset == 0 && record >= table_end + 40 {
            let sentinel = idx_at(record - 40, 12, &where_str)?;
            if sentinel == [0xff; 12] {
                continue;
            }
        }
        let rec_fields = idx_at(record + field_offset, 16, &where_str)?;
        let offset = u64le(rec_fields, 0)?;
        let raw_size = u32le(rec_fields, 8)? as u64;
        let stored_size = u32le(rec_fields, 12)? as u64;
        if raw_size == 0 {
            continue;
        }
        let at = payload.checked_add(offset);
        let invalid_range = stored_size == 0
            || at
                .and_then(|a| a.checked_add(stored_size))
                .is_none_or(|e| e > total_len);
        if invalid_range {
            if field_offset != 0 {
                // Compact external record pointing into a `rom:/...` name after an 0xff*8 sentinel.
                let lo = (table_end + 24).saturating_sub(start as usize);
                let hi = (record + 5).min(end_usize).saturating_sub(start as usize);
                if lo <= hi && hi <= idx.len() {
                    let window = &idx[lo..hi];
                    if let Some(rel_pos) = memchr::memmem::rfind(window, b"rom:/") {
                        let name_file = (start as usize) + lo + rel_pos;
                        let name_idx = lo + rel_pos;
                        let record_idx = record - (start as usize);
                        let end_idx = end_usize - (start as usize);
                        if name_file >= (start as usize) + 24
                            && idx[name_idx - 24..name_idx - 16] == [0xff; 8]
                            && !idx[name_idx..record_idx].contains(&0)
                            && idx[record_idx..end_idx].contains(&0)
                        {
                            continue;
                        }
                    }
                }
            }
            red!("{where_str}: invalid databin member range");
        }
        let at = at.unwrap();
        let member = (at, raw_size, stored_size);
        if !seen.insert(member) {
            continue;
        }
        let body = if raw_size == stored_size {
            let head = src.read(at, (stored_size as usize).min(8)).map_err(ioerr)?;
            if head.as_slice() != KTGL_TDPACK {
                continue;
            }
            src.read(at, stored_size as usize).map_err(ioerr)?
        } else {
            let probe = src
                .read(at, (stored_size as usize).min(256))
                .map_err(ioerr)?;
            let head = match crate::inflate::run(&probe, crate::inflate::Wrap::Zlib, Some(8)) {
                Ok(z) => z.out,
                Err(_) => match crate::zlibx::decompress(&probe, Some(8)) {
                    Ok(z) => z.out,
                    Err(e) => red!("error: {e}"),
                },
            };
            if head.as_slice() != KTGL_TDPACK {
                continue;
            }
            let raw_data = src.read(at, stored_size as usize).map_err(ioerr)?;
            let want = raw_size as usize;
            if let Ok(z) =
                crate::inflate::run(&raw_data, crate::inflate::Wrap::Zlib, Some(want + 1))
                && z.eof
                && z.used == raw_data.len()
                && z.out.len() == want
            {
                z.out
            } else {
                let z = crate::zlibx::decompress(&raw_data, Some(want + 1))
                    .map_err(|e| Failure::Red(format!("error: {e}")))?;
                if !z.eof || z.used != raw_data.len() || z.out.len() != want {
                    red!("{where_str}: invalid tdpack inflated size");
                }
                z.out
            }
        };
        if contains(&body, &GLSLC_MAGIC) {
            found.extend(glslc_shaders(&body, &where_str, true, &[])?);
        }
    }
    Ok(found)
}
