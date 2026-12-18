//! Liquid Engine (Frostpunk) indexed `.idx`/`.str`/`.dat` shader archives (`liquid_index`, `liquid_names`, `liquid_shaders`, nxnative 100a5f2).

use crate::archive::nested_zstd;
use crate::bytes::{field_ok, span, u32le, u64le};
use crate::ctl::{check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use std::collections::{HashMap, HashSet};

pub const MAGIC: &[u8; 3] = b"\x00\x05\x02";
const ENTRY_SIZE: usize = 29;
const SHADER_HEADER_SIZE: usize = 36;
const SHADER_MAGIC: &[u8; 4] = b"\x60\x56\xbe\xcd";
const ZSTD_FIRST_BLOCK: usize = 0x21000;

#[derive(Clone)]
pub struct LiquidJob {
    pub file: FileRef,
    pub count: u32,
}

impl LiquidJob {
    pub fn identity(&self) -> Vec<String> {
        vec![format!(
            "liquid:{}:{}:{}:{}",
            self.file.root,
            self.file.rel,
            self.file.loc.len(),
            self.count
        )]
    }
}

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

/// Check if a `.idx` file has a Liquid Engine header and companion `.str`/`.dat` files.
pub fn index_count(f: &FileRef, have: &HashSet<(usize, &str)>) -> Option<u32> {
    if !f.rel.ends_with(".idx") {
        return None;
    }
    let stem = &f.rel[..f.rel.len() - 4];
    let str_rel = format!("{stem}.str");
    let dat_rel = format!("{stem}.dat");
    if !(have.contains(&(f.root, str_rel.as_str())) && have.contains(&(f.root, dat_rel.as_str()))) {
        return None;
    }
    let src = f.loc.open().ok()?;
    let header = src.read(0, 11).ok()?;
    if header.len() != 11 || &header[..3] != MAGIC {
        return None;
    }
    let count = u32::from_le_bytes(header[3..7].try_into().unwrap());
    let reserved = u32::from_le_bytes(header[7..11].try_into().unwrap());
    let expected = 11u64.checked_add((ENTRY_SIZE as u64).checked_mul(count as u64)?)?;
    (reserved == 0 && src.len() == expected).then_some(count)
}

/// Plan Liquid Engine jobs and return `(jobs, taken_files)` where `taken_files` includes `.idx`, `.str`, and `.dat`.
pub fn plan(files: &[FileRef]) -> (Vec<LiquidJob>, HashSet<(usize, String)>) {
    let have: HashSet<(usize, &str)> = files.iter().map(|f| (f.root, f.rel.as_str())).collect();
    let mut jobs = Vec::new();
    let mut taken = HashSet::new();
    for f in files {
        let Some(count) = index_count(f, &have) else {
            continue;
        };
        let stem = &f.rel[..f.rel.len() - 4];
        for ext in [".idx", ".str", ".dat"] {
            taken.insert((f.root, format!("{stem}{ext}")));
        }
        jobs.push(LiquidJob {
            file: f.clone(),
            count,
        });
    }
    (jobs, taken)
}

fn liquid_names(data: &[u8], header: &[u8], count: u32, label: &str) -> Res<HashMap<u32, String>> {
    if data.len() < 11 || &data[..11] != header {
        red!("{label}: header does not match the index");
    }
    let mut names = HashMap::with_capacity(count as usize);
    let mut pos = 11usize;
    for _ in 0..count {
        field_ok(data, pos, 8, label)?;
        let key = u32le(data, pos)?;
        let length = u32le(data, pos + 4)? as usize;
        pos += 8;
        let name = String::from_utf8_lossy(span(data, pos, length, label)?).into_owned();
        names.insert(key, name);
        pos += length;
    }
    if pos != data.len() || names.len() != count as usize {
        red!("{label}: invalid name table for {count} entries");
    }
    Ok(names)
}

pub fn liquid_shaders(
    cx: &Ctx<'_>,
    idx_src: &dyn Source,
    str_src: &dyn Source,
    dat_src: &dyn Source,
    rel: &str,
    count: u32,
) -> Res<Vec<Shader>> {
    let label = format!("/{}", &rel[..rel.len() - 4]);
    let idx_all = idx_src.read_all().map_err(ioerr)?;
    if idx_all.len() < 11 {
        red!("{label}.idx: truncated index");
    }
    let (header, index) = idx_all.split_at(11);
    let str_all = str_src.read_all().map_err(ioerr)?;
    let names = liquid_names(&str_all, header, count, &format!("{label}.str"))?;
    let dat_size = dat_src.len();
    let mut found = Vec::new();
    for row in index.as_chunks::<ENTRY_SIZE>().0 {
        let key = u32le(row, 0)?;
        let stored = u64le(row, 4)?;
        let length = u64le(row, 12)?;
        let offset = u64le(row, 20)?;
        let packed = row[28];
        let name_fallback;
        let member_name = match names.get(&key) {
            Some(s) => s.as_str(),
            None => {
                name_fallback = format!("{key:08x}");
                name_fallback.as_str()
            }
        };
        let where_str = format!("{label}.dat/{member_name}");
        if offset.checked_add(stored).is_none_or(|e| e > dat_size)
            || packed > 1
            || (packed == 0 && stored != length)
        {
            red!("{where_str}: invalid archive member range, length, or compression flag");
        }
        if length < SHADER_HEADER_SIZE as u64 {
            continue;
        }
        let peek_len = if packed != 0 {
            (stored as usize).min(ZSTD_FIRST_BLOCK)
        } else {
            (stored as usize).min(4)
        };
        let mut head = dat_src.read(offset, peek_len).map_err(ioerr)?;
        if packed != 0 {
            head = cx
                .zstd
                .decompress(&head, None, Some(4))
                .map_err(|e| Failure::Red(format!("{where_str}: {e}")))?;
        }
        if head.len() != 4 {
            red!("{where_str}: truncated archive member");
        }
        if head.as_slice() != SHADER_MAGIC {
            continue;
        }
        if length > crate::inflate::MAX_DECODED as u64 {
            red!("{}", crate::inflate::cap_error(crate::inflate::MAX_DECODED));
        }
        let mut data = dat_src.read(offset, stored as usize).map_err(ioerr)?;
        if packed != 0 {
            data = nested_zstd(cx, &data, &where_str, length as i64)?;
        }
        if data.len() as u64 != length {
            red!(
                "{where_str}: decoded {} bytes, expected {length}",
                data.len()
            );
        }
        let version = u32le(&data, 4)?;
        let total = u32le(&data, 24)?;
        let code_len = u32le(&data, 28)? as usize;
        let ctl_len = u32le(&data, 32)? as usize;
        if version != 4 || (total as u64) != (code_len as u64) + (ctl_len as u64) + 8 {
            red!("{where_str}: invalid Liquid shader header (version {version})");
        }
        let code = span(&data, SHADER_HEADER_SIZE, code_len, &where_str)?;
        let ctl = span(&data, SHADER_HEADER_SIZE + code_len, ctl_len, &where_str)?;
        let stage = glslc_stage(ctl, code)?;
        let reason = match stage {
            Some(st) => check(st, ctl, code)?,
            None => Some("no stage"),
        };
        if let Some(why) = reason {
            red!("{where_str}: not a shader: {why}");
        }
        found.push(Shader::new(
            format!("{where_str}#LIQUID@{SHADER_HEADER_SIZE:#x}"),
            stage.unwrap(),
            ctl,
            code,
        ));
    }
    Ok(found)
}

fn run_inner(cx: &Ctx<'_>, job: &LiquidJob) -> Res<FileResult> {
    let rel = &job.file.rel;
    let stem = &rel[..rel.len() - 4];
    let idx_src = job.file.loc.open().map_err(ioerr)?;
    let str_loc = cx
        .files
        .get(job.file.root, &format!("{stem}.str"))
        .ok_or_else(|| Failure::Red(format!("/{stem}.str: missing companion .str")))?;
    let dat_loc = cx
        .files
        .get(job.file.root, &format!("{stem}.dat"))
        .ok_or_else(|| Failure::Red(format!("/{stem}.dat: missing companion .dat")))?;
    let str_src = str_loc.open().map_err(ioerr)?;
    let dat_src = dat_loc.open().map_err(ioerr)?;
    let found = liquid_shaders(cx, &idx_src, &str_src, &dat_src, rel, job.count)?;
    finish(cx, rel, found, [], Trees::new())
}

pub fn scan(cx: &Ctx<'_>, job: &LiquidJob) -> Result<FileResult, String> {
    crate::falcom::left_out(cx, &job.file.rel, run_inner(cx, job))
}
