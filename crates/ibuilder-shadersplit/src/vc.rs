//! Visual Concepts' NVN shader entries in the executable and in numbered RomFS stores: `visual_concepts.py` and `vc_jobs` / the `VC_ZIP` jobs of `shader_split.py` (nxnative 2b67b381).
//!
//! A store directory holds an index file `0A` (starting with [`INDEX`]) and stores named by two characters of `[0-9A-Z]` (`0A` itself among them). Several ZIP streams share a store, with
//! gaps and data outside their central directories, so the local entries are found by name: a local header whose name is `<stage>.<16 hex digits>.shader` ([`find_headers`], the regex
//! `HEADER`). Each entry is raw deflate (method 8) or Oodle (method 27: the game's legacy LZNA through its own decoder in the Mac host; there is none here, so such an entry ends the split,
//! [`Failure::Unsupported`]), and decodes to a 24-byte wrapper {u32 0xc69e1ce8, u32 stage, u32 control length, u32 code length, 8 bytes} and the two sections.
//! The same local records appear in the decompressed executable's data ([`embedded`]). The Python raises `ValueError` here, not `red()`: its text is `ValueError: <where>: ...`.

use crate::ctl::{St, check};
use crate::error::{Failure, Res};
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::{MemSource, Source};
use crate::unity::Trees;
use crate::unsupported;
use std::collections::HashSet;

pub const INDEX: &[u8; 4] = b"\xbf\xb3\x00\xaa";
pub const STAGES: [St; 6] = [St::Vs, St::Hs, St::Ds, St::Gs, St::Ps, St::Cs];
const STAGE_NAMES: [&str; 6] = ["vs", "hs", "ds", "gs", "ps", "cs"];
pub const BLOCK: u64 = 8 << 20;
/// a local header and its shader name, minus one byte
pub const LOOKAHEAD: u64 = 55;
/// the length of a `HEADER` match: 'PK\x03\x04', 26 header bytes, the 26-byte name
const MATCH: usize = 56;
const STEP: u64 = 128 << 20;
const WRAPPER: u32 = 0xc69e1ce8;
const LIMIT: u64 = 16 << 20;

