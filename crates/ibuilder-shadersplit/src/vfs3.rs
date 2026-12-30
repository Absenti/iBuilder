//! Read shader assets from Level-5's VFS3 archives with stripped zstd blocks (`dm/gfx/tools/vfs3.py`, nxnative 100a5f2).

use crate::bytes::{field_in, u32le, u64le};
use crate::error::{Failure, Res};
use crate::red;
use crate::source::{Source, Window};
use crate::zstd::Zstd;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

pub const HEADER: &[u8; 12] = b"VFS3\x10\0\0\0\x01\0\0\0";
const FILE_SIZE: usize = 40;
const SHADER_EXTENSIONS: [&[u8]; 4] = [b".vfxo", b".pfxo", b".gfxo", b".cfxo"];
const MAX_SHADER: usize = 16 << 20;
const MAX_BLOCK: usize = 128 << 10;

/// Read by ranges, as the Python maps the file: the file records, the tables (chunk lists, dictionaries, names), then each shader asset
pub fn shader_members(
    src: &dyn Source,
    label: &str,
    zstd: &dyn Zstd,
) -> Res<Vec<(String, Vec<u8>)>> {
    let where_str = format!("{label} VFS3");
    let len = src.len() as usize;
    let io = |e: std::io::Error| Failure::Red(format!("{where_str}: {e}"));
    let read = |at: usize, n: usize| -> Res<Vec<u8>> { src.read(at as u64, n).map_err(io) };
    field_in(len, 12, 4, &where_str)?;
    let nfolders = u32le(&read(12, 4)?, 0)? as usize;
    let Some(files_at_hdr) = nfolders
        .checked_mul(28)
        .and_then(|n| 16usize.checked_add(n))
    else {
        red!("{where_str}: invalid table offsets");
    };
    field_in(len, files_at_hdr, 4, &where_str)?;
    let nfiles = u32le(&read(files_at_hdr, 4)?, 0)? as usize;
    let files_at = files_at_hdr + 4;
    let Some(files_end) = nfiles
        .checked_mul(FILE_SIZE)
        .and_then(|n| files_at.checked_add(n))
    else {
        red!("{where_str}: invalid table offsets");
    };
    field_in(len, files_end, 24, &where_str)?;
    let pointers = read(files_end, 24)?;
    let chunks_at = u64le(&pointers, 0)? as usize;
    let dicts_at = u64le(&pointers, 8)? as usize;
    let names_at = u64le(&pointers, 16)? as usize;
    let payload = (files_end + 24 + 15) & !15;
    if !(payload <= chunks_at && chunks_at < dicts_at && dicts_at < names_at && names_at < len) {
        red!("{where_str}: invalid table offsets");
    }
    let mut tables = Window::new(src);
    let u32_at = |tables: &mut Window<'_>, at: usize| -> Res<usize> {
        field_in(len, at, 4, &where_str)?;
        Ok(u32le(tables.get(at as u64, 4).map_err(io)?, 0)? as usize)
    };

    let count = u32_at(&mut tables, names_at)?;
    if count != nfiles || count > (len - names_at - 4) / 4 {
        red!("{where_str}: invalid file name count {count}");
    }
    let mut names: HashMap<usize, String> = HashMap::new();
    let mut pos = names_at + 4;
    for index in 0..nfiles {
        let length = u32_at(&mut tables, pos)?;
        pos += 4;
        if length > len - pos {
            red!("{where_str}: file name {index} exceeds the name table");
        }
        let name = tables.get(pos as u64, length).map_err(io)?;
        if length >= 5 && SHADER_EXTENSIONS.contains(&&name[length - 5..]) {
            names.insert(index, String::from_utf8_lossy(name).into_owned());
        }
        pos += length;
    }
    if names.is_empty() {
        return Ok(Vec::new());
    }

    let chunk_bytes = u32_at(&mut tables, chunks_at)?;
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
        let length = u32_at(&mut tables, pos)?;
        pos += 4;
        if pos > dicts_at || !length.is_multiple_of(4) || length > dicts_at - pos {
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

    field_in(len, dicts_at, 8, &where_str)?;
    let ndicts = u32_at(&mut tables, dicts_at)?;
    let dict_bytes = u32_at(&mut tables, dicts_at + 4)?;
    pos = dicts_at + 8;
    if pos.checked_add(dict_bytes) != Some(names_at) || ndicts > dict_bytes / 4 {
        red!("{where_str}: invalid dictionary table size");
    }
    let mut dictionaries: Vec<(usize, usize)> = Vec::with_capacity(ndicts);
    for index in 0..ndicts {
        let length = u32_at(&mut tables, pos)?;
        pos += 4;
        if pos > names_at || length > (names_at - pos).min(MAX_SHADER) {
            red!("{where_str}: invalid size of dictionary {index}");
        }
        dictionaries.push((pos, length));
        pos += length;
    }
    if pos != names_at {
        red!("{where_str}: wrong number of dictionaries");
    }

    let mut out = Vec::new();
    let mut loaded: HashMap<usize, Vec<u8>> = HashMap::new(); // the dictionaries the shader assets name
    // `files_end <= len`, as the pointers behind it were read
    let records = read(files_at, files_end - files_at)?;
    for i in 0..nfiles {
        let r = &records[i * FILE_SIZE..][..FILE_SIZE];
        let off = u64le(r, 0)? as usize;
        let stored = u64le(r, 8)? as usize;
        let decoded = u64le(r, 16)? as usize;
        let index = u32le(r, 28)? as usize;
        let folder = u32le(r, 32)? as usize;
        let method = i16::from_le_bytes([r[36], r[37]]);
        let dictionary = i16::from_le_bytes([r[38], r[39]]);
        if index >= nfiles || folder >= nfolders {
            let record = files_at + i * FILE_SIZE;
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
            out.push((name, read(at0, stored)?));
            continue;
        }
        if method != 3 || dictionary < -1 || (dictionary as isize) >= (ndicts as isize) {
            red!("{where_str}{name}: unsupported compression method or dictionary");
        }
        let (cpos, clen) = chunks[&index];
        let list = read(cpos, clen)?;
        let nblocks = clen / 4;
        let mut sizes: Vec<i32> = Vec::with_capacity(nblocks);
        let mut sum = 0u64;
        for b in 0..nblocks {
            let sz = i32::from_le_bytes(list[b * 4..b * 4 + 4].try_into().unwrap());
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
        let asset = read(at0, stored)?;
        let mut at = 0;
        let total_blocks = sizes.len();
        for (idx, &size) in sizes.iter().enumerate() {
            let n = size.unsigned_abs() as usize;
            let last_bit = if idx + 1 == total_blocks { 1u32 } else { 0u32 };
            let type_bits = if size > 0 { 4u32 } else { 0u32 };
            let header = ((n as u32) << 3) | type_bits | last_bit;
            frame.extend_from_slice(&header.to_le_bytes()[..3]);
            frame.extend_from_slice(&asset[at..at + n]);
            at += n;
        }
        let dict_slice = if dictionary >= 0 {
            let (dpos, dlen) = dictionaries[dictionary as usize];
            if dlen == 0 {
                None
            } else {
                Some(
                    match loaded.entry(dpos) {
                        Entry::Occupied(e) => e.into_mut(),
                        Entry::Vacant(e) => e.insert(read(dpos, dlen)?),
                    }
                    .as_slice(),
                )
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
