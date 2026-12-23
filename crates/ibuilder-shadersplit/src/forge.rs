//! Ubisoft's Anvil / Scimitar `.forge` archives: `forge.py` and `forge_jobs` / `forge_shaders` / `anvil_shaders` of `shader_split.py` (nxnative 48781edc, c22289c0, 5e907fb8).
//!
//! * Version 28 (Anvil, Immortals Fenyx Rising): chained index headers of 20-byte rows `{u64 offset, u64 file ID, u32 size}`; each entry is a run of compressed containers (magic
//!   `33 AA FB 57 99 FA 04 10`, u32 chunk sizes) whose shaders are `GPUCODEONLY\0` records (also the whole of the loose `ShaderDataNVN.bin`, `scan_blob`).
//! * Versions 25 and 31 (Scimitar, Assassin's Creed: The Ezio Collection): chained tables of 16-byte rows and 0xbc-byte name records; blocks of u16 chunk sizes (types 4 Mermaid, 6
//!   Leviathan) holding NVN control sections each followed by its code area.
//! * Version 27 (Assassin's Creed III Remastered): the same tables with 20-byte rows and 0xc0-byte names, blocks of type 0 (LZO1X, decoded here: [`lzo1x_decompress_safe`]) holding BNSH files.
//!
//! Oodle chunks (every compressed chunk of versions 25, 28 and 31) need the game's own decoder, which the engine runs in the Mac host (`DM_OODLE_HOST`); there is none here, so such an
//! entry ends its job with the Python's no-host line, as the engine's Python does on a machine without the host. Stored chunks are read.

use crate::bytes::{field_ok, find, span, u32le};
use crate::ctl::{CS_MAGIC, CTL_MAGIC, GFX_MAGIC, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan::FileRef;
use crate::scan_types::{Ctx, Shader};
use crate::source::Source;
use std::collections::{HashMap, HashSet};

pub const MAGIC: &[u8] = b"scimitar\0";
const BLOCK: [u8; 8] = [0x33, 0xaa, 0xfb, 0x57, 0x99, 0xfa, 0x04, 0x10];
pub const ANVIL_CODE: &[u8] = b"GPUCODEONLY\0";
const SCIMITAR_LZO_VERSION: u32 = 27;
const NAME_REC: u64 = 0xbc;
const NAME_AT: usize = 0x2c;
/// the v25 / v31 entry's FILEDATA header, which the index's size leaves out
const ENTRY_HEAD: u64 = 0x1b8;
const PARTS: f64 = 64.0;

fn scimitar(v: u32) -> bool {
    matches!(v, 25 | 27 | 31)
}
fn anvil(v: u32) -> bool {
    v == 28
}
const KNOWN: &str = "[25, 27, 28, 31]";

/// An entry: `(offset, size, name)` of a Scimitar forge (the full size: v25 / v31 add the FILEDATA header) or `(offset, size, file ID)` of an Anvil one
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    pub off: u64,
    pub size: u64,
    pub fid: u64,
    pub name: String,
}

/// One job (`(ANVIL_FORGE, version, entries)`), or a forge whose tables do not read (`(ANVIL_FORGE, None, why)`)
#[derive(Clone)]
pub struct ForgeJob {
    pub file: FileRef,
    pub version: u32,
    pub entries: Vec<Entry>,
    pub error: Option<String>,
}

impl ForgeJob {
    pub fn identity(&self) -> Vec<String> {
        std::iter::once(format!(
            "forge:{}:{}:{}:{}:{:?}",
            self.file.root,
            self.file.rel,
            self.file.loc.len(),
            self.version,
            self.error
        ))
        .chain(self.entries.iter().map(|e| format!("{e:?}")))
        .collect()
    }
}

fn io(e: std::io::Error) -> String {
    format!("OSError: {e}")
}

/// `forge.version(head, what)`
fn version(h: &[u8], what: &str) -> Result<u32, String> {
    if h.len() < MAGIC.len() || &h[..MAGIC.len()] != MAGIC {
        let hex: String = h.iter().take(9).map(|b| format!("{b:02x}")).collect();
        return Err(format!("{what}: not a Scimitar/Anvil forge (magic {hex})"));
    }
    if h.len() < 13 {
        return Err(format!("{what}: the header runs past the end"));
    }
    Ok(u32::from_le_bytes(h[9..13].try_into().unwrap()))
}

