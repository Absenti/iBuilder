//! TT Games / Double Eleven `.DATNX` indexed archives (LEGO Harry Potter Collection): `datnx.py` and `datnx_jobs`, `datnx_shaders` of `shader_split.py` (nxnative 2b67b381).
//!
//! Little-endian: a 16-byte header {u64 index offset, u64 index length}; the index: i32 version (-1), u32 resource count, then per resource a 24-byte record {u64 offset, u32 marker
//! 0x12345678, u32 stored length, u32 decoded length, u32 flags}, then a u32 hash per resource. Flags 0 = raw (stored length = decoded length), 0x04040404 = a zlib-wrapped LZHAM stream
//! (dictionary 2^15). The index holds hashes, not names, so every member is decoded and probed with `ttdat_programs(data, label, strict=False)` ([`crate::ttdat::programs_strict`]).
//!
//! LZHAM: members flagged `FLAG_LZHAM` (0x04040404) are decoded in-process via [`ibuilder_lzham::decompress`] (dictionary 2^15, zlib-wrapped + Adler-32, matching `dm/gfx/tools/lzham.py`).

use crate::error::{Failure, Res, SplitError};
use crate::red;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult};
use crate::source::Source;
use crate::unity::Trees;
use std::collections::HashSet;

pub const HEADER_SIZE: u64 = 16;
pub const INDEX_HEADER_SIZE: u64 = 8;
pub const RECORD_SIZE: usize = 24;
pub const HASH_SIZE: u64 = 4;
pub const ENTRY_STRIDE: u64 = RECORD_SIZE as u64 + HASH_SIZE;
pub const VERSION: i32 = -1;
pub const MARKER: u32 = 0x12345678;
pub const FLAG_RAW: u32 = 0x00000000;
pub const FLAG_LZHAM: u32 = 0x04040404;
pub const MAX_TABLE: u64 = 64 << 20;
pub const MAX_MEMBER: u64 = 256 << 20;
const PARTS: u64 = 64;

/// One member: (index, offset, stored length, decoded length, flags)
pub type Entry = (u64, u64, u64, u64, u32);

/// `_range(offset, size, end, what)`
fn range(offset: u64, size: u64, end: u64, what: &str) -> Result<(), String> {
    if offset > end || size > end - offset {
        return Err(format!(
            "{what}: range {offset:#x}+{size:#x} exceeds {end:#x} bytes"
        ));
    }
    Ok(())
}

