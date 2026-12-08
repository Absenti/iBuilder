//! Read shader assets from Level-5's VFS3 archives with stripped zstd blocks (`dm/gfx/tools/vfs3.py`, nxnative 100a5f2).

use crate::bytes::{field_ok, u32le, u64le};
use crate::error::Res;
use crate::red;
use crate::zstd::Zstd;
use std::collections::HashMap;

pub const HEADER: &[u8; 12] = b"VFS3\x10\0\0\0\x01\0\0\0";
const FILE_SIZE: usize = 40;
const SHADER_EXTENSIONS: [&[u8]; 4] = [b".vfxo", b".pfxo", b".gfxo", b".cfxo"];
const MAX_SHADER: usize = 16 << 20;
const MAX_BLOCK: usize = 128 << 10;

pub fn shader_members(data: &[u8], label: &str, zstd: &dyn Zstd) -> Res<Vec<(String, Vec<u8>)>> {
    let where_str = format!("{label} VFS3");
    field_ok(data, 12, 4, &where_str)?;
    let nfolders = u32le(data, 12)? as usize;
    let Some(files_at_hdr) = nfolders
        .checked_mul(28)
        .and_then(|n| 16usize.checked_add(n))
    else {
        red!("{where_str}: invalid table offsets");
    };
    field_ok(data, files_at_hdr, 4, &where_str)?;
    let nfiles = u32le(data, files_at_hdr)? as usize;
    let files_at = files_at_hdr + 4;
    let Some(files_end) = nfiles
        .checked_mul(FILE_SIZE)
        .and_then(|n| files_at.checked_add(n))
    else {
        red!("{where_str}: invalid table offsets");
    };
    field_ok(data, files_end, 24, &where_str)?;
    let chunks_at = u64le(data, files_end)? as usize;
    let dicts_at = u64le(data, files_end + 8)? as usize;
    let names_at = u64le(data, files_end + 16)? as usize;
    let payload = (files_end + 24 + 15) & !15;
    if !(payload <= chunks_at
        && chunks_at < dicts_at
        && dicts_at < names_at
        && names_at < data.len())
    {
        red!("{where_str}: invalid table offsets");
    }

    field_ok(data, names_at, 4, &where_str)?;
    let count = u32le(data, names_at)? as usize;
    if count != nfiles || count > (data.len() - names_at - 4) / 4 {
        red!("{where_str}: invalid file name count {count}");
    }
    let mut names: HashMap<usize, String> = HashMap::new();
    let mut pos = names_at + 4;
    for index in 0..nfiles {
        field_ok(data, pos, 4, &where_str)?;
        let length = u32le(data, pos)? as usize;
        pos += 4;
        if length > data.len() - pos {
            red!("{where_str}: file name {index} exceeds the name table");
        }
        if length >= 5 && SHADER_EXTENSIONS.contains(&&data[pos + length - 5..pos + length]) {
            names.insert(
                index,
                String::from_utf8_lossy(&data[pos..pos + length]).into_owned(),
            );
        }
        pos += length;
    }
    if names.is_empty() {
        return Ok(Vec::new());
    }

    field_ok(data, chunks_at, 4, &where_str)?;
    let chunk_bytes = u32le(data, chunks_at)? as usize;
    if chunks_at
        .checked_add(4)
        .and_then(|x| x.checked_add(chunk_bytes))
        != Some(dicts_at)
    {
        red!("{where_str}: chunk table does not end at the dictionary table");
    }
    let mut chunks: HashMap<usize, (usize, usize)> = HashMap::new();
    pos = chunks_at + 4;
    for index in 0..nfiles {
        field_ok(data, pos, 4, &where_str)?;
        let length = u32le(data, pos)? as usize;
        pos += 4;
        if !length.is_multiple_of(4) || length > dicts_at - pos {
            red!("{where_str}: invalid chunk list for file {index}");
        }
        if let Some(nm) = names.get(&index) {
            if length > MAX_SHADER {
                red!("{where_str}: chunk list for {nm} is too large");
            }
            chunks.insert(index, (pos, length));
        }
        pos += length;
    }
    if pos != dicts_at {
        red!("{where_str}: wrong number of chunk lists");
    }

    field_ok(data, dicts_at, 8, &where_str)?;
    let ndicts = u32le(data, dicts_at)? as usize;
    let dict_bytes = u32le(data, dicts_at + 4)? as usize;
    pos = dicts_at + 8;
    if pos.checked_add(dict_bytes) != Some(names_at) || ndicts > dict_bytes / 4 {
        red!("{where_str}: invalid dictionary table size");
    }
    let mut dictionaries: Vec<(usize, usize)> = Vec::with_capacity(ndicts);
    for index in 0..ndicts {
        field_ok(data, pos, 4, &where_str)?;
        let length = u32le(data, pos)? as usize;
        pos += 4;
        if length > (names_at - pos).min(MAX_SHADER) {
            red!("{where_str}: invalid size of dictionary {index}");
        }
        dictionaries.push((pos, length));
        pos += length;
    }
    if pos != names_at {
        red!("{where_str}: wrong number of dictionaries");
    }

    let mut out = Vec::new();
    for i in 0..nfiles {
        let record = files_at + i * FILE_SIZE;
        let off = u64le(data, record)? as usize;
        let stored = u64le(data, record + 8)? as usize;
        let decoded = u64le(data, record + 16)? as usize;
        let index = u32le(data, record + 28)? as usize;
        let folder = u32le(data, record + 32)? as usize;
        let method = i16::from_le_bytes([data[record + 36], data[record + 37]]);
        let dictionary = i16::from_le_bytes([data[record + 38], data[record + 39]]);
        if index >= nfiles || folder >= nfolders {
            red!("{where_str}: invalid file or directory index at {record:#x}");
        }
        let Some(fname) = names.remove(&index) else {
            continue;
        };
        let name = format!("#{index}/{fname}");
        let Some(at0) = payload.checked_add(off) else {
            red!("{where_str}{name}: invalid shader asset range");
        };
        if stored == 0
            || stored > decoded
            || decoded > MAX_SHADER
            || at0 > chunks_at
            || stored > chunks_at - at0
        {
            red!("{where_str}{name}: invalid shader asset range");
        }
        if stored == decoded {
            out.push((name, data[at0..at0 + stored].to_vec()));
            continue;
        }
        if method != 3 || dictionary < -1 || (dictionary as isize) >= (ndicts as isize) {
            red!("{where_str}{name}: unsupported compression method or dictionary");
        }
        let (cpos, clen) = chunks[&index];
        let nblocks = clen / 4;
        let mut sizes: Vec<i32> = Vec::with_capacity(nblocks);
        let mut sum = 0u64;
        for b in 0..nblocks {
            let sz = i32::from_le_bytes(data[cpos + b * 4..cpos + b * 4 + 4].try_into().unwrap());
            let abs = sz.unsigned_abs() as usize;
            if abs == 0 || abs > MAX_BLOCK {
                red!("{where_str}{name}: invalid zstd block lengths");
            }
            sum += abs as u64;
            sizes.push(sz);
        }
        if sum != stored as u64 {
            red!("{where_str}{name}: invalid zstd block lengths");
        }

        // Recreate a single-segment zstd frame with its declared decoded size.
        let mut frame = Vec::with_capacity(9 + 3 * sizes.len() + stored);
        frame.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0xa0]);
        frame.extend_from_slice(&(decoded as u32).to_le_bytes());
        let mut at = at0;
        let total_blocks = sizes.len();
        for (idx, &size) in sizes.iter().enumerate() {
            let n = size.unsigned_abs() as usize;
            let last_bit = if idx + 1 == total_blocks { 1u32 } else { 0u32 };
            let type_bits = if size > 0 { 4u32 } else { 0u32 };
            let header = ((n as u32) << 3) | type_bits | last_bit;
            frame.extend_from_slice(&header.to_le_bytes()[..3]);
            frame.extend_from_slice(&data[at..at + n]);
            at += n;
        }
        let dict_slice = if dictionary >= 0 {
            let (dpos, dlen) = dictionaries[dictionary as usize];
            if dlen == 0 {
                None
            } else {
                Some(&data[dpos..dpos + dlen])
            }
        } else {
            None
        };
        let body = match zstd.decompress(&frame, dict_slice, Some(decoded + 1)) {
            Ok(b) => b,
            Err(e) => red!("{where_str}{name}: invalid zstd data: {e}"),
        };
        if body.len() != decoded {
            red!("{where_str}{name}: zstd output does not match the declared size {decoded}");
        }
        out.push((name, body));
    }
    if !names.is_empty() {
        red!(
            "{where_str}: missing records for {} shader assets",
            names.len()
        );
    }
    Ok(out)
}