/// A little-endian read of a source at a range the tables were checked to hold
struct Rd<'a> {
    src: &'a dyn Source,
}
impl Rd<'_> {
    fn b(&self, off: u64, n: usize) -> Result<Vec<u8>, String> {
        let v = self.src.read(off, n).map_err(io)?;
        if v.len() < n {
            return Err(format!(
                "struct.error: unpack_from requires a buffer of at least {} bytes",
                off + n as u64
            ));
        }
        Ok(v)
    }
    fn u32(&self, off: u64) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.b(off, 4)?.try_into().unwrap()))
    }
    fn u64(&self, off: u64) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.b(off, 8)?.try_into().unwrap()))
    }
    fn i64(&self, off: u64) -> Result<i64, String> {
        Ok(self.u64(off)? as i64)
    }
}

/// `forge.entries(d, what)`: the entries in index order; `Err` is its ValueError
pub fn entries(src: &dyn Source, what: &str) -> Result<Vec<Entry>, String> {
    let r = Rd { src };
    let len = src.len() as i128;
    let ver = version(&src.read(0, 13).map_err(io)?, what)?;
    if len < 0x15 {
        return Err(format!("{what}: the header runs past the end"));
    }
    if scimitar(ver) {
        let (tab_off, row, name_stride, entry_head): (i128, u64, u64, u64) =
            if ver == SCIMITAR_LZO_VERSION {
                (0x24, 20, 0xc0, 0)
            } else {
                (0x20, 16, NAME_REC, ENTRY_HEAD)
            };
        let hdr = r.i64(13)? as i128;
        if !(0x15 <= hdr && hdr <= len - tab_off - 8) {
            return Err(format!(
                "{what}: the file data header at {} is outside the file",
                hex(hdr)
            ));
        }
        let count = r.u32(hdr as u64)? as usize;
        let mut tab = r.i64((hdr + tab_off) as u64)? as i128;
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        while tab != -1 {
            if seen.contains(&tab) || !(0 <= tab && tab <= len - 0x30) {
                return Err(format!(
                    "{what}: a table at {} is outside the file or read twice",
                    hex(tab)
                ));
            }
            seen.insert(tab);
            let h = r.b(tab as u64, 0x30)?;
            let n = u32::from_le_bytes(h[0..4].try_into().unwrap()) as i128;
            let idx = i64::from_le_bytes(h[8..16].try_into().unwrap()) as i128;
            let nxt = i64::from_le_bytes(h[16..24].try_into().unwrap()) as i128;
            let names = i64::from_le_bytes(h[32..40].try_into().unwrap()) as i128;
            if !(0 <= idx
                && idx + row as i128 * n <= len
                && 0 <= names
                && names + name_stride as i128 * n <= len)
            {
                return Err(format!(
                    "{what}: the {n} entries of the table at {} run past the end",
                    hex(tab)
                ));
            }
            let rows = r.b(idx as u64, (row as i128 * n) as usize)?;
            let recs = r.b(names as u64, (name_stride as i128 * n) as usize)?;
            for i in 0..n as usize {
                let rw = &rows[i * row as usize..];
                let (off, size) = if row == 20 {
                    (
                        u64::from_le_bytes(rw[0..8].try_into().unwrap()) as i128,
                        u32::from_le_bytes(rw[16..20].try_into().unwrap()) as i128,
                    )
                } else {
                    (
                        i64::from_le_bytes(rw[0..8].try_into().unwrap()) as i128,
                        u32::from_le_bytes(rw[12..16].try_into().unwrap()) as i128,
                    )
                };
                let size = size + entry_head as i128;
                if !(0 <= off && off <= len - size) {
                    return Err(format!(
                        "{what}: entry {} ({}, {} bytes) is outside the file",
                        out.len(),
                        hex(off),
                        hex(size)
                    ));
                }
                let rec = &recs[i * name_stride as usize..(i + 1) * name_stride as usize];
                let tail = &rec[NAME_AT..];
                let nm = &tail[..tail.iter().position(|&b| b == 0).unwrap_or(tail.len())];
                out.push(Entry {
                    off: off as u64,
                    size: size as u64,
                    fid: 0,
                    name: nm.iter().map(|&b| b as char).collect(), // latin-1
                });
            }
            tab = nxt;
        }
        if out.len() != count {
            return Err(format!(
                "{what}: {} entries in the tables, the header counts {count}",
                out.len()
            ));
        }
        return Ok(out);
    }
    if anvil(ver) {
        let hdr = r.u64(13)? as i128;
        if !(0x15 <= hdr && hdr <= len - 0x2c) {
            return Err(format!(
                "{what}: the data header at {} is outside the file",
                hex(hdr)
            ));
        }
        let count = r.u32(hdr as u64)? as usize;
        let mut ih = r.u64((hdr + 0x24) as u64)? as i128;
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        while ih != u64::MAX as i128 {
            if seen.contains(&ih) || !(0 <= ih && ih <= len - 0x18) {
                return Err(format!(
                    "{what}: index header {} is outside the file or chained twice",
                    hex(ih)
                ));
            }
            seen.insert(ih);
            let h = r.b(ih as u64, 0x18)?;
            let cnt = u32::from_le_bytes(h[0..4].try_into().unwrap()) as i128;
            let tab = u64::from_le_bytes(h[8..16].try_into().unwrap()) as i128;
            let nxt = u64::from_le_bytes(h[16..24].try_into().unwrap()) as i128;
            if !(0 <= tab && tab + 20 * cnt <= len) {
                return Err(format!(
                    "{what}: index table at {} runs past the end",
                    hex(tab)
                ));
            }
            let rows = r.b(tab as u64, (20 * cnt) as usize)?;
            for i in 0..cnt as usize {
                let rw = &rows[20 * i..20 * i + 20];
                let off = u64::from_le_bytes(rw[0..8].try_into().unwrap()) as i128;
                let fid = u64::from_le_bytes(rw[8..16].try_into().unwrap());
                let size = u32::from_le_bytes(rw[16..20].try_into().unwrap()) as i128;
                if !(0 <= off && size <= len - off) {
                    return Err(format!(
                        "{what}: entry {} ({}, {} bytes) is outside the file",
                        out.len(),
                        hex(off),
                        hex(size)
                    ));
                }
                out.push(Entry {
                    off: off as u64,
                    size: size as u64,
                    fid,
                    name: String::new(),
                });
            }
            ih = nxt;
        }
        if out.len() != count {
            return Err(format!(
                "{what}: the index tables list {} files, the data header {count}",
                out.len()
            ));
        }
        return Ok(out);
    }
    Err(format!(
        "{what}: forge version {ver} is not known (known: {KNOWN})"
    ))
}