/// `STORE.fullmatch(name)`: two characters of `[0-9A-Z]`
pub fn is_store(name: &str) -> bool {
    name.len() == 2
        && name
            .bytes()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

/// `HEADER.match(d, i)`: `PK\x03\x04.{26}((?:VS|HS|DS|GS|PS|CS)\.[0-9a-fA-F]{16}\.shader)` (DOTALL) at i
fn header_at(d: &[u8], i: usize) -> bool {
    let Some(m) = d.get(i..i + MATCH) else {
        return false;
    };
    if &m[..4] != b"PK\x03\x04" {
        return false;
    }
    let n = &m[30..];
    matches!(&n[..2], b"VS" | b"HS" | b"DS" | b"GS" | b"PS" | b"CS")
        && n[2] == b'.'
        && n[3..19].iter().all(|c| c.is_ascii_hexdigit())
        && &n[19..] == b".shader"
}

/// `HEADER.finditer(d)`: the start of every match, leftmost first, never overlapping (the pattern has one length, so the next search starts at the previous match's end)
pub fn find_headers(d: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(k) = memchr::memmem::find(&d[i..], b"PK\x03\x04") {
        let at = i + k;
        if header_at(d, at) {
            out.push(at);
            i = at + MATCH;
        } else {
            i = at + 1;
        }
    }
    out
}

/// `HEADER.search(image)`: whether main holds such records ([`embedded`] is then read)
pub fn has_header(d: &[u8]) -> bool {
    let mut i = 0;
    while let Some(k) = memchr::memmem::find(&d[i..], b"PK\x03\x04") {
        if header_at(d, i + k) {
            return true;
        }
        i += k + 1;
    }
    false
}

fn value(msg: String) -> Failure {
    Failure::Red(format!("ValueError: {msg}"))
}

/// `raw = zlib.decompressobj(-15).decompress(payload, size + 1)`, `not eof or unused_data` → `ValueError`; a damaged stream is `zlib.error` (`error: Error -3 while decompressing data: ...`)
fn inflate(payload: &[u8], size: usize, wh: &str) -> Res<Vec<u8>> {
    if let Ok(z) = crate::inflate::run(payload, crate::inflate::Wrap::Raw, Some(size + 1))
        && z.eof
        && z.used == payload.len()
    {
        return Ok(z.out);
    }
    match crate::zlibx::decompress_raw(payload, Some(size + 1)) {
        Err(e) => Err(Failure::Red(format!("error: {e}"))),
        Ok(z) if !z.eof || z.used != payload.len() => {
            Err(value(format!("{wh}: invalid raw DEFLATE stream")))
        }
        Ok(z) => Ok(z.out),
    }
}

/// `visual_concepts.shaders(stream, start, end, label, oodle)`: the local shader entries whose header starts in `[start, end)` of the stream, read 8 MiB at a time
pub fn shaders(
    src: &dyn Source,
    start: u64,
    end: u64,
    label: &str,
    oodle: Option<&dyn crate::oodle::OodleDecoder>,
) -> Res<Vec<Shader>> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let mut out = Vec::new();
    let mut offset = start;
    while offset < end {
        let owned = BLOCK.min(end - offset);
        let data = src.read(offset, (owned + LOOKAHEAD) as usize).map_err(io)?;
        for at in find_headers(&data) {
            if at as u64 >= owned {
                break;
            }
            let name = std::str::from_utf8(&data[at + 30..at + MATCH]).unwrap();
            let h = |o: usize| u16::from_le_bytes([data[at + o], data[at + o + 1]]);
            let w = |o: usize| u32::from_le_bytes(data[at + o..at + o + 4].try_into().unwrap());
            let (version, flags, method) = (h(4), h(6), h(8));
            let (crc, stored, size) = (w(14), w(18) as u64, w(22) as u64);
            let (name_len, extra_len) = (h(26) as usize, h(28) as u64);
            if version != 20 || name_len != name.len() {
                continue;
            }
            let wh = format!("{label}#VC@{:#x}/{name}", offset + at as u64);
            if flags != 0 || !(0 < stored && stored <= LIMIT) || !(0 < size && size <= LIMIT) {
                return Err(value(format!(
                    "{wh}: invalid local shader entry flags or lengths"
                )));
            }
            let payload = src
                .read(offset + (at + MATCH) as u64 + extra_len, stored as usize)
                .map_err(io)?;
            if payload.len() as u64 != stored {
                return Err(value(format!("{wh}: truncated shader entry")));
            }
            let raw = match method {
                8 => inflate(&payload, size as usize, &wh)?,
                27 => match oodle {
                    Some(dec) => dec
                        .decode(&payload, size as usize, true)
                        .map_err(|e| value(format!("{wh}: Oodle LZNA: {e}")))?,
                    None => unsupported!(
                        "Oodle (legacy LZNA) Visual Concepts shader entry ({wh}: the game's own decoder in the Mac host)"
                    ),
                },
                m => {
                    return Err(value(format!(
                        "{wh}: unknown shader compression method {m}"
                    )));
                }
            };
            if raw.len() as u64 != size || crc32fast::hash(&raw) != crc {
                return Err(value(format!(
                    "{wh}: decoded shader length or CRC does not match its ZIP entry"
                )));
            }
            if raw.len() < 24 {
                return Err(value(format!("{wh}: truncated shader wrapper")));
            }
            let r = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap()) as u64;
            let (magic, stage, ctl_len, code_len) = (r(0), r(4), r(8), r(12));
            if magic != WRAPPER as u64
                || stage >= STAGES.len() as u64
                || 24 + ctl_len + code_len != raw.len() as u64
            {
                return Err(value(format!("{wh}: invalid shader wrapper")));
            }
            let (st, sname) = (STAGES[stage as usize], STAGE_NAMES[stage as usize]);
            if sname != name[..2].to_lowercase() {
                return Err(value(format!("{wh}: the wrapper stage is {sname}")));
            }
            let c = 24 + ctl_len as usize;
            let (ctl, code) = (&raw[24..c], &raw[c..]);
            if let Some(why) = check(st, ctl, code)? {
                return Err(value(format!("{wh}: {why}")));
            }
            out.push(Shader::new(wh, st, ctl, code));
        }
        offset += BLOCK;
    }
    Ok(out)
}

/// `visual_concepts.embedded(image, label, oodle)`: the same records in main's image (call it when [`has_header`])
pub fn embedded(
    image: &[u8],
    label: &str,
    oodle: Option<&dyn crate::oodle::OodleDecoder>,
) -> Res<Vec<Shader>> {
    shaders(&MemSource(image), 0, image.len() as u64, label, oodle)
}

/// One `(path, rel, (VC_ZIP, start, end))` job: the entries whose header starts in `[start, end)` of a store
#[derive(Clone)]
pub struct VcJob {
    pub file: FileRef,
    pub start: u64,
    pub end: u64,
}

