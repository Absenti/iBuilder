//! The containers the Python plans as jobs of their own (`linkdata_jobs`, `kpka_jobs`, `bdt_jobs`, `pkz_jobs`, `zip_jobs`, `arh_jobs` of `shader_split.main`): archives whose members are
//! scanned like loose files. Their files are taken out of the plain list, and their jobs run **before** the plain files' jobs (the Python's `big + files`), which fixes which copy of a
//! key is the first.

use crate::archive::*;
use crate::bytes::*;
use crate::ctl::*;
use crate::error::{Failure, Res, SplitError};
use crate::glslc::glslc_shaders;
use crate::oodle::OodleDecoder;
use crate::saber::saber_sdc_kind;
use crate::scan::{FileRef, Gather, finish, scan_blob};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::Source;
use crate::unity::Trees;
use crate::{red, unsupported};
use std::collections::{BTreeMap, HashSet};

const PARTS: u64 = 64;

/// One job of an archive: a range of its members
#[derive(Clone)]
pub enum Special {
    /// `(file, member names)`
    Zip(FileRef, Vec<ZipEntry>),
    /// `(pak, entries)`: `(path hash, offset, stored length, length, attributes)`
    Kpka(FileRef, Vec<KEntry>),
    /// `(bdt, entries)`: `(path hash, offset, size)`
    Bdt(FileRef, Vec<(u32, u64, u64)>),
    /// `(pkz, entries)`: `(name, compression, offset, stored length, length)`
    Pkz(FileRef, Vec<(String, String, u64, u64, u64)>),
    /// `(ard, entries)`: `(name, offset, size)`
    Arh(FileRef, Vec<(String, u64, u64)>),
    /// `(archive, its index, first entry, end entry)`: Koei Tecmo's LINKDATA
    Linkdata(FileRef, FileRef, usize, usize),
    /// files of an Unreal pak with inline shaders (`ue_legacy_jobs`, uepak.rs)
    Ue(crate::uepak::UeJob),
    /// a range of Game Freak's Trinity packs (`trpfs_jobs`, trinity.rs)
    Trinity(crate::trinity::TrinityJob),
    /// a range of Super Smash Bros. Ultimate's data.arc files (`smash_arc_jobs`, smash_arc.rs)
    SmashArc(crate::smash_arc::ArcJob),
    /// a range of a CRI CPK's entries (`cpk_jobs`, cpk.rs)
    Cpk(crate::cpk::CpkJob),
    /// a byte range of a Diablo III package (`d3cpk_jobs`, cpk.rs)
    D3(crate::cpk::D3Job),
    /// a range of one CASC archive's files (Diablo II: Resurrected, casc.rs)
    Casc(crate::casc::CascJob),
    /// a range of Camelot's CRA archive's files (cra.rs)
    Cra(crate::cra::CraJob),
    /// a byte range of a phx PDAT archive (Kirby Air Riders, pdat.rs)
    Pdat(crate::pdat::PdatJob),
    /// a range of a Rockstar RPF6 archive's files (Red Dead Redemption, rpf6.rs)
    Rpf(crate::rpf6::RpfJob),
    /// a range of a Larian package's BSHD members (Divinity: Original Sin 2, lspk.rs)
    Lspk(crate::lspk::LspkJob),
    /// a range of a Ubisoft Anvil / Scimitar forge's entries (`forge_jobs`, forge.rs)
    Forge(crate::forge::ForgeJob),
    /// a chunk of a Koei Tecmo RDB (IDRK / PDRK) archive's entries, streamed so giant RDBs (e.g. Pokopia, 130k+ shaders) merge straight to Spill in bounded RAM
    Idrk(FileRef, Vec<(u64, u64, u32)>),
}

impl Special {
    pub fn file(&self) -> &FileRef {
        match self {
            Special::Zip(f, _)
            | Special::Kpka(f, _)
            | Special::Bdt(f, _)
            | Special::Pkz(f, _)
            | Special::Arh(f, _)
            | Special::Linkdata(f, _, _, _) => f,
            Special::Ue(j) => &j.file,
            Special::Trinity(j) => &j.file,
            Special::SmashArc(j) => &j.file,
            Special::Cpk(j) => &j.file,
            Special::D3(j) => &j.file,
            Special::Casc(j) => &j.file,
            Special::Cra(j) => &j.file,
            Special::Pdat(j) => &j.file,
            Special::Rpf(j) => &j.file,
            Special::Lspk(j) => &j.file,
            Special::Forge(j) => &j.file,
            Special::Idrk(f, _) => f,
        }
    }

    /// what the memo keys a job by
    pub fn identity(&self) -> Vec<String> {
        match self {
            Special::Zip(f, n) => {
                std::iter::once(format!("zip:{}:{}:{}", f.root, f.rel, f.loc.len()))
                    .chain(n.iter().map(|e| e.name.clone()))
                    .collect()
            }
            Special::Kpka(f, e) => {
                std::iter::once(format!("kpka:{}:{}:{}", f.root, f.rel, f.loc.len()))
                    .chain(e.iter().map(|x| format!("{x:?}")))
                    .collect()
            }
            Special::Bdt(f, e) => {
                std::iter::once(format!("bdt:{}:{}:{}", f.root, f.rel, f.loc.len()))
                    .chain(e.iter().map(|x| format!("{x:?}")))
                    .collect()
            }
            Special::Pkz(f, e) => {
                std::iter::once(format!("pkz:{}:{}:{}", f.root, f.rel, f.loc.len()))
                    .chain(e.iter().map(|x| format!("{x:?}")))
                    .collect()
            }
            Special::Arh(f, e) => {
                std::iter::once(format!("arh:{}:{}:{}", f.root, f.rel, f.loc.len()))
                    .chain(e.iter().map(|x| format!("{x:?}")))
                    .collect()
            }
            Special::Linkdata(f, i, lo, hi) => vec![format!(
                "linkdata:{}:{}:{}:{}:{}:{lo}:{hi}",
                f.root,
                f.rel,
                f.loc.len(),
                i.rel,
                i.loc.len()
            )],
            Special::Ue(j) => j.identity(),
            Special::Trinity(j) => j.identity(),
            Special::SmashArc(j) => j.identity(),
            Special::Cpk(j) => j.identity(),
            Special::D3(j) => j.identity(),
            Special::Casc(j) => j.identity(),
            Special::Cra(j) => j.identity(),
            Special::Pdat(j) => j.identity(),
            Special::Rpf(j) => j.identity(),
            Special::Lspk(j) => j.identity(),
            Special::Forge(j) => j.identity(),
            Special::Idrk(f, e) => {
                let first = e.first().map_or(0, |x| x.0);
                let last = e.last().map_or(0, |x| x.1);
                vec![format!(
                    "idrk:{}:{}:{}:{}:{first:#x}:{last:#x}",
                    f.root,
                    f.rel,
                    f.loc.len(),
                    e.len()
                )]
            }
        }
    }
}

/// `(root, rel)` of the files a planner's jobs read
pub type Taken = HashSet<(usize, String)>;

pub struct Plan {
    pub jobs: Vec<Special>,
    /// `(root, rel)` of the files the jobs read: they are not scanned as loose files
    pub taken: HashSet<(usize, String)>,
    /// where split.rs puts the MVGL jobs among `jobs` (the Python's `mv_jobs`: after the CPK jobs, before the Diablo III, CASC and CRA jobs)
    pub mvgl_at: usize,
    /// where split.rs puts the Frostbite jobs among `jobs` (the Python's `fb_jobs`: after the ARH jobs, before the PDAT, RPF6 and LSPK jobs)
    pub fb_at: usize,
}

/// What the planners need besides the files: the `main` of each version (`main_v`: the AES key of an encrypted Unreal pak, an RPF6 key), `DM_NRO_DIR` (the NRO that lists a CRA
/// archive) and the zstd decoder of the tables a planner reads (Super Smash Bros. Ultimate's file system table)
pub struct PlanEnv<'a> {
    pub mains: &'a [std::path::PathBuf],
    pub nro_dir: Option<&'a std::path::Path>,
    pub zstd: &'a dyn crate::zstd::Zstd,
}

impl Default for PlanEnv<'_> {
    fn default() -> Self {
        PlanEnv {
            mains: &[],
            nro_dir: None,
            zstd: &crate::zstd::Ruzstd,
        }
    }
}

fn io(e: std::io::Error) -> SplitError {
    SplitError::Io(e.to_string())
}

fn head(f: &FileRef, n: usize) -> Vec<u8> {
    f.loc
        .open()
        .ok()
        .and_then(|s| s.read(0, n).ok())
        .unwrap_or_default()
}

/// Ranges of about equal weight: `step = total / parts`, a job closes once its weight reaches it
fn chunk_by<T: Clone>(items: &[T], weight: impl Fn(&T) -> u64, parts: u64) -> Vec<Vec<T>> {
    let total: u64 = items.iter().map(&weight).sum();
    let step = total as f64 / parts as f64;
    let (mut jobs, mut cur, mut size) = (Vec::new(), Vec::new(), 0u64);
    for it in items {
        cur.push(it.clone());
        size += weight(it);
        if size as f64 >= step {
            jobs.push(std::mem::take(&mut cur));
            size = 0;
        }
    }
    if !cur.is_empty() {
        jobs.push(cur);
    }
    jobs
}

// ---- zip --------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub flags: u16,
    pub crc: u32,
    pub csize: u64,
    pub size: u64,
    pub header_offset: u64,
}

/// The ZIP compression method of Oodle streams (OodleLZ without a header, version 6.4 archives)
pub const OODLE_METHOD: u16 = 15;

/// A texture, sound or film by its name: such a member of an Oodle archive is not decoded (nearly the whole of Kingdom Come: Deliverance; upstream decodes them, to find nothing).
/// CryEngine cuts a texture in `<name>.dds`, `<name>.dds.1` ...
fn is_media(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let ext = base.rfind('.').map_or("", |i| &base[i..]);
    let base = base.to_ascii_lowercase();
    crate::scan::is_non_shader_media_ext(ext) || base.ends_with(".dds") || base.contains(".dds.")
}

/// `zipfile.ZipFile(source).infolist()`: the central directory of a classic zip (a prefix before the archive is allowed, as `zipfile` does)
pub fn zip_entries(src: &dyn Source) -> Result<Vec<ZipEntry>, String> {
    let len = src.len();
    let tail_n = (len.min(0x10000 + 22)) as usize;
    let tail = src
        .read(len - tail_n as u64, tail_n)
        .map_err(|e| e.to_string())?;
    let pos = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or("File is not a zip file")?;
    let e = &tail[pos..];
    if e.len() < 22 {
        return Err("Truncated central directory".into());
    }
    let (total, mut size_cd, mut offset_cd) = (
        u16::from_le_bytes([e[10], e[11]]) as u64,
        u32::from_le_bytes(e[12..16].try_into().unwrap()) as u64,
        u32::from_le_bytes(e[16..20].try_into().unwrap()) as u64,
    );
    let ecd_at = len - tail_n as u64 + pos as u64;
    let concat = if size_cd == 0xffff_ffff || offset_cd == 0xffff_ffff || total == 0xffff {
        if ecd_at < 20 {
            return Err("Truncated ZIP64 central directory locator".into());
        }
        let loc = src.read(ecd_at - 20, 20).map_err(|err| err.to_string())?;
        if loc.len() < 20 || &loc[..4] != b"PK\x06\x07" {
            return Err("Missing ZIP64 end of central directory locator".into());
        }
        let eocd64_off = u64::from_le_bytes(loc[8..16].try_into().unwrap());
        let mut concat64 = 0u64;
        let mut eocd64 = src.read(eocd64_off, 56).unwrap_or_default();
        if eocd64.len() < 56 || &eocd64[..4] != b"PK\x06\x06" {
            let scan_start = (ecd_at - 20).saturating_sub(4096);
            let buf = src
                .read(scan_start, (ecd_at - 20 - scan_start) as usize)
                .map_err(|err| err.to_string())?;
            let rel = buf
                .windows(4)
                .rposition(|w| w == b"PK\x06\x06")
                .ok_or("Missing ZIP64 end of central directory")?;
            let actual = scan_start + rel as u64;
            concat64 = actual
                .checked_sub(eocd64_off)
                .ok_or("Bad offset for ZIP64 central directory")?;
            eocd64 = src.read(actual, 56).map_err(|err| err.to_string())?;
        }
        if eocd64.len() < 56 || &eocd64[..4] != b"PK\x06\x06" {
            return Err("Bad magic number for ZIP64 end of central directory".into());
        }
        size_cd = u64::from_le_bytes(eocd64[40..48].try_into().unwrap());
        offset_cd = u64::from_le_bytes(eocd64[48..56].try_into().unwrap());
        concat64
    } else {
        ecd_at
            .checked_sub(size_cd + offset_cd)
            .ok_or("Bad offset for central directory")?
    };
    if size_cd > crate::inflate::MAX_DECODED as u64 {
        return Err("Central directory too large".into());
    }
    let cd_off = concat
        .checked_add(offset_cd)
        .ok_or("Bad offset for central directory")?;
    let cd = src
        .read(cd_off, size_cd as usize)
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 46 <= cd.len() {
        if &cd[p..p + 4] != b"PK\x01\x02" {
            return Err("Bad magic number for central directory".into());
        }
        let u16at = |o: usize| u16::from_le_bytes([cd[p + o], cd[p + o + 1]]);
        let u32at = |o: usize| u32::from_le_bytes(cd[p + o..p + o + 4].try_into().unwrap());
        let (flags, method, crc, mut csize, mut size) = (
            u16at(8),
            u16at(10),
            u32at(16),
            u32at(20) as u64,
            u32at(24) as u64,
        );
        let (nl, xl, cl) = (u16at(28) as usize, u16at(30) as usize, u16at(32) as usize);
        let mut off = u32at(42) as u64;
        if (csize == 0xffff_ffff || size == 0xffff_ffff || off == 0xffff_ffff)
            && let Some(extra) = cd.get(p + 46 + nl..p + 46 + nl + xl)
        {
            let mut ep = 0usize;
            while ep + 4 <= extra.len() {
                let tag = u16::from_le_bytes([extra[ep], extra[ep + 1]]);
                let esz = u16::from_le_bytes([extra[ep + 2], extra[ep + 3]]) as usize;
                let ed = extra.get(ep + 4..ep + 4 + esz).unwrap_or(&[]);
                if tag == 0x0001 {
                    let mut fp = 0usize;
                    let mut next64 = || -> Option<u64> {
                        let v = ed.get(fp..fp + 8)?;
                        fp += 8;
                        Some(u64::from_le_bytes(v.try_into().unwrap()))
                    };
                    if size == 0xffff_ffff
                        && let Some(v) = next64()
                    {
                        size = v;
                    }
                    if csize == 0xffff_ffff
                        && let Some(v) = next64()
                    {
                        csize = v;
                    }
                    if off == 0xffff_ffff
                        && let Some(v) = next64()
                    {
                        off = v;
                    }
                    break;
                }
                ep += 4 + esz;
            }
        }
        let nb = cd
            .get(p + 46..p + 46 + nl)
            .ok_or("Truncated central directory")?;
        let name = if flags & 0x800 != 0 {
            String::from_utf8_lossy(nb).into_owned()
        } else {
            nb.iter().map(|&b| b as char).collect()
        };
        out.push(ZipEntry {
            name,
            method,
            flags,
            crc,
            csize,
            size,
            header_offset: off
                .checked_add(concat)
                .ok_or("Bad offset for local header")?,
        });
        p += 46 + nl + xl + cl;
    }
    Ok(out)
}