/// Python's `{v:#x}` of a possibly negative integer
fn hex(v: i128) -> String {
    if v < 0 {
        format!("-{:#x}", -v)
    } else {
        format!("{v:#x}")
    }
}

/// `forge_jobs(files)`: every `.forge` file that opens with the magic, its entries (in offset order for v28) in about 64 jobs of equal stored size; a forge whose tables do not read is
/// one job of its error, before the others. → (jobs, the forges taken)
pub fn plan(files: &[FileRef]) -> (Vec<ForgeJob>, crate::jobs::Taken) {
    let (mut jobs, mut taken) = (Vec::new(), crate::jobs::Taken::new());
    let mut ents: Vec<(&FileRef, u32, Vec<Entry>)> = Vec::new();
    for f in files {
        if !f.rel.ends_with(".forge") {
            continue;
        }
        let Ok(src) = f.loc.open() else { continue };
        let Ok(h) = src.read(0, 13) else { continue };
        if h.len() < MAGIC.len() || &h[..MAGIC.len()] != MAGIC {
            continue;
        }
        taken.insert((f.root, f.rel.clone()));
        let what = format!("/{}", f.rel);
        let got = version(&h, &what).and_then(|v| entries(&src, &what).map(|e| (v, e)));
        match got {
            Ok((ver, mut es)) => {
                if anvil(ver) {
                    es.sort();
                }
                ents.push((f, ver, es));
            }
            Err(e) => jobs.push(ForgeJob {
                file: f.clone(),
                version: 0,
                entries: vec![],
                error: Some(e),
            }),
        }
    }
    if ents.is_empty() {
        return (jobs, taken);
    }
    let step = ents
        .iter()
        .flat_map(|x| x.2.iter())
        .map(|e| e.size as f64)
        .sum::<f64>()
        / PARTS;
    for (f, ver, es) in ents {
        let (mut cur, mut size) = (Vec::new(), 0f64);
        for e in es {
            size += e.size as f64;
            cur.push(e);
            if size >= step {
                jobs.push(ForgeJob {
                    file: f.clone(),
                    version: ver,
                    entries: std::mem::take(&mut cur),
                    error: None,
                });
                size = 0.0;
            }
        }
        if !cur.is_empty() {
            jobs.push(ForgeJob {
                file: f.clone(),
                version: ver,
                entries: cur,
                error: None,
            });
        }
    }
    (jobs, taken)
}

