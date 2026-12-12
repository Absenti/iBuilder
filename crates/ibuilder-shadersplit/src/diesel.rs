//! Indexed shader resources in Diesel's Switch bundles (PAYDAY 2): `diesel_bundle.py` and `diesel_jobs` of `shader_split.py`.

use crate::error::{Failure, Res};
use crate::inflate::{Wrap, run_as_zlib};
use crate::red;
use crate::scan::{FileRef, finish, scan_blob};
use crate::scan_types::{Ctx, Extra, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use std::collections::{HashMap, HashSet};

/// Diesel Idstring for the shader library resource type
pub const SHADERS: u64 = 0x8455_96B3_5DE9_7E61;
const DB_ENTRY_SIZE: usize = 32; // <QQIIII
const PACK_ENTRY_SIZE: usize = 12; // <III
const CHUNK_SIZE: usize = 0x10000;
const SHADER_MAGIC: &[u8; 4] = b"\xff\xff\xff\xff";
const SHADER_TAG: &[u8; 4] = b"\x1a\x2c\x81\x12";

/// One planned Diesel bundle job
#[derive(Clone)]
pub struct DieselJob {
    pub file: FileRef,
    /// `(asset_id, start_offset, stored_length)`
    pub ranges: Vec<(u32, u64, u64)>,
    /// If planning failed for this database, report this red error when executed
    pub error: Option<String>,
}

impl DieselJob {
    pub fn identity(&self) -> Vec<String> {
        let mut out = vec![format!(
            "diesel:{}:{}:{}",
            self.file.root,
            self.file.rel,
            self.file.loc.len()
        )];
        if let Some(err) = &self.error {
            out.push(format!("err:{err}"));
        } else {
            for (asset, start, stored) in &self.ranges {
                out.push(format!("{asset}:{start}:{stored}"));
            }
        }
        out
    }
}

fn table(data: &[u8], at: usize, count: usize, stride: usize) -> Result<&[u8], String> {
    let Some(end) = count.checked_mul(stride).and_then(|n| at.checked_add(n)) else {
        return Err("Diesel table lies outside the index".into());
    };
    if at == 0 || at > end || end > data.len() {
        return Err("Diesel table lies outside the index".into());
    }
    Ok(&data[at..end])
}

/// `shader_ids(path)`: asset IDs of shader library resources in `bundle_db.blb`
pub fn shader_ids(data: &[u8]) -> Result<HashSet<u32>, String> {
    if data.len() < 0x50 {
        return Err("truncated Diesel bundle database".into());
    }
    let count = u32::from_le_bytes(data[0x30..0x34].try_into().unwrap()) as usize;
    let capacity = u32::from_le_bytes(data[0x34..0x38].try_into().unwrap()) as usize;
    let at_u64 = u64::from_le_bytes(data[0x38..0x40].try_into().unwrap());
    let Ok(at) = usize::try_from(at_u64) else {
        return Err("invalid Diesel bundle database table".into());
    };
    if count > capacity || at < 0x50 {
        return Err("invalid Diesel bundle database table".into());
    }
    let tbl = table(data, at, count, DB_ENTRY_SIZE)?;
    let mut ids = HashSet::new();
    for row in tbl.as_chunks::<DB_ENTRY_SIZE>().0 {
        let kind = u64::from_le_bytes(row[0..8].try_into().unwrap());
        if kind == SHADERS {
            let asset = u32::from_le_bytes(row[24..28].try_into().unwrap());
            ids.insert(asset);
        }
    }
    Ok(ids)
}

/// `index_data(path)`: decode the zlib-chunked `*_h.bundle` stream index
pub fn index_data(raw_file: &[u8]) -> Result<Vec<u8>, String> {
    if raw_file.len() < 8 {
        return Err("truncated Diesel bundle index".into());
    }
    let size = u32::from_le_bytes(raw_file[0..4].try_into().unwrap()) as usize;
    let mut pos = 8usize;
    let mut data = Vec::new();
    while pos < raw_file.len() {
        if raw_file.len() - pos < 4 || data.len() >= size {
            return Err("invalid Diesel bundle index chunk table".into());
        }
        let stored = u32::from_le_bytes(raw_file[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if stored == 0 || stored > CHUNK_SIZE + 0x100 {
            return Err("invalid Diesel bundle index chunk length".into());
        }
        if raw_file.len() - pos < stored {
            return Err("truncated Diesel bundle index chunk".into());
        }
        let raw = &raw_file[pos..pos + stored];
        pos += stored;
        let z = run_as_zlib(raw, Wrap::Zlib, Some(CHUNK_SIZE + 1))
            .map_err(|_| "invalid Diesel bundle index chunk".to_string())?;
        if !z.eof || z.out.len() != CHUNK_SIZE {
            return Err("invalid Diesel bundle index chunk".into());
        }
        data.extend_from_slice(&z.out);
    }
    let lo = 0x18usize.max(data.len().saturating_add(1).saturating_sub(CHUNK_SIZE));
    if !(lo <= size && size <= data.len()) {
        return Err("invalid Diesel bundle index length".into());
    }
    data.truncate(size);
    Ok(data)
}

/// One stream pack and its `(asset, start, end)` shader ranges
type PackRanges<'a> = (&'a FileRef, Vec<(u32, u64, u64)>);

/// `packs(base, ids)`: parse `*_h.bundle` and compute `(pack_file, ranges)` for every stream pack
fn packs<'a>(
    base_rel: &str,
    root: usize,
    idx_file: &FileRef,
    by_rel: &HashMap<(usize, &str), &'a FileRef>,
    ids: &HashSet<u32>,
) -> Result<Vec<PackRanges<'a>>, String> {
    let idx_raw = idx_file
        .loc
        .open()
        .and_then(|s| s.read_all())
        .map_err(|e| format!("OSError: {e}"))?;
    let data = index_data(&idx_raw)?;
    if data.len() < 16 {
        return Err("unsupported Diesel stream index".into());
    }
    let pack_count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let pack_table = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    if version != 10 || pack_table != 0x18 {
        return Err("unsupported Diesel stream index".into());
    }
    let desc_tbl = table(&data, pack_table, pack_count, 0x30)?;
    let mut out = Vec::with_capacity(pack_count);
    for desc in desc_tbl.as_chunks::<0x30>().0 {
        let number = u32::from_le_bytes(desc[4..8].try_into().unwrap());
        let count = u32::from_le_bytes(desc[20..24].try_into().unwrap()) as usize;
        let capacity = u32::from_le_bytes(desc[24..28].try_into().unwrap()) as usize;
        let at = u32::from_le_bytes(desc[28..32].try_into().unwrap()) as usize;
        let pack_rel = format!("{base_rel}_{number}.bundle");
        let Some(&pack_file) = by_rel.get(&(root, pack_rel.as_str())) else {
            return Err(format!("missing Diesel pack {pack_rel}"));
        };
        let size = pack_file.loc.len();
        if count > capacity {
            return Err("invalid Diesel stream member count".into());
        }
        let ent_tbl = table(&data, at, count, PACK_ENTRY_SIZE)?;
        let mut entries: Vec<(u64, u32)> = Vec::with_capacity(count);
        for row in ent_tbl.as_chunks::<PACK_ENTRY_SIZE>().0 {
            let asset = u32::from_le_bytes(row[4..8].try_into().unwrap());
            let offset = u32::from_le_bytes(row[8..12].try_into().unwrap()) as u64;
            entries.push((offset, asset));
        }
        entries.sort_unstable();
        let mut ranges = Vec::new();
        for i in 0..entries.len() {
            let (start, asset) = entries[i];
            let end = entries.get(i + 1).map(|&(o, _)| o).unwrap_or(size);
            if !ids.contains(&asset) {
                continue;
            }
            if !(start < end && end <= size) {
                return Err(format!(
                    "{pack_rel}: invalid range for Diesel shader resource {asset}"
                ));
            }
            ranges.push((asset, start, end - start));
        }
        out.push((pack_file, ranges));
    }
    Ok(out)
}