/// `datnx.entries(path)`: the members, `Ok(None)` for a file of another layout, `Err` the text of the `ValueError` / `OSError` (`str(e)`) for a recognised archive this reader cannot read.
/// `path` is the file's path as the Python names it in its messages
pub fn entries(path: &str, src: &dyn Source) -> Result<Option<Vec<Entry>>, String> {
    let io = |e: std::io::Error| e.to_string();
    let size = src.len();
    if size < HEADER_SIZE + INDEX_HEADER_SIZE {
        return Ok(None);
    }
    let head = src.read(0, HEADER_SIZE as usize).map_err(io)?;
    if head.len() as u64 != HEADER_SIZE {
        return Ok(None);
    }
    let index_offset = u64::from_le_bytes(head[..8].try_into().unwrap());
    let index_size = u64::from_le_bytes(head[8..16].try_into().unwrap());
    if index_offset < HEADER_SIZE
        || index_size < INDEX_HEADER_SIZE
        || index_offset > size - INDEX_HEADER_SIZE
    {
        return Ok(None);
    }
    let ih = src
        .read(index_offset, INDEX_HEADER_SIZE as usize)
        .map_err(io)?;
    if ih.len() as u64 != INDEX_HEADER_SIZE {
        return Ok(None);
    }
    let version = i32::from_le_bytes(ih[..4].try_into().unwrap());
    let count = u32::from_le_bytes(ih[4..8].try_into().unwrap()) as u64;
    if version != VERSION {
        return Ok(None);
    }
    range(
        index_offset,
        index_size,
        size,
        &format!("{path} DATNX index"),
    )?;
    if index_size > MAX_TABLE {
        return Err(format!(
            "{path}: DATNX index length {index_size:#x} exceeds limit {MAX_TABLE:#x}"
        ));
    }
    let expected = INDEX_HEADER_SIZE + count * ENTRY_STRIDE;
    if index_size != expected {
        return Err(format!(
            "{path}: DATNX index length {index_size:#x} disagrees with {count} entries ({expected:#x})"
        ));
    }
    let n = (index_size - INDEX_HEADER_SIZE) as usize;
    let table = src.read(index_offset + INDEX_HEADER_SIZE, n).map_err(io)?;
    if table.len() != n {
        return Err(format!("{path}: truncated DATNX index"));
    }
    let index_end = index_offset + index_size;
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let r = &table[i as usize * RECORD_SIZE..][..RECORD_SIZE];
        let w = |o: usize| u32::from_le_bytes(r[o..o + 4].try_into().unwrap());
        let off = u64::from_le_bytes(r[..8].try_into().unwrap());
        let (marker, stored, decoded, flags) = (w(8), w(12) as u64, w(16) as u64, w(20));
        if marker != MARKER {
            return Err(format!(
                "{path}: DATNX entry {i} has marker {marker:#x}, expected {MARKER:#x}"
            ));
        }
        if flags != FLAG_RAW && flags != FLAG_LZHAM {
            return Err(format!(
                "{path}: DATNX entry {i} has unsupported compression flags {flags:#010x}"
            ));
        }
        if flags == FLAG_RAW && stored != decoded {
            return Err(format!(
                "{path}: DATNX raw entry {i} has stored {stored:#x} != decoded {decoded:#x}"
            ));
        }
        if decoded > MAX_MEMBER {
            return Err(format!(
                "{path}: DATNX entry {i} decoded length {decoded:#x} exceeds limit {MAX_MEMBER:#x}"
            ));
        }
        if stored > MAX_MEMBER * 2 {
            return Err(format!(
                "{path}: DATNX entry {i} stored length {stored:#x} exceeds limit {:#x}",
                MAX_MEMBER * 2
            ));
        }
        let what = format!("{path} DATNX entry {i}");
        if stored != 0 {
            if off < HEADER_SIZE {
                return Err(format!(
                    "{path}: DATNX entry {i} at {off:#x} overlaps archive header"
                ));
            }
            range(off, stored, size, &what)?;
            if off < index_end && off + stored > index_offset {
                return Err(format!(
                    "{path}: DATNX entry {i} ({off:#x}+{stored:#x}) overlaps DATNX index"
                ));
            }
        } else {
            range(off, 0, size, &what)?;
        }
        out.push((i, off, stored, decoded, flags));
    }
    Ok(Some(out))
}

/// `datnx.read(f, entry)`: a member's bytes (raw, or LZHAM via `ibuilder-lzham`); `Err(Red)` carries `str(e)` of the `ValueError` / `OSError` (the caller names the member).
pub fn read(src: &dyn Source, e: &Entry, label: &str) -> Res<Vec<u8>> {
    let (idx, off, stored, decoded, flags) = *e;
    let raw = if stored != 0 {
        src.read(off, stored as usize)
            .map_err(|x| Failure::Red(x.to_string()))?
    } else {
        Vec::new()
    };
    if raw.len() as u64 != stored {
        return Err(Failure::Red(format!(
            "entry {idx}: truncated data ({:#x} of {stored:#x} bytes)",
            raw.len()
        )));
    }
    if flags == FLAG_RAW {
        if stored != decoded {
            return Err(Failure::Red(format!(
                "entry {idx}: raw stored length {stored:#x} disagrees with decoded {decoded:#x}"
            )));
        }
        return Ok(raw);
    }
    if flags == FLAG_LZHAM {
        let _ = label;
        let data =
            ibuilder_lzham::decompress(&raw, decoded as usize, 15, ibuilder_lzham::DEFAULT_FLAGS)
                .map_err(|e| Failure::Red(format!("entry {idx}: {e}")))?;
        if data.len() as u64 != decoded {
            return Err(Failure::Red(format!(
                "entry {idx}: LZHAM decoded {:#x} bytes, expected {decoded:#x}",
                data.len()
            )));
        }
        return Ok(data);
    }
    Err(Failure::Red(format!(
        "entry {idx}: unsupported compression flags {flags:#010x}"
    )))
}

/// One job of `datnx_jobs`: a range of one archive's members, or the error of an index this reader recognises and cannot read (`(DATNX, None, str(e))`)
#[derive(Clone)]
pub struct DatnxJob {
    pub file: FileRef,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
}

impl DatnxJob {
    pub fn identity(&self) -> Vec<String> {
        let mut v = vec![format!(
            "datnx:{}:{}:{}:{:?}",
            self.file.root,
            self.file.rel,
            self.file.loc.len(),
            self.error
        )];
        v.extend(self.entries.iter().map(|e| format!("{e:?}")));
        v
    }
}

