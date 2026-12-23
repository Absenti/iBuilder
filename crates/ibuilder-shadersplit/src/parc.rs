//! Shader members of Ryu Ga Gotoku's version 2 PARC archives (`dm/gfx/tools/parc.py` + `parc_shaders`, nxnative 100a5f2).

use crate::ctl::St;
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;
use std::collections::BTreeMap;

const SHADER_EXTENSIONS: [&[u8]; 4] = [b".cso", b".fxo", b".pso", b".vso"];
const EFFECT_MAGICS: [&[u8]; 2] = [b"GSFX4", b"GSFX5"];
const SHADER_MAGICS: [&[u8]; 8] = [
    b"GSFX4", b"GSFX5", b"GSCS4", b"GSPS4", b"GSVS4", b"GSCS5", b"GSPS5", b"GSVS5",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

fn value(msg: impl Into<String>) -> Failure {
    Failure::Red(format!("ValueError: {}", msg.into()))
}

fn r16(b: &[u8], o: usize, e: Endian) -> u16 {
    match e {
        Endian::Little => u16::from_le_bytes([b[o], b[o + 1]]),
        Endian::Big => u16::from_be_bytes([b[o], b[o + 1]]),
    }
}

fn r32(b: &[u8], o: usize, e: Endian) -> u32 {
    match e {
        Endian::Little => u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]),
        Endian::Big => u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]),
    }
}

pub fn archive_endian(header: &[u8]) -> Option<Endian> {
    if header.len() >= 12 && &header[..5] == b"PARC\x02" && header[5] <= 1 {
        let e = if header[5] == 0 {
            Endian::Little
        } else {
            Endian::Big
        };
        if r32(header, 8, e) == 0x20001 {
            return Some(e);
        }
    }
    None
}

pub fn sllz_v1(data: &[u8], expected: usize) -> Result<Vec<u8>, String> {
    if data.len() < 16 || &data[..4] != b"SLLZ" || data[4] > 1 || data[5] != 1 {
        return Err("invalid SLLZ v1 header".into());
    }
    let e = if data[4] == 0 {
        Endian::Little
    } else {
        Endian::Big
    };
    let header = r16(data, 6, e) as usize;
    let raw = r32(data, 8, e) as usize;
    let stored = r32(data, 12, e) as usize;
    if header != 16
        || raw != expected
        || stored != data.len()
        || (raw as u128) > 9u128 * (stored.saturating_sub(header) as u128)
    {
        return Err("invalid SLLZ member sizes".into());
    }
    let mut out = Vec::with_capacity(raw);
    let mut pos = header;
    let mut flags: u16 = 0;
    let mut bits: u8 = 0;
    while out.len() < raw {
        if bits == 0 {
            if pos >= stored {
                return Err("truncated SLLZ flags".into());
            }
            flags = data[pos] as u16;
            bits = 8;
            pos += 1;
        }
        let copy = (flags & 0x80) != 0;
        flags = (flags << 1) & 0xff;
        bits -= 1;
        // The next flag byte precedes the eighth token of the current group.
        if bits == 0 {
            if pos >= stored {
                return Err("truncated SLLZ flags".into());
            }
            flags = data[pos] as u16;
            bits = 8;
            pos += 1;
        }
        let need = if copy { 2 } else { 1 };
        if pos + need > stored {
            return Err("truncated SLLZ token".into());
        }
        if copy {
            let token = (data[pos] as usize) | ((data[pos + 1] as usize) << 8);
            let distance = (token >> 4) + 1;
            let count = (token & 15) + 3;
            if distance > out.len() || out.len() + count > raw {
                return Err("invalid SLLZ back-reference".into());
            }
            let start = out.len() - distance;
            for i in 0..count {
                let b = out[start + (i % distance)];
                out.push(b);
            }
            pos += 2;
        } else {
            out.push(data[pos]);
            pos += 1;
        }
    }
    if pos != stored {
        return Err("unused SLLZ payload bytes".into());
    }
    Ok(out)
}