/// `shader_members(path, ranges)`: read and (if zlib-compressed) decompress each shader resource
pub fn shader_members(
    src: &dyn Source,
    path_label: &str,
    ranges: &[(u32, u64, u64)],
) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let mut out = Vec::with_capacity(ranges.len());
    for &(asset, start, stored) in ranges {
        let raw = src
            .read(start, stored as usize)
            .map_err(|e| format!("OSError: {e}"))?;
        if raw.len() as u64 != stored {
            return Err(format!(
                "{path_label}: truncated Diesel shader resource {asset}"
            ));
        }
        let data = if raw.starts_with(SHADER_MAGIC) {
            if raw.len() < 16 || &raw[12..16] != SHADER_TAG {
                return Err(format!(
                    "{path_label}: invalid Diesel shader resource {asset}"
                ));
            }
            let size = u32::from_le_bytes(raw[4..8].try_into().unwrap()) as usize;
            if size < 16 {
                return Err(format!(
                    "{path_label}: invalid Diesel shader resource {asset} length"
                ));
            }
            if raw.len() < size {
                return Err(format!(
                    "{path_label}: Diesel shader resource {asset} length mismatch"
                ));
            }
            raw[..size].to_vec()
        } else {
            let head = run_as_zlib(&raw, Wrap::Zlib, Some(16)).map_err(|e| {
                format!("{path_label}: invalid Diesel shader resource {asset}: {e}")
            })?;
            if head.out.len() != 16
                || &head.out[..4] != SHADER_MAGIC
                || &head.out[12..16] != SHADER_TAG
            {
                return Err(format!(
                    "{path_label}: invalid Diesel shader resource {asset}"
                ));
            }
            let size = u32::from_le_bytes(head.out[4..8].try_into().unwrap()) as usize;
            if size < 16 {
                return Err(format!(
                    "{path_label}: invalid Diesel shader resource {asset} length"
                ));
            }
            let full = run_as_zlib(&raw, Wrap::Zlib, Some(size + 1)).map_err(|e| {
                format!("{path_label}: invalid Diesel shader resource {asset}: {e}")
            })?;
            if full.out.len() != size || !full.eof {
                return Err(format!(
                    "{path_label}: Diesel shader resource {asset} length mismatch"
                ));
            }
            full.out
        };
        out.push((asset, data));
    }
    Ok(out)
}