type BlockGroup = (u8, Vec<(usize, usize, usize)>);

/// `forge.blocks(d, off, size, what, version)` over the entry's bytes: [(type, [(raw size, stored size, offset of the stored bytes)])]
fn blocks(e: &[u8], what: &str, ver: u32) -> Result<Vec<BlockGroup>, String> {
    let lzo = ver == SCIMITAR_LZO_VERSION;
    let (mut p, end, mut out) = (0usize, e.len(), Vec::new());
    while let Some(q0) = find(e, &BLOCK, p) {
        p = q0;
        if p + 17 > end {
            return Err(format!(
                "{what}: a block header at {p:#x} runs past the entry"
            ));
        }
        // `<HBIH` at +8: version, type, chunk size (block v2), chunk count
        let v = u16::from_le_bytes([e[p + 8], e[p + 9]]);
        let typ = e[p + 10];
        let chunk_size = u32::from_le_bytes([e[p + 11], e[p + 12], e[p + 13], e[p + 14]]);
        let n = u16::from_le_bytes([e[p + 15], e[p + 16]]) as usize;
        // nxnative 4a226034 (The Rebel Collection): a version 2 block of the LZO forge has u32 {raw, stored} chunk sizes, version 1 u16
        let wide = match v {
            1 => false,
            2 if lzo => true,
            _ => {
                return Err(format!(
                    "{what}: unsupported block version {v} at {p:#x} in forge version {ver}"
                ));
            }
        };
        let known = if lzo { typ == 0 } else { typ == 4 || typ == 6 };
        if !known {
            return Err(format!(
                "{what}: unsupported compression type {typ} at {p:#x} (known: {})",
                if lzo { "[0]" } else { "[4, 6]" }
            ));
        }
        let size = if wide { 8 } else { 4 };
        let mut q = p + 17 + size * n;
        if q > end {
            return Err(format!(
                "{what}: the chunk table of the block at {p:#x} runs past the entry"
            ));
        }
        let mut chunks = Vec::with_capacity(n);
        for i in 0..n {
            let t = p + 17 + size * i;
            let (raw, stored) = if wide {
                (
                    u32::from_le_bytes([e[t], e[t + 1], e[t + 2], e[t + 3]]) as usize,
                    u32::from_le_bytes([e[t + 4], e[t + 5], e[t + 6], e[t + 7]]) as usize,
                )
            } else {
                (
                    u16::from_le_bytes([e[t], e[t + 1]]) as usize,
                    u16::from_le_bytes([e[t + 2], e[t + 3]]) as usize,
                )
            };
            // Rogue's v2 header has 0x80040000 at +11 for 256 KiB chunks: the LZO output is bounded before it is allocated
            if v == 2 && raw > (chunk_size & 0x7fff_ffff) as usize {
                return Err(format!(
                    "{what}: chunk {i} exceeds the block chunk size at {p:#x}"
                ));
            }
            if q + 4 + stored > end {
                return Err(format!(
                    "{what}: chunk {i} of the block at {p:#x} runs past the entry"
                ));
            }
            chunks.push((raw, stored, q + 4));
            q += 4 + stored;
        }
        out.push((typ, chunks));
        p = q;
    }
    Ok(out)
}

/// What reading an entry can end with: forge.py's ValueError (the reader's red line) or the engine's own red line (an Oodle chunk without the Mac host)
enum ReadErr {
    Value(String),
    Red(String),
}