/// The DATNX plan: (the jobs, the files they read as (root, rel)).
pub type DatnxPlan = (Vec<DatnxJob>, HashSet<(usize, String)>);

/// `datnx_jobs(files)`: every `.datnx` whose index is this layout: the ones whose index cannot be read first (one job each, in files order), then the members of the others in ranges of
/// about equal decoded length (an empty member counts 1). `path_of(f)` is the path the Python names the file by
pub fn plan(
    files: &[FileRef],
    path_of: &dyn Fn(&FileRef) -> String,
) -> Result<DatnxPlan, SplitError> {
    let mut jobs = Vec::new();
    let mut taken = HashSet::new();
    let mut found: Vec<(&FileRef, Vec<Entry>)> = Vec::new();
    for f in files {
        if !f.rel.to_lowercase().ends_with(".datnx") {
            continue;
        }
        let r = match f.loc.open() {
            Ok(src) => entries(&path_of(f), &src),
            Err(e) => Err(e.to_string()),
        };
        match r {
            Ok(None) => {}
            Ok(Some(es)) => {
                taken.insert((f.root, f.rel.clone()));
                found.push((f, es));
            }
            Err(e) => {
                taken.insert((f.root, f.rel.clone()));
                jobs.push(DatnxJob {
                    file: f.clone(),
                    entries: vec![],
                    error: Some(e),
                });
            }
        }
    }
    let total: u64 = found
        .iter()
        .flat_map(|x| x.1.iter())
        .map(|e| e.3.max(1))
        .sum();
    let step = (total / PARTS).max(1);
    for (f, es) in found {
        let (mut cur, mut size) = (Vec::new(), 0u64);
        for e in es {
            size += e.3.max(1);
            cur.push(e);
            if size >= step {
                jobs.push(DatnxJob {
                    file: f.clone(),
                    entries: std::mem::take(&mut cur),
                    error: None,
                });
                size = 0;
            }
        }
        if !cur.is_empty() {
            jobs.push(DatnxJob {
                file: f.clone(),
                entries: cur,
                error: None,
            });
        }
    }
    Ok((jobs, taken))
}

/// `datnx_shaders(path, rel, entries, out)`: each member probed with `ttdat_programs(data, f'/{rel}#{index}', strict=False)`
fn run(cx: &Ctx<'_>, job: &DatnxJob) -> Res<FileResult> {
    if let Some(e) = &job.error {
        red!("{e}");
    }
    let src = job
        .file
        .loc
        .open()
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let mut found = Vec::new();
    for e in &job.entries {
        let label = format!("/{}#{}", job.file.rel, e.0);
        let d = match read(&src, e, &label) {
            Ok(d) => d,
            Err(Failure::Red(m)) => red!("{label}: {m}"),
            Err(x) => return Err(x),
        };
        found.extend(crate::ttdat::programs_strict(&d, &label, false)?);
    }
    finish(cx, &job.file.rel, found, std::iter::empty(), Trees::new())
}

