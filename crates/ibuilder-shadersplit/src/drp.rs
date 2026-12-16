//! Shader members of Bandai Namco's version 4 DRP archives (`dm/gfx/tools/drp.py`, nxnative 100a5f2).

use crate::error::{Failure, Res};
use crate::oodle::OodleDecoder;
use crate::source::Source;
use crate::unsupported;

pub const HEADER_SIZE: usize = 0x60;
pub const PACK_MAGIC: &[u8; 4] = b"YS\x0e\x7f";
pub const PACK_HEADER: usize = 0x94;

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

fn le32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

struct XorShift {
    a: i32,
    b: i32,
    c: i32,
    d: i32,
}

impl XorShift {
    fn new(mut seed: i32) -> Self {
        let mut state = [0i32; 4];
        for slot in &mut state {
            seed = seed.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039);
            *slot = seed;
        }
        Self {
            a: state[0],
            b: state[1],
            c: state[2],
            d: state[3],
        }
    }

    fn next_draw(&mut self) -> u32 {
        let t = self.d ^ (self.d << 11);
        let next_a = self.a ^ (self.a >> 19) ^ t ^ (t >> 8);
        self.d = self.c;
        self.c = self.b;
        self.b = self.a;
        self.a = next_a;
        (self.a as u32) & 0x7fff_ffff
    }
}

/// Little-endian DRP pack records: the 4-byte checksum selects four seed bytes from `table`.
pub fn unpack_words(data: &[u8], table: &[u8]) -> Vec<u8> {
    let mut seed_bytes = [0u8; 4];
    for (idx, &b) in data.iter().take(4).enumerate() {
        seed_bytes[idx] = table[(b & 127) as usize];
    }
    let seed = i32::from_le_bytes(seed_bytes);
    let mut stream = XorShift::new(seed);
    let mut result = data.to_vec();
    let mut i = 4usize;
    while i + 4 <= data.len() {
        let word = le32(data, i);
        let d1 = stream.next_draw();
        let d2 = stream.next_draw();
        let mask = d1 | ((d2 >> 30) << 31);
        result[i..i + 4].copy_from_slice(&(word ^ mask).to_le_bytes());
        i += 4;
    }
    result
}

fn pack_shaders(
    src: &dyn Source,
    header: &[u8],
    oodle: Option<&dyn OodleDecoder>,
) -> Res<Vec<(String, Vec<u8>)>> {
    if header.len() < PACK_HEADER {
        return Err(value("truncated DRP pack header"));
    }
    let table = &header[20..PACK_HEADER];
    let encoded = &header[8..12] != b"\xe8SW\xc6";
    let read_rec = |data: &[u8]| -> Vec<u8> {
        if encoded {
            unpack_words(data, table)
        } else {
            data.to_vec()
        }
    };
    let h_rec = read_rec(&header[4..20]);
    let magic = le32(&h_rec, 4);
    let length = le32(&h_rec, 8) as usize;
    let count = le32(&h_rec, 12) as usize;
    if magic != 0xc657_53e8 || length != PACK_HEADER - 4 {
        return Err(value("invalid DRP pack header"));
    }
    let end = src.len();
    if !end.is_multiple_of(4) {
        return Err(value("unaligned DRP pack"));
    }
    let mut pos = PACK_HEADER as u64;
    let mut out = Vec::new();
    for _ in 0..count {
        let peek_len = 128usize.min((end.saturating_sub(pos)) as usize);
        let raw_prefix = src
            .read(pos, peek_len)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        let mut prefix = read_rec(&raw_prefix);
        if prefix.len() < 24 {
            return Err(value("truncated DRP pack entry"));
        }
        let tag = le32(&prefix, 4);
        let size = le32(&prefix, 8) as usize;
        let stored = le32(&prefix, 16) as usize;
        let raw_len = le32(&prefix, 20) as usize;
        if tag != 0xe0a3_31b4
            || size < 28
            || !size.is_multiple_of(4)
            || pos.checked_add(size as u64).is_none_or(|e| e > end)
        {
            return Err(value("invalid DRP pack entry"));
        }
        if size < stored || size - stored < 28 {
            return Err(value("invalid DRP pack member size"));
        }
        let name_lim = size - stored;
        if !prefix[24..prefix.len().min(name_lim)].contains(&0) {
            let full_hdr = src
                .read(pos, name_lim & !3)
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            prefix = read_rec(&full_hdr);
        }
        let name_slice = &prefix[24..prefix.len().min(name_lim)];
        let nul = name_slice
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(name_slice.len());
        let name_bytes = &name_slice[..nul];
        if name_bytes.ends_with(b".nushdb") {
            let full = src
                .read(pos, size)
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            let data = read_rec(&full);
            let start = (24 + name_bytes.len() + 4) & !3;
            if stored <= 4 || start + stored > size || &data[start..start + 4] != b"\xba\x98-\xe4" {
                return Err(value("invalid DRP shader payload"));
            }
            let Some(dec) = oodle else {
                unsupported!(
                    "Oodle-compressed DRP pack shader member ({}: needs the game's own decoder)",
                    String::from_utf8_lossy(name_bytes)
                );
            };
            let decoded = dec
                .decode(&data[start + 4..start + stored], raw_len, false)
                .map_err(|e| Failure::Red(format!("DRP pack Oodle: {e}")))?;
            let name: String = name_bytes.iter().map(|&b| b as char).collect();
            out.push((name, decoded));
        }
        pos += size as u64;
    }
    Ok(out)
}

/// Yield `(name, shader data)` from DRP packs (`YS\x0e\x7f`) or version 4 DRP archives led by a shader entry.
pub fn shader_members(
    src: &dyn Source,
    oodle: Option<&dyn OodleDecoder>,
) -> Res<Vec<(String, Vec<u8>)>> {
    let prefix = src
        .read(0, 2 * HEADER_SIZE)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if prefix.starts_with(PACK_MAGIC) {
        return pack_shaders(src, &prefix, oodle);
    }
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
