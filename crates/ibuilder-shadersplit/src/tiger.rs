//! Foundation Engine's Switch Tiger archives and their NVN shader libraries (`dm/gfx/tools/tiger.py`, nxnative 100a5f2).

use crate::ctl::CTL_MAGIC;
use crate::error::{Failure, Res};
use crate::red;
use crate::scan::FileRef;
use crate::scan_types::Ctx;
use crate::source::Source;
use std::collections::{BTreeMap, BTreeSet};

const TAFS3: &[u8; 8] = b"TAFS\x03\0\0\0";
const RESOURCE_COLLECTION: &[u8; 4] = b"\x16\0\0\0";
const SHADER_LIBRARY: u32 = 9;
const MAX_LIBRARY: usize = 16 << 20;

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

fn u32le_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Match `(.+)\.(\d{3})(\.tiger)\Z` (case-insensitive on `.tiger`).
pub fn split_tiger_part(rel: &str) -> Option<(&str, usize, &str)> {
    if rel.len() < 11 {
        return None;
    }
    let suffix_start = rel.len() - 6;
    let suffix = &rel[suffix_start..];
    if !suffix.eq_ignore_ascii_case(".tiger") {
        return None;
    }
    let before_suffix = &rel[..suffix_start];
    if before_suffix.len() < 5 {
        return None;
    }
    let dot = before_suffix.len() - 4;
    if before_suffix.as_bytes()[dot] != b'.' {
        return None;
    }
    let digits = &before_suffix[dot + 1..];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let stem = &before_suffix[..dot];
    if stem.is_empty() {
        return None;
    }
    let part: usize = digits.parse().ok()?;
    Some((stem, part, suffix))
}

pub type ShaderSection = (String, Vec<u8>, Vec<u8>);

/// Read shader libraries through the TAFS index and its version 22 resource collections.
/// Returns `Ok(None)` for files outside this format and `Ok(Some(vec![]))` for continuation parts.
pub fn shader_sections(cx: &Ctx<'_>, f: &FileRef, label: &str) -> Res<Option<Vec<ShaderSection>>> {
    let Some((stem, current_part, suffix)) = split_tiger_part(&f.rel) else {
        return Ok(None);
    };
    let index_loc = if current_part != 0 {
        let Some(loc) = cx.files.get(f.root, &format!("{stem}.000{suffix}")) else {
            return Ok(None);
        };
        loc
    } else {
        &f.loc
    };
    let index = index_loc.open().map_err(ioerr)?;
    let header = index.read(0, 52).map_err(ioerr)?;
    if header.len() != 52 || &header[..8] != TAFS3 || !header[20..].starts_with(b"nx-") {
        return Ok(None);
    }
    let parts = u32le_at(&header, 8) as usize;
    let count = u32le_at(&header, 12) as u64;
    let index_len = index.len();
    if parts == 0 || parts > 16 || count == 0 || count > (index_len.saturating_sub(52)) / 16 {
        red!("{label}: invalid Tiger index size or part count");
    }
    if current_part != 0 {
        return Ok(if current_part < parts {
            Some(Vec::new())
        } else {
            None
        });
    }

    let mut files = Vec::with_capacity(parts);
    let mut sizes = Vec::with_capacity(parts);
    for part in 0..parts {
        let part_rel = format!("{stem}.{part:03}{suffix}");
        let Some(loc) = cx.files.get(f.root, &part_rel) else {
            return Err(Failure::Red(format!(
                "FileNotFoundError: [Errno 2] No such file or directory: '{part_rel}'"
            )));
        };
        let s = loc.open().map_err(ioerr)?;
        sizes.push(s.len());
        files.push(s);
    }

    let libraries = library_locations(&index, count, &files, &sizes, label)?;
    let mut found = Vec::new();
    let label_prefix = &label[..label.len() - "000.tiger".len()];
    for ((part, offset), size) in libraries {
        let where_str = format!("{label_prefix}{part:03}{suffix}#TIGER@{offset:#x}");
        let raw = files[part].read(offset, size).map_err(ioerr)?;
        let decoded = cdrm(&raw, &where_str)?;
        found.extend(library_sections(&decoded, &where_str)?);
    }
    Ok(Some(found))
}