/// `scan_file((path, rel, (DATNX, entries)))`: an NXSD magic at the file's start is read as NXSD first, as `scan_file_in` does (its BSA / PPKG / RDAR head checks cannot match a DATNX
/// header, whose first u64 is an index offset inside the file); a member that cannot be read leaves the job's shaders out
pub fn scan(cx: &Ctx<'_>, job: &DatnxJob) -> Result<FileResult, String> {
    if job
        .file
        .loc
        .open()
        .and_then(|s| s.read(0, 4))
        .is_ok_and(|h| h == crate::nxsd::MAGIC)
    {
        return crate::scan::scan_file(cx, &job.file);
    }
    crate::falcom::left_out(cx, &job.file.rel, run(cx, job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    fn archive(records: &[(u64, u32, u32, u32, u32)], body: &[u8]) -> Vec<u8> {
        let mut d = vec![0u8; 16];
        d.extend_from_slice(body);
        let at = d.len() as u64;
        let size = 8 + records.len() as u64 * 28;
        d[..8].copy_from_slice(&at.to_le_bytes());
        d[8..16].copy_from_slice(&size.to_le_bytes());
        d.extend_from_slice(&(-1i32).to_le_bytes());
        d.extend_from_slice(&(records.len() as u32).to_le_bytes());
        for &(o, m, s, n, f) in records {
            d.extend_from_slice(&o.to_le_bytes());
            for w in [m, s, n, f] {
                d.extend_from_slice(&w.to_le_bytes());
            }
        }
        d.extend(std::iter::repeat_n(0u8, records.len() * 4));
        d
    }

    // texts as datnx.py (2b67b381) raises them, checked against the Python on the same bytes
    #[test]
    fn index_texts() {
        let ok = archive(&[(16, MARKER, 4, 4, 0), (20, MARKER, 0, 0, 0)], b"abcd");
        assert_eq!(
            entries("p", &MemSource(&ok)).unwrap(),
            Some(vec![(0, 16, 4, 4, 0), (1, 20, 0, 0, 0)])
        );
        let bad = archive(&[(16, 0x1234, 4, 4, 0)], b"abcd");
        assert_eq!(
            entries("p", &MemSource(&bad)).unwrap_err(),
            "p: DATNX entry 0 has marker 0x1234, expected 0x12345678"
        );
        let flags = archive(&[(16, MARKER, 4, 4, 7)], b"abcd");
        assert_eq!(
            entries("p", &MemSource(&flags)).unwrap_err(),
            "p: DATNX entry 0 has unsupported compression flags 0x00000007"
        );
        let over = archive(&[(16, MARKER, 8, 8, 0)], b"abcd");
        assert_eq!(
            entries("p", &MemSource(&over)).unwrap_err(),
            "p: DATNX entry 0 (0x10+0x8) overlaps DATNX index"
        );
        assert_eq!(entries("p", &MemSource(&[0; 23])).unwrap(), None);
    }

    /// Build a minimal valid zlib-wrapped LZHAM stream holding one raw block (`cRawBlock`) + `cEOFBlock` + Adler-32.
    fn lzham_raw_stream(payload: &[u8]) -> Vec<u8> {
        struct Bits {
            out: Vec<u8>,
            cur: u8,
            used: u8,
        }
        impl Bits {
            fn push(&mut self, val: u32, n: u8) {
                for i in (0..n).rev() {
                    self.cur = (self.cur << 1) | (((val >> i) & 1) as u8);
                    self.used += 1;
                    if self.used == 8 {
                        self.out.push(self.cur);
                        self.cur = 0;
                        self.used = 0;
                    }
                }
            }
            fn align(&mut self) {
                if self.used != 0 {
                    self.push(0, 8 - self.used);
                }
            }
        }
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &b in payload {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        let adler = (s2 << 16) | s1;
        let n = (payload.len() - 1) as u32;
        let check = ((n & 0xff) ^ ((n >> 8) & 0xff) ^ ((n >> 16) & 0xff)) & 0xff;
        let mut b = Bits {
            out: Vec::new(),
            cur: 0,
            used: 0,
        };
        // Zlib header for LZHAM (method 14 = 0x0e, dict 15 -> 0x7e0f % 31 == 0)
        b.push(0x7e, 8);
        b.push(0x0f, 8);
        // cRawBlock = 2 (2 bits), 24-bit length-1, 8-bit XOR check, byte-aligned payload
        b.push(2, 2);
        b.push(n, 24);
        b.push(check, 8);
        b.align();
        b.out.extend_from_slice(payload);
        // cEOFBlock = 3 (2 bits), byte-aligned 32-bit Adler-32
        b.push(3, 2);
        b.align();
        b.push(adler >> 16, 16);
        b.push(adler & 0xffff, 16);
        b.out
    }

    #[test]
    fn lzham_member_is_decoded_and_bad_stream_rejected() {
        let want = b"DATNX_LZHAM_OK_1234";
        let z = lzham_raw_stream(want);
        let ok = archive(
            &[(16, MARKER, z.len() as u32, want.len() as u32, FLAG_LZHAM)],
            &z,
        );
        let src = MemSource(&ok);
        let es = entries("p", &src).unwrap().unwrap();
        assert_eq!(read(&src, &es[0], "/p#0").unwrap(), want);

        let bad_z = [0x7e, 0x0f, 0xff, 0xff];
        let bad = archive(&[(16, MARKER, bad_z.len() as u32, 16, FLAG_LZHAM)], &bad_z);
        let err = read(&MemSource(&bad), &(0, 16, 4, 16, FLAG_LZHAM), "/p#0").unwrap_err();
        assert!(
            matches!(err, Failure::Red(ref m) if m.contains("LZHAM")),
            "{err:?}"
        );
    }
}