/// `forge.read(d, off, size, decode, what, version)` over the entry's bytes: each block / container decoded
fn read(
    e: &[u8],
    what: &str,
    ver: u32,
    oodle_dec: Option<&dyn crate::oodle::OodleDecoder>,
) -> Result<Vec<Vec<u8>>, ReadErr> {
    let oodle = || ReadErr::Red(crate::uepak::OODLE_RED.to_string());
    if anvil(ver) {
        let (mut p, end, mut out) = (0usize, e.len(), Vec::new());
        while p < end && e.get(p..p + 8) == Some(&BLOCK[..]) {
            if p + 19 > end {
                return Err(ReadErr::Value(format!(
                    "{what}: a data container header at {p:#x} runs past the entry"
                )));
            }
            let n = u32::from_le_bytes(e[p + 15..p + 19].try_into().unwrap()) as usize;
            let mut q = p + 19 + 8 * n;
            if q > end {
                return Err(ReadErr::Value(format!(
                    "{what}: the chunk table of the container at {p:#x} runs past the entry"
                )));
            }
            let mut b = Vec::new();
            for i in 0..n {
                let t = p + 19 + 8 * i;
                let raw = u32::from_le_bytes(e[t..t + 4].try_into().unwrap()) as usize;
                let stored = u32::from_le_bytes(e[t + 4..t + 8].try_into().unwrap()) as usize;
                if q + 4 + stored > end {
                    return Err(ReadErr::Value(format!(
                        "{what}: chunk {i} of the container at {p:#x} runs past the entry"
                    )));
                }
                let c = &e[q + 4..q + 4 + stored];
                q += 4 + stored;
                if raw != stored {
                    match oodle_dec {
                        Some(dec) => {
                            let dec_b = dec
                                .decode(c, raw, false)
                                .map_err(|err| ReadErr::Red(format!("{what} Oodle: {err}")))?;
                            b.extend_from_slice(&dec_b);
                            continue;
                        }
                        None => return Err(oodle()),
                    }
                }
                b.extend_from_slice(c);
            }
            out.push(b);
            p = q;
        }
        return Ok(out);
    }
    if !scimitar(ver) {
        return Err(ReadErr::Value(format!(
            "{what}: forge version {ver} is not known (known: {KNOWN})"
        )));
    }
    let lzo = ver == SCIMITAR_LZO_VERSION;
    let mut out = Vec::new();
    for (typ, chunks) in blocks(e, what, ver).map_err(ReadErr::Value)? {
        let mut b = Vec::new();
        for (raw, stored, at) in chunks {
            let c = &e[at..at + stored];
            if raw == stored {
                b.extend_from_slice(c);
                continue;
            }
            if !lzo {
                match oodle_dec {
                    Some(dec) => {
                        let dec_b = dec
                            .decode(c, raw, false)
                            .map_err(|err| ReadErr::Red(format!("{what} Oodle: {err}")))?;
                        b.extend_from_slice(&dec_b);
                        continue;
                    }
                    None => return Err(oodle()),
                }
            }
            // raw is the file's word (up to 2 GiB a chunk): cap each chunk and the joined block
            if raw > crate::inflate::MAX_DECODED - b.len().min(crate::inflate::MAX_DECODED) {
                return Err(ReadErr::Value(format!(
                    "{what}: LZO chunk of {raw:#x} bytes passes the decode cap"
                )));
            }
            let mut dst = vec![0u8; raw];
            let (rc, actual) = lzo1x_decompress_safe(c, &mut dst);
            if rc != 0 || actual != raw {
                return Err(ReadErr::Value(format!(
                    "LZO1X returned {rc} and {actual:#x} bytes, expected {raw:#x}"
                )));
            }
            let _ = typ;
            b.extend_from_slice(&dst);
        }
        out.push(b);
    }
    Ok(out)
}

/// `anvil_shaders(d, label)`: Anvil's `GPUCODEONLY\0` records (u32 code length, the code area, u32 control length, the control section), labelled `<label>#GPUCODEONLY@<offset>`
pub fn anvil_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    for o in crate::bytes::find_all(d, ANVIL_CODE) {
        let wh = format!("{label}#GPUCODEONLY@{o:x}");
        field_ok(d, o + 12, 4, &wh)?;
        let n = u32le(d, o + 12)? as usize;
        let code = span(d, o + 16, n, &wh)?;
        field_ok(d, o + 16 + n, 4, &wh)?;
        let k = u32le(d, o + 16 + n)? as usize;
        let ctl = span(d, o + 20 + n, k, &wh)?;
        if ctl.len() < 4 || ctl[..4] != CTL_MAGIC {
            red!("{wh}: no control section after the {n:#x}-byte code area");
        }
        let st = glslc_stage(ctl, code)?;
        let why = match st {
            Some(s) => check(s, ctl, code)?,
            None => Some("no stage in the code area header"),
        };
        if let Some(w) = why {
            red!("{wh}: {w}");
        }
        out.push(Shader::new(wh, st.unwrap(), ctl, code));
    }
    Ok(out)
}

