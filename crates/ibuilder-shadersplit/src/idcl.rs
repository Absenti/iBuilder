//! Shader members of id Tech 6 and 7's IDCL version 12 resource archives (`dm/gfx/tools/idcl.py`, nxnative 100a5f2).
//!
//! Each 0x90-byte directory entry's +0x20 indexes a type/name pair of u64 string indices.
//! Only `renderProgResource` members hold GLSLC outputs; compressed members are bare Oodle streams.

use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use crate::{red, unsupported};
use std::collections::HashMap;

pub const MAGIC: &[u8; 8] = b"IDCL\x0c\0\0\0";
const SHADER_TYPE: &[u8] = b"renderProgResource\0";
const HEADER_SIZE: u64 = 0x78;
const EXTENDED_HEADER_SIZE: u64 = 0x7c;
const ENTRY_SIZE: u64 = 0x90;
pub const MAX_MEMBER: u64 = 64 << 20;
const PARTS: f64 = 64.0;

/// `(name, offset, stored_size, decoded_size)`
pub type Entry = (String, u64, u64, u64);

#[derive(Clone)]
pub struct IdclJob {
    pub file: FileRef,
    /// `Ok(entries)` or `Err(error_text)` when index parsing failed during planning
    pub body: Result<Vec<Entry>, String>,
}