pub fn shader_members(src: &dyn Source, header: &[u8]) -> Res<Vec<(String, u64, Vec<u8>)>> {
    let Some(endian) = archive_endian(header) else {
        return Ok(Vec::new());
    };
    if header.len() < 32 {
        return Err(value("truncated PARC header"));
    }
    let directories = r32(header, 16, endian) as u64;
    let directory_table = r32(header, 20, endian) as u64;
    let files = r32(header, 24, endian) as u64;
    let file_table = r32(header, 28, endian) as u64;
    let names_start = 32u64.saturating_add(directories.saturating_mul(64));
    let names_end = names_start.saturating_add(files.saturating_mul(64));
    let table_end = file_table.saturating_add(files.saturating_mul(32));
    let size = src.len();
    if !(names_end <= directory_table && directory_table <= file_table)
        || directory_table.saturating_add(directories.saturating_mul(32)) > file_table
        || table_end > size
    {
        return Err(value("invalid PARC table bounds"));
    }
    let names_len = (files * 64) as usize;
    let names = src
        .read(names_start, names_len)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if names.len() != names_len {
        return Err(value("truncated PARC names"));
    }
    let mut out = Vec::new();
    for index in 0..files as usize {
        let slot = &names[index * 64..(index + 1) * 64];
        let nlen = slot.iter().position(|&b| b == 0).unwrap_or(64);
        let name = &slot[..nlen];
        let low: Vec<u8> = name.iter().map(|b| b.to_ascii_lowercase()).collect();
        if !SHADER_EXTENSIONS.iter().any(|ext| low.ends_with(ext)) {
            continue;
        }
        let entry = src
            .read(file_table + (index as u64) * 32, 32)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        if entry.len() != 32 {
            return Err(value("truncated PARC file entry"));
        }
        let flags = r32(&entry, 0, endian);
        let raw = r32(&entry, 4, endian) as usize;
        let stored = r32(&entry, 8, endian) as u64;
        let low_off = r32(&entry, 12, endian) as u64;
        let high_off = r32(&entry, 20, endian) as u64;
        let offset = low_off | ((high_off & 15) << 32);
        if offset < table_end || stored > size - offset {
            return Err(value("invalid PARC member bounds"));
        }
        let data = src
            .read(offset, stored as usize)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        if data.len() as u64 != stored {
            return Err(value("truncated PARC member"));
        }
        let decoded = if flags & 0x8000_0000 != 0 {
            sllz_v1(&data, raw).map_err(value)?
        } else {
            data
        };
        let name_str = String::from_utf8_lossy(name).into_owned();
        out.push((name_str, offset, decoded));
    }
    Ok(out)
}

/// Standalone SLLZ streams embedded in the executable (`parc.embedded_shaders`).
pub fn embedded_shaders(image: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let mut out = Vec::new();
    let mut end = 0usize;
    for start in memchr::memmem::find_iter(image, b"SLLZ") {
        if start < end || start + 16 > image.len() {
            continue;
        }
        let e_byte = image[start + 4];
        if e_byte > 1 || image[start + 5] != 1 {
            continue;
        }
        let h = &image[start + 6..start + 8];
        if h != [0x10, 0x00] && h != [0x00, 0x10] {
            continue;
        }
        let endian = if e_byte == 0 {
            Endian::Little
        } else {
            Endian::Big
        };
        let raw = r32(image, start + 8, endian) as usize;
        let stored = r32(image, start + 12, endian) as usize;
        if !(16 <= stored && stored <= image.len() - start) {
            continue;
        }
        let Ok(data) = sllz_v1(&image[start..start + stored], raw) else {
            continue;
        };
        end = start + stored;
        if SHADER_MAGICS.iter().any(|m| data.starts_with(m)) {
            out.push((start, data));
        }
    }
    out
}

/// `parc_shaders(data, label)`: GSFX4 and GSFX5 share the same four offset/size pairs for one program.
pub fn parc_shaders(data: &[u8], label: &str) -> Res<Vec<Shader>> {
    if !EFFECT_MAGICS.iter().any(|m| data.starts_with(m)) {
        return glslc_shaders(data, label, true, &[]);
    }
    let magic = std::str::from_utf8(&data[..5]).unwrap_or("GSFX");
    if data.len() < 0x50
        || u32::from_le_bytes(data[0x0c..0x10].try_into().unwrap()) as usize != data.len()
    {
        red!("{label}: invalid {magic} size");
    }
    let mut stages: Vec<(St, Shader)> = Vec::new();
    let mut seen: BTreeMap<St, ()> = BTreeMap::new();
    let mut end = 0x50usize;
    for i in 0..4 {
        let start =
            u32::from_le_bytes(data[0x30 + i * 8..0x34 + i * 8].try_into().unwrap()) as usize;
        let size =
            u32::from_le_bytes(data[0x34 + i * 8..0x38 + i * 8].try_into().unwrap()) as usize;
        if size == 0 {
            continue;
        }
        if start < end || start > data.len() || size > data.len() - start {
            red!("{label}: invalid {magic} stage bounds");
        }
        end = start + size;
        let entries = glslc_shaders(&data[start..end], &format!("{label}@{start:#x}"), true, &[])?;
        if entries.len() != 1 || seen.contains_key(&entries[0].st) {
            red!("{label}: invalid {magic} program stages");
        }
        let mut s = entries.into_iter().next().unwrap();
        seen.insert(s.st, ());
        s.label = format!("{label}#GLSLC@0x0#var");
        stages.push((s.st, s));
    }
    if stages.is_empty() {
        red!("{label}: empty {magic} program");
    }
    Ok(stages.into_iter().map(|(_, s)| s).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gsfx4_stage_start_past_end_returns_error_not_panic() {
        let mut buf = vec![0u8; 0x60];
        buf[..5].copy_from_slice(b"GSFX4");
        buf[0x0c..0x10].copy_from_slice(&(0x60u32).to_le_bytes());
        buf[0x30..0x34].copy_from_slice(&(0x1000u32).to_le_bytes());
        buf[0x34..0x38].copy_from_slice(&(1u32).to_le_bytes());
        let err = parc_shaders(&buf, "oob-stage").unwrap_err();
        assert!(
            err.to_string().contains("invalid GSFX4 stage bounds"),
            "unexpected error: {err}"
        );
    }
}