/// `forge.nvn_shaders(b)`: the NVN shaders of a decoded Scimitar block, [(offset, control, code)], and [(offset, why)] for control sections without their code area
#[allow(clippy::type_complexity)]
fn nvn_shaders(b: &[u8]) -> (Vec<(usize, &[u8], &[u8])>, Vec<(usize, String)>) {
    let (mut out, mut bad) = (Vec::new(), Vec::new());
    let mut c = find(b, &CTL_MAGIC, 0);
    while let Some(ci) = c {
        if ci + 0x708 <= b.len() {
            let nctl = u32::from_le_bytes(b[ci + 0x20..ci + 0x24].try_into().unwrap()) as usize;
            if (0x760..=0x880).contains(&nctl) {
                let n = u32::from_le_bytes(b[ci + 0x704..ci + 0x708].try_into().unwrap()) as usize;
                let k = ci + nctl;
                let head = b.get(k..k + 4);
                if k <= b.len()
                    && (head == Some(&GFX_MAGIC[..]) || head == Some(&CS_MAGIC[..]))
                    && k + n <= b.len()
                {
                    out.push((ci, &b[ci..k], &b[k..k + n]));
                    c = find(b, &CTL_MAGIC, k + n);
                    continue;
                }
                bad.push((
                    ci,
                    format!("no code area of {n:#x} bytes right after its {nctl:#x}-byte control section"),
                ));
            }
        }
        c = find(b, &CTL_MAGIC, ci + 4);
    }
    (out, bad)
}