impl IdclJob {
    pub fn identity(&self) -> Vec<String> {
        let mut out = vec![format!(
            "idcl:{}:{}:{}",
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

fn u32le_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64le_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Parse an IDCL v12 archive's directory and return `(name, offset, stored, size)` for every `renderProgResource`.
pub fn shaders(path: &str, src: &dyn Source) -> Result<Vec<Entry>, String> {
    let head = src.read(0, MAGIC.len()).map_err(|e| format!("{e}"))?;
    if head.as_slice() != MAGIC {
        return Ok(Vec::new());
    }
    let total = src.len();
    if total < HEADER_SIZE {
        return Err(format!("{path}: truncated IDCL header"));
    }
    let hdr = src
        .read(0, EXTENDED_HEADER_SIZE.min(total) as usize)
        .map_err(|e| format!("{e}"))?;
    let (header_size, count, id_count, ref_count, names, names_end, directory, ids, data) =
        if hdr.len() >= 0x58 && u64le_at(&hdr, 0x50) == EXTENDED_HEADER_SIZE {
            let count = u32le_at(&hdr, 0x20) as u64;
            let id_count = u32le_at(&hdr, 0x28) as u64;
            let ref_count = u32le_at(&hdr, 0x2c) as u64;
            (
                EXTENDED_HEADER_SIZE,
                count,
                id_count,
                ref_count,
                u64le_at(&hdr, 0x40),
                u64le_at(&hdr, 0x48),
                u64le_at(&hdr, 0x50),
                u64le_at(&hdr, 0x60),
                u64le_at(&hdr, 0x68),
            )
        } else {
            let count = u32le_at(&hdr, 0x28) as u64;
            let id_count = u32le_at(&hdr, 0x30) as u64;
            let ref_count = u32le_at(&hdr, 0x34) as u64;
            (
                HEADER_SIZE,
                count,
                id_count,
                ref_count,
                u64le_at(&hdr, 0x48),
                u64le_at(&hdr, 0x50),
                u64le_at(&hdr, 0x58),
                u64le_at(&hdr, 0x68),
                u64le_at(&hdr, 0x70),
            )
        };
    let dir_bytes = count.checked_mul(ENTRY_SIZE);
    let dir_end = dir_bytes.and_then(|n| directory.checked_add(n));
    let refs = id_count.checked_mul(4).and_then(|n| ids.checked_add(n));
    let refs_end = refs.and_then(|r| ref_count.checked_mul(8).and_then(|n| r.checked_add(n)));
    let limit = data.min(total);
    let bounds_ok = match (dir_end, refs, refs_end) {
        (Some(de), Some(r), Some(re)) => {
            header_size <= directory
                && directory <= de
                && de <= names
                && names.checked_add(8).is_some_and(|n8| n8 <= names_end)
                && names_end <= ids
                && ids <= r
                && r <= re
                && re <= limit
        }
        _ => false,
    };
    if !bounds_ok {
        return Err(format!(
            "{path}: IDCL directory or name tables outside the archive"
        ));
    }
    let dir_bytes = dir_bytes.unwrap() as usize;
    let names_len = (names_end - names) as usize;
    let refs = refs.unwrap();
    let refs_len = (refs_end.unwrap() - refs) as usize;
    let dir_buf = src.read(directory, dir_bytes).map_err(|e| format!("{e}"))?;
    let name_buf = src.read(names, names_len).map_err(|e| format!("{e}"))?;
    let ref_buf = src.read(refs, refs_len).map_err(|e| format!("{e}"))?;
    if dir_buf.len() != dir_bytes || name_buf.len() != names_len || ref_buf.len() != refs_len {
        return Err(format!(
            "{path}: IDCL directory or name tables outside the archive"
        ));
    }
    let string_count = u64le_at(&name_buf, 0);
    let string_base = string_count
        .checked_add(1)
        .and_then(|n| n.checked_mul(8))
        .ok_or_else(|| format!("{path}: IDCL string offsets outside the name table"))?;
    if string_base > names_len as u64 {
        return Err(format!(
            "{path}: IDCL string offsets outside the name table"
        ));
    }
    let string_base = string_base as usize;
    let string_at = |index: u64| -> Result<usize, String> {
        if index >= string_count {
            return Err(format!(
                "{path}: IDCL string index {index} outside the name table"
            ));
        }
        let off = u64le_at(&name_buf, ((index + 1) * 8) as usize);
        if off >= (names_len - string_base) as u64 {
            return Err(format!(
                "{path}: IDCL string offset {off:#x} outside the name table"
            ));
        }
        Ok(string_base + off as usize)
    };

    let mut is_shader_type: HashMap<u64, bool> = HashMap::new();
    let mut members = Vec::new();
    for i in 0..count as usize {
        let off = i * ENTRY_SIZE as usize;
        let reference = u64le_at(&dir_buf, off + 0x20);
        if reference.checked_add(1).is_none_or(|r| r >= ref_count) {
            return Err(format!(
                "{path}: IDCL reference {reference} outside the type and name table"
            ));
        }
        let r_off = (reference as usize) * 8;
        let type_index = u64le_at(&ref_buf, r_off);
        let name_index = u64le_at(&ref_buf, r_off + 8);
        let matched = match is_shader_type.get(&type_index) {
            Some(&v) => v,
            None => {
                let ts = string_at(type_index)?;
                let v = ts + SHADER_TYPE.len() <= names_len
                    && &name_buf[ts..ts + SHADER_TYPE.len()] == SHADER_TYPE;
                is_shader_type.insert(type_index, v);
                v
            }
        };
        if !matched {
            continue;
        }
        let start = string_at(name_index)?;
        let Some(rel_end) = name_buf[start..].iter().position(|&b| b == 0) else {
            return Err(format!("{path}: unterminated IDCL shader name"));
        };
        let name = String::from_utf8_lossy(&name_buf[start..start + rel_end]).into_owned();
        let begin = u64le_at(&dir_buf, off + 0x38);
        let stored = u64le_at(&dir_buf, off + 0x40);
        let size = u64le_at(&dir_buf, off + 0x48);
        if !(data <= begin && begin <= total) || stored == 0 || stored > total - begin || size == 0
        {
            return Err(format!(
                "{path}: IDCL shader {name}: invalid payload range or size"
            ));
        }
        if stored.max(size) > MAX_MEMBER {
            return Err(format!(
                "{path}: IDCL shader {name}: payload exceeds {} MiB limit",
                MAX_MEMBER >> 20
            ));
        }
        members.push((name, begin, stored, size));
    }
    Ok(members)
}

/// `idcl_jobs(files, parts=64)`: split IDCL shader members by decoded size.
pub fn jobs(files: &[FileRef]) -> Vec<IdclJob> {
    let mut archives: Vec<(&FileRef, Vec<Entry>)> = Vec::new();
    let mut out = Vec::new();
    for f in files {
        let label = format!("/{}", f.rel);
        match f
            .loc
            .open()
            .map_err(|e| format!("{e}"))
            .and_then(|s| shaders(&label, &s))
        {
            Ok(es) => archives.push((f, es)),
            Err(e) => out.push(IdclJob {
                file: f.clone(),
                body: Err(e),
            }),
        }
    }
    let total_raw: u64 = archives
        .iter()
        .flat_map(|(_, es)| es.iter().map(|e| e.3))
        .sum();
    let step = (total_raw as f64 / PARTS).max(1.0);
    for (f, es) in archives {
        let mut batch = Vec::new();
        let mut size = 0u64;
        for e in es {
            size += e.3;
            batch.push(e);
            if size as f64 >= step {
                out.push(IdclJob {
                    file: f.clone(),
                    body: Ok(std::mem::take(&mut batch)),
                });
                size = 0;
            }
        }
        if !batch.is_empty() {
            out.push(IdclJob {
                file: f.clone(),
                body: Ok(batch),
            });
        }
    }
    out
}

/// Run one planned IDCL job.
pub fn run(cx: &Ctx<'_>, job: &IdclJob) -> Result<FileResult, String> {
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

fn run_inner(cx: &Ctx<'_>, job: &IdclJob) -> Res<FileResult> {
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
        let mut data = src
            .read(*offset, *stored as usize)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        if data.len() as u64 != *stored {
            red!("{label}: truncated IDCL shader payload");
        }
        if stored != size {
            let Some(dec) = cx.oodle else {
                unsupported!(
                    "Oodle-compressed IDCL shader member ({label}: needs the game's own decoder)"
                );
            };
            data = dec
                .decode(&data, *size as usize, false)
                .map_err(|e| Failure::Red(format!("{label}: Oodle: {e}")))?;
        }
        if data.len() as u64 != *size {
            red!("{label}: IDCL shader payload length does not match its directory");
        }
        found.extend(glslc_shaders(&data, &label, true, &[])?);
    }
    finish(cx, &job.file.rel, found, [], Trees::new())
}
