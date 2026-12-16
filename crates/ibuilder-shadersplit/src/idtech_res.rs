//! Shader members of id Tech 6's version 5 RES archives (`.index`/`.pindex` + `.resources`/`.patch`,
//! DOOM 2016; `dm/gfx/tools/idtech_res.py` + `shader_split.py`: `idtech_res_jobs` / `idtech_res_shaders`,
//! nxnative c0c465fa).

use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use std::collections::{BTreeMap, HashMap, HashSet};

pub const MAGIC: &[u8; 4] = b"\x05SER";
const MAX_SIZE: u64 = 64 << 20;

/// `(name, offset, stored_size, decoded_size)`
pub type Entry = (String, u64, u64, u64);

#[derive(Clone)]
pub struct IdtechResJob {
    pub file: FileRef,
    /// `Ok(entries)` or `Err(error_text)` when index parsing failed during planning
    pub body: Result<Vec<Entry>, String>,
}

impl IdtechResJob {
    pub fn identity(&self) -> Vec<String> {
        let mut out = vec![format!(
            "idtech_res:{}:{}:{}",
            self.file.root,
            self.file.rel,
            self.file.loc.len()
        )];
        match &self.body {
            Ok(es) => {
                for (n, o, s, d) in es {
                    out.push(format!("{n}:{o}:{s}:{d}"));
                }
            }
            Err(e) => out.push(format!("err:{e}")),
        }
        out
    }
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

/// Parse a RES v5 `.index` / `.pindex` and return `(patch_number, name, offset, stored, size)`.
pub fn shader_entries(path: &str, src: &dyn Source) -> Result<Vec<(u32, Entry)>, String> {
    let header = src.read(0, 0x20).map_err(|e| format!("{e}"))?;
    if header.len() != 0x20 || &header[..4] != MAGIC {
        return Err(format!("{path}: invalid RES index header"));
    }
    let length = be32(&header, 4) as u64;
    if !(4..=MAX_SIZE).contains(&length) {
        return Err(format!("{path}: invalid RES index length {length}"));
    }
    if src.len() != 0x20 + length {
        return Err(format!("{path}: RES index length does not match file"));
    }
    let data = src
        .read(0x20, length as usize)
        .map_err(|e| format!("{e}"))?;
    if data.len() as u64 != length {
        return Err(format!("{path}: RES index length does not match file"));
    }

    let string_at = |pos: usize| -> Result<(&[u8], usize), String> {
        if pos.checked_add(4).is_none_or(|e| e > data.len()) {
            return Err(format!("{path}: RES string outside index"));
        }
        let size = le32(&data, pos) as usize;
        let start = pos + 4;
        if size > data.len() - start {
            return Err(format!("{path}: RES string outside index"));
        }
        Ok((&data[start..start + size], start + size))
    };

    let count = be32(&data, 0) as usize;
    let mut cursor = 4usize;
    let mut out = Vec::new();
    for _ in 0..count {
        // skip 4-byte resource ID
        let (kind, c1) = string_at(cursor + 4)?;
        let (_, c2) = string_at(c1)?;
        let (name, c3) = string_at(c2)?;
        if c3.checked_add(21).is_none_or(|e| e > data.len()) {
            return Err(format!("{path}: truncated RES directory entry"));
        }
        let offset = be64(&data, c3);
        let size = be32(&data, c3 + 8) as u64;
        let stored = be32(&data, c3 + 12) as u64;
        let patch = data[c3 + 20] as u32;
        cursor = c3 + 21;

        if kind != b"renderProg" || !(name.starts_with(b"generated/nx/") && name.ends_with(b".sb"))
        {
            continue;
        }
        if !(size > 0 && size <= MAX_SIZE && stored > 0 && stored <= MAX_SIZE && offset >= 4) {
            return Err(format!(
                "{path}: invalid RES shader range for {:?}",
                String::from_utf8_lossy(name)
            ));
        }
        out.push((
            patch,
            (
                String::from_utf8_lossy(name).into_owned(),
                offset,
                stored,
                size,
            ),
        ));
    }
    if cursor != data.len() {
        return Err(format!("{path}: RES directory does not fill its index"));
    }
    Ok(out)
}

/// Read one RES shader entry (raw Deflate with optional Z_SYNC_FLUSH tail) and strip its 8-byte header.
pub fn read_shader(
    src: &dyn Source,
    offset: u64,
    stored: u64,
    size: u64,
) -> Result<Vec<u8>, String> {
    let mut data = src
        .read(offset, stored as usize)
        .map_err(|e| format!("{e}"))?;
    if data.len() as u64 != stored {
        return Err("truncated RES shader".into());
    }
    if stored != size {
        let dec = crate::inflate::run(&data, crate::inflate::Wrap::Raw, Some(size as usize + 1))
            .map_err(|e| format!("invalid RES shader Deflate stream: {e}"))?;
        let sync_flush_tail = data.ends_with(b"\0\0\xff\xff");
        if dec.out.len() as u64 != size || dec.used != data.len() || (!dec.eof && !sync_flush_tail)
        {
            return Err("invalid RES shader Deflate stream".into());
        }
        data = dec.out;
    }
    if data.len() < 8 || be32(&data, 4) as usize != data.len() - 8 {
        return Err("invalid RES shader binary length".into());
    }
    Ok(data[8..].to_vec())
}

fn split_ext(s: &str) -> (&str, &str) {
    let slash = s.rfind('/').map(|i| i + 1).unwrap_or(0);
    match s[slash..].rfind('.') {
        Some(dot) if dot > 0 => (&s[..slash + dot], &s[slash + dot..]),
        _ => (s, ""),
    }
}

/// Split `_NNN` (3 ASCII digits) suffix if present.
fn strip_patch_suffix(stem: &str) -> Option<(&str, u32)> {
    let bytes = stem.as_bytes();
    if bytes.len() >= 4
        && bytes[bytes.len() - 4] == b'_'
        && bytes[bytes.len() - 3..].iter().all(|b| b.is_ascii_digit())
    {
        let n: u32 = stem[stem.len() - 3..].parse().ok()?;
        Some((&stem[..stem.len() - 4], n))
    } else {
        None
    }
}

/// Plan RES v5 jobs from `files`, returning `(jobs, taken_indices)`.
pub fn plan(files: &[FileRef], heads: &[Vec<u8>]) -> (Vec<IdtechResJob>, HashSet<usize>) {
    // Key by (root, stem) so updates in separate RomFS roots stay scoped like full paths in Python
    let mut by_key: HashMap<(usize, String), usize> = HashMap::new();
    for (idx, f) in files.iter().enumerate() {
        by_key.insert((f.root, f.rel.clone()), idx);
    }

    let mut indexes: BTreeMap<(usize, String), BTreeMap<u32, usize>> = BTreeMap::new();
    let mut archives: BTreeMap<(usize, String), BTreeMap<u32, usize>> = BTreeMap::new();
    for (idx, f) in files.iter().enumerate() {
        if heads[idx].len() < 4 || &heads[idx][..4] != MAGIC {
            continue;
        }
        let (stem, ext) = split_ext(&f.rel);
        if ext == ".index" {
            let res_rel = format!("{stem}.resources");
            if let Some(&res_idx) = by_key.get(&(f.root, res_rel)) {
                indexes
                    .entry((f.root, stem.to_string()))
                    .or_default()
                    .insert(0, idx);
                archives
                    .entry((f.root, stem.to_string()))
                    .or_default()
                    .insert(0, res_idx);
            }
        } else if ext == ".pindex" || ext == ".patch" {
            let (base, number) = match strip_patch_suffix(stem) {
                Some((b, n)) => (b, n),
                None => (stem, 1),
            };
            if number == 0 {
                continue;
            }
            let table = if ext == ".pindex" {
                &mut indexes
            } else {
                &mut archives
            };
            table
                .entry((f.root, base.to_string()))
                .or_default()
                .insert(number, idx);
        }
    }

    let mut jobs = Vec::new();
    let mut taken = HashSet::new();
    for (stem_key, versions) in indexes {
        if !versions.contains_key(&0) {
            continue;
        }
        let Some(paths) = archives.get(&stem_key) else {
            continue;
        };
        taken.extend(versions.values().copied());
        taken.extend(paths.values().copied());

        let &latest_idx = versions.values().next_back().unwrap();
        let index_file = &files[latest_idx];
        let mut by_patch: BTreeMap<u32, Vec<Entry>> = BTreeMap::new();
        let parsed = index_file
            .loc
            .open()
            .map_err(|e| format!("{e}"))
            .and_then(|s| shader_entries(&index_file.rel, &s))
            .and_then(|es| {
                for (patch, entry) in es {
                    let Some(&arch_idx) = paths.get(&patch) else {
                        return Err(format!(
                            "RES shader references missing or invalid archive {patch}"
                        ));
                    };
                    if heads[arch_idx].len() < 4 || &heads[arch_idx][..4] != MAGIC {
                        return Err(format!(
                            "RES shader references missing or invalid archive {patch}"
                        ));
                    }
                    by_patch.entry(patch).or_default().push(entry);
                }
                Ok(())
            });
        if let Err(err) = parsed {
            jobs.push(IdtechResJob {
                file: index_file.clone(),
                body: Err(err),
            });
            continue;
        }
        for (patch, mut members) in by_patch {
            let arch_idx = paths[&patch];
            members.sort_by_key(|e| e.1);
            jobs.push(IdtechResJob {
                file: files[arch_idx].clone(),
                body: Ok(members),
            });
        }
    }
    (jobs, taken)
}

/// Run one planned RES v5 job.
pub fn run(cx: &Ctx<'_>, job: &IdtechResJob) -> Result<FileResult, String> {
    match run_inner(cx, job) {
        Ok(r) => Ok(r),
        Err(Failure::Unsupported(m)) => Err(m),
        Err(e) => {
            let msg = e.to_string();
            let name = job.file.rel.as_str();
            let why = if msg
                .trim_start_matches('/')
                .starts_with(name.trim_start_matches('/'))
            {
                msg
            } else {
                format!("{name}: {msg}")
            };
            cx.print(&format!("[RED] {why} (its shaders are left out)"));
            Ok(FileResult {
                rel: job.file.rel.clone(),
                uniq: vec![],
                pairs: vec![],
                extra: crate::scan_types::Extra::Unreadable { why, count: 1 },
            })
        }
    }
}

fn run_inner(cx: &Ctx<'_>, job: &IdtechResJob) -> Res<FileResult> {
    let entries = match &job.body {
        Ok(es) => es,
        Err(msg) => red!("{msg}"),
    };
    let src = job
        .file
        .loc
        .open()
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let mut found: Vec<Shader> = Vec::new();
    for (name, offset, stored, size) in entries {
        let label = format!("/{}#{name}@{offset:#x}", job.file.rel);
        let data = match read_shader(&src, *offset, *stored, *size) {
            Ok(d) => d,
            Err(e) => red!("{label}: {e}"),
        };
        found.extend(glslc_shaders(&data, &label, true, &[])?);
    }
    finish(cx, &job.file.rel, found, [], Trees::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    fn push_str(out: &mut Vec<u8>, s: &[u8]) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s);
    }