fn dir_and_base(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('/') {
        Some((d, b)) => (d, b),
        None => ("", rel),
    }
}

/// `diesel_jobs(files)`: plan Diesel bundle jobs and return `(jobs, taken_packs)`
pub fn plan(files: &[FileRef]) -> (Vec<DieselJob>, HashSet<(usize, String)>) {
    let by_rel: HashMap<(usize, &str), &FileRef> = files
        .iter()
        .map(|f| ((f.root, f.rel.as_str()), f))
        .collect();
    let mut jobs = Vec::new();
    let mut taken = HashSet::new();

    for db in files {
        let (dir, base) = dir_and_base(&db.rel);
        if base != "bundle_db.blb" {
            continue;
        }
        let mut streams: Vec<(String, &FileRef)> = Vec::new();
        for f in files {
            if f.root != db.root {
                continue;
            }
            let (fdir, _) = dir_and_base(&f.rel);
            if fdir != dir || !f.rel.ends_with(".bfs") {
                continue;
            }
            let stem = &f.rel[..f.rel.len() - 4];
            let idx_rel = format!("{stem}_h.bundle");
            if let Some(&idx_file) = by_rel.get(&(db.root, idx_rel.as_str())) {
                streams.push((stem.to_string(), idx_file));
            }
        }
        if streams.is_empty() {
            continue;
        }
        let res = (|| -> Result<(), String> {
            let db_raw = db
                .loc
                .open()
                .and_then(|s| s.read_all())
                .map_err(|e| format!("OSError: {e}"))?;
            let ids = shader_ids(&db_raw)?;
            let mut found: HashSet<u32> = HashSet::new();
            for (stem, idx_file) in &streams {
                for (pack_file, ranges) in packs(stem, db.root, idx_file, &by_rel, &ids)? {
                    taken.insert((pack_file.root, pack_file.rel.clone()));
                    if !ranges.is_empty() {
                        for &(asset, _, _) in &ranges {
                            found.insert(asset);
                        }
                        jobs.push(DieselJob {
                            file: pack_file.clone(),
                            ranges,
                            error: None,
                        });
                    }
                }
            }
            let mut missing: Vec<u32> = ids.difference(&found).copied().collect();
            if !missing.is_empty() {
                missing.sort_unstable();
                return Err(format!(
                    "{}: missing Diesel shader resource(s) {missing:?}",
                    db.rel
                ));
            }
            Ok(())
        })();
        if let Err(e) = res {
            jobs.push(DieselJob {
                file: db.clone(),
                ranges: Vec::new(),
                error: Some(format!("{}: {e}", db.rel)),
            });
        }
    }
    (jobs, taken)
}