/// `zip_member(z, name, viper=False)`: the data of the last entry of this name (`getinfo`), checked against its CRC.
/// For `ZIP_STORED` (method 0) when `!viper`, reads `e.size` bytes (matching Python `zipfile.read`, including Saber's alignment-padded stored members).
/// `oodle`: for method 15, what Kingdom Come: Deliverance's CryEngine paks compress with (nxnative 734849b4).
pub fn zip_member_viper(
    src: &dyn Source,
    entries: &[ZipEntry],
    name: &str,
    viper: bool,
    oodle: Option<&dyn OodleDecoder>,
) -> Res<Vec<u8>> {
    let e = match entries.iter().rev().find(|e| e.name == name) {
        Some(e) => e,
        None => red!("KeyError: \"There is no item named '{name}' in the archive\""),
    };
    if viper && e.method == 0 && e.csize != e.size {
        return viper_zip_member(src, e);
    }
    if e.flags & 1 != 0 {
        red!("RuntimeError: File '{name}' is encrypted, password required for extraction");
    }
    let h = src
        .read(e.header_offset, 30)
        .map_err(|x| Failure::Red(format!("OSError: {x}")))?;
    if h.len() < 30 || &h[..4] != b"PK\x03\x04" {
        red!("BadZipFile: Bad magic number for file header");
    }
    let (nl, xl) = (
        u16::from_le_bytes([h[26], h[27]]) as u64,
        u16::from_le_bytes([h[28], h[29]]) as u64,
    );
    let Some(name_off) = e.header_offset.checked_add(30) else {
        red!("BadZipFile: local header offset overflow");
    };
    let lname = src
        .read(name_off, nl as usize)
        .map_err(|x| Failure::Red(format!("OSError: {x}")))?;
    let lname: String = if e.flags & 0x800 != 0 {
        String::from_utf8_lossy(&lname).into_owned()
    } else {
        lname.iter().map(|&b| b as char).collect()
    };
    // CryEngine's paks: backslashes in the member's own header, and in one of Kingdom Come's another case
    let same = |n: &str| n.replace('\\', "/").to_lowercase();
    if lname != e.name && same(&lname) != same(&e.name) {
        red!(
            "BadZipFile: File name in directory '{}' and header '{lname}' differ.",
            e.name
        );
    }
    let read_len = if e.method == 0 { e.size } else { e.csize } as usize;
    if read_len > crate::inflate::MAX_DECODED {
        red!("{}", crate::inflate::cap_error(crate::inflate::MAX_DECODED));
    }
    let Some(data_off) = name_off.checked_add(nl).and_then(|o| o.checked_add(xl)) else {
        red!("BadZipFile: data offset overflow");
    };
    let raw = src
        .read(data_off, read_len)
        .map_err(|x| Failure::Red(format!("OSError: {x}")))?;
    let data = match e.method {
        0 => raw,
        // CryEngine marks empty placeholders in .pak ZIPs as Deflate or Oodle without storing a stream.
        8 | OODLE_METHOD if e.csize == 0 && e.size == 0 => Vec::new(),
        8 => {
            let z = crate::inflate::run(&raw, crate::inflate::Wrap::Raw, None)
                .map_err(|x| Failure::Red(format!("zlib.error: {x}")))?;
            if !z.eof {
                red!("EOFError: Compressed file ended before the end-of-stream marker was reached");
            }
            z.out
        }
        OODLE_METHOD => {
            if e.size > crate::inflate::MAX_DECODED as u64 {
                red!(
                    "{name}: {}",
                    crate::inflate::cap_error(crate::inflate::MAX_DECODED)
                );
            }
            match oodle {
                Some(dec) => dec
                    .decode(&raw, e.size as usize, false)
                    .map_err(|x| Failure::Red(format!("{name} Oodle: {x}")))?,
                None => unsupported!(
                    "Oodle (zip member {name}, method {OODLE_METHOD}): requires an Oodle decoder"
                ),
            }
        }
        12 => {
            crate::bzip2::decompress(&raw).map_err(|x| Failure::Red(format!("BZip2Error: {x}")))?
        }
        14 => {
            if raw.len() < 4 {
                red!("LZMAError: truncated zip LZMA header ({name})");
            }
            let psz = u16::from_le_bytes([raw[2], raw[3]]) as usize;
            if raw.len() < 4 + psz {
                red!("LZMAError: truncated zip LZMA properties ({name})");
            }
            if e.size > crate::inflate::MAX_DECODED as u64 {
                red!(
                    "LZMAError: {name} declares {} bytes, past the decode cap",
                    e.size
                );
            }
            let dec =
                crate::lzma1::decompress_props(&raw[4..4 + psz], &raw[4 + psz..], e.size as usize)
                    .map_err(|x| Failure::Red(format!("LZMAError: {x}")))?;
            dec.out
        }
        m => unsupported!("zip member compressed with method {m} ({name})"),
    };
    if data.len() as u64 != e.size || crc32fast::hash(&data) != e.crc {
        red!("BadZipFile: Bad CRC-32 for file '{name}'");
    }
    Ok(data)
}

/// `zip_member(z, name)` with `viper = false` (compat wrapper for tests).
pub fn zip_member(src: &dyn Source, entries: &[ZipEntry], name: &str) -> Res<Vec<u8>> {
    zip_member_viper(src, entries, name, false, None)
}

