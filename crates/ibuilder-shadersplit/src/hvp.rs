//! Godot Switch port HVP archives (Brotato): LZO1X-compressed `.zfx` effects (`hvp_shaders`, nxnative 100a5f2).

use crate::bytes::{find_all, u32le};
use crate::ctl::{CTL_MAGIC, GFX_MAGIC, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;

pub const HVP6: &[u8; 8] = b"\0\0\x06\0\0\0\0\0";
const HEADER_SIZE: usize = 20;
const ENTRY_SIZE: usize = 28;

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

pub fn hvp_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let end = src.len();
    let hdr = src.read(0, HEADER_SIZE).map_err(ioerr)?;
    if hdr.len() < HEADER_SIZE {
        red!("{label}: HVP index runs past the archive");
    }
    let count = u32le(&hdr, 8)? as u64;
    let name_size = u32le(&hdr, 16)? as u64;
    let Some(index_end) = (HEADER_SIZE as u64).checked_add(name_size).and_then(|n| {
        count
            .checked_mul(ENTRY_SIZE as u64)
            .and_then(|m| n.checked_add(m))
    }) else {
        red!("{label}: HVP index runs past the archive");
    };
    if index_end > end {
        red!("{label}: HVP index runs past the archive");
    }
    let names = src
        .read(HEADER_SIZE as u64, name_size as usize)
        .map_err(ioerr)?;
    let index = src
        .read(
            HEADER_SIZE as u64 + name_size,
            (count as usize) * ENTRY_SIZE,
        )
        .map_err(ioerr)?;

    let mut found = Vec::new();
    for row in index.as_chunks::<ENTRY_SIZE>().0 {
        let flags = u32le(row, 4)?;
        if flags == 4 {
            continue;
        }
        let size = u32le(row, 12)? as usize;
        let name_at = u32le(row, 16)? as usize;
        let offset = u32le(row, 20)? as u64;
        let stored = u32le(row, 24)? as u64;
        let Some(rel_end) = names
            .get(name_at..)
            .and_then(|s| s.iter().position(|&b| b == 0))
        else {
            red!("{label}: invalid HVP name offset {name_at:#x}");
        };
        let name = &names[name_at..name_at + rel_end];
        if !name.ends_with(b".zfx") {
            continue;
        }
        let name_str = std::str::from_utf8(name)
            .map_err(|e| Failure::Red(format!("UnicodeDecodeError: {e}")))?;
        let where_str = format!("{label}#HVP@{offset:#x}/{name_str}");
        if !(index_end <= offset
            && offset <= end
            && 0 < stored
            && stored <= end - offset
            && 0 < size
            && size < (1 << 28))
        {
            red!("{where_str}: invalid HVP effect size or location");
        }
        let mut body = src.read(offset, stored as usize).map_err(ioerr)?;
        if flags == 1 {
            let mut decoded = vec![0u8; size];
            let (rc, written) = crate::forge::lzo1x_decompress_safe(&body, &mut decoded);
            if rc != 0 || written != size {
                red!(
                    "ValueError: LZO1X decompression failed ({rc}, got {written} of {size} bytes)"
                );
            }
            body = decoded;
        }
        if (flags != 0 && flags != 1) || body.len() != size || body.get(4..8) != Some(b"SERZ") {
            red!("{where_str}: invalid HVP effect encoding");
        }
        for c in find_all(&body, &CTL_MAGIC) {
            if c + 0x760 > body.len() {
                continue;
            }
            let code_size = u32le(&body, c + 0x704)? as usize;
            let Some(k) = c.checked_sub(code_size) else {
                continue;
            };
            if k < 8 || body[k..k + 4] != GFX_MAGIC {
                continue;
            }
            let l_code = u32le(&body, k - 8)? as usize;
            let l_ctl = u32le(&body, k - 4)? as usize;
            let control_size = u32le(&body, c + 0x20)? as usize;
            if (l_code, l_ctl) != (code_size, control_size)
                || !(0x760 <= control_size && control_size <= body.len() - c)
            {
                red!("{where_str}: invalid NVN stage lengths at {k:#x}");
            }
            let ctl = &body[c..c + l_ctl];
            let code = &body[k..c];
            let stage = glslc_stage(ctl, code)?;
            let why = match stage {
                Some(st) => check(st, ctl, code)?,
                None => Some("unknown NVN stage"),
            };
            if let Some(w) = why {
                red!("{where_str}: {w}");
            }
            found.push(Shader::new(
                format!("{where_str}@{k:#x}"),
                stage.unwrap(),
                ctl,
                code,
            ));
        }
    }
    Ok(found)
}
