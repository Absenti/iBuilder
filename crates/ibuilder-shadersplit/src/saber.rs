//! Saber Interactive Switch shader caches (`shadercachenx.sdc`, `common_nx64_*.sdc`, nxnative 100a5f2).

use crate::bytes::{field_ok, find_all, span, u32le, u64le};
use crate::ctl::{CTL_MAGIC, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;

fn saber_sdc_blocks(d: &[u8], label: &str, combined: bool) -> Res<Vec<(usize, Vec<u8>)>> {
    field_ok(d, 0, 12, label)?;
    let first = u32le(d, 0)? as usize;
    let second = u32le(d, 4)? as usize;
    let third = u32le(d, 8)? as usize;
    let streams: Vec<(usize, usize, Option<usize>)> = if combined {
        if first != 20230112 || second != d.len() - 12 || !(0 < third && third <= (1 << 30)) {
            red!("{label}: invalid combined shader cache header");
        }
        vec![(12, second, Some(third))]
    } else {
        let Some(data) = d.len().checked_sub(third) else {
            red!("{label}: invalid indexed shader cache header");
        };
        if !(16 <= data && data <= d.len())
            || !(0 < first && first <= (data - 16) / 8)
            || {
                field_ok(d, 12, 4, label)?;
                u32le(d, 12)? != 1
            }
        {
            red!("{label}: invalid indexed shader cache header");
        }
        let mut s = Vec::with_capacity(first);
        let mut at = 16usize;
        let mut index_count = 0usize;
        let mut offset = data;
        for i in 0..first {
            field_ok(d, at, 8, label)?;
            let size = u32le(d, at)? as usize;
            let entries = u32le(d, at + 4)? as usize;
            let Some(next_at) = entries
                .checked_mul(12)
                .and_then(|n| at.checked_add(8).and_then(|a| a.checked_add(n)))
            else {
                red!("{label}: invalid shader cache block {i}");
            };
            at = next_at;
            if at > data || size == 0 || size > d.len() - offset {
                red!("{label}: invalid shader cache block {i}");
            }
            s.push((offset, size, None));
            index_count = index_count.saturating_add(entries);
            offset += size;
        }
        if at != data || index_count != second || offset != d.len() {
            red!("{label}: shader cache block sizes do not fill the file");
        }
        s
    };

    let mut out = Vec::with_capacity(streams.len());
    for (offset, size, expected) in streams {
        let where_str = format!("{label} block at {offset:#x}");
        let budget = expected
            .unwrap_or_else(|| (1usize << 30).min((1usize << 20).max(size.saturating_mul(256))));
        let slice = &d[offset..offset + size];
        let body = if let Ok(z) =
            crate::inflate::run(slice, crate::inflate::Wrap::Zlib, Some(budget + 1))
            && z.eof
            && z.used == slice.len()
            && z.out.len() <= budget
            && expected.is_none_or(|e| z.out.len() == e)
        {
            z.out
        } else {
            let z = crate::zlibx::decompress(slice, Some(budget + 1))
                .map_err(|e| Failure::Red(format!("{where_str}: invalid zlib stream ({e})")))?;
            if !z.eof
                || z.used != slice.len()
                || z.out.len() > budget
                || expected.is_some_and(|e| z.out.len() != e)
            {
                red!("{where_str}: zlib stream does not match its declared or bounded size");
            }
            z.out
        };
        out.push((offset, body));
    }
    Ok(out)
}

/// `saber_sdc_shaders(d, label, combined)`: byte-packed NVN stages preceded by 4 u64s `(0x20, nctl, ncode, pcode)`.
pub fn saber_sdc_shaders(d: &[u8], label: &str, combined: bool) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    for (block, body) in saber_sdc_blocks(d, label, combined)? {
        let mut end = 0usize;
        for c in find_all(&body, &CTL_MAGIC) {
            if c < end + 0x20 {
                continue;
            }
            field_ok(&body, c - 0x20, 8, label)?;
            if u64le(&body, c - 0x20)? != 0x20 {
                continue;
            }
            let where_str = format!("{label}#SDC@{block:#x}:{:#x}", c - 0x20);
            field_ok(&body, c - 0x18, 24, &where_str)?;
            let nctl = u64le(&body, c - 0x18)? as usize;
            let ncode = u64le(&body, c - 0x10)? as usize;
            let pcode = u64le(&body, c - 0x08)? as usize;
            if nctl < 0x754 || (pcode as u64) != 0x20u64 + (nctl as u64) || ncode == 0 {
                red!("{where_str}: invalid shader record lengths");
            }
            let ctl = span(&body, c, nctl, &where_str)?;
            let code = span(&body, c + nctl, ncode, &where_str)?;
            let st = glslc_stage(ctl, code)?;
            let why = match st {
                Some(s) => check(s, ctl, code)?,
                None => Some("unknown stage"),
            };
            if let Some(w) = why {
                red!("{where_str}: {w}");
            }
            out.push(Shader::new(where_str, st.unwrap(), ctl, code));
            end = c + nctl + ncode;
        }
    }
    if out.is_empty() {
        red!("{label}: no NVN shader records in the cache");
    }
    Ok(out)
}