/// `viper_zip_member(z, info)`: a member of Star Fox's data.zip the central directory calls stored at another size than its file size: a chain of 64 KB chunks, each a u32 length and an
/// LZ4 block compressed against the previous chunk's output as its dictionary (a chunk whose length equals what is left is stored raw); the CRC is the decoded data's
fn viper_zip_member(src: &dyn Source, e: &ZipEntry) -> Res<Vec<u8>> {
    const CHUNK: usize = 0x10000;
    let io = |x: std::io::Error| Failure::Red(format!("OSError: {x}"));
    let name = &e.name;
    let h = src.read(e.header_offset, 30).map_err(io)?;
    if h.len() < 4 || &h[..4] != b"PK\x03\x04" {
        red!("zip/{name}: no local header at {:#x}", e.header_offset);
    }
    if h.len() < 30 {
        red!(
            "error: unpack_from requires a buffer of at least 30 bytes for unpacking 4 bytes at offset 26 (actual buffer size is {})",
            h.len()
        );
    }
    let (nl, xl) = (
        u16::from_le_bytes([h[26], h[27]]) as u64,
        u16::from_le_bytes([h[28], h[29]]) as u64,
    );
    let Some(data_off) = e
        .header_offset
        .checked_add(30)
        .and_then(|o| o.checked_add(nl))
        .and_then(|o| o.checked_add(xl))
    else {
        red!("{name}: local header offset overflow");
    };
    let u = e.size as usize;
    if u > crate::inflate::MAX_DECODED || (e.csize as usize) > crate::inflate::MAX_DECODED {
        red!(
            "{name}: {}",
            crate::inflate::cap_error(crate::inflate::MAX_DECODED)
        );
    }
    let d = src.read(data_off, e.csize as usize).map_err(io)?;
    let (mut out, mut off) = (Vec::<u8>::new(), 0usize);
    while off + 4 <= d.len() && out.len() < u {
        let n = u32::from_le_bytes(d[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        let want = CHUNK.min(u - out.len());
        if !(0 < n && n <= d.len() - off) {
            red!(
                "{name}: LZ4 chunk of {n} bytes at {:#x} runs past the member ({} bytes)",
                off - 4,
                d.len()
            );
        }
        if n == want {
            out.extend_from_slice(&d[off..off + n]);
        } else {
            let mut buf = vec![0u8; want];
            let dict = &out[out.len().saturating_sub(CHUNK)..];
            let r = if out.is_empty() {
                lz4_flex::block::decompress_into(&d[off..off + n], &mut buf)
            } else {
                lz4_flex::block::decompress_into_with_dict(&d[off..off + n], &mut buf, dict)
            };
            match r {
                Ok(k) => out.extend_from_slice(&buf[..k]),
                Err(x) => red!(
                    "{name}: LZ4 chunk at {:#x}: Decompression failed: corrupt input or insufficient space in destination buffer ({x})",
                    off - 4
                ),
            }
        }
        off += n;
    }
    if off != d.len() || out.len() != u {
        red!(
            "{name}: the LZ4 chunks make {} of {u} bytes from {off} of {}",
            out.len(),
            d.len()
        );
    }
    if crc32fast::hash(&out) != e.crc {
        red!("{name}: CRC mismatch after the LZ4 chunks");
    }
    Ok(out)
}

// ---- RE Engine KPKA ---------------------------------------------------------------------------------------------------------------

pub const KPKA: &[u8] = b"KPKA";
const KPKA_BLOCKS: u16 = 0x20;
const KPKA_HASH_TABLE: u16 = 0x40;
const KPKA_KNOWN_FEATURES: u16 = KPKA_BLOCKS | KPKA_HASH_TABLE;
const KPKA_IN_BLOCKS: i64 = 0x1000000;

/// `(path hash, offset, stored length, length, attributes)`
pub type KEntry = (u64, i64, i64, i64, i64);

/// `kpka_entries(path)`; None when the file is no KPKA. `Err` is `red()` in `kpka_jobs` itself (the whole split ends).
pub fn kpka_entries(src: &dyn Source) -> Result<Option<Vec<KEntry>>, String> {
    let h = src.read(0, 16).map_err(|e| e.to_string())?;
    if h.len() < 4 || &h[..4] != KPKA {
        return Ok(None);
    }
    if h.len() < 16 {
        return Err("PAK: the header is cut short".into());
    }
    let (ver, feat, n) = (
        h[4],
        u16::from_le_bytes([h[6], h[7]]),
        u32::from_le_bytes(h[8..12].try_into().unwrap()) as usize,
    );
    if ver != 4 || feat & !KPKA_KNOWN_FEATURES != 0 {
        return Err(format!(
            "PAK version {ver}, features {feat:#x}: only version 4 with a plain entry table, a block table (0x20), or a 0x40 hash table is known"
        ));
    }
    let t = src.read(16, 0x30 * n).map_err(|e| e.to_string())?;
    if t.len() % 0x30 != 0 {
        return Err(
            "struct.error: iterative unpacking requires a buffer of a multiple of 48 bytes".into(),
        );
    }
    Ok(Some(
        t.chunks(0x30)
            .map(|c| {
                let q = |i: usize| i64::from_le_bytes(c[8 * i..8 * i + 8].try_into().unwrap());
                (
                    u64::from_le_bytes(c[..8].try_into().unwrap()),
                    q(1),
                    q(2),
                    q(3),
                    q(4),
                )
            })
            .collect(),
    ))
}

/// A KPKA index: (the data start, its blocks as (offset, length)).
pub type KpkaBlocks = (u64, Vec<(u64, u64)>);

/// `kpka_blocks(path)`: the block table of a PAK with feature KPKA_BLOCKS: (block length, [(offset, stored length)])
pub fn kpka_blocks(src: &dyn Source) -> Res<Option<KpkaBlocks>> {
    let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
    let h = src.read(0, 16).map_err(io)?;
    if h.len() < 16 || &h[..4] != KPKA {
        return Ok(None);
    }
    let feat = u16::from_le_bytes([h[6], h[7]]);
    if feat & KPKA_BLOCKS == 0 {
        return Ok(None);
    }
    let n = u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64;
    let mut off = 16u64 + 0x30 * n;
    if feat & KPKA_HASH_TABLE != 0 {
        let ht = src.read(off, 8).map_err(io)?;
        if ht.len() < 8 {
            return Err(short("kpka hash table"));
        }
        let cnt = u32::from_le_bytes(ht[..4].try_into().unwrap()) as u64;
        off = off
            .checked_add(8 + cnt * 16)
            .ok_or_else(|| short("kpka hash table"))?;
    }
    let b = src.read(off, 8).map_err(io)?;
    if b.len() < 8 {
        return Err(short("kpka blocks"));
    }
    let (bl, nb) = (
        u32::from_le_bytes(b[..4].try_into().unwrap()) as u64,
        u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize,
    );
    let table_bytes = nb.checked_mul(8).ok_or_else(|| short("kpka blocks"))?;
    let t = src.read(off + 8, table_bytes).map_err(io)?;
    if t.len() < table_bytes {
        return Err(short("kpka blocks"));
    }
    Ok(Some((
        bl,
        t.chunks(8)
            .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
            .map(|b| (b & ((1 << 42) - 1), b >> 42))
            .collect(),
    )))
}

/// `kpka_data(d, e, head, blocks)`: an entry's data (head: only its first bytes)
fn kpka_data(
    cx: &Ctx<'_>,
    src: &dyn Source,
    e: &KEntry,
    head: Option<usize>,
    blocks: &Option<(u64, Vec<(u64, u64)>)>,
) -> Res<Vec<u8>> {
    let io = |x: std::io::Error| Failure::Red(format!("OSError: {x}"));
    let (hash, off, csz, usz, attr) = *e;
    if attr & KPKA_IN_BLOCKS != 0 {
        let (bl, bs) = match blocks {
            Some(b) => b,
            None => {
                red!("PAK entry {hash:016x}: its data is in blocks, but its PAK has no block table")
            }
        };
        if attr & 0xf != 0 {
            red!(
                "PAK entry {hash:016x}: compression {} inside blocks is not known",
                attr & 0xf
            );
        }
        let want = head.unwrap_or(usz.max(0) as usize).min(usz.max(0) as usize);
        if want > crate::inflate::MAX_DECODED {
            red!(
                "PAK entry {hash:016x}: {}",
                crate::inflate::cap_error(crate::inflate::MAX_DECODED)
            );
        }
        let mut out: Vec<u8> = Vec::new();
        let mut i = off.max(0) as usize;
        while out.len() < want {
            if i >= bs.len() {
                red!(
                    "PAK entry {hash:016x}: block {i} is past the block table ({} blocks)",
                    bs.len()
                );
            }
            let (o, n) = bs[i];
            if (n as usize) > crate::inflate::MAX_DECODED {
                red!(
                    "PAK entry {hash:016x}: {}",
                    crate::inflate::cap_error(crate::inflate::MAX_DECODED)
                );
            }
            let raw = src.read(o, n as usize).map_err(io)?;
            if n == *bl {
                out.extend_from_slice(&raw);
            } else {
                let dec = cx
                    .zstd
                    .decompress(&raw, None, None)
                    .map_err(|x| Failure::Red(format!("ZstdError: {x}")))?;
                if out.len().saturating_add(dec.len()) > crate::inflate::MAX_DECODED {
                    red!(
                        "PAK entry {hash:016x}: {}",
                        crate::inflate::cap_error(crate::inflate::MAX_DECODED)
                    );
                }
                out.extend_from_slice(&dec);
            }
            i += 1;
        }
        out.truncate(want);
        return Ok(out);
    }
    // a peek reads the entry's first compressed block at most (128 KiB in zstd): the PAKs hold the whole game (65 GB in Street Fighter 6), and an entry may be a whole film
    let want = match head.filter(|&h| h != 0) {
        Some(h) if attr & 0xf == 0 => h,
        Some(h) => h + (128 << 10) + 64,
        None => usize::MAX,
    };
    let raw = src
        .read(off.max(0) as u64, (csz.max(0) as usize).min(want))
        .map_err(io)?;
    match attr & 0xf {
        0 => Ok(match head {
            Some(h) if h != 0 => raw[..h.min(raw.len())].to_vec(),
            _ => raw,
        }),
        1 => {
            let z = crate::inflate::run(&raw, crate::inflate::Wrap::Raw, head.filter(|&h| h != 0))
                .map_err(|x| Failure::Red(format!("zlib.error: {x}")))?;
            Ok(z.out)
        }
        2 => cx
            .zstd
            .decompress(&raw, None, head.filter(|&h| h != 0))
            .map_err(|x| Failure::Red(format!("ZstdError: {x}"))),
        k => red!("PAK entry {hash:016x}: compression {k} is not known"),
    }
}

const SDF_STAGES: [St; 6] = [St::Vs, St::Hs, St::Ds, St::Gs, St::Ps, St::Cs];
/// (first entry, entry length, the stage record's lengths at, its control section at)
type SdfLayout = (usize, usize, usize, usize);
const SDF_LAYOUTS: [SdfLayout; 5] = [
    (0x10, 0x108, 0, 8),
    (0x10, 0x110, 8, 0x58),
    (0x18, 0x110, 8, 0x58),
    (0x18, 0x110, 8, 0x60),
    (0x10, 0x108, 8, 0x58), // Street Fighter 6 (nxnative 76392a5ea)
];

fn sdf_stage_matches(st: St, ctl: &[u8], code: &[u8]) -> bool {
    if nvn2_ctl(ctl) {
        let got = nvn2_stage(ctl, code);
        got == Some(st) || (st == St::Hs && got == Some(St::Ms))
    } else {
        st == St::Cs || sph_stage(code) == Some(st)
    }
}

fn sdf_layout(d: &[u8], n: usize, label: &str) -> Res<SdfLayout> {
    // the number of stage records the layout finds, 0 when the file's offsets do not fit it
    let fits = |lay: &SdfLayout, check_stage: bool| -> usize {
        let (base, size, lens, at) = *lay;
        let Some(end) = size.checked_mul(n).and_then(|s| base.checked_add(s)) else {
            return 0;
        };
        if end > d.len() {
            return 0;
        }
        let mut found = 0;
        for i in 0..n {
            for (k, &st) in SDF_STAGES.iter().enumerate() {
                let Ok(o_u64) = u64le(d, base + size * i + 0x10 + 8 * k) else {
                    return 0;
                };
                if o_u64 == 0 {
                    continue;
                }
                let Ok(o) = usize::try_from(o_u64) else {
                    return 0;
                };
                found += 1;
                if o < end || o.saturating_add(at + 4) > d.len() || !eq_at(d, o + at, &CTL_MAGIC) {
                    return 0;
                }
                if check_stage {
                    if o.saturating_add(lens + 8) > d.len() {
                        return 0;
                    }
                    let (Ok(nctl), Ok(ncode)) = (u32le(d, o + lens), u32le(d, o + lens + 4)) else {
                        return 0;
                    };
                    let (nctl, ncode) = (nctl as usize, ncode as usize);
                    let Some(ctl_start) = o.checked_add(at) else {
                        return 0;
                    };
                    let Some(code_start) = ctl_start.checked_add(nctl) else {
                        return 0;
                    };
                    let Some(code_end) = code_start.checked_add(ncode) else {
                        return 0;
                    };
                    if code_end > d.len() {
                        return 0;
                    }
                    let (ctl, code) = (&d[ctl_start..code_start], &d[code_start..code_end]);
                    if !sdf_stage_matches(st, ctl, code) {
                        return 0;
                    }
                }
            }
        }
        found
    };
    let lay: Vec<_> = SDF_LAYOUTS.iter().filter(|l| fits(l, false) != 0).collect();
    if lay.len() > 1 {
        let narrowed: Vec<_> = lay.iter().map(|l| (fits(l, true), *l)).collect();
        let most = narrowed.iter().map(|x| x.0).max().unwrap_or(0);
        // Kunitsu-Gami's layout and Street Fighter 6's differ by the entry's length alone. They read a file of one entry alike (upstream takes the longest entry). In a file of two, the wrong
        // one may find the second entry empty, where upstream refuses the file: the layout that finds the most records is the file's
        let best: Vec<&SdfLayout> = narrowed
            .iter()
            .filter(|x| x.0 == most && most != 0)
            .map(|x| x.1)
            .collect();
        let alike = best
            .iter()
            .all(|l| (l.0, l.2, l.3) == (best[0].0, best[0].2, best[0].3));
        if let Some(l) = best.iter().max_by_key(|l| l.1)
            && (best.len() == 1 || (n == 1 && alike))
        {
            return Ok(**l);
        }
    }
    if lay.len() != 1 {
        red!(
            "{label}: the SDF entries fit {} of the {} known layouts",
            lay.len(),
            SDF_LAYOUTS.len()
        );
    }
    Ok(*lay[0])
}

/// `sdf_shaders(d, label)`: RE Engine shader definition ('SDF\0')
pub fn sdf_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    sdf_each(d, label, &mut |s| {
        out.push(s);
        Ok(())
    })?;
    Ok(out)
}

/// [`sdf_shaders`], one shader at a time: a definition names the same stage record in many of its variations
fn sdf_each(d: &[u8], label: &str, out: &mut dyn FnMut(Shader) -> Res<()>) -> Res<()> {
    field_ok(d, 4, 4, &format!("{label} SDF header"))?;
    let (ver, n) = (u16le(d, 4)?, u16le(d, 6)? as usize);
    if ver == 0 && n == 0 {
        return Ok(()); // an empty definition: 16 bytes, version 0, no entries
    }
    if ver != 1 {
        red!("{label}: SDF version {ver}");
    }
    if n == 0 {
        return Ok(());
    }
    let (base, size, lens, at) = sdf_layout(d, n, label)?;
    for i in 0..n {
        field_ok(
            d,
            base + size * i + 0x10,
            48,
            &format!("{label} SDF entry {i}"),
        )?;
        for (k, st0) in SDF_STAGES.iter().enumerate() {
            let o = u64le(d, base + size * i + 0x10 + 8 * k)? as usize;
            if o == 0 {
                continue;
            }
            let wh = format!("{label} SDF entry {i} {}", st0.short());
            field_ok(d, o + lens, 8, &wh)?;
            let (nctl, ncode) = (
                u32le(d, o + lens)? as usize,
                u32le(d, o + lens + 4)? as usize,
            );
            let b = span(d, o + at, nctl + ncode, &wh)?;
            let (ctl, code) = (&b[..nctl], &b[nctl..]);
            let mut st = *st0;
            let mut why = check(st, ctl, code)?.map(str::to_string);
            if why.is_none() && nvn2_ctl(ctl) {
                // NVN2: the stage from the control section or the SPH (nvn2_stage); PRAGMATA keeps its 1,407 mesh shaders in the hull slot
                let got = nvn2_stage(ctl, code);
                if got == Some(st) || (st == St::Hs && got == Some(St::Ms)) {
                    st = got.unwrap();
                } else {
                    why = Some(format!(
                        "the stage ({}) does not match the entry slot",
                        got.map(|s| s.short()).unwrap_or("None")
                    ));
                }
            } else if why.is_none() && st != St::Cs && sph_stage(code) != Some(st) {
                why = Some("the SPH stage does not match the entry slot".to_string());
            }
            if let Some(w) = why {
                red!("{label} SDF entry {i} {}: {w}", st.short());
            }
            out(Shader::new(format!("{label}#SDF#var{i}"), st, ctl, code))?;
        }
    }
    Ok(())
}

/// `ocio_shaders(d, label)`: RE Engine's OpenColorIO pipelines ('OCIO'): stage records found by scanning for NVN2 control sections whose record header names their length
pub fn ocio_shaders(cx: &Ctx<'_>, d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let (mut out, mut other) = (Vec::new(), 0usize);
    for c in find_all(d, &CTL_MAGIC) {
        // the record header's length: its lengths are at c - hl + 8 (the Python's `for hl in (0x58, 0x60)`, a `break` on the first that fits)
        let mut chosen: Option<(usize, &[u8], &[u8])> = None;
        for hl in [0x58usize, 0x60] {
            if c < hl {
                continue;
            }
            let (nctl, ncode) = (
                u32le(d, c - hl + 8)? as usize,
                u32le(d, c - hl + 12)? as usize,
            );
            let (ctl, code) = (at(d, c, nctl), at(d, c + nctl, ncode));
            if code.len() == ncode
                && nctl != 0
                && (!nvn2_ctl(ctl) || u32le(ctl, 0x44)? as usize == ncode)
            {
                chosen = Some((hl, ctl, code));
                break;
            }
        }
        let Some((hl, ctl, code)) = chosen else {
            continue;
        };
        if !nvn2_ctl(ctl) {
            other += 1;
            continue;
        }
        match nvn2_stage(ctl, code) {
            Some(st) => {
                if let Some(w) = check(st, ctl, code)? {
                    red!("{label} OCIO record @{:#x} {}: {w}", c - hl, st.short());
                }
                out.push(Shader::new(
                    format!("{label}#OCIO@{:x}", c - hl),
                    st,
                    ctl,
                    code,
                ));
            }
            // a record of no stage would end the split's key table with a None: the Python fails there
            None => red!("{label} OCIO record @{:#x}: no stage", c - hl),
        }
    }
    if other != 0 {
        cx.print(&format!("[RED] {label}: {other} control sections of a GPU other than NVN2 in an OCIO file are left out (no such file has been read yet)"));
    }
    Ok(out)
}

// ---- FromSoftware dvdbnd / BND4 / CGSB -------------------------------------------------------------------------------------------

pub const BND4: &[u8; 4] = b"BND4";
pub const CGSB: &[u8; 4] = b"CGSB";

fn undcx(d: &[u8], label: &str, oodle: Option<&dyn crate::oodle::OodleDecoder>) -> Res<Vec<u8>> {
    let (n, csz) = (u32be(d, 0x1c)? as usize, u32be(d, 0x20)? as usize);
    let method = at(d, 0x28, 4);
    if !eq_at(d, 0x44, b"DCA\0") || (method != b"DFLT" && method != b"KRAK") {
        red!("{label}: DCX method {method:?}: only DFLT and KRAK are known");
    }
    let body = at(d, 0x4c, csz);
    let out = if method == b"DFLT" {
        crate::inflate::zlib_decompress(body)
            .map_err(|e| Failure::Red(format!("zlib.error: {e}")))?
    } else {
        match oodle {
            Some(dec) => dec
                .decode(body, n, false)
                .map_err(|e| Failure::Red(format!("{label}: DCX KRAK Oodle: {e}")))?,
            None => unsupported!(
                "FromSoftware DCX KRAK (Oodle Kraken) container ({label}): requires an Oodle decoder"
            ),
        }
    };
    if out.len() != n {
        red!(
            "{label}: DCX holds {:#x} bytes, its header says {n:#x}",
            out.len()
        );
    }
    Ok(out)
}

/// `bnd4_members(d, label)`: FromSoftware's BND4 archive (ELDEN RING Tarnished Edition)
pub fn bnd4_members(d: &[u8], label: &str) -> Res<Vec<(String, Vec<u8>)>> {
    field_ok(d, 0x0c, 0x26, label)?;
    let cnt = u32le(d, 0x0c)? as usize;
    let hdr_sz = u64le(d, 0x10)? as usize;
    let ent_sz = u64le(d, 0x20)? as usize;
    let (uni, fmt) = (u8at(d, 0x30)?, u8at(d, 0x31)?);
    if (fmt != 0x54 && fmt != 0x74) || ent_sz != 0x24 {
        red!(
            "{label}: BND4 format {fmt:#x}, entry size {ent_sz:#x}: only formats 0x54 / 0x74 with 0x24-byte entries are known"
        );
    }
    if hdr_sz.saturating_add(cnt.saturating_mul(ent_sz)) > d.len() {
        red!("{label}: BND4 entry table past end");
    }
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let base = hdr_sz + ent_sz * i;
        let csz = u64le(d, base + 8)? as usize;
        let usz = u64le(d, base + 16)? as usize;
        let off = u32le(d, base + 24)? as usize;
        let nm = u32le(d, base + 32)? as usize;
        if csz != usz {
            red!("{label}: BND4 entry {i} is compressed ({csz:#x} of {usz:#x} bytes)");
        }
        if off.checked_add(csz).is_none_or(|e| e > d.len()) {
            red!(
                "{label}: BND4 entry {i} past end ({off:#x}+{csz:#x} > {:#x})",
                d.len()
            );
        }
        let name = if uni != 0 {
            let mut end = nm;
            while end + 1 < d.len() && (d[end] != 0 || d[end + 1] != 0) {
                end += 2;
            }
            let units: Vec<u16> = d[nm.min(d.len())..end.min(d.len())]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units).replace('\\', "/")
        } else {
            let end = find(d, &[0], nm).unwrap_or(d.len());
            String::from_utf8_lossy(sl(d, nm, end)).replace('\\', "/")
        };
        out.push((name, d[off..off + csz].to_vec()));
    }
    Ok(out)
}

