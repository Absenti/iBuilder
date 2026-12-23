//! The early form of Level-5's VFS3 archives (Ni no Kuni: Wrath of the White Witch, `data.vfs`): the `VFS3` branch of `vfs2_shaders` and `vfs_pack` of `shader_split.py`. The later form,
//! with its own header and stripped zstd blocks, is `vfs3.rs`.
//!
//! `VFS3`, u32 alignment (1 or 16), then VFS2's tables (`vfs2.rs`): directories, files, name table offset; the data starts at the next multiple of the alignment. The GLSLC outputs are in the
//! `.pac` members: mode 0 stored, mode 3 u32 decoded length + a zstd 0.4 frame, older than the standard format. Ni no Kuni's archive is 1.3 GB with two `.pac` of 2.7 MB in all, so
//! only the tables and those members are read.

use crate::bytes::{i32le, u32le, u64le};
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;
use std::collections::{HashMap, HashSet};

pub const MAGIC: &[u8] = b"VFS3";
const ZSTD04_MAGIC: [u8; 4] = [0x24, 0xb5, 0x2f, 0xfd];
const MAX_PACK: usize = 128 << 20;
/// the most a table (directories and files, or names) may hold: Ni no Kuni's are 1.5 MB each
const MAX_TABLE: u64 = 64 << 20;

/// Is this the early form? (`vfs3.rs` reads the later one)
pub fn is_early(head: &[u8]) -> bool {
    head.starts_with(MAGIC) && !head.starts_with(crate::vfs3::HEADER)
}

/// `[at, at + n)` whole, or a refusal
fn read(src: &dyn Source, at: u64, n: u64, wh: &str) -> Res<Vec<u8>> {
    let len = src.len();
    if at > len || n > len - at {
        red!("{wh}: {n:#x} bytes at {at:#x} lie outside the {len:#x} bytes there are");
    }
    let b = src
        .read(at, n as usize)
        .map_err(|e| Failure::Red(format!("{wh}: {e}")))?;
    if b.len() as u64 != n {
        red!("{wh}: the file ends {} bytes early", n - b.len() as u64);
    }
    Ok(b)
}

fn read_table(src: &dyn Source, at: u64, n: u64, wh: &str) -> Res<Vec<u8>> {
    if n > MAX_TABLE {
        red!("{wh}: {n:#x} bytes is more than the {MAX_TABLE:#x} allowed");
    }
    read(src, at, n, wh)
}

/// u32 count + that many length-prefixed UTF-8 names
fn name_list(t: &[u8], pos: &mut usize, want: usize, wh: &str) -> Res<Vec<String>> {
    let mut take = |n: usize| -> Res<&[u8]> {
        let Some(b) = pos.checked_add(n).and_then(|e| t.get(*pos..e)) else {
            red!("{wh}: the names run past the name table");
        };
        *pos += n;
        Ok(b)
    };
    let count = u32le(take(4)?, 0)? as usize;
    if count != want {
        red!("{wh}: {count} names for {want} entries");
    }
    let mut v = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let n = u32le(take(4)?, 0)? as usize;
        v.push(String::from_utf8_lossy(take(n)?).into_owned());
    }
    Ok(v)
}

fn dir_path(
    idx: usize,
    parents: &[i32],
    names: &[String],
    cache: &mut HashMap<usize, String>,
    label: &str,
) -> Res<String> {
    if let Some(s) = cache.get(&idx) {
        return Ok(s.clone());
    }
    let (mut parts, mut cur, mut seen) = (Vec::new(), idx as i32, HashSet::new());
    while cur >= 0 {
        if !seen.insert(cur) {
            red!("{label}: directory parent cycle at {cur}");
        }
        let name = names[cur as usize].as_str();
        if !name.is_empty() {
            parts.push(name);
        }
        cur = parents[cur as usize];
    }
    parts.reverse();
    let s = parts.join("/");
    cache.insert(idx, s.clone());
    Ok(s)
}

/// `vfs_pack(data, mode, label)`
fn unpack(raw: Vec<u8>, mode: u32, label: &str) -> Res<Vec<u8>> {
    if mode == 0 {
        return Ok(raw);
    }
    if mode != 3 || raw.get(4..8) != Some(&ZSTD04_MAGIC[..]) {
        red!("{label}: unsupported VFS pack encoding {mode}");
    }
    let size = u32le(&raw, 0)? as usize;
    if !(0 < size && size <= MAX_PACK) {
        red!("{label}: invalid VFS pack length {size}");
    }
    let out = zstd::bulk::decompress(&raw[4..], size).map_err(|e| {
        Failure::Red(format!(
            "{label}: failed to decode {size} bytes of zstd v0.4: {e}"
        ))
    })?;
    if out.len() != size {
        red!(
            "{label}: zstd v0.4 gave {} bytes of the {size} expected",
            out.len()
        );
    }
    Ok(out)
}