/// `forge_shaders(path, rel, ver, ents, out)` (a job of `plan`; a job of an unreadable forge is its red line)
pub fn shaders(cx: &Ctx<'_>, job: &ForgeJob) -> Res<Vec<Shader>> {
    if let Some(e) = &job.error {
        return Err(Failure::Red(e.clone()));
    }
    let src = job
        .file
        .loc
        .open()
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    let rel = &job.file.rel;
    let mut out = Vec::new();
    let flen = src.len();
    for en in &job.entries {
        let label = if anvil(job.version) {
            format!("/{rel}#{:x}", en.fid)
        } else if job.version == SCIMITAR_LZO_VERSION {
            format!("/{rel}#SCIMITAR:{:x}:{}", en.off, en.name)
        } else {
            format!("/{rel}#SCIMITAR:{}", en.name)
        };
        if en.size > flen.saturating_sub(en.off) {
            // the planner checked it; a file changed since is the reader's ValueError
            red!(
                "{label}: {} bytes at {:#x} run past the forge",
                if anvil(job.version) {
                    en.size.to_string()
                } else {
                    format!("{:#x}", en.size)
                },
                en.off
            );
        }
        let e = src
            .read(en.off, en.size as usize)
            .map_err(|x| Failure::Red(format!("OSError: {x}")))?;
        let blobs = match read(&e, &label, job.version, cx.oodle) {
            Ok(b) => b,
            Err(ReadErr::Value(m)) | Err(ReadErr::Red(m)) => return Err(Failure::Red(m)),
        };
        if anvil(job.version) {
            for b in &blobs {
                if crate::bytes::contains(b, ANVIL_CODE) {
                    out.extend(anvil_shaders(b, &label)?);
                }
            }
        } else if job.version == SCIMITAR_LZO_VERSION {
            for (i, blob) in blobs.iter().enumerate() {
                if !crate::bytes::contains(blob, b"BNSH\0\0\0\0") {
                    continue;
                }
                let mut found = Vec::new();
                crate::scan::scan_blob(
                    cx,
                    blob,
                    &format!("{label}/block{i}"),
                    &mut found,
                    0,
                    None,
                )?;
                let mut counts: HashMap<String, usize> = HashMap::new();
                for s in &found {
                    *counts.entry(s.label.clone()).or_default() += 1;
                }
                // AC III and Liberation store one stage per BNSH: only genuine multi-stage variations supply their own pairs
                for mut s in found {
                    if s.label.contains("#BNSH@")
                        && counts[&s.label] == 1
                        && let Some(i) = s.label.rfind("#var")
                    {
                        s.label = format!("{}#stage{}", &s.label[..i], &s.label[i + 4..]);
                    }
                    out.push(s);
                }
            }
        } else {
            for b in &blobs {
                let (found, bad) = nvn_shaders(b);
                for (c, why) in bad {
                    cx.print(&format!("[RED] {label}@{c:#x}: {why}; left out"));
                }
                for (c, ctl, code) in found {
                    let st = glslc_stage(ctl, code)?;
                    let why = match st {
                        Some(s) => check(s, ctl, code)?,
                        None => Some("no stage in the code area header"),
                    };
                    if let Some(w) = why {
                        cx.print(&format!("[RED] {label}@{c:#x}: {w}; left out"));
                        continue;
                    }
                    out.push(Shader::new(
                        format!("{label}@{c:#x}"),
                        st.unwrap(),
                        ctl,
                        code,
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// liblzo2's `lzo1x_decompress_safe(src, len, dst, &dst_len, NULL)`, statement for statement (lzo1x_d.ch with the input, output and look-behind checks): → (its return code, the bytes it
/// wrote). 0 `LZO_E_OK`, -4 input overrun, -5 output overrun, -6 look-behind overrun, -8 input not consumed
pub fn lzo1x_decompress_safe(inp: &[u8], out: &mut [u8]) -> (i32, usize) {
    const INPUT_OVERRUN: i32 = -4;
    const OUTPUT_OVERRUN: i32 = -5;
    const LOOKBEHIND_OVERRUN: i32 = -6;
    const INPUT_NOT_CONSUMED: i32 = -8;
    const M2_MAX_OFFSET: usize = 0x0800;
    let (ip_end, op_end) = (inp.len(), out.len());
    let (mut ip, mut op) = (0usize, 0usize);
    macro_rules! need_ip {
        ($x:expr) => {
            if ip_end - ip < ($x) {
                return (INPUT_OVERRUN, op);
            }
        };
    }
    macro_rules! need_op {
        ($x:expr) => {
            if op_end - op < ($x) {
                return (OUTPUT_OVERRUN, op);
            }
        };
    }
    // a look-behind position `op - back` (TEST_LB: before the start, or not behind op)
    macro_rules! lb {
        ($back:expr) => {{
            let back: usize = $back;
            if back == 0 || back > op {
                return (LOOKBEHIND_OVERRUN, op);
            }
            op - back
        }};
    }
    #[derive(Clone, Copy)]
    enum At {
        Top,
        FirstLiteralRun,
        Match,
        MatchDone,
        MatchNext,
    }
    let mut t: usize;
    let mut m_pos: usize;
    let mut at;
    need_ip!(1);
    if inp[ip] > 17 {
        t = inp[ip] as usize - 17;
        ip += 1;
        if t < 4 {
            at = At::MatchNext;
        } else {
            need_op!(t);
            need_ip!(t + 3);
            out[op..op + t].copy_from_slice(&inp[ip..ip + t]);
            op += t;
            ip += t;
            at = At::FirstLiteralRun;
        }
    } else {
        t = 0;
        at = At::Top;
    }
    loop {
        match at {
            At::Top => {
                need_ip!(3);
                t = inp[ip] as usize;
                ip += 1;
                if t >= 16 {
                    at = At::Match;
                    continue;
                }
                if t == 0 {
                    while inp[ip] == 0 {
                        t += 255;
                        ip += 1;
                        need_ip!(1);
                    }
                    t += 15 + inp[ip] as usize;
                    ip += 1;
                }
                need_op!(t + 3);
                need_ip!(t + 6);
                out[op..op + t + 3].copy_from_slice(&inp[ip..ip + t + 3]);
                op += t + 3;
                ip += t + 3;
                at = At::FirstLiteralRun;
            }
            At::FirstLiteralRun => {
                t = inp[ip] as usize;
                ip += 1;
                if t >= 16 {
                    at = At::Match;
                    continue;
                }
                let back = 1 + M2_MAX_OFFSET + (t >> 2) + ((inp[ip] as usize) << 2);
                ip += 1;
                m_pos = lb!(back);
                need_op!(3);
                for k in 0..3 {
                    out[op + k] = out[m_pos + k];
                }
                op += 3;
                at = At::MatchDone;
            }
            At::Match => {
                if t >= 64 {
                    // a M2 match
                    let back = 1 + ((t >> 2) & 7) + ((inp[ip] as usize) << 3);
                    ip += 1;
                    t = (t >> 5) - 1;
                    m_pos = lb!(back);
                    need_op!(t + 3 - 1);
                } else if t >= 32 {
                    // a M3 match
                    t &= 31;
                    if t == 0 {
                        while inp[ip] == 0 {
                            t += 255;
                            ip += 1;
                            need_ip!(1);
                        }
                        t += 31 + inp[ip] as usize;
                        ip += 1;
                        need_ip!(2);
                    }
                    let back = 1 + ((inp[ip] as usize) >> 2) + ((inp[ip + 1] as usize) << 6);
                    ip += 2;
                    m_pos = lb!(back);
                    need_op!(t + 3 - 1);
                } else if t >= 16 {
                    // a M4 match
                    let mut back = (t & 8) << 11;
                    t &= 7;
                    if t == 0 {
                        while inp[ip] == 0 {
                            t += 255;
                            ip += 1;
                            need_ip!(1);
                        }
                        t += 7 + inp[ip] as usize;
                        ip += 1;
                        need_ip!(2);
                    }
                    back += ((inp[ip] as usize) >> 2) + ((inp[ip + 1] as usize) << 6);
                    ip += 2;
                    if back == 0 {
                        // the end of the stream
                        return (
                            if ip == ip_end {
                                0
                            } else if ip < ip_end {
                                INPUT_NOT_CONSUMED
                            } else {
                                INPUT_OVERRUN
                            },
                            op,
                        );
                    }
                    back += 0x4000;
                    m_pos = lb!(back);
                    need_op!(t + 3 - 1);
                } else {
                    // a M1 match
                    let back = 1 + (t >> 2) + ((inp[ip] as usize) << 2);
                    ip += 1;
                    m_pos = lb!(back);
                    need_op!(2);
                    out[op] = out[m_pos];
                    out[op + 1] = out[m_pos + 1];
                    op += 2;
                    at = At::MatchDone;
                    continue;
                }
                // copy_match: t + 2 bytes, one at a time (the source may overlap what is written)
                for _ in 0..t + 2 {
                    out[op] = out[m_pos];
                    op += 1;
                    m_pos += 1;
                }
                at = At::MatchDone;
            }
            At::MatchDone => {
                t = (inp[ip - 2] & 3) as usize;
                if t == 0 {
                    at = At::Top;
                    continue;
                }
                at = At::MatchNext;
            }
            At::MatchNext => {
                need_op!(t);
                need_ip!(t + 3);
                out[op..op + t].copy_from_slice(&inp[ip..ip + t]);
                op += t;
                ip += t;
                t = inp[ip] as usize;
                ip += 1;
                at = At::Match;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzo_literals_and_end() {
        // a literal run of 5 (first byte 17 + 5), then the end marker (M4 with distance 0: 0x11 0x00 0x00)
        let inp = [22, b'h', b'e', b'l', b'l', b'o', 0x11, 0, 0];
        let mut out = [0u8; 5];
        assert_eq!(lzo1x_decompress_safe(&inp, &mut out), (0, 5));
        assert_eq!(&out, b"hello");
        let mut small = [0u8; 4];
        assert_eq!(lzo1x_decompress_safe(&inp, &mut small).0, -5);
        assert_eq!(lzo1x_decompress_safe(&inp[..7], &mut out).0, -4);
    }

    /// a block header: version, type, chunk size, then the chunk table and each chunk (a u32 checksum, its stored bytes)
    fn block(v: u16, chunk_size: u32, chunks: &[(u32, &[u8])]) -> Vec<u8> {
        let mut b = BLOCK.to_vec();
        b.extend_from_slice(&v.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&chunk_size.to_le_bytes());
        b.extend_from_slice(&(chunks.len() as u16).to_le_bytes());
        for (raw, data) in chunks {
            if v == 2 {
                b.extend_from_slice(&raw.to_le_bytes());
                b.extend_from_slice(&(data.len() as u32).to_le_bytes());
            } else {
                b.extend_from_slice(&(*raw as u16).to_le_bytes());
                b.extend_from_slice(&(data.len() as u16).to_le_bytes());
            }
        }
        for (_, data) in chunks {
            b.extend_from_slice(&[0; 4]);
            b.extend_from_slice(data);
        }
        b
    }

    /// nxnative 4a226034 (`test_v27_wide_lzo_chunks`): a v27 LZO forge's version 2 block has u32 chunk sizes, bounded by the block's chunk size; other forges keep version 1 only
    #[test]
    fn v27_wide_lzo_chunks() {
        let big = vec![7u8; 0x10];
        let e = block(2, 0x8004_0000, &[(0x40000, &big), (0x20, b"abc")]);
        let got = blocks(&e, "x", SCIMITAR_LZO_VERSION).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].1,
            vec![(0x40000, 0x10, 21 + 16), (0x20, 3, 21 + 16 + 0x10 + 4)]
        );
        let over = block(2, 0x8004_0000, &[(0x40001, b"a")]);
        assert_eq!(
            blocks(&over, "x", SCIMITAR_LZO_VERSION).unwrap_err(),
            "x: chunk 0 exceeds the block chunk size at 0x0"
        );
        assert_eq!(
            blocks(&e, "x", 30).unwrap_err(),
            "x: unsupported block version 2 at 0x0 in forge version 30"
        );
        let v1 = block(1, 0, &[(5, b"hello")]);
        let got = blocks(&v1, "x", SCIMITAR_LZO_VERSION).unwrap();
        assert_eq!(got[0].1, vec![(5, 5, 21 + 4)]);
    }
}