/// `cgsb_shader(d, label)`: FromSoftware's Switch 2 shader container (ELDEN RING Tarnished Edition)
pub fn cgsb_shader(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    if d.len() < 0x68 || !starts(d, CGSB) {
        return Ok(vec![]);
    }
    let bom = u32le(d, 4)?;
    let nvn_off = u64le(d, 0x10)? as usize;
    if bom != 0x0011_2233
        || nvn_off.checked_add(0x50).is_none_or(|e| e > d.len())
        || !eq_at(d, nvn_off, b"NVN ")
    {
        red!("{label}: unsupported CGSB header");
    }
    let code_off = u64le(d, nvn_off + 0x10)? as usize;
    let code_sz = u64le(d, nvn_off + 0x18)? as usize;
    let ctl_off = u64le(d, nvn_off + 0x20)? as usize;
    let ctl_sz = u64le(d, nvn_off + 0x28)? as usize;
    let ctl = span(d, ctl_off, ctl_sz, label)?;
    let code = span(d, code_off, code_sz, label)?;
    if !nvn2_ctl(ctl) {
        red!("{label}: CGSB control section is not NVN2");
    }
    let Some(st) = nvn2_stage(ctl, code) else {
        red!("{label}: CGSB shader stage unknown");
    };
    if let Some(why) = check(st, ctl, code)? {
        red!("{label}: {why}");
    }
    Ok(vec![Shader::new(label.to_string(), st, ctl, code)])
}

/// `cgsb_scan(d, label)`: embedded CGSB NVN2 shaders in a code module
pub fn cgsb_scan(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    const SIG: &[u8; 8] = b"CGSB\x33\x22\x11\x00";
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(p) = find(d, SIG, pos) {
        pos = p + 4;
        if p + 0x68 > d.len() {
            break;
        }
        let nvn_off = u64le(d, p + 0x10)? as usize;
        if nvn_off != 0x18 || !eq_at(d, p + nvn_off, b"NVN ") {
            continue;
        }
        let code_off = u64le(d, p + nvn_off + 0x10)? as usize;
        let code_sz = u64le(d, p + nvn_off + 0x18)? as usize;
        let ctl_off = u64le(d, p + nvn_off + 0x20)? as usize;
        let ctl_sz = u64le(d, p + nvn_off + 0x28)? as usize;
        let end = code_off
            .saturating_add(code_sz)
            .max(ctl_off.saturating_add(ctl_sz));
        if end <= d.len() - p {
            out.extend(cgsb_shader(
                &d[p..p + end],
                &format!("{label}#CGSB@{p:#x}"),
            )?);
        }
    }
    Ok(out)
}

/// `dcx_bnd4_shaders(d, label, out)`: FromSoftware's Switch 2 shader bundles (`.shaderbnd.dcx`, `.shaderbdlebnd.dcx`)
pub fn dcx_bnd4_shaders(cx: &Ctx<'_>, d: &[u8], label: &str, out: &mut Vec<Shader>) -> Res<()> {
    let d = undcx(d, label, cx.oodle)?;
    if !starts(&d, BND4) {
        return Ok(());
    }
    for (nm, b) in bnd4_members(&d, label)? {
        if starts(&b, BND4) {
            for (snm, sb) in bnd4_members(&b, &format!("{label}/{nm}"))? {
                if starts(&sb, CGSB) {
                    out.extend(cgsb_shader(&sb, &format!("{label}/{nm}/{snm}"))?);
                } else if starts(&sb, &GLSLC_MAGIC) {
                    out.extend(glslc_shaders(
                        &sb,
                        &format!("{label}/{nm}/{snm}"),
                        true,
                        &[],
                    )?);
                }
            }
        } else if starts(&b, CGSB) {
            out.extend(cgsb_shader(&b, &format!("{label}/{nm}"))?);
        } else if starts(&b, &GLSLC_MAGIC) {
            out.extend(glslc_shaders(&b, &format!("{label}/{nm}"), true, &[])?);
        }
    }
    Ok(())
}

fn bnd3_members(d: &[u8], label: &str) -> Res<Vec<(String, Vec<u8>)>> {
    let (f, big) = (u8at(d, 12)?, u8at(d, 13)?);
    if (f != 0x5c && f != 0x7c) || big != 0 {
        red!(
            "{label}: BND3 format {f:#x}, big-endian {big}: only formats 0x5c and 0x7c, little-endian, are known"
        );
    }
    let mut out = Vec::new();
    for i in 0..i32le(d, 0x10)?.max(0) as usize {
        let b = 0x20 + 28 * i;
        // <B3xiQiIi: flags, 3 pad, i32 length, u64 offset, i32 id, u32 name offset, i32 unpacked length
        let (n, off, nm, usz) = (
            i32le(d, b + 4)?,
            u64le(d, b + 8)? as usize,
            u32le(d, b + 20)? as usize,
            i32le(d, b + 24)?,
        );
        if n != usz {
            red!("{label}: BND3 entry {i} is compressed ({n:#x} of {usz:#x} bytes)");
        }
        let e = match find(d, &[0], nm) {
            Some(e) => e,
            None => red!("ValueError: subsection not found"),
        };
        // Shift JIS paths: ASCII names decode as they are
        let name = String::from_utf8_lossy(&d[nm..e]).replace('\\', "/");
        let name = name
            .rsplit_once("/Source/")
            .map(|x| x.1.to_string())
            .unwrap_or(name);
        out.push((name, at(d, off, n.max(0) as usize).to_vec()));
    }
    Ok(out)
}

// ---- Monolith ARH ------------------------------------------------------------------------------------------------------------------

/// `arh_entries(d)`: Monolith ARH1/ARH2 index → (path, ARD offset, stored size)
pub fn arh_entries(d: &[u8]) -> Result<Vec<(String, u64, u64)>, String> {
    let err = |m: &str| Err(m.to_string());
    let rd = |o: usize| u32le(d, o).map_err(|e| e.to_string());
    if starts(d, b"arh2") {
        if d.len() < 16 {
            return err("ARH2: truncated header");
        }
        let (count, align) = (rd(4)? as usize, rd(8)? as u64);
        if align == 0 || align & (align - 1) != 0 {
            return err("ARH2: invalid file alignment");
        }
        if count > (d.len() - 16) / 16 {
            return err("ARH2: index table out of bounds");
        }
        let (mut out, mut off) = (Vec::new(), 0u64);
        for i in 0..count {
            let key = u64le(d, 16 + i * 16).map_err(|e| e.to_string())?;
            let size = rd(24 + i * 16)? as u64;
            if size != 0 {
                out.push((format!("/#{key:016x}"), off, size));
            }
            off += (size + align - 1) & !(align - 1);
        }
        return Ok(out);
    }
    if d.len() < 48 || !starts(d, b"arh1") {
        return Ok(vec![]);
    }
    let (count, so, sn, no, nn, fo, fn_, key) = (
        rd(8)? as usize,
        rd(12)? as usize,
        rd(16)? as usize,
        rd(20)? as usize,
        rd(24)? as usize,
        rd(28)? as usize,
        rd(32)? as usize,
        rd(36)?,
    );
    let oob = |o: usize, n: usize| o > d.len() || n > d.len() - o;
    if nn != count * 8 || oob(so, sn) || oob(no, nn) || oob(fo, fn_ * 24) {
        return err("ARH1: index table out of bounds");
    }
    let key = (key ^ 0xf3f3_5353).to_le_bytes();
    // the format encrypts whole u32 words; a final partial word stays plain
    let dec = |o: usize, n: usize| -> Vec<u8> {
        let mut v: Vec<u8> = d[o..o + (n & !3)]
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ key[i & 3])
            .collect();
        v.extend_from_slice(&d[o + (n & !3)..o + n]);
        v
    };
    let strings = dec(so, sn);
    let nodes: Vec<(i32, i32)> = dec(no, nn)
        .chunks(8)
        .map(|c| {
            (
                i32::from_le_bytes(c[..4].try_into().unwrap()),
                i32::from_le_bytes(c[4..8].try_into().unwrap()),
            )
        })
        .collect();
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    for (i, &(nxt, prev)) in nodes.iter().enumerate() {
        if nxt >= 0 || prev < 0 {
            continue;
        }
        let off = (-(nxt as i64)) as usize;
        let end = match strings
            .get(off..)
            .and_then(|s| s.iter().position(|&b| b == 0))
            .map(|p| p + off)
        {
            Some(e) if e + 5 <= strings.len() && strings[off..e].is_ascii() => e,
            _ => return err("ARH1: invalid path suffix"),
        };
        let fid = u32::from_le_bytes(strings[end + 1..end + 5].try_into().unwrap());
        let (mut prefix, mut cur, mut seen) = (Vec::new(), i, HashSet::new());
        while cur != 0 {
            if !seen.insert(cur) || cur >= nodes.len() {
                return err("ARH1: invalid path trie");
            }
            let parent = nodes[cur].1;
            if parent < 0 || parent as usize >= nodes.len() {
                return err("ARH1: invalid path parent");
            }
            let ch = cur as i64 ^ nodes[parent as usize].0 as i64;
            if !(0..128).contains(&ch) {
                return err("ARH1: invalid path character");
            }
            prefix.push(ch as u8);
            cur = parent as usize;
        }
        prefix.reverse();
        prefix.extend_from_slice(&strings[off..end]);
        names.insert(fid, String::from_utf8_lossy(&prefix).into_owned());
    }
    let mut out = Vec::new();
    for i in 0..fn_ {
        let (off, size, flags, fid) = (
            u64le(d, fo + i * 24).map_err(|e| e.to_string())?,
            rd(fo + i * 24 + 8)? as u64,
            rd(fo + i * 24 + 16)?,
            rd(fo + i * 24 + 20)?,
        );
        // HasXbc1Header (bit 1): stored size excludes the 48-byte wrapper
        if size != 0 {
            out.push((
                names
                    .get(&fid)
                    .cloned()
                    .unwrap_or_else(|| format!("#{fid}")),
                off,
                size + if flags & 2 != 0 { 48 } else { 0 },
            ));
        }
    }
    Ok(out)
}

// ---- planning --------------------------------------------------------------------------------------------------------------------

/// The jobs of the archives among `files`, in the Python's `plan_jobs` order (linkdata, [ea], kpka, trpfs, ue, bdt, smash_arc, pkz, cpk, [mvgl], d3cpk, casc, cra, zip, arh,
/// [frostbite], pdat, rpf, lspk; then kit, ttdat, falcom_pka); the bracketed ones are planned in split.rs and put at their place there ([`Plan::mvgl_at`], [`Plan::fb_at`])
pub fn plan(files: &[FileRef], log: &(dyn Fn(&str) + Sync)) -> Result<Plan, SplitError> {
    plan_env(
        files,
        log,
        &|f: &FileRef| f.rel.clone(),
        &PlanEnv::default(),
    )
}