fn library_locations(
    index: &dyn Source,
    mut count: u64,
    files: &[crate::source::FileSource],
    sizes: &[u64],
    label: &str,
) -> Res<BTreeMap<(usize, u64), usize>> {
    let mut libraries: BTreeMap<(usize, u64), usize> = BTreeMap::new();
    let mut idx_pos = 52u64;
    while count > 0 {
        let batch = count.min(4096) as usize;
        let buf = index.read(idx_pos, 16 * batch).map_err(ioerr)?;
        idx_pos += (16 * batch) as u64;
        count -= batch as u64;
        for row in buf.as_chunks::<16>().0 {
            let size = u32le_at(row, 8) as u64;
            let packed = u32le_at(row, 12) as u64;
            if size < 32 || (packed & 0x7f0) != 0 {
                continue;
            }
            let part = (packed & 15) as usize;
            let offset = packed & !0x7ff;
            if part >= files.len() || offset > sizes[part] || size > sizes[part] - offset {
                red!(
                    "{label}: Tiger file entry at part {part} offset {offset:#x} exceeds its part"
                );
            }
            let head = files[part].read(offset, 32).map_err(ioerr)?;
            if head.len() < 32 || &head[..4] != RESOURCE_COLLECTION {
                continue;
            }
            let includes = u32le_at(&head, 4) as u64;
            let deps = u32le_at(&head, 8) as u64;
            let rcount = u32le_at(&head, 24) as u64;
            let start = 32u64
                .saturating_add(20u64.saturating_mul(rcount))
                .saturating_add(includes)
                .saturating_add(deps);
            if start.saturating_add(16u64.saturating_mul(rcount)) != size {
                continue;
            }
            let mut rleft = rcount;
            let mut rpos = offset + start;
            while rleft > 0 {
                let rb = rleft.min(4096) as usize;
                let rbuf = files[part].read(rpos, 16 * rb).map_err(ioerr)?;
                rpos += (16 * rb) as u64;
                rleft -= rb as u64;
                for rrow in rbuf.as_chunks::<16>().0 {
                    let key = u32le_at(rrow, 0);
                    let location = u32le_at(rrow, 4) as u64;
                    let stored = u32le_at(rrow, 8) as usize;
                    if (key >> 24) != SHADER_LIBRARY {
                        continue;
                    }
                    let shader_part = (location & 15) as usize;
                    let shader_offset = location & !0x7ff;
                    if (location & 0x7f0) != 0
                        || shader_part >= files.len()
                        || shader_offset > sizes[shader_part]
                        || stored == 0
                        || (stored as u64)
                            > (MAX_LIBRARY as u64).min(sizes[shader_part] - shader_offset)
                    {
                        red!(
                            "{label}: invalid Tiger shader library {:#x} at {location:#x} ({stored:#x} bytes)",
                            key & 0x00ff_ffff
                        );
                    }
                    let loc = (shader_part, shader_offset);
                    if let Some(&prev) = libraries.get(&loc) {
                        if prev != stored {
                            red!(
                                "{label}: conflicting sizes for the Tiger shader library at {location:#x}"
                            );
                        }
                    } else {
                        libraries.insert(loc, stored);
                    }
                }
            }
        }
    }
    Ok(libraries)
}