/// Run one Diesel bundle job
pub fn scan(cx: &Ctx<'_>, job: &DieselJob) -> Result<FileResult, String> {
    if let Some(err) = &job.error {
        cx.print(&format!("[RED] {err} (its shaders are left out)"));
        return Ok(FileResult {
            rel: job.file.rel.clone(),
            uniq: vec![],
            pairs: vec![],
            extra: Extra::Unreadable {
                why: err.clone(),
                count: 1,
            },
        });
    }
    let rel = &job.file.rel;
    let r: Res<FileResult> = (|| {
        let src = job
            .file
            .loc
            .open()
            .map_err(|e| Failure::Red(format!("{rel}: OSError: {e}")))?;
        let members = shader_members(&src, rel, &job.ranges)
            .map_err(|e| Failure::Red(format!("{rel}: {e}")))?;
        let mut found: Vec<Shader> = Vec::new();
        for (asset, record) in members {
            let mut shaders = Vec::new();
            scan_blob(
                cx,
                &record,
                &format!("/{rel}#{asset}"),
                &mut shaders,
                0,
                None,
            )?;
            if shaders.is_empty() {
                red!("{rel}: Diesel shader resource {asset} contains no BNSH programs");
            }
            found.extend(shaders);
        }
        finish(cx, rel, found, [], Trees::new())
    })();
    match r {
        Ok(res) => Ok(res),
        Err(Failure::Unsupported(why)) => Err(why),
        Err(Failure::NoTree(e)) => Err(e),
        Err(Failure::Red(why)) => {
            cx.print(&format!("[RED] {why} (its shaders are left out)"));
            Ok(FileResult {
                rel: rel.clone(),
                uniq: vec![],
                pairs: vec![],
                extra: Extra::Unreadable { why, count: 1 },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;
    use std::io::Write;

    fn zlib(d: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(d).unwrap();
        z.finish().unwrap()
    }

    #[test]
    fn diesel_db_index_and_members() {
        // 1. bundle_db.blb with 2 entries (1 shader, 1 non-shader)
        let mut db = vec![0u8; 0x50 + 2 * DB_ENTRY_SIZE];
        db[0x30..0x34].copy_from_slice(&2u32.to_le_bytes());
        db[0x34..0x38].copy_from_slice(&2u32.to_le_bytes());
        db[0x38..0x40].copy_from_slice(&0x50u64.to_le_bytes());
        // Entry 0: shader asset 42
        db[0x50..0x58].copy_from_slice(&SHADERS.to_le_bytes());
        db[0x50 + 24..0x50 + 28].copy_from_slice(&42u32.to_le_bytes());
        // Entry 1: non-shader asset 99
        db[0x50 + 32..0x50 + 40].copy_from_slice(&0x1234u64.to_le_bytes());
        db[0x50 + 32 + 24..0x50 + 32 + 28].copy_from_slice(&99u32.to_le_bytes());
        let ids = shader_ids(&db).unwrap();
        assert_eq!(ids, HashSet::from([42u32]));

        // 2. index_data: 64 KiB padded zlib chunk
        let mut logical = vec![0u8; 0x18 + 0x30];
        logical[4..8].copy_from_slice(&1u32.to_le_bytes());
        logical[8..12].copy_from_slice(&10u32.to_le_bytes());
        logical[12..16].copy_from_slice(&0x18u32.to_le_bytes());
        let mut padded = logical.clone();
        padded.resize(CHUNK_SIZE, 0);
        let zchunk = zlib(&padded);
        let mut idx_file = Vec::new();
        idx_file.extend_from_slice(&(logical.len() as u32).to_le_bytes());
        idx_file.extend_from_slice(&0u32.to_le_bytes());
        idx_file.extend_from_slice(&(zchunk.len() as u32).to_le_bytes());
        idx_file.extend_from_slice(&zchunk);
        let decoded = index_data(&idx_file).unwrap();
        assert_eq!(decoded, logical);

        // 3. shader_members: raw + zlib-compressed shader resources
        let mut res_body = Vec::new();
        res_body.extend_from_slice(SHADER_MAGIC);
        res_body.extend_from_slice(&24u32.to_le_bytes()); // size = 24
        res_body.extend_from_slice(&0u32.to_le_bytes());
        res_body.extend_from_slice(SHADER_TAG);
        res_body.extend_from_slice(b"BNSH\0\0\0\0");
        let zres = zlib(&res_body);
        let mut pack = Vec::new();
        let off0 = 0u64;
        pack.extend_from_slice(&res_body);
        let off1 = pack.len() as u64;
        pack.extend_from_slice(&zres);
        let members = shader_members(
            &MemSource(&pack),
            "all_0.bundle",
            &[
                (10, off0, res_body.len() as u64),
                (11, off1, zres.len() as u64),
            ],
        )
        .unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(members[0], (10, res_body.clone()));
        assert_eq!(members[1], (11, res_body));
    }
}