    #[test]
    fn parses_res_v5_index_and_reads_stored_shader() {
        let payload = b"GLSC_DUMMY_BODY";
        let mut res_file = Vec::new();
        res_file.extend_from_slice(MAGIC);
        let off = res_file.len() as u64;
        res_file.extend_from_slice(&1u32.to_be_bytes()); // id
        res_file.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        res_file.extend_from_slice(payload);
        let entry_size = (8 + payload.len()) as u32;

        // Build index directory
        let mut dir = Vec::new();
        dir.extend_from_slice(&1u32.to_be_bytes()); // count = 1
        dir.extend_from_slice(&0u32.to_be_bytes()); // resource ID
        push_str(&mut dir, b"renderProg");
        push_str(&mut dir, b"");
        push_str(&mut dir, b"generated/nx/test.sb");
        dir.extend_from_slice(&off.to_be_bytes());
        dir.extend_from_slice(&entry_size.to_be_bytes());
        dir.extend_from_slice(&entry_size.to_be_bytes());
        dir.extend_from_slice(&[0u8; 4]);
        dir.push(0u8); // patch 0

        let mut idx = vec![0u8; 0x20];
        idx[..4].copy_from_slice(MAGIC);
        idx[4..8].copy_from_slice(&(dir.len() as u32).to_be_bytes());
        idx.extend_from_slice(&dir);

        let idx_src = MemSource(&idx);
        let entries = shader_entries("base.index", &idx_src).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, 0);
        assert_eq!(entries[0].1.0, "generated/nx/test.sb");

        let res_src = MemSource(&res_file);
        let got = read_shader(&res_src, entries[0].1.1, entries[0].1.2, entries[0].1.3).unwrap();
        assert_eq!(got, payload);
    }
}