/// Join stored and zlib CDRM blocks. The table and every payload are 16-byte aligned.
pub fn cdrm(data: &[u8], label: &str) -> Res<Vec<u8>> {
    if data.len() < 16 || &data[..8] != b"CDRM\0\0\0\0" {
        red!("{label}: invalid CDRM header");
    }
    let count = u32le_at(data, 8) as usize;
    let Some(end_table) = count.checked_mul(8).and_then(|n| 16usize.checked_add(n)) else {
        red!("{label}: invalid CDRM block table");
    };
    if count == 0 || end_table > data.len() {
        red!("{label}: invalid CDRM block table");
    }
    let mut out = Vec::new();
    let mut at = (end_table + 15) & !15;
    for (index, row) in data[16..end_table].as_chunks::<8>().0.iter().enumerate() {
        let attr = u32le_at(row, 0);
        let stored = u32le_at(row, 4) as usize;
        let kind = attr & 0xff;
        let size = (attr >> 8) as usize;
        if stored == 0
            || at > data.len()
            || stored > data.len() - at
            || size == 0
            || size > MAX_LIBRARY.saturating_sub(out.len())
        {
            red!("{label}: invalid CDRM block {index} range or size");
        }
        let slice = &data[at..at + stored];
        let block: Vec<u8> = if kind == 2 {
            let dec = crate::zlibx::decompress(slice, Some(size + 1)).map_err(|e| {
                Failure::Red(format!("{label}: invalid CDRM zlib block {index}: {e}"))
            })?;
            if !dec.eof || dec.used != slice.len() {
                red!("{label}: incomplete or overlong CDRM zlib block {index}");
            }
            dec.out
        } else if kind == 1 {
            slice.to_vec()
        } else {
            red!("{label}: unknown CDRM compression {kind} in block {index}");
        };
        if block.len() != size {
            red!(
                "{label}: CDRM block {index} decodes to {} bytes, expected {size}",
                block.len()
            );
        }
        out.extend_from_slice(&block);
        at = (at + stored + 15) & !15;
    }
    Ok(out)
}

/// Library v1 (1 offset per variant) or v2 (4 slots, absent = -1) of `BAADF00D` shader records.
pub fn library_sections(data: &[u8], label: &str) -> Res<Vec<ShaderSection>> {
    if data.len() < 12 {
        red!("{label}: truncated Tiger shader library header");
    }
    let version = u32le_at(data, 0);
    let table_size = u32le_at(data, 4) as usize;
    let size = u32le_at(data, 8) as usize;
    let table_end = 12usize.saturating_add(table_size);
    let stride = if version == 1 { 4 } else { 16 };
    if (version != 1 && version != 2)
        || size.checked_add(4) != Some(data.len())
        || table_size == 0
        || table_size > data.len() - 12
        || !table_size.is_multiple_of(stride)
    {
        red!("{label}: invalid Tiger shader library layout (version {version})");
    }
    let mut off_set = BTreeSet::new();
    for w in data[12..table_end].as_chunks::<4>().0 {
        let raw = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        if raw != 0xffff_ffff {
            off_set.insert((raw as usize).saturating_add(4));
        }
    }
    let offsets: Vec<usize> = off_set.into_iter().collect();
    let mut out = Vec::with_capacity(offsets.len());
    for (idx, &at) in offsets.iter().enumerate() {
        let limit = offsets.get(idx + 1).copied().unwrap_or(data.len());
        let where_str = format!("{label}+{at:#x}");
        if at < table_end || limit < 24 || at > limit - 24 || limit > data.len() {
            red!("{where_str}: Tiger shader record outside its data range");
        }
        let tag = u32le_at(data, at);
        let length = u32le_at(data, at + 4) as usize;
        let code_size = (u32le_at(data, at + 16) >> 16) as usize;
        let ctl_size = (u32le_at(data, at + 20) & 0xffff) as usize;
        let Some(end) = at.checked_add(length) else {
            red!("{where_str}: invalid Tiger shader record");
        };
        let Some(control_at) = end.checked_sub(ctl_size) else {
            red!("{where_str}: invalid Tiger shader record");
        };
        let Some(code_at) = control_at.checked_sub(code_size) else {
            red!("{where_str}: invalid Tiger shader record");
        };
        if tag != 0xbaad_f00d
            || end > limit
            || code_at < at + 24
            || code_size == 0
            || ctl_size < 0x760
            || data[control_at..control_at + 4] != CTL_MAGIC
        {
            red!("{where_str}: invalid Tiger shader record");
        }
        out.push((
            where_str,
            data[control_at..end].to_vec(),
            data[code_at..control_at].to_vec(),
        ));
    }
    Ok(out)
}