/// The shaders of the archive's `.pac` members
pub fn shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let wh = format!("{label} VFS3");
    let len = src.len();
    let head = read(src, 0, 12, &wh)?;
    if !is_early(&head) {
        red!("{wh}: not an early VFS3 archive");
    }
    let align = u32le(&head, 4)? as u64;
    if align != 1 && align != 16 && align != 32 {
        red!("{label}: invalid VFS alignment {align}");
    }
    let ndir = u32le(&head, 8)? as u64;
    let dirs = read_table(src, 12, ndir * 20, &format!("{wh} directory table"))?;
    let files_at = 12 + ndir * 20 + 4;
    let nfile = u32le(&read(src, files_at - 4, 4, &wh)?, 0)? as u64;
    // Both VFS3 layouts can use 16-byte alignment. Identify 40-byte wide records by the
    // 64-bit pointer after them and the matching count at the name table.
    let wide_at = files_at.saturating_add(nfile.saturating_mul(40));
    let mut wide = false;
    if wide_at.saturating_add(8) <= len
        && let Ok(pb) = read(src, wide_at, 8, &wh)
        && let Ok(ptr) = u64le(&pb, 0)
        && ptr >= wide_at + 8
        && ptr.checked_add(4).is_some_and(|e| e <= len)
        && let Ok(cb) = read(src, ptr, 4, &wh)
        && u32le(&cb, 0).ok() == Some(nfile as u32)
    {
        wide = true;
    }
    let rec_len = if wide { 40u64 } else { 24u64 };
    let ptr_len = if wide { 8u64 } else { 4u64 };
    let files = read_table(
        src,
        files_at,
        nfile * rec_len + ptr_len,
        &format!("{wh} file table"),
    )?;
    let names_off = if wide {
        u64le(&files, files.len() - 8)?
    } else {
        u32le(&files, files.len() - 4)? as u64
    };
    let data_start = (files_at + nfile * rec_len + ptr_len).next_multiple_of(align);
    if names_off == 0 {
        return Ok(Vec::new()); // no names: nothing says which members are .pac
    }
    if !(data_start <= names_off && names_off <= len) {
        red!("{wh}: name table offset {names_off:#x} lies outside [{data_start:#x}, {len:#x}]");
    }
    let (ndir, nfile) = (ndir as usize, nfile as usize);
    let mut parents = Vec::with_capacity(ndir);
    for i in 0..ndir {
        let p = i32le(&dirs, i * 20 + 8)?;
        if p < -1 || p >= ndir as i32 {
            red!("{wh}: directory {i} has out-of-range parent {p}");
        }
        parents.push(p);
    }
    let table = read_table(src, names_off, len - names_off, &format!("{wh} name table"))?;
    let mut pos = 0;
    let fnames = name_list(&table, &mut pos, nfile, &format!("{wh} file names"))?;
    let dnames = name_list(&table, &mut pos, ndir, &format!("{wh} directory names"))?;
    drop(table);

    let span = names_off - data_start;
    let mut cache = HashMap::new();
    let mut found = Vec::new();
    for (i, name) in fnames.iter().enumerate() {
        let (flags, dir, off, size, raw_len) = if wide {
            let r = i * 40;
            (
                u32le(&files, r + 32)?,
                u32le(&files, r + 36)? as usize,
                u64le(&files, r)?,
                u64le(&files, r + 8)?,
                u64le(&files, r + 16)?,
            )
        } else {
            let r = i * 24;
            (
                u32le(&files, r + 8)?,
                u32le(&files, r + 12)? as usize,
                u32le(&files, r + 16)? as u64,
                u32le(&files, r + 20)? as u64,
                0u64,
            )
        };
        if ndir != 0 && dir >= ndir {
            red!("{wh}: entry #{i} names directory {dir} of {ndir}");
        }
        if off > span || size > span - off {
            red!(
                "{wh}: entry {name} ({size:#x} bytes at {off:#x}) lies outside the {span:#x}-byte data section"
            );
        }
        if wide {
            let lower = name.to_ascii_lowercase();
            if !(lower.ends_with(".vs")
                || lower.ends_with(".ps")
                || lower.ends_with(".gs")
                || lower.ends_with(".cs")
                || lower.ends_with(".cache"))
            {
                continue;
            }
            let folder = if ndir != 0 {
                dir_path(dir, &parents, &dnames, &mut cache, &wh)?
            } else {
                String::new()
            };
            let member = if folder.is_empty() {
                format!("{label}/{name}")
            } else {
                format!("{label}/{folder}/{name}")
            };
            if raw_len == 0 || raw_len > MAX_PACK as u64 {
                red!("{member}: invalid VFS3 decoded length {raw_len}");
            }
            if size > MAX_PACK as u64 {
                red!("{member}: {size:#x} stored bytes is more than the {MAX_PACK:#x} allowed");
            }
            let mode = flags & 7;
            let raw = read(src, data_start + off, size, &member)?;
            let body = if mode == 0 && size == raw_len {
                raw
            } else if mode == 3 {
                let out = zstd::bulk::decompress(&raw, raw_len as usize).map_err(|e| {
                    Failure::Red(format!("{member}: invalid VFS3 zstd frame ({e})"))
                })?;
                if out.len() as u64 != raw_len {
                    red!(
                        "{member}: VFS3 zstd gave {} bytes of the {raw_len} expected",
                        out.len()
                    );
                }
                out
            } else {
                red!("{member}: invalid VFS3 encoding {mode} or stored length {size}");
            };
            found.extend(glslc_shaders(&body, &member, true, &[])?);
            continue;
        }
        if !name.ends_with(".pac") {
            continue;
        }
        let folder = if ndir != 0 {
            dir_path(dir, &parents, &dnames, &mut cache, &wh)?
        } else {
            String::new()
        };
        let member = if folder.is_empty() {
            format!("{label}/{name}")
        } else {
            format!("{label}/{folder}/{name}")
        };
        if size > MAX_PACK as u64 {
            red!("{member}: {size:#x} stored bytes is more than the {MAX_PACK:#x} allowed");
        }
        let body = unpack(
            read(src, data_start + off, size, &member)?,
            flags & 7,
            &member,
        )?;
        found.extend(glslc_shaders(&body, &member, false, &[])?);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    /// "hello hello hello zstd 0.4" in one raw block: the v0.4 frame is magic, window byte, blocks of a 3-byte big-endian header (kind in the top 2 bits), an end block
    fn frame(body: &[u8]) -> Vec<u8> {
        let mut f = (body.len() as u32).to_le_bytes().to_vec();
        f.extend(ZSTD04_MAGIC);
        f.push(0);
        f.extend([
            0x40 | (body.len() >> 16) as u8,
            (body.len() >> 8) as u8,
            body.len() as u8,
        ]);
        f.extend(body);
        f.extend([0xc0, 0, 0]);
        f
    }

    fn archive(members: &[(&str, u32, Vec<u8>)]) -> Vec<u8> {
        let mut d = MAGIC.to_vec();
        // 16-byte alignment, two directories (with one, the header is the later form's)
        for v in [16u32, 2, 0, 0, u32::MAX, 0, 0, 0, 1, 0, 0, 0] {
            d.extend(v.to_le_bytes());
        }
        d.extend((members.len() as u32).to_le_bytes());
        let mut off = 0u32;
        for (i, (_, mode, b)) in members.iter().enumerate() {
            for v in [0, i as u32, *mode, 1, off, b.len() as u32] {
                d.extend(v.to_le_bytes());
            }
            off += b.len() as u32;
        }
        let start = (d.len() + 4).next_multiple_of(16);
        d.extend((start as u32 + off).to_le_bytes());
        d.resize(start, 0);
        for m in members {
            d.extend(&m.2);
        }
        d.extend((members.len() as u32).to_le_bytes());
        for m in members {
            d.extend((m.0.len() as u32).to_le_bytes());
            d.extend(m.0.as_bytes());
        }
        d.extend(2u32.to_le_bytes());
        for n in ["data", "shader"] {
            d.extend((n.len() as u32).to_le_bytes());
            d.extend(n.as_bytes());
        }
        d
    }

    #[test]
    fn zstd_04_packs_decode_and_damage_is_refused() {
        let body = b"hello hello hello zstd 0.4".to_vec();
        let f = frame(&body);
        assert_eq!(unpack(f.clone(), 3, "t").ok(), Some(body.clone()));
        assert_eq!(unpack(body.clone(), 0, "t").ok(), Some(body));
        assert!(unpack(f.clone(), 2, "t").is_err());
        for cut in 0..f.len() - 3 {
            assert!(unpack(f[..cut].to_vec(), 3, "t").is_err(), "cut at {cut}");
        }
        let mut huge = f;
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(unpack(huge, 3, "t").is_err());
    }

    #[test]
    fn only_pac_members_are_read_and_tables_are_bounded() {
        // the .bin has an encoding the reader does not know: it must not be looked at
        let good = archive(&[("a.bin", 7, vec![1; 40]), ("b.pac", 3, frame(&[0; 64]))]);
        assert!(is_early(&good) && !is_early(crate::vfs3::HEADER));
        assert!(shaders(&MemSource(&good), "/data.vfs").is_ok_and(|v| v.is_empty()));
        let bad = archive(&[("b.pac", 7, vec![1; 40])]);
        let e = shaders(&MemSource(&bad), "/data.vfs").unwrap_err();
        assert!(format!("{e:?}").contains("/data.vfs/data/shader/b.pac: unsupported"));
        for cut in 0..good.len() {
            assert!(
                shaders(&MemSource(&good[..cut]), "/d").is_err(),
                "cut {cut}"
            );
        }
        for at in (4..good.len()).step_by(4) {
            let mut d = good.clone();
            d[at..].iter_mut().take(4).for_each(|b| *b = 0xff);
            let _ = shaders(&MemSource(&d), "/d"); // refused or read, never a panic
        }
    }
}
