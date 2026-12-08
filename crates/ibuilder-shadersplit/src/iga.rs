//! Shader members of an Alchemy IGA v13 archive (`dm/gfx/tools/iga.py`, nxnative 100a5f2).
//!
//! Selects virtual names matching `shaders/*.igz` (case-insensitive) and decodes either stored
//! (`0xf`) or 32 KiB blocked raw-LZMA1 (`2`) members.

use crate::error::{Failure, Res};
use crate::source::Source;

pub const MAGIC: &[u8; 8] = b"IGA\x1a\x0d\0\0\0";
const HEADER_SIZE: u64 = 56;
const ENTRY_SIZE: usize = 16;
const BLOCK: usize = 0x8000;

fn value(msg: impl Into<String>) -> Failure {
    Failure::Red(format!("ValueError: {}", msg.into()))
}

fn u32le_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64le_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn shader_members(src: &dyn Source, label: &str) -> Res<Vec<(String, Vec<u8>)>> {
    let size = src.len();
    let read_at = |offset: u64, count: u64, limit: u64| -> Res<Vec<u8>> {
        if offset > limit || count > limit - offset {
            return Err(value(format!(
                "{label}: IGA read outside its section at {offset:#x}, {count} bytes"
            )));
        }
        let data = src
            .read(offset, count as usize)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        if data.len() as u64 != count {
            return Err(value(format!("{label}: short IGA read at {offset:#x}")));
        }
        Ok(data)
    };

    let hdr = read_at(0, HEADER_SIZE, size)?;
    let toc_size = u32le_at(&hdr, 8) as u64;
    let count = u32le_at(&hdr, 12) as u64;
    let sector = u32le_at(&hdr, 16) as u64;
    let large = u32le_at(&hdr, 28) as u64;
    let medium = u32le_at(&hdr, 32) as u64;
    let small = u32le_at(&hdr, 36) as u64;
    let names_at = u64le_at(&hdr, 40);
    let names_size = u32le_at(&hdr, 48) as u64;

    let table_at = count.saturating_mul(4 + ENTRY_SIZE as u64);
    let table_end = table_at
        .saturating_add(4 * large)
        .saturating_add(2 * medium)
        .saturating_add(small);
    if &hdr[..8] != MAGIC
        || sector == 0
        || (sector & (sector - 1)) != 0
        || names_at < HEADER_SIZE
        || table_end > toc_size
        || toc_size > names_at - HEADER_SIZE
        || names_size < 4 * count
    {
        return Err(value(format!("{label}: invalid IGA v13 table layout")));
    }

    let toc = read_at(HEADER_SIZE, toc_size, names_at)?;
    let names = read_at(names_at, names_size, size)?;
    let mut out = Vec::new();

    for i in 0..count as usize {
        let name_at = u32le_at(&names, 4 * i) as usize;
        if name_at < (4 * count as usize) || name_at >= names.len() {
            return Err(value(format!(
                "{label}: IGA name {i} is outside the name table"
            )));
        }
        let Some(p_rel) = names[name_at..].iter().position(|&b| b == 0) else {
            return Err(value("substring not found"));
        };
        let physical_end = name_at + p_rel;
        if physical_end + 1 > names.len() {
            return Err(value("substring not found"));
        }
        let Some(v_rel) = names[physical_end + 1..].iter().position(|&b| b == 0) else {
            return Err(value("substring not found"));
        };
        let virtual_end = physical_end + 1 + v_rel;
        let raw_name: Vec<u8> = names[physical_end + 1..virtual_end]
            .iter()
            .map(|&b| if b == b'\\' { b'/' } else { b })
            .collect();
        let low: Vec<u8> = raw_name.iter().map(|b| b.to_ascii_lowercase()).collect();
        if !low.starts_with(b"shaders/") || !low.ends_with(b".igz") {
            continue;
        }
        let name = std::str::from_utf8(&raw_name)
            .map_err(|e| Failure::Red(format!("UnicodeDecodeError: {e}")))?
            .to_string();

        let e_off = (count as usize) * 4 + i * ENTRY_SIZE;
        let offset = u32le_at(&toc, e_off) as u64;
        let length = u32le_at(&toc, e_off + 8) as u64;
        let info = u32le_at(&toc, e_off + 12);
        if offset < HEADER_SIZE + toc_size || offset > names_at || !offset.is_multiple_of(sector) {
            return Err(value(format!(
                "{label}/{name}: invalid IGA member offset {offset:#x}"
            )));
        }
        let comp = info >> 28;
        if comp == 0xf {
            let body = read_at(offset, length, names_at)?;
            out.push((name, body));
            continue;
        }
        if comp != 2 {
            return Err(value(format!(
                "{label}/{name}: unsupported IGA compression {comp}"
            )));
        }
        if length > crate::inflate::MAX_DECODED as u64 {
            return Err(value(format!(
                "{label}/{name}: IGA decoded length {length} exceeds cap"
            )));
        }

        let sectors = length.div_ceil(sector);
        let (start, count_blocks, width): (usize, usize, usize) = if sectors <= 0x7f {
            (
                (table_at + 4 * large + 2 * medium) as usize,
                small as usize,
                1,
            )
        } else if sectors <= 0x7fff {
            ((table_at + 4 * large) as usize, medium as usize, 2)
        } else {
            (table_at as usize, large as usize, 4)
        };
        let flag: u32 = 1u32 << (8 * width - 1);
        let first = (info & 0x0fff_ffff) as usize;
        let blocks = (length as usize).div_ceil(BLOCK);
        if first.saturating_add(blocks) >= count_blocks {
            return Err(value(format!(
                "{label}/{name}: IGA block index exceeds its table"
            )));
        }

        let read_entry = |idx: usize| -> u32 {
            let p = start + idx * width;
            match width {
                1 => toc[p] as u32,
                2 => u16::from_le_bytes([toc[p], toc[p + 1]]) as u32,
                _ => u32le_at(&toc, p),
            }
        };

        // Bound initial capacity by the archive size so a corrupt length cannot pre-allocate up to 4 GiB.
        let init_cap = (length as usize).min(size.min(usize::MAX as u64) as usize);
        let mut data = Vec::with_capacity(init_cap);
        for block in 0..blocks {
            let entry = read_entry(first + block);
            let next_entry = read_entry(first + block + 1);
            let at = offset + ((entry & !flag) as u64) * sector;
            let end = offset + ((next_entry & !flag) as u64) * sector;
            if !(at < end && end <= names_at) {
                return Err(value(format!(
                    "{label}/{name}: invalid IGA block {block} extent"
                )));
            }
            let want = BLOCK.min((length as usize) - data.len());
            if entry & flag != 0 {
                let bh = read_at(at, 9, end)?;
                let packed = u32le_at(&bh, 0) as u64;
                let props = bh[4];
                if props >= 225 {
                    return Err(Failure::Red("LZMAError: invalid properties byte".into()));
                }
                let dictionary = u32le_at(&bh, 5);
                let stream = read_at(at + 9, packed, end)?;
                let lc = (props % 9) as u32;
                let lp = ((props / 9) % 5) as u32;
                let pb = (props / 45) as u32;
                let dec = crate::lzma1::decompress_raw(
                    &stream,
                    lc,
                    lp,
                    pb,
                    dictionary.min(BLOCK as u32),
                    want,
                )
                .map_err(|e| Failure::Red(format!("LZMAError: {e}")))?;
                if dec.out.len() != want {
                    return Err(value(format!(
                        "{label}/{name}: IGA block {block} decoded to {} bytes, expected {want}",
                        dec.out.len()
                    )));
                }
                data.extend_from_slice(&dec.out);
            } else {
                let raw = read_at(at, want as u64, end)?;
                data.extend_from_slice(&raw);
            }
        }
        out.push((name, data));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    #[test]
    fn iga_rejects_member_length_past_max_decoded() {
        // Minimal valid IGA v13 header with 1 compressed member ("shaders/a.igz") claiming length = MAX_DECODED + 1.
        let sector = 1u32;
        let count = 1u32;
        let large = 2u32; // >= 1 block entry + sentinel
        let toc_size = count * (4 + ENTRY_SIZE as u32) + 4 * large;
        let names_at = HEADER_SIZE + toc_size as u64;
        let name_bytes = b"p\0shaders/a.igz\0";
        let names_size = 4 * count + name_bytes.len() as u32;
        let mut img = vec![0u8; names_at as usize + names_size as usize];
        img[..8].copy_from_slice(MAGIC);
        img[8..12].copy_from_slice(&toc_size.to_le_bytes());
        img[12..16].copy_from_slice(&count.to_le_bytes());
        img[16..20].copy_from_slice(&sector.to_le_bytes());
        img[28..32].copy_from_slice(&large.to_le_bytes());
        img[40..48].copy_from_slice(&names_at.to_le_bytes());
        img[48..52].copy_from_slice(&names_size.to_le_bytes());
        // Entry 0 at toc + 4: offset = names_at, length = MAX_DECODED + 1, info = (2 << 28)
        let e_off = HEADER_SIZE as usize + 4;
        let bad_len = (crate::inflate::MAX_DECODED as u32).saturating_add(1);
        img[e_off..e_off + 4].copy_from_slice(&(names_at as u32).to_le_bytes());
        img[e_off + 8..e_off + 12].copy_from_slice(&bad_len.to_le_bytes());
        img[e_off + 12..e_off + 16].copy_from_slice(&(2u32 << 28).to_le_bytes());
        // Names table: offset[0] = 4, then "p\0shaders/a.igz\0"
        let n_off = names_at as usize;
        img[n_off..n_off + 4].copy_from_slice(&4u32.to_le_bytes());
        img[n_off + 4..n_off + 4 + name_bytes.len()].copy_from_slice(name_bytes);

        let src = MemSource(&img);
        let err = shader_members(&src, "bad.iga").unwrap_err();
        assert!(
            err.to_string().contains("exceeds") && err.to_string().contains("decoded"),
            "expected decoded-length cap error, got: {err}"
        );
    }
}