/// [`plan`], `path_of` naming a file as the Python's messages do (the RomFS argument and the path below it: the Unreal pak reader's), with what [`PlanEnv`] gives the planners
pub fn plan_env(
    files: &[FileRef],
    log: &(dyn Fn(&str) + Sync),
    path_of: &dyn Fn(&FileRef) -> String,
    env: &PlanEnv<'_>,
) -> Result<Plan, SplitError> {
    let mut jobs: Vec<Special> = Vec::new();
    let mut taken: HashSet<(usize, String)> = HashSet::new();
    let key = |f: &FileRef| (f.root, f.rel.clone());

    // linkdata_jobs: a LINKDATA archive's index (32-byte entries {u64 offset, u64 inflated length, u64 stored length, u64 compressed}) split into ranges of about equal stored size
    for f in files {
        let base = f.rel.rsplit('/').next().unwrap_or(&f.rel);
        let dir = &f.rel[..f.rel.len() - base.len()];
        let idx_name = if base == "DATA1.bin" {
            Some("DATA0.bin".to_string())
        } else if base == "LINKDATA.BIN" {
            Some("LINKDATA.IDX".to_string())
        } else if base.starts_with("LD_") && base.ends_with(".BIN") {
            Some(format!("LI_{}.IDX", &base[3..base.len() - 4]))
        } else {
            None
        };
        let Some(idx_name) = idx_name else { continue };
        let Some(il) = files
            .iter()
            .find(|x| x.root == f.root && x.rel == format!("{dir}{idx_name}"))
        else {
            continue;
        };
        let n = (il.loc.len() / 32) as usize;
        let step = f.loc.len() as f64 / PARTS as f64;
        let raw = il.loc.open().and_then(|s| s.read(0, n * 32)).map_err(io)?;
        // `read` clamps to what the file holds (a truncated image, a file cut after it was listed): fewer bytes than the length said is a damaged index, as `struct.unpack_from` raises in the Python
        if raw.len() < n * 32 {
            return Err(SplitError::Input(format!(
                "{}: the index holds {} bytes, {} short of the {} its length says",
                il.rel,
                raw.len(),
                n * 32 - raw.len(),
                n * 32
            )));
        }
        let first = |i: usize| u64::from_le_bytes(raw[32 * i..32 * i + 8].try_into().unwrap());
        let (mut lo, mut njobs) = (0usize, 0usize);
        for i in 1..=n {
            if i == n || first(i) as f64 >= (njobs + 1) as f64 * step {
                jobs.push(Special::Linkdata(f.clone(), il.clone(), lo, i));
                njobs += 1;
                lo = i;
            }
        }
        if njobs > 0 {
            taken.insert(key(f)); // `not linkdata_jobs(p, r)`: an empty list leaves the file in the plain list
        }
    }

    // kpka_jobs: the game reads its PAKs as one view: a path in a later patch PAK replaces the same path hash in earlier ones
    let mut paks: Vec<(&FileRef, Vec<KEntry>)> = Vec::new();
    // 2b67b381 (kpka.jobs): the PAKs are read once, in rel order (a stable sort, as `sorted`), so the first damaged one in that order is the one that ends the split
    let mut by_rel: Vec<&FileRef> = files.iter().filter(|f| f.rel.ends_with(".pak")).collect();
    by_rel.sort_by(|a, b| a.rel.cmp(&b.rel));
    for f in by_rel {
        {
            let src = f.loc.open().map_err(io)?;
            if let Some(e) =
                kpka_entries(&src).map_err(|m| SplitError::Red(format!("{}: {m}", f.rel)))?
            {
                paks.push((f, e));
            }
        }
    }
    if !paks.is_empty() {
        let mut order: Vec<usize> = (0..paks.len()).collect();
        order.sort_by(|&a, &b| paks[a].0.rel.cmp(&paks[b].0.rel));
        let mut view: BTreeMap<u64, (usize, KEntry)> = BTreeMap::new();
        for &pi in &order {
            for e in &paks[pi].1 {
                view.insert(e.0, (pi, *e));
            }
        }
        let mut items: Vec<(usize, KEntry)> = view.into_values().collect();
        items.sort_by(|a, b| (&paks[a.0].0.rel, a.1.1).cmp(&(&paks[b.0].0.rel, b.1.1)));
        let total: i64 = items.iter().map(|x| x.1.2).sum();
        let step = total as f64 / PARTS as f64;
        let (mut cur, mut size): (Vec<(usize, Vec<KEntry>)>, i64) = (Vec::new(), 0);
        let flush = |cur: &mut Vec<(usize, Vec<KEntry>)>, jobs: &mut Vec<Special>| {
            for (pi, es) in cur.drain(..) {
                jobs.push(Special::Kpka(paks[pi].0.clone(), es));
            }
        };
        for (pi, e) in items {
            match cur.iter_mut().find(|(p, _)| *p == pi) {
                Some((_, v)) => v.push(e),
                None => cur.push((pi, vec![e])),
            }
            size += e.2;
            if size as f64 >= step {
                flush(&mut cur, &mut jobs);
                size = 0;
            }
        }
        flush(&mut cur, &mut jobs);
        for (f, _) in &paks {
            taken.insert(key(f));
        }
    }

    // trpfs_jobs (after kpka_jobs): Game Freak's Trinity packs, data.trpfs read through data.trpfd
    {
        let (tr, tr_taken) = crate::trinity::plan(files, log)?;
        jobs.extend(tr.into_iter().map(Special::Trinity));
        taken.extend(tr_taken);
    }

    // ue_legacy_jobs (after kpka_jobs and trpfs_jobs, before bdt_jobs, as the Python plans them): Unreal paks with inline shaders
    {
        let (ue, ue_taken) = crate::uepak::legacy_jobs(files, path_of, log, env.mains)?;
        jobs.extend(ue.into_iter().map(Special::Ue));
        taken.extend(ue_taken);
    }

    // bdt_jobs: the entries of every dvdbnd archive by its .bhd5 index
    for f in files {
        if !f.rel.ends_with(".bdt") {
            continue;
        }
        let idx = format!("{}.bhd5", &f.rel[..f.rel.len() - 4]);
        let Some(il) = files.iter().find(|x| x.root == f.root && x.rel == idx) else {
            continue;
        };
        let d = il.loc.open().and_then(|s| s.read_all()).map_err(io)?;
        if !starts(&d, b"BHD5\xff") {
            return Err(SplitError::Red(format!(
                "{idx}: not a little-endian BHD5 index"
            )));
        }
        let rd = |r: Res<u64>| r.map_err(|e| SplitError::Red(e.to_string()));
        let (nb, tab) = (
            u32le(&d, 0x10).map_err(|e| SplitError::Red(e.to_string()))? as usize,
            rd(u64le(&d, 0x18))? as usize,
        );
        let mut ents: Vec<(u32, u64, u64)> = Vec::new();
        for i in 0..nb {
            let (n, at_) = (
                u32le(&d, tab + 16 * i).map_err(|e| SplitError::Red(e.to_string()))? as usize,
                rd(u64le(&d, tab + 16 * i + 8))? as usize,
            );
            for k in 0..n {
                let o = at_ + 16 * k;
                if o + 16 > d.len() {
                    break; // iter_unpack over a short slice drops the tail
                }
                ents.push((
                    u32le(&d, o).unwrap(),
                    u32le(&d, o + 4).unwrap() as u64,
                    u64le(&d, o + 8).unwrap(),
                ));
            }
        }
        taken.insert(key(f));
        ents.sort_by_key(|e| e.2);
        // the entries are (hash, size, offset) in the index; the job keeps (hash, offset, size)
        let ents: Vec<(u32, u64, u64)> = ents
            .into_iter()
            .map(|(h, size, off)| (h, off, size))
            .collect();
        for c in chunk_by(&ents, |e| e.2, PARTS) {
            jobs.push(Special::Bdt(f.clone(), c));
        }
    }

    // smash_arc_jobs (after bdt_jobs, before pkz_jobs): Super Smash Bros. Ultimate's data.arc, its current files in ranges
    {
        let (arc, arc_taken) = crate::smash_arc::plan(files, env.zstd, path_of)?;
        jobs.extend(arc.into_iter().map(Special::SmashArc));
        taken.extend(arc_taken);
    }

    // pkz_jobs
    for f in files {
        if !f.rel.ends_with(".pkz") {
            continue;
        }
        let src = f.loc.open().map_err(io)?;
        let h = src.read(0, 0x20).map_err(io)?;
        if !starts(&h, b"pkzl") {
            continue;
        }
        let w = |o: usize| u32le(&h, o).map_err(|e| SplitError::Red(e.to_string()));
        let (ver, n, eo, nl) = (w(4)?, w(16)? as usize, w(20)? as u64, w(24)? as usize);
        if ver != 0x10000 && ver != 0x20000 {
            return Err(SplitError::Red(format!(
                "/{}: PKZ version {ver:#x}: only 0x10000 and 0x20000 are known",
                f.rel
            )));
        }
        let t = src.read(eo, 0x20 * n + nl).map_err(io)?;
        let nm = |o: usize| -> Result<String, SplitError> {
            let s = 0x20 * n + o;
            let e = find(&t, &[0], s)
                .ok_or_else(|| SplitError::Red("ValueError: subsection not found".into()))?;
            Ok(String::from_utf8_lossy(&t[s..e]).into_owned())
        };
        let mut ents = Vec::new();
        for i in 0..n {
            let c = t
                .get(0x20 * i..0x20 * i + 0x20)
                .ok_or_else(|| SplitError::Red("struct.error: PKZ entry table".into()))?;
            let (a, b) = (
                u32::from_le_bytes(c[..4].try_into().unwrap()) as usize,
                u32::from_le_bytes(c[4..8].try_into().unwrap()) as usize,
            );
            let (usz, off, csz) = (
                u64::from_le_bytes(c[8..16].try_into().unwrap()),
                u64::from_le_bytes(c[16..24].try_into().unwrap()),
                u64::from_le_bytes(c[24..32].try_into().unwrap()),
            );
            ents.push((nm(a)?, nm(b)?, off, csz, usz));
        }
        taken.insert(key(f));
        let total: u64 = ents.iter().map(|e| e.3).sum();
        let step = (total as f64 / PARTS as f64).max(0.0);
        let (mut cur, mut size) = (Vec::new(), 0u64);
        for e in ents {
            size += e.3;
            cur.push(e);
            if size as f64 >= step {
                jobs.push(Special::Pkz(f.clone(), std::mem::take(&mut cur)));
                size = 0;
            }
        }
        if !cur.is_empty() {
            jobs.push(Special::Pkz(f.clone(), cur));
        }
    }

    // cpk_jobs; mvgl_jobs go here (split.rs); then d3cpk_jobs (cpk.rs), casc_jobs and cra_jobs
    let mvgl_at;
    {
        let (cj, ct) = crate::cpk::cpk_jobs(files, path_of, log)?;
        jobs.extend(cj.into_iter().map(Special::Cpk));
        taken.extend(ct);
        mvgl_at = jobs.len();
        let (dj, dt) = crate::cpk::d3cpk_jobs(files)?;
        jobs.extend(dj.into_iter().map(Special::D3));
        taken.extend(dt);
        let (cj, ct) = crate::casc::plan(files, log, path_of)?;
        jobs.extend(cj.into_iter().map(Special::Casc));
        taken.extend(ct);
        let (rj, rt) = crate::cra::plan(files, env.nro_dir)?;
        jobs.extend(rj.into_iter().map(Special::Cra));
        taken.extend(rt);
    }

    // zip_jobs
    let mut zs: Vec<(&FileRef, Vec<ZipEntry>)> = Vec::new();
    for f in files {
        let h = head(f, 4);
        if h != b"PK\x03\x04" && h != b"VZIP" {
            continue;
        }
        let src = f.loc.open().map_err(io)?;
        match zip_entries(&src) {
            Ok(es) => {
                // Preserve exact last-entry-wins semantics for duplicate names, in original order.
                let mut last_idx: std::collections::HashMap<&str, usize> =
                    std::collections::HashMap::with_capacity(es.len());
                for (i, e) in es.iter().enumerate() {
                    if !e.name.ends_with('/') {
                        last_idx.insert(e.name.as_str(), i);
                    }
                }
                let resolved: Vec<ZipEntry> = es
                    .iter()
                    .filter(|e| !e.name.ends_with('/'))
                    .map(|e| es[last_idx[e.name.as_str()]].clone())
                    .collect();
                zs.push((f, resolved));
            }
            Err(e) => log(&format!(
                "[RED] /{}: the zip cannot be read ({e}); scanned as one file",
                f.rel
            )),
        }
    }
    // Saber's games keep every shader in .sdc caches; their other .pak ZIPs hold tens of gigabytes of textures and geometry (68 GB in SnowRunner for Switch 2), not to be read for nothing
    // (nxnative a868b5c0)
    if zs
        .iter()
        .any(|z| z.1.iter().any(|e| saber_sdc_kind(&e.name).is_some()))
    {
        for (f, es) in &mut zs {
            taken.insert(key(f));
            es.retain(|e| e.name.to_lowercase().ends_with(".sdc"));
        }
    }
    if !zs.is_empty() {
        let total: u64 = zs.iter().flat_map(|z| z.1.iter().map(|e| e.size)).sum();
        let step = total as f64 / PARTS as f64;
        for (f, es) in &zs {
            let (mut cur, mut size) = (Vec::new(), 0u64);
            for e in es {
                cur.push(e.clone());
                size += e.size;
                if size as f64 >= step {
                    jobs.push(Special::Zip((*f).clone(), std::mem::take(&mut cur)));
                    size = 0;
                }
            }
            if !cur.is_empty() {
                jobs.push(Special::Zip((*f).clone(), cur));
            }
            taken.insert(key(f));
        }
    }

    // arh_jobs
    for f in files {
        if !f.rel.ends_with(".arh") {
            continue;
        }
        let d = f.loc.open().and_then(|s| s.read_all()).map_err(io)?;
        if !starts(&d, b"arh1") && !starts(&d, b"arh2") {
            continue;
        }
        let ard_rel = format!("{}.ard", &f.rel[..f.rel.len() - 4]);
        let Some(ard) = files.iter().find(|x| x.root == f.root && x.rel == ard_rel) else {
            return Err(SplitError::Red(format!(
                "{}: ARH index has no ARD data file",
                f.rel
            )));
        };
        let entries = arh_entries(&d).map_err(SplitError::Red)?;
        let length = ard.loc.len();
        if entries
            .iter()
            .any(|(_, o, n)| *o > length || *n > length - *o)
        {
            return Err(SplitError::Red(format!(
                "{}: ARD entry out of bounds",
                f.rel
            )));
        }
        let step = entries.len().div_ceil(PARTS as usize).max(1);
        for c in entries.chunks(step) {
            jobs.push(Special::Arh(ard.clone(), c.to_vec()));
        }
        taken.insert(key(f));
        taken.insert(key(ard));
    }

    // frostbite_jobs go here (split.rs); then forge_jobs (48781edc, c22289c0), pdat_jobs, rpf_jobs, lspk_jobs; kit_jobs, ttdat_jobs and falcom_pka_jobs follow in split.rs
    let fb_at = jobs.len();
    {
        let (fj, ft) = crate::forge::plan(files);
        jobs.extend(fj.into_iter().map(Special::Forge));
        taken.extend(ft);
        let (pj, pt) = crate::pdat::plan(files);
        jobs.extend(pj.into_iter().map(Special::Pdat));
        taken.extend(pt);
        let mains: Vec<&std::path::Path> = env.mains.iter().map(|m| m.as_path()).collect();
        let (rj, rt) = crate::rpf6::plan(files, &mains, path_of)?;
        jobs.extend(rj.into_iter().map(Special::Rpf));
        taken.extend(rt);
        let (lj, lt) = crate::lspk::plan(files, path_of);
        jobs.extend(lj.into_iter().map(Special::Lspk));
        taken.extend(lt);
    }
    // Koei Tecmo RDB (IDRK / PDRK): chunk large archives so each job stays in bounded RAM and streams straight into Spill
    const IDRK_CHUNK_BYTES: u64 = 8 << 20;
    const IDRK_CHUNK_ENTRIES: usize = 64;
    for f in files {
        if taken.contains(&key(f)) || f.loc.len() < (1 << 20) {
            continue;
        }
        let Ok(src) = f.loc.open() else { continue };
        let Ok(head) = src.read(0, 8) else { continue };
        if head.as_slice() != IDRK && head.as_slice() != PDRK {
            continue;
        }
        let Ok(entries) = crate::archive::idrk_shader_entries(&src) else {
            continue;
        };
        if entries.is_empty() {
            // Every entry was a known non-shader KTGL asset: claim the archive so the fallback scanner skips it too.
            taken.insert(key(f));
            continue;
        }
        if entries.len() <= 1 {
            continue;
        }
        let mut cur: Vec<(u64, u64, u32)> = Vec::new();
        let mut cur_bytes: u64 = 0;
        for e in entries {
            let sz = e.1.saturating_sub(e.0);
            if !cur.is_empty()
                && (cur.len() >= IDRK_CHUNK_ENTRIES
                    || cur_bytes.saturating_add(sz) > IDRK_CHUNK_BYTES)
            {
                jobs.push(Special::Idrk(f.clone(), std::mem::take(&mut cur)));
                cur_bytes = 0;
            }
            cur.push(e);
            cur_bytes = cur_bytes.saturating_add(sz);
        }
        if !cur.is_empty() {
            jobs.push(Special::Idrk(f.clone(), cur));
        }
        taken.insert(key(f));
    }
    Ok(Plan {
        jobs,
        taken,
        mvgl_at,
        fb_at,
    })
}