impl VcJob {
    pub fn identity(&self) -> Vec<String> {
        vec![format!(
            "vc:{}:{}:{}:{}:{}",
            self.file.root,
            self.file.rel,
            self.file.loc.len(),
            self.start,
            self.end
        )]
    }
}

/// The VC plan: (the jobs, the store files as (root, rel), which no other planner and no plain scan takes).
pub type VcPlan = (Vec<VcJob>, HashSet<(usize, String)>);

fn split_dir(rel: &str) -> (&str, &str) {
    match rel.rfind('/') {
        Some(i) => (&rel[..i], &rel[i + 1..]),
        None => ("", rel),
    }
}

/// `vc_jobs(files, heads)`: the directories holding a `0A` that starts with [`INDEX`]; every file there with a store name, in files order, in 128 MiB ranges (a file the Python cannot open
/// fails its head read; here it is not an index)
pub fn plan(files: &[FileRef]) -> VcPlan {
    let mut roots: HashSet<(usize, &str)> = HashSet::new();
    for f in files {
        let (dir, base) = split_dir(&f.rel);
        if base == "0A"
            && f.loc
                .open()
                .and_then(|s| s.read(0, 4))
                .is_ok_and(|h| h == INDEX)
        {
            roots.insert((f.root, dir));
        }
    }
    let mut jobs = Vec::new();
    let mut taken = HashSet::new();
    for f in files {
        let (dir, base) = split_dir(&f.rel);
        if !roots.contains(&(f.root, dir)) || !is_store(base) {
            continue;
        }
        taken.insert((f.root, f.rel.clone()));
        let size = f.loc.len();
        let mut start = 0;
        while start < size {
            jobs.push(VcJob {
                file: f.clone(),
                start,
                end: (start + STEP).min(size),
            });
            start += STEP;
        }
    }
    (jobs, taken)
}

fn run(cx: &Ctx<'_>, job: &VcJob) -> Res<FileResult> {
    let src = job
        .file
        .loc
        .open()
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let found = shaders(
        &src,
        job.start,
        job.end,
        &format!("/{}", job.file.rel),
        cx.oodle,
    )?;
    let mut r = finish(cx, &job.file.rel, found, std::iter::empty(), Trees::new())?;
    r.pairs.clear(); // `return rel, uniq_keys(found), set(), trees`: no variation pairs
    Ok(r)
}

/// `scan_file((path, rel, (VC_ZIP, start, end)))`. The head checks `scan_file_in` makes before the job's tag (NXSD, BSA, PPKG, IPK, APF, IDRK, ...) are not repeated: a store starts with
/// a ZIP local header or entry data, none of those magics
pub fn scan(cx: &Ctx<'_>, job: &VcJob) -> Result<FileResult, String> {
    crate::falcom::left_out(cx, &job.file.rel, run(cx, job))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        name: &str,
        method: u16,
        version: u16,
        payload: &[u8],
        crc: u32,
        size: u32,
    ) -> Vec<u8> {
        let mut d = b"PK\x03\x04".to_vec();
        for v in [version, 0, method, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, payload.len() as u32, size] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&(name.len() as u16).to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(name.as_bytes());
        d.extend_from_slice(payload);
        d
    }

    #[test]
    fn headers_and_texts() {
        let name = "PS.0123456789abcdef.shader";
        let mut d = vec![0u8; 3];
        d.extend(entry(name, 0, 20, b"x", 0, 1));
        assert_eq!(find_headers(&d), vec![3]);
        assert!(has_header(&d));
        // method 0: unknown, as visual_concepts.py raises it
        let e = embedded(&d, "main", None).unwrap_err();
        assert_eq!(
            e,
            Failure::Red(format!(
                "ValueError: main#VC@0x3/{name}: unknown shader compression method 0"
            ))
        );
        // version 10: not taken
        let d2 = entry(name, 8, 10, b"x", 0, 1);
        assert!(embedded(&d2, "main", None).unwrap().is_empty());
        // wrapper: deflate stored block of 24 zero bytes
        let raw = [0u8; 24];
        let mut z = vec![1u8, 24, 0, !24u8, 0xff];
        z.extend_from_slice(&raw);
        let d3 = entry(name, 8, 20, &z, crc32fast::hash(&raw), 24);
        assert_eq!(
            embedded(&d3, "m", None).unwrap_err(),
            Failure::Red(format!(
                "ValueError: m#VC@0x0/{name}: invalid shader wrapper"
            ))
        );
        assert!(is_store("0A") && is_store("Z9") && !is_store("0a") && !is_store("0AB"));
    }
}
