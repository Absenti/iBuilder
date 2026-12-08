//! Jade Engine BPAK shader archives (Beyond Good & Evil - 20th Anniversary Edition): LZ4-compressed `.sbc` records (`bpak_shaders`, nxnative 100a5f2).

use crate::bytes::{field_ok, span, u32le, u64le};
use crate::ctl::{CS_MAGIC, GFX_MAGIC, St, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;

pub const BPAK_SHADER: &[u8; 16] = b"BPAK\x01\0\0\0\x02\0\0\0\x01\0\0\0";

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

pub fn bpak_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let size = src.len();
    let header = src.read(0, 24).map_err(ioerr)?;
    field_ok(&header, 16, 8, label)?;
    let count = u32le(&header, 16)? as u64;
    let index_size = u32le(&header, 20)? as u64;
    let Some(index_start) = size.checked_sub(index_size) else {
        red!("{label}: invalid BPAK shader archive header or index bounds");
    };
    if &header[..16] != BPAK_SHADER || index_start < 24 || count == 0 || count > index_size / 30 {
        red!("{label}: invalid BPAK shader archive header or index bounds");
    }
    let index = src.read(index_start, index_size as usize).map_err(ioerr)?;
    let mut found = Vec::with_capacity(count as usize);
    let mut pos = 0usize;
    for _ in 0..count {
        field_ok(&index, pos, 5, label)?;
        let kind = index[pos];
        let name_size = u32le(&index, pos + 1)? as usize;
        if kind != 0 || name_size == 0 {
            red!("{label}: invalid BPAK shader member name at index offset {pos:#x}");
        }
        pos += 5;
        let name = String::from_utf8_lossy(span(&index, pos, name_size, label)?).into_owned();
        pos += name_size;
        let where_str = format!("{label}#BPAK@{name}");
        field_ok(&index, pos, 24, &where_str)?;
        let raw = u32le(&index, pos)? as u64;
        let stored = u32le(&index, pos + 4)? as u64;
        let rel_offset = u64le(&index, pos + 16)?;
        pos += 24;
        let Some(offset) = rel_offset.checked_add(24) else {
            red!("{where_str}: invalid BPAK shader member range or length");
        };
        if stored == 0
            || offset > index_start
            || stored > index_start - offset
            || raw < 16
            || raw > 255u64.saturating_mul(stored)
            || raw > crate::inflate::MAX_DECODED as u64
        {
            red!("{where_str}: invalid BPAK shader member range or length");
        }
        let compressed = src.read(offset, stored as usize).map_err(ioerr)?;
        let raw_usize = raw as usize;
        // Start with a buffer bounded by the archive size so corrupt LZ4 blocks with an inflated `raw`
        // header fail before allocating up to 255x the stored size; grow to `raw_usize` only if valid LZ4 needs it.
        let init_cap = raw_usize.min((size.min(usize::MAX as u64) as usize).max(64 * 1024));
        let mut data = vec![0u8; init_cap];
        match lz4_flex::block::decompress_into(&compressed, &mut data) {
            Ok(n) => data.truncate(n),
            Err(lz4_flex::block::DecompressError::OutputTooSmall { .. })
                if init_cap < raw_usize =>
            {
                data.resize(raw_usize, 0);
                match lz4_flex::block::decompress_into(&compressed, &mut data) {
                    Ok(n) => data.truncate(n),
                    Err(e) => red!("{where_str}: invalid BPAK LZ4 block: {e}"),
                }
            }
            Err(e) => red!("{where_str}: invalid BPAK LZ4 block: {e}"),
        }
        field_ok(&data, 0, 12, &where_str)?;
        let stage_id = u32le(&data, 0)? as usize;
        let control_size = u32le(&data, 4)? as usize;
        let code_size = u32le(&data, 8)? as usize;
        if data.len() != raw_usize
            || 16usize
                .checked_add(code_size)
                .and_then(|n| n.checked_add(control_size))
                != Some(raw_usize)
        {
            red!("{where_str}: invalid SBC member length");
        }
        let code = &data[16..16 + code_size];
        let control = &data[16 + code_size..];
        let stage = match stage_id {
            0 => Some(St::Vs),
            1 => Some(St::Ps),
            2 => Some(St::Gs),
            3 => Some(St::Hs),
            4 => Some(St::Ds),
            5 => Some(St::Cs),
            _ => None,
        };
        let magic_ok = code.len() >= 4 && (code[..4] == GFX_MAGIC || code[..4] == CS_MAGIC);
        if stage.is_none() || stage != glslc_stage(control, code)? || !magic_ok {
            red!("{where_str}: invalid SBC shader stage {stage_id}");
        }
        let st = stage.unwrap();
        if let Some(why) = check(st, control, code)? {
            red!("{where_str}: {why}");
        }
        found.push(Shader::new(where_str, st, control, code));
    }
    if pos != index.len() {
        red!("{label}: BPAK entry count does not match its index length");
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    #[test]
    fn bpak_rejects_raw_length_past_max_decoded() {
        // Synthetic BPAK with a 5 MiB stored payload claiming raw = MAX_DECODED + 1 (< 255 * stored).
        let stored = 5usize * 1024 * 1024;
        let raw = (crate::inflate::MAX_DECODED as u32).saturating_add(1);
        let name = b"s.sbc";
        let mut idx = Vec::new();
        idx.push(0u8);
        idx.extend_from_slice(&(name.len() as u32).to_le_bytes());
        idx.extend_from_slice(name);
        idx.extend_from_slice(&raw.to_le_bytes());
        idx.extend_from_slice(&(stored as u32).to_le_bytes());
        idx.extend_from_slice(&0u64.to_le_bytes());
        idx.extend_from_slice(&0u64.to_le_bytes()); // rel_offset = 0 -> offset = 24

        let mut img = Vec::with_capacity(24 + stored + idx.len());
        img.extend_from_slice(BPAK_SHADER);
        img.extend_from_slice(&1u32.to_le_bytes());
        img.extend_from_slice(&(idx.len() as u32).to_le_bytes());
        img.resize(24 + stored, 0u8);
        img.extend_from_slice(&idx);

        let src = MemSource(&img);
        let err = bpak_shaders(&src, "huge.bpak").unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid BPAK shader member range or length"),
            "expected BPAK range/length error before allocating raw, got: {err}"
        );
    }
}