// ---- running a job -------------------------------------------------------------------------------------------------------------------

/// `scan_file(args)` of a special job: an unreadable member ends the job, not the split; an unsupported one ends the split
pub fn scan_special(cx: &Ctx<'_>, job: &Special) -> Result<FileResult, String> {
    crate::falcom::left_out(cx, &job.file().rel, run(cx, job))
}

/// the result of one special job (`scan_file_in` with a job tag): the shaders of its members, as one file's result named after the archive
pub fn run(cx: &Ctx<'_>, job: &Special) -> Result<FileResult, Failure> {
    if let Special::Ue(j) = job {
        // `lost or trees`: the packages that did not read are counted, the shaders of the others kept
        let mut out = Vec::new();
        let lost = crate::uepak::legacy_shaders(cx, j, &mut out)?;
        let mut r = finish(cx, &j.file.rel, out, std::iter::empty(), Trees::new())?;
        if let Some((why, count)) = lost {
            r.extra = crate::scan_types::Extra::Unreadable { why, count };
        }
        return Ok(r);
    }
    if let Special::Cpk(j) = job {
        // ca4ffed4: the Unity files' pass-input covers, the trees the bundles carry, and the entries that wait for a borrowed tree (`DeferredUnity`)
        let f = crate::cpk::cpk_shaders(cx, j)?;
        let mut r = finish(cx, &j.file.rel, f.shaders, f.covers, Trees::new())?;
        r.extra = if f.deferred.is_empty() {
            crate::scan_types::Extra::Trees(f.trees)
        } else {
            crate::scan_types::Extra::Defer(f.trees, Some(f.deferred))
        };
        return Ok(r);
    }
    if let Special::D3(j) = job {
        let out = crate::cpk::d3cpk_shaders(cx, j)?;
        return finish(cx, &j.file.rel, out, std::iter::empty(), Trees::new());
    }
    if let Special::Idrk(f, entries) = job {
        let src = f
            .loc
            .open()
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        let label = format!("/{}", f.rel);
        let mut out = Vec::new();
        idrk_entries_shaders(&src, entries, &label, &mut out)?;
        return finish(cx, &f.rel, out, std::iter::empty(), Trees::new());
    }
    let (f, found) = match job {
        Special::Zip(f, ents) => {
            let src = f
                .loc
                .open()
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            let viper = src.read(0, 4).ok().as_deref() == Some(b"VZIP");
            let mut out = Vec::new();
            for e in ents {
                let nm = &e.name;
                if e.method == OODLE_METHOD && is_media(nm) {
                    continue;
                }
                let d = zip_member_viper(&src, std::slice::from_ref(e), nm, viper, cx.oodle)?;
                let label = format!("/{}/{nm}", f.rel);
                if let Some(kind) = saber_sdc_kind(nm) {
                    out.extend(crate::saber::saber_sdc_shaders(&d, &label, kind)?);
                    continue;
                }
                let n = out.len();
                scan_blob(cx, &d, &label, &mut out, 0, None)?;
                if out.len() == n && !starts(&d, b"MSHD") && contains(&d, &GLSLC_MAGIC) {
                    out.extend(glslc_shaders(&d, &label, false, &[])?);
                }
            }
            (f, out)
        }
        Special::Kpka(f, ents) => {
            let src = f
                .loc
                .open()
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            let blocks = kpka_blocks(&src)?;
            let mut out = Gather::new(cx);
            for e in ents {
                if e.3 < 0x10 {
                    continue;
                }
                let h = kpka_data(cx, &src, e, Some(4), &blocks)?;
                let label = format!("/{}#{:016x}", f.rel, e.0);
                if h == b"SDF\0" {
                    let d = kpka_data(cx, &src, e, None, &blocks)?;
                    sdf_each(&d, &label, &mut |s| out.push(s))?;
                } else if h == b"OCIO" {
                    let d = kpka_data(cx, &src, e, None, &blocks)?;
                    for s in ocio_shaders(cx, &d, &label)? {
                        out.push(s)?;
                    }
                }
            }
            return Ok(out.finish(&f.rel));
        }
        Special::Bdt(f, ents) => {
            let src = f
                .loc
                .open()
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            let mut out = Vec::new();
            for (h, off, n) in ents {
                let label = format!("/{}#{h:08x}", f.rel);
                let mut d = src
                    .read(*off, *n as usize)
                    .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
                if starts(&d, b"DCX\0") {
                    d = undcx(&d, &label, cx.oodle)?;
                }
                if !starts(&d, b"BND3") || !contains(&d, &GLSLC_MAGIC) {
                    continue; // the game's other BND3 archives use other formats (0x78) and hold no shaders
                }
                for (nm, b) in bnd3_members(&d, &label)? {
                    if starts(&b, &GLSLC_MAGIC) {
                        out.extend(glslc_shaders(&b, &format!("{label}/{nm}"), true, &[])?);
                    }
                }
            }
            (f, out)
        }
        Special::Pkz(f, ents) => {
            let src = f
                .loc
                .open()
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            let mut out = Vec::new();
            for (name, comp, off, csz, usz) in ents {
                let c = src
                    .read(*off, *csz as usize)
                    .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
                let d: Vec<u8> = match comp.as_str() {
                    "None" => c,
                    "OodleKraken" => match cx.oodle {
                        Some(dec) => dec
                            .decode(&c, *usz as usize, false)
                            .map_err(|e| Failure::Red(format!("/{}/{name} Oodle: {e}", f.rel)))?,
                        None => unsupported!(
                            "Oodle Kraken (PKZ entry /{}/{name}: the game's own decoder in the Mac host)",
                            f.rel
                        ),
                    },
                    "ZStandard" => cx
                        .zstd
                        .decompress(&c, None, None)
                        .map_err(|e| Failure::Red(format!("ZstdError: {e}")))?,
                    other => red!("/{}/{name}: compression {other:?} is not known", f.rel),
                };
                if d.len() as u64 != *usz {
                    red!(
                        "/{}/{name}: {} bytes decoded, the entry says {usz}",
                        f.rel,
                        d.len()
                    );
                }
                scan_blob(cx, &d, &format!("/{}/{name}", f.rel), &mut out, 0, None)?;
            }
            (f, out)
        }
        Special::Linkdata(f, il, lo, hi) => {
            let io = |e: std::io::Error| Failure::Red(format!("OSError: {e}"));
            let idx = il.loc.open().and_then(|s| s.read_all()).map_err(io)?;
            let src = f.loc.open().map_err(io)?;
            let mut out = Vec::new();
            for i in *lo..*hi {
                let (off, n, stored, comp) = (
                    u64le(&idx, i * 32)?,
                    u64le(&idx, i * 32 + 8)?,
                    u64le(&idx, i * 32 + 16)?,
                    u64le(&idx, i * 32 + 24)?,
                );
                if n != 0 {
                    let d = src
                        .read(off, if comp != 0 { stored } else { n } as usize)
                        .map_err(io)?;
                    kt_shaders(cx, &d, &format!("/{}#{i}", f.rel), &mut out)?;
                }
            }
            (f, out)
        }
        Special::Arh(f, ents) => {
            let src = f
                .loc
                .open()
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            let mut out = Vec::new();
            for (name, off, size) in ents {
                let d = src
                    .read(*off, *size as usize)
                    .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
                monolith_shaders(cx, &d, &format!("/{}{name}", f.rel), &mut out, 0)?;
            }
            (f, out)
        }
        Special::Trinity(j) => (&j.file, crate::trinity::shaders(cx, j)?),
        Special::SmashArc(j) => (&j.file, crate::smash_arc::shaders(cx, j)?),
        Special::Casc(j) => (&j.file, crate::casc::shaders(cx, j)?),
        Special::Cra(j) => (&j.file, crate::cra::shaders(cx, j)?),
        Special::Pdat(j) => (&j.file, crate::pdat::shaders(cx, j)?),
        Special::Rpf(j) => (&j.file, crate::rpf6::shaders(cx, j)?),
        Special::Lspk(j) => (&j.file, crate::lspk::shaders(cx, j)?),
        Special::Forge(j) => (&j.file, crate::forge::shaders(cx, j)?),
        Special::Ue(_) | Special::Cpk(_) | Special::D3(_) | Special::Idrk(_, _) => {
            red!("an Unreal pak or CPK job reached the archive readers") // handled above
        }
    };
    // the arh job is named after its ARD: `rel[:-4] + '.ard'` is the file's own rel here
    finish(cx, &f.rel, found, std::iter::empty(), Trees::new())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bethesda::testkit::nvn2;
    use std::io::Write;

    fn zlib(d: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(d).unwrap();
        z.finish().unwrap()
    }

    type Program = (Vec<u8>, Vec<u8>);

    /// An SDF file of this layout: its entries' stages (slot, program), each record with its lengths and its control section where the layout has them (`test_kpka.py`'s `sdf`)
    fn sdf(lay: SdfLayout, entries: &[Vec<(usize, Program)>]) -> Vec<u8> {
        let (base, size, lens, at) = lay;
        let mut d = b"SDF\0\x01\0".to_vec();
        d.extend((entries.len() as u16).to_le_bytes());
        d.resize(base + size * entries.len(), 0);
        for (i, stages) in entries.iter().enumerate() {
            for (slot, (ctl, code)) in stages {
                let (o, off) = (base + size * i + 0x10 + 8 * slot, d.len() as u64);
                d[o..o + 8].copy_from_slice(&off.to_le_bytes());
                d.resize(d.len() + lens, 0);
                d.extend((ctl.len() as u32).to_le_bytes());
                d.extend((code.len() as u32).to_le_bytes());
                d.resize(off as usize + at, 0);
                d.extend(ctl);
                d.extend(code);
            }
        }
        d
    }

    #[test]
    fn every_sdf_layout_is_read() {
        let p = |seed, st| nvn2(seed, st, 0x100, 0x80);
        for (k, lay) in SDF_LAYOUTS.into_iter().enumerate() {
            let one = sdf(lay, &[vec![(0, p(301, St::Vs)), (4, p(303, St::Ps))]]);
            let got = sdf_shaders(&one, "/x.sdf").unwrap();
            let st: Vec<St> = got.iter().map(|s| s.st).collect();
            assert_eq!(st, [St::Vs, St::Ps], "layout {k}");
            // (Street Fighter 6's layout and Kunitsu-Gami's both read a file of one entry of the second: the second is taken)
            assert_eq!(sdf_layout(&one, 1, "x").unwrap(), lay, "layout {k}");
            let cs = vec![(5, p(305, St::Cs))];
            assert_eq!(
                sdf_layout(&sdf(lay, std::slice::from_ref(&cs)), 1, "x").unwrap(),
                lay,
                "layout {k}"
            );
            // two entries of a compute program each: the second is empty for the layout whose entries are 8 bytes shorter
            let two = sdf(lay, &[cs, vec![(5, p(307, St::Cs))]]);
            assert_eq!(sdf_layout(&two, 2, "x").unwrap(), lay, "layout {k}");
            assert_eq!(sdf_shaders(&two, "/x.sdf").unwrap().len(), 2, "layout {k}");
            // cut anywhere: refused, never a panic nor a shader that is not whole
            for n in 0..two.len() {
                let got = sdf_shaders(&two[..n], "x").unwrap_or_default();
                assert!(got.len() < 2, "layout {k}, {n} bytes");
                assert!(got.iter().all(|s| s.code.len() == 0x80), "layout {k}, {n}");
            }
        }
    }

    fn with_cx(f: impl FnOnce(&Ctx<'_>)) {
        let (rules, trees, dicts, files) = (
            KeyRules::default(),
            Trees::new(),
            Default::default(),
            crate::split::FileIndex::empty(),
        );
        f(&Ctx {
            rules: &rules,
            zstd: &crate::zstd::Ruzstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &|_| {},
            files: &files,
            oodle: None,
            bahs_var: Default::default(),
            target_nvn2: None,
        });
    }

    /// a source that counts what is read of it
    struct Counted<'a>(&'a [u8], std::sync::atomic::AtomicUsize);
    impl Source for Counted<'_> {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = crate::source::MemSource(self.0).read_at(off, buf)?;
            self.1.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
            Ok(n)
        }
    }

    /// The first bytes of an entry cost its first block, not the entry (a film, in a PAK of 65 GB)
    #[test]
    fn a_pak_entry_is_not_read_whole_for_its_first_bytes() {
        let big: Vec<u8> = crate::bethesda::testkit::lcg(5, 3 << 20);
        let deflate = {
            let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(&big).unwrap();
            z.finish().unwrap()
        };
        let zstd = zstd::bulk::compress(&big, 1).unwrap();
        with_cx(|cx| {
            for (attr, d) in [(0, &big), (1, &deflate), (2, &zstd)] {
                let src = Counted(d, Default::default());
                let n = d.len() as i64;
                let e: KEntry = (1, 0, n, big.len() as i64, attr);
                let head = kpka_data(cx, &src, &e, Some(4), &None).unwrap();
                assert_eq!(head, big[..4], "compression {attr}");
                let read = src.1.load(std::sync::atomic::Ordering::Relaxed);
                assert!(read < 200 << 10, "compression {attr}: {read} bytes");
                assert_eq!(kpka_data(cx, &src, &e, None, &None).unwrap(), big);
            }
        });
    }

    pub(crate) fn make_cgsb(ctl: &[u8], code: &[u8]) -> Vec<u8> {
        let nvn_off = 0x18usize;
        let code_off = nvn_off + 0x50;
        let ctl_off = code_off + code.len();
        let mut d = vec![0u8; ctl_off + ctl.len()];
        d[0..4].copy_from_slice(CGSB);
        d[4..8].copy_from_slice(&0x0011_2233u32.to_le_bytes());
        d[0x10..0x18].copy_from_slice(&(nvn_off as u64).to_le_bytes());
        d[nvn_off..nvn_off + 4].copy_from_slice(b"NVN ");
        d[nvn_off + 0x10..nvn_off + 0x18].copy_from_slice(&(code_off as u64).to_le_bytes());
        d[nvn_off + 0x18..nvn_off + 0x20].copy_from_slice(&(code.len() as u64).to_le_bytes());
        d[nvn_off + 0x20..nvn_off + 0x28].copy_from_slice(&(ctl_off as u64).to_le_bytes());
        d[nvn_off + 0x28..nvn_off + 0x30].copy_from_slice(&(ctl.len() as u64).to_le_bytes());
        d[code_off..code_off + code.len()].copy_from_slice(code);
        d[ctl_off..ctl_off + ctl.len()].copy_from_slice(ctl);
        d
    }

    pub(crate) fn make_bnd4(entries: &[(&str, &[u8])], unicode: bool) -> Vec<u8> {
        let hdr_sz = 0x40usize;
        let ent_sz = 0x24usize;
        let mut names_blob = Vec::new();
        let mut name_offs = Vec::new();
        for (nm, _) in entries {
            name_offs.push(hdr_sz + entries.len() * ent_sz + names_blob.len());
            if unicode {
                for u in nm.encode_utf16() {
                    names_blob.extend_from_slice(&u.to_le_bytes());
                }
                names_blob.extend_from_slice(&[0, 0]);
            } else {
                names_blob.extend_from_slice(nm.as_bytes());
                names_blob.push(0);
            }
        }
        let data_start = hdr_sz + entries.len() * ent_sz + names_blob.len();
        let mut data_blob = Vec::new();
        let mut data_offs = Vec::new();
        for (_, body) in entries {
            data_offs.push(data_start + data_blob.len());
            data_blob.extend_from_slice(body);
        }
        let mut out = vec![0u8; hdr_sz];
        out[0..4].copy_from_slice(BND4);
        out[0x0c..0x10].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        out[0x10..0x18].copy_from_slice(&(hdr_sz as u64).to_le_bytes());
        out[0x20..0x28].copy_from_slice(&(ent_sz as u64).to_le_bytes());
        out[0x28..0x30].copy_from_slice(&(data_start as u64).to_le_bytes());
        out[0x30] = unicode as u8;
        out[0x31] = 0x74;
        for (i, (_, body)) in entries.iter().enumerate() {
            let mut e = vec![0u8; ent_sz];
            let sz = body.len() as u64;
            e[8..16].copy_from_slice(&sz.to_le_bytes());
            e[16..24].copy_from_slice(&sz.to_le_bytes());
            e[24..28].copy_from_slice(&(data_offs[i] as u32).to_le_bytes());
            e[32..36].copy_from_slice(&(name_offs[i] as u32).to_le_bytes());
            out.extend_from_slice(&e);
        }
        out.extend_from_slice(&names_blob);
        out.extend_from_slice(&data_blob);
        out
    }

    pub(crate) fn make_dcx_dflt(raw: &[u8]) -> Vec<u8> {
        let z = zlib(raw);
        let mut d = vec![0u8; 0x4c];
        d[0..4].copy_from_slice(b"DCX\0");
        d[0x18..0x1c].copy_from_slice(b"DCS\0");
        d[0x1c..0x20].copy_from_slice(&(raw.len() as u32).to_be_bytes());
        d[0x20..0x24].copy_from_slice(&(z.len() as u32).to_be_bytes());
        d[0x24..0x28].copy_from_slice(b"DCP\0");
        d[0x28..0x2c].copy_from_slice(b"DFLT");
        d[0x44..0x48].copy_from_slice(b"DCA\0");
        d.extend_from_slice(&z);
        d
    }

    #[test]
    fn fromsoft_cgsb_bnd4_and_dcx() {
        let (ctl, code) = nvn2(401, St::Vs, 0x100, 0x80);
        let cgsb = make_cgsb(&ctl, &code);

        // Direct cgsb_shader + embedded cgsb_scan
        let sh = cgsb_shader(&cgsb, "/a.cgsb").unwrap();
        assert_eq!(sh.len(), 1);
        assert_eq!(sh[0].st, St::Vs);

        let mut img = vec![0u8; 0x20];
        img.extend_from_slice(&cgsb);
        let scanned = cgsb_scan(&img, "main").unwrap();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].label, "main#CGSB@0x20");

        // Nested BND4 inside BND4 inside DCX DFLT
        let inner = make_bnd4(&[("sub\\v.cgsb", &cgsb)], false);
        let outer = make_bnd4(&[("bundle.shaderbdle", &inner)], true);
        let dcx = make_dcx_dflt(&outer);

        let dec = undcx(&dcx, "/all.shaderbdlebnd.dcx", None).unwrap();
        assert_eq!(dec, outer);
        let outer_m = bnd4_members(&dec, "/all.shaderbdlebnd.dcx").unwrap();
        assert_eq!(outer_m.len(), 1);
        assert_eq!(outer_m[0].0, "bundle.shaderbdle");
        let inner_m = bnd4_members(&outer_m[0].1, "/inner").unwrap();
        assert_eq!(inner_m[0].0, "sub/v.cgsb");
        assert_eq!(cgsb_shader(&inner_m[0].1, "/sub").unwrap().len(), 1);
    }

    #[test]
    fn zip_empty_deflate_placeholder_succeeds() {
        let name = b"empty.fxcb";
        let mut zip = Vec::new();
        // Local file header: method=8 (Deflate), csize=0, size=0, crc=0
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&8u16.to_le_bytes()); // Deflate
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes()); // crc
        zip.extend_from_slice(&0u32.to_le_bytes()); // csize
        zip.extend_from_slice(&0u32.to_le_bytes()); // size
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_off = zip.len() as u32;
        // Central directory header
        let mut cd = Vec::new();
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&8u16.to_le_bytes()); // Deflate
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes()); // crc
        cd.extend_from_slice(&0u32.to_le_bytes()); // csize
        cd.extend_from_slice(&0u32.to_le_bytes()); // size
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        cd.extend_from_slice(name);
        let cd_sz = cd.len() as u32;
        zip.extend_from_slice(&cd);
        // EOCD
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_sz.to_le_bytes());
        zip.extend_from_slice(&cd_off.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let src = crate::source::MemSource(&zip);
        let entries = zip_entries(&src).unwrap();
        assert_eq!(
            zip_member(&src, &entries, "empty.fxcb").unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn an_rdb_is_cut_into_small_jobs_that_miss_and_repeat_no_entry() {
        // entries stored as they are: a 0x30-byte header, then the data; one is bigger than a whole job may be
        let mut d = Vec::new();
        let mut entry = |n: usize| {
            let at = d.len();
            d.extend_from_slice(crate::archive::IDRK);
            d.extend_from_slice(&((0x30 + n) as u64).to_le_bytes());
            d.extend_from_slice(&(n as u64).to_le_bytes());
            d.resize(at + 0x30 + n, 0);
        };
        (0..150).for_each(|_| entry(0x2000));
        entry(9 << 20);
        (0..5).for_each(|_| entry(3 << 20));
        let path =
            std::env::temp_dir().join(format!("ibuilder-rdb-jobs-{}.rdb", std::process::id()));
        std::fs::write(&path, &d).unwrap();
        let f = FileRef {
            root: 0,
            rel: "a.rdb".into(),
            loc: crate::image::Loc::Path(path.clone(), d.len() as u64),
        };
        let plan = plan(std::slice::from_ref(&f), &|_: &str| {});
        let whole = idrk_entries(&f.loc.open().unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        let plan = plan.map_err(|_| "plan").unwrap();
        assert!(plan.taken.contains(&(0, "a.rdb".to_string())));
        let mut got = Vec::new();
        let mut sizes = Vec::new();
        let mut ids = HashSet::new();
        for j in &plan.jobs {
            assert!(ids.insert(j.identity()), "two jobs share one identity");
            let Special::Idrk(_, e) = j else {
                panic!("another reader took the RDB")
            };
            sizes.push(e.len());
            got.extend_from_slice(e);
        }
        assert_eq!(whole.len(), 156);
        assert_eq!(got, whole);
        assert_eq!(sizes, [64, 64, 22, 1, 2, 2, 1]);
    }

    #[test]
    fn idrk_shader_entries_skips_known_non_shader_ktids_and_keeps_shaders() {
        let mut d = Vec::new();
        let mut push_entry = |t_ktid: u32, payload: &[u8]| {
            let at = d.len();
            let esz = (0x30 + payload.len()) as u64;
            d.extend_from_slice(crate::archive::IDRK);
            d.extend_from_slice(&esz.to_le_bytes());
            d.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            d.resize(at + 0x28, 0);
            d.extend_from_slice(&t_ktid.to_le_bytes());
            d.extend_from_slice(&0u32.to_le_bytes()); // flags = uncompressed
            d.extend_from_slice(payload);
        };
        push_entry(0xafbe_c60c, b"GT1G0600texture"); // G1T texture -> skipped
        push_entry(0x6fa9_1671, b"_A1G2400anim"); // G1A animation -> skipped
        push_entry(0x0d34_474d, b"TSRS0000audio"); // SRST audio -> skipped
        push_entry(0x7bcd_279f, b"_S2G7000shader"); // G2S shader -> kept
        push_entry(0x20a6_a0bb, b"_DOK0000obj"); // KOD -> kept
        push_entry(0x0000_0002, b"_S2G0000synth"); // synthetic/unknown -> kept

        let src = crate::source::MemSource(&d);
        let all = idrk_entries(&src).unwrap();
        let filtered = crate::archive::idrk_shader_entries(&src).unwrap();
        assert_eq!(all.len(), 6);
        assert_eq!(filtered.len(), 3);
        for &(a, b, flags) in &filtered {
            let got = crate::archive::idrk_data_if_shader(&src, a, b, flags)
                .unwrap()
                .expect("shader payload");
            assert_eq!(
                got,
                crate::archive::idrk_data(&src, a, b, flags, None).unwrap()
            );
        }
    }

    #[test]
    fn idrk_data_if_shader_handles_zlib_and_lz4b_in_one_pass() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let make_zlib_chunk = |plain: &[u8]| {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(plain).unwrap();
            enc.finish().unwrap()
        };

        let s2g_payload = b"_S2G7000_payload_bytes_here_1234567890";
        let tex_payload = b"GT1G0600_not_a_shader_payload_bytes";

        // 1. New-style zlib (flags = 0x400000, 10-byte chunk header with u16 cs)
        let mut z_s2g = Vec::new();
        let c1 = make_zlib_chunk(&s2g_payload[..16]);
        let c2 = make_zlib_chunk(&s2g_payload[16..]);
        for c in [&c1, &c2] {
            z_s2g.extend_from_slice(&(c.len() as u16).to_le_bytes());
            z_s2g.extend_from_slice(&[0u8; 8]);
            z_s2g.extend_from_slice(c);
        }
        let src_z = crate::source::MemSource(&z_s2g);
        let got_z = crate::archive::idrk_data_if_shader(&src_z, 0, z_s2g.len() as u64, 0x400000)
            .unwrap()
            .unwrap();
        assert_eq!(got_z, s2g_payload);

        let mut z_tex = Vec::new();
        let ct = make_zlib_chunk(tex_payload);
        z_tex.extend_from_slice(&(ct.len() as u16).to_le_bytes());
        z_tex.extend_from_slice(&[0u8; 8]);
        z_tex.extend_from_slice(&ct);
        let src_zt = crate::source::MemSource(&z_tex);
        assert!(
            crate::archive::idrk_data_if_shader(&src_zt, 0, z_tex.len() as u64, 0x400000)
                .unwrap()
                .is_none()
        );

        // 2. LZ4B (flags = 0x500000, 10-byte chunk header with u16 cs)
        let mut lz_s2g = Vec::new();
        let b1 = lz4_flex::block::compress(&s2g_payload[..16]);
        let b2 = lz4_flex::block::compress(&s2g_payload[16..]);
        for b in [&b1, &b2] {
            lz_s2g.extend_from_slice(&(b.len() as u16).to_le_bytes());
            lz_s2g.extend_from_slice(&[0u8; 8]);
            lz_s2g.extend_from_slice(b);
        }
        let src_lz = crate::source::MemSource(&lz_s2g);
        let got_lz = crate::archive::idrk_data_if_shader(&src_lz, 0, lz_s2g.len() as u64, 0x500000)
            .unwrap()
            .unwrap();
        assert_eq!(got_lz, s2g_payload);

        let mut lz_tex = Vec::new();
        let bt = lz4_flex::block::compress(tex_payload);
        lz_tex.extend_from_slice(&(bt.len() as u16).to_le_bytes());
        lz_tex.extend_from_slice(&[0u8; 8]);
        lz_tex.extend_from_slice(&bt);
        let src_lzt = crate::source::MemSource(&lz_tex);
        assert!(
            crate::archive::idrk_data_if_shader(&src_lzt, 0, lz_tex.len() as u64, 0x500000)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_damaged_idrk_length_does_not_allocate_what_it_claims() {
        // the header claims 2^60 bytes, the file holds 16: the read stops at the end of the file, like `idrk_data`
        let esz = 1u64 << 60;
        let mut d = Vec::new();
        d.extend_from_slice(crate::archive::IDRK);
        d.extend_from_slice(&esz.to_le_bytes());
        d.extend_from_slice(&(esz - 0x30).to_le_bytes());
        d.resize(0x30, 0);
        d.extend_from_slice(b"_S2G7000abcdefgh");
        let src = crate::source::MemSource(&d);
        let (a, b, flags) = crate::archive::idrk_shader_entries(&src).unwrap()[0];
        let got = crate::archive::idrk_data_if_shader(&src, a, b, flags).unwrap();
        assert_eq!(got.as_deref(), Some(&b"_S2G7000abcdefgh"[..]));
    }

    #[test]
    fn padded_idrk_entries_are_found_without_reading_a_whole_chunk() {
        struct Counted<'a>(&'a [u8], std::sync::atomic::AtomicUsize);
        impl Source for Counted<'_> {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1
                    .fetch_add(buf.len(), std::sync::atomic::Ordering::Relaxed);
                crate::source::MemSource(self.0).read_at(off, buf)
            }
        }
        // gaps of 0 to 15 bytes (alignment), then one wider than the short look-ahead
        let (mut d, mut want) = (Vec::new(), Vec::new());
        for gap in (0..16usize).chain([500, 0]) {
            let at = d.len();
            d.extend_from_slice(crate::archive::IDRK);
            d.extend_from_slice(&0x34u64.to_le_bytes());
            d.extend_from_slice(&4u64.to_le_bytes());
            d.resize(at + 0x30, 0);
            d.extend_from_slice(b"_S2G");
            want.push((at as u64 + 0x30, at as u64 + 0x34, 0u32));
            d.resize(d.len() + gap, 0);
        }
        // a last entry of 2 MiB, so that every chunked search would read a full 1 MiB
        let at = d.len() as u64;
        d.extend_from_slice(crate::archive::IDRK);
        d.extend_from_slice(&(0x30u64 + (2 << 20)).to_le_bytes());
        d.extend_from_slice(&(2u64 << 20).to_le_bytes());
        d.resize(d.len() + 0x18 + (2 << 20), 0);
        want.push((at + 0x30, d.len() as u64, 0));
        let src = Counted(&d, Default::default());
        assert_eq!(idrk_entries(&src).unwrap(), want);
        // only the 500-byte gap needs the chunked search
        let read = src.1.load(std::sync::atomic::Ordering::Relaxed);
        assert!(read < 2 << 20, "{read} bytes read");
    }

    #[test]
    fn rdb_with_only_known_non_shader_ktids_is_taken_with_zero_jobs() {
        // > 1 MiB PDRK archive holding only G1T textures (0xafbe_c60c): plan must claim it with 0 jobs
        let mut d = Vec::new();
        d.extend_from_slice(crate::archive::PDRK);
        d.extend_from_slice(&0x10u64.to_le_bytes());
        let payload_len = 512 << 10;
        for _ in 0..3 {
            let at = d.len();
            d.extend_from_slice(crate::archive::IDRK);
            d.extend_from_slice(&((0x30 + payload_len) as u64).to_le_bytes());
            d.extend_from_slice(&(payload_len as u64).to_le_bytes());
            d.resize(at + 0x28, 0);
            d.extend_from_slice(&0xafbe_c60cu32.to_le_bytes()); // G1T texture
            d.extend_from_slice(&0u32.to_le_bytes());
            d.resize(at + 0x30 + payload_len, 0);
        }
        let path = std::env::temp_dir().join(format!(
            "ibuilder-rdb-nonshader-{}.fdata",
            std::process::id()
        ));
        std::fs::write(&path, &d).unwrap();
        let f = FileRef {
            root: 0,
            rel: "textures.fdata".into(),
            loc: crate::image::Loc::Path(path.clone(), d.len() as u64),
        };
        let plan = plan(std::slice::from_ref(&f), &|_: &str| {}).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(plan.taken.contains(&(0, "textures.fdata".to_string())));
        assert!(plan.jobs.is_empty());
    }

    #[test]
    fn kpka_block_table_after_hash_table() {
        // Feature 0x60 = KPKA_BLOCKS | KPKA_HASH_TABLE (RE Engine Switch 2 PAKs, e.g. Dragon's Dogma 2 / RE Requiem)
        let bl = 0x100usize;
        let mut big: Vec<u8> = (0u8..=255).collect();
        big.extend_from_slice(&b"tail".repeat(16));
        let b0 = &big[..bl];
        let mut b1 = big[bl..].to_vec();
        b1.resize(bl, 0);

        let n = 1usize;
        let mut hash_table = Vec::new();
        hash_table.extend_from_slice(&2u32.to_le_bytes());
        hash_table.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..2 {
            hash_table.extend_from_slice(&0xaaau64.to_le_bytes());
            hash_table.extend_from_slice(&0xaaau64.to_le_bytes());
        }
        let table_end = 16 + 0x30 * n;
        let blocks_at = table_end + hash_table.len() + 8;
        let data_at = blocks_at + 16;
        let b0_off = data_at as u64;
        let b1_off = b0_off + b0.len() as u64;

        let mut pak = Vec::new();
        pak.extend_from_slice(KPKA);
        pak.extend_from_slice(&[4, 2]);
        pak.extend_from_slice(&(KPKA_BLOCKS | KPKA_HASH_TABLE).to_le_bytes());
        pak.extend_from_slice(&(n as u32).to_le_bytes());
        pak.extend_from_slice(&0u32.to_le_bytes());
        // One 0x30-byte entry stored in blocks
        pak.extend_from_slice(&0x2222u64.to_le_bytes());
        pak.extend_from_slice(&0i64.to_le_bytes());
        pak.extend_from_slice(&((b0.len() + b1.len()) as i64).to_le_bytes());
        pak.extend_from_slice(&(big.len() as i64).to_le_bytes());
        pak.extend_from_slice(&KPKA_IN_BLOCKS.to_le_bytes());
        pak.extend_from_slice(&0i64.to_le_bytes());
        pak.extend_from_slice(&hash_table);
        pak.extend_from_slice(&(bl as u32).to_le_bytes());
        pak.extend_from_slice(&2u32.to_le_bytes());
        pak.extend_from_slice(&(b0_off | ((b0.len() as u64) << 42)).to_le_bytes());
        pak.extend_from_slice(&(b1_off | ((b1.len() as u64) << 42)).to_le_bytes());
        pak.extend_from_slice(b0);
        pak.extend_from_slice(&b1);

        let src = crate::source::MemSource(&pak);
        let es = kpka_entries(&src).unwrap().unwrap();
        assert_eq!(es.len(), 1);
        assert_eq!(es[0].0, 0x2222);
        let bt = kpka_blocks(&src).unwrap().unwrap();
        assert_eq!(
            bt,
            (
                bl as u64,
                vec![(b0_off, b0.len() as u64), (b1_off, b1.len() as u64)]
            )
        );
        let rules = KeyRules::default();
        let zstd = crate::zstd::Ruzstd;
        let borrowed = Trees::new();
        let zdicts = std::collections::HashMap::new();
        let files = crate::split::FileIndex::empty();
        let log = |_: &str| {};
        let cx = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &borrowed,
            zdicts: &zdicts,
            log: &log,
            files: &files,
            oodle: None,
            bahs_var: std::cell::RefCell::new(std::collections::HashMap::new()),
            target_nvn2: None,
        };
        assert_eq!(
            kpka_data(&cx, &src, &es[0], None, &Some(bt.clone())).unwrap(),
            big
        );
        assert_eq!(
            kpka_data(&cx, &src, &es[0], Some(4), &Some(bt)).unwrap(),
            &big[..4]
        );
    }

    #[test]
    fn kpka_hash_table_without_blocks_unknown_and_truncated() {
        // Feature 0x40 alone: entries accepted, no block table.
        let mut pak40 = Vec::new();
        pak40.extend_from_slice(KPKA);
        pak40.extend_from_slice(&[4, 2]);
        pak40.extend_from_slice(&KPKA_HASH_TABLE.to_le_bytes());
        pak40.extend_from_slice(&0u32.to_le_bytes());
        pak40.extend_from_slice(&0u32.to_le_bytes());
        let src40 = crate::source::MemSource(&pak40);
        assert_eq!(kpka_entries(&src40).unwrap().unwrap().len(), 0);
        assert_eq!(kpka_blocks(&src40).unwrap(), None);

        // Unknown feature 0x8 is still rejected.
        let mut pak8 = Vec::new();
        pak8.extend_from_slice(KPKA);
        pak8.extend_from_slice(&[4, 0]);
        pak8.extend_from_slice(&0x8u16.to_le_bytes());
        pak8.extend_from_slice(&0u32.to_le_bytes());
        pak8.extend_from_slice(&0u32.to_le_bytes());
        let err = kpka_entries(&crate::source::MemSource(&pak8)).unwrap_err();
        assert!(err.contains("features 0x8"), "{err}");

        // Feature 0x60 with truncated hash table fails cleanly instead of panicking.
        let mut pak60 = Vec::new();
        pak60.extend_from_slice(KPKA);
        pak60.extend_from_slice(&[4, 2]);
        pak60.extend_from_slice(&(KPKA_BLOCKS | KPKA_HASH_TABLE).to_le_bytes());
        pak60.extend_from_slice(&0u32.to_le_bytes());
        pak60.extend_from_slice(&0u32.to_le_bytes());
        pak60.extend_from_slice(&[0u8; 4]);
        assert!(kpka_blocks(&crate::source::MemSource(&pak60)).is_err());
    }
}
