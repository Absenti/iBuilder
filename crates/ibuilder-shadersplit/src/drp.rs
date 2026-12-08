//! Shader members of Bandai Namco's version 4 DRP archives (`dm/gfx/tools/drp.py`, nxnative 100a5f2).

use crate::error::{Failure, Res};
use crate::source::Source;

pub const HEADER_SIZE: usize = 0x60;

fn value(msg: impl Into<String>) -> Failure {
    Failure::Red(format!("ValueError: {}", msg.into()))
}

fn is_shader_type(cat: u16, kind: u16) -> bool {
    matches!((cat, kind), (0x1000, 0x02) | (0x1000, 0x18))
}

fn be16(d: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([d[o], d[o + 1]])
}

fn be32(d: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

/// Decode whole big-endian words, leaving the seed word at index 7 (+0x1c) in place.
pub fn decode(data: &[u8]) -> Vec<u8> {
    let mut seed = i32::from_be_bytes([data[0x1c], data[0x1d], data[0x1e], data[0x1f]]);
    let mut state = [0i32; 4];
    for slot in &mut state {
        seed = seed.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039);
        *slot = seed;
    }
    let [mut a, mut b, mut c, mut d] = state;
    let mut carry: u32 = 0;
    let mut result = data.to_vec();
    for (index, chunk) in data.as_chunks::<4>().0.iter().enumerate() {
        let word = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let t = d ^ (d << 11);
        let next_a = a ^ (a >> 19) ^ t ^ (t >> 8);
        d = c;
        c = b;
        b = a;
        a = next_a;
        if index != 7 {
            let out_w = word ^ ((a as u32) & 0x7fff_ffff) ^ carry;
            result[index * 4..index * 4 + 4].copy_from_slice(&out_w.to_be_bytes());
        }
        carry = ((a as u32) << 13) & 0x8000_0000;
    }
    result
}

/// Yield `(name, NSNX data)` from DRP archives led by a shader entry.
pub fn shader_members(src: &dyn Source) -> Res<Vec<(String, Vec<u8>)>> {
    let prefix = src
        .read(0, 2 * HEADER_SIZE)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if prefix.len() != 2 * HEADER_SIZE {
        return Ok(Vec::new());
    }
    let seed = be32(&prefix, 0x1c);
    if (seed >> 14) & 0xf != 4 {
        return Ok(Vec::new());
    }
    let header = decode(&prefix);
    let count = be16(&header, 0x16) as usize;
    let first_cat = be16(&header, HEADER_SIZE + 0x40);
    let first_kind = be16(&header, HEADER_SIZE + 0x42);
    if header[4..0x14].iter().any(|&b| b != 0)
        || count == 0
        || !is_shader_type(first_cat, first_kind)
    {
        return Ok(Vec::new());
    }

    let encoded = src
        .read_all()
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if !encoded.len().is_multiple_of(4) {
        return Err(value("unaligned DRP archive"));
    }
    let data = decode(&encoded);
    let mut out = Vec::new();
    let mut offset = HEADER_SIZE;
    for _ in 0..count {
        if offset
            .checked_add(HEADER_SIZE)
            .is_none_or(|e| e > data.len())
        {
            return Err(value("truncated DRP entry"));
        }
        let name_bytes = &data[offset..offset + 0x40];
        let name_len = name_bytes.iter().position(|&b| b == 0).unwrap_or(0x40);
        let name: String = name_bytes[..name_len].iter().map(|&b| b as char).collect();
        let category = be16(&data, offset + 0x40);
        let kind = be16(&data, offset + 0x42);
        let size = be32(&data, offset + 0x44) as usize;
        let flags = be16(&data, offset + 0x48);
        let parts = be16(&data, offset + 0x4a);
        let Some(end) = offset.checked_add(size) else {
            return Err(value(format!("{name}: invalid DRP entry size")));
        };
        if size < HEADER_SIZE || end > data.len() {
            return Err(value(format!("{name}: invalid DRP entry size")));
        }
        if is_shader_type(category, kind) {
            let payload = offset + HEADER_SIZE;
            let part_size = be32(&data, offset + 0x50) as usize;
            if parts != 1 || part_size <= 4 || part_size > end - payload {
                return Err(value(format!("{name}: invalid DRP shader part")));
            }
            let raw_size = be32(&data, payload) as usize;
            let raw_slice = &data[payload + 4..payload + part_size];
            let raw: Vec<u8> = if flags == 1 {
                let d = crate::zlibx::decompress(raw_slice, Some(raw_size.saturating_add(1)))
                    .map_err(|e| Failure::Red(format!("error: {e}")))?;
                if !d.eof || d.out.len() != raw_size {
                    return Err(value(format!("{name}: invalid DRP shader inflated size")));
                }
                d.out
            } else if flags == 0 && raw_size <= raw_slice.len() {
                raw_slice[..raw_size].to_vec()
            } else {
                return Err(value(format!("{name}: invalid DRP shader storage")));
            };
            if !raw.starts_with(b"NSNX") {
                return Err(value(format!("{name}: missing NSNX shader archive")));
            }
            out.push((name, raw));
        }
        offset = end;
    }
    Ok(out)
}
