//! The game files DirectArchive cannot mount, turned once (at import) into one it can.
//!
//! * a `.nsz` whose `.ncz` entries are **solid** zstd streams (no random access): the same `.nsz`,
//!   each solid entry re-cut as `NCZBLOCK` (1 MiB blocks, the layout `nsz -B` writes);
//! * a `.xcz` (an XCI whose `secure` HFS0 holds `.ncz` entries): a `.nsz` of that partition's
//!   entries, the inner streams copied as they are, solid ones re-cut;
//! * a dump split for FAT32 (`.xc0`/`.xc1`…, `.ns0`…, `name.xci.00`/`.001`…, or a folder `name.nsp/`
//!   holding `00`, `01`…): the parts joined, in order, into one file.
//!
//! Nothing is decrypted, and a re-cut entry keeps the original's first 0x4000 bytes and section
//! table, so the NCA it stands for is unchanged. The output is written to `<dest>.part` and renamed
//! when whole; the source is never touched.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::ncz::{self, Layout, Ncz};
use crate::{Pfs0, container, hfs0};

/// The block size a re-cut entry gets (2^20, what `nsz -B` writes by default).
pub const BLOCK_EXP: u8 = 20;
const BLOCK: usize = 1 << BLOCK_EXP;
/// Blocks read and compressed per batch (two rotating 16 MiB buffers overlap decode and compress).
const BATCH: usize = 16;
/// zstd level of a re-cut block: speed first, the size is close to `nsz`'s default.
const LEVEL: i32 = 3;
/// Copy chunk of a plain entry or a split part.
const COPY: usize = 8 << 20;
/// Maximum number of 1 MiB blocks in a re-cut NCZBLOCK table (64 MiB table, 16 TiB virtual NCA).
const MAX_BLOCKS: u64 = 16 << 20;

fn is_ncz_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ncz"))
}

fn lowercase_ext(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("{stem}.{}", ext.to_ascii_lowercase())
        }
        _ => name.to_string(),
    }
}

fn same_filename_ci(a: &Path, b: &str) -> bool {
    a.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(b))
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Ncz(ncz::Error),
    Bad(String),
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "lecture/écriture : {e}"),
            Error::Ncz(e) => write!(f, "{e}"),
            Error::Bad(s) => write!(f, "{s}"),
            Error::Cancelled => write!(f, "annulé"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<ncz::Error> for Error {
    fn from(e: ncz::Error) -> Self {
        Error::Ncz(e)
    }
}

impl From<crate::Error> for Error {
    fn from(e: crate::Error) -> Self {
        Error::Bad(e.to_string())
    }
}

/// What a file needs before DirectArchive can mount it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing: mounts as it is.
    Ready,
    /// A `.nsz` with `n` solid entries: re-cut into `<stem>.nsz`.
    Reblock { solid: usize },
    /// A `.xcz`: repacked into `<stem>.nsz`.
    XczToNsz,
    /// The first part of a split dump: the parts, in order, joined into `<stem>.<ext>`.
    Join { parts: Vec<PathBuf>, ext: String },
    /// A bare `.ncz` (one compressed NCA): wrapped into `<stem>.nsz` (re-cut as `NCZBLOCK` if solid).
    WrapNcz,
    /// A folder of loose `.nca`/`.ncz` files (and optional `.tik`/`.cert`/`.xml`): packed into `<name>.nsp` or `<name>.nsz`.
    PackNcaDir { files: Vec<PathBuf>, has_ncz: bool },
}

/// Progress (`done`, `total` bytes of output work); returns `false` to cancel.
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64) -> bool;

/// Says what `path` needs.  A file that is not a game container at all is `Ready` (not ours).
pub fn plan(path: &Path) -> Result<Plan, Error> {
    if let Some((parts, ext)) = split_parts(path) {
        return Ok(Plan::Join { parts, ext });
    }
    if path.is_dir() {
        if let Some((files, has_ncz)) = nca_dir_files(path) {
            return Ok(Plan::PackNcaDir { files, has_ncz });
        }
        return Ok(Plan::Ready);
    }
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    match container::detect(&mut f, len)? {
        container::Kind::Ncz => Ok(Plan::WrapNcz),
        container::Kind::Nsz { .. } => {
            let pfs = read_pfs0(&f, 0, len)?;
            let mut solid = 0;
            for e in pfs.entries.iter().filter(|e| is_ncz_name(&e.name)) {
                let z = Ncz::open_with(&f, e.offset, e.size, &e.name, ncz::Envelope::Pfs0, true)?;
                if matches!(z.layout(), Layout::Solid { .. }) {
                    solid += 1;
                }
            }
            Ok(if solid > 0 {
                Plan::Reblock { solid }
            } else {
                Plan::Ready
            })
        }
        container::Kind::Xci { root } => {
            let secure = secure_entries(&f, root, len)?;
            Ok(if secure.iter().any(|e| is_ncz_name(&e.name)) {
                Plan::XczToNsz
            } else {
                Plan::Ready
            })
        }
        _ => Ok(Plan::Ready),
    }
}

/// The name the result of `plan` gets, beside the source (or beside the folder of a split dump).
pub fn output_path(src: &Path, plan: &Plan) -> Option<PathBuf> {
    let parent = src.parent()?;
    let file = src.file_name()?.to_string_lossy().to_string();
    match plan {
        Plan::Ready => None,
        Plan::Reblock { .. } | Plan::XczToNsz | Plan::WrapNcz => {
            let stem = Path::new(&file).file_stem()?.to_string_lossy().to_string();
            let mut out = parent.join(format!("{stem}.nsz"));
            if same_filename_ci(&out, &file) {
                out = parent.join(format!("{stem} [blocs].nsz"));
            }
            Some(out)
        }
        Plan::PackNcaDir { has_ncz, .. } => {
            let ext = if *has_ncz { "nsz" } else { "nsp" };
            let stem = match Path::new(&file).extension().and_then(|e| e.to_str()) {
                Some(e) if GAME_EXTS.contains(&e.to_ascii_lowercase().as_str()) => Path::new(&file)
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
                _ => file.clone(),
            };
            let mut out = parent.join(format!("{stem}.{ext}"));
            if same_filename_ci(&out, &file) {
                out = parent.join(format!("{stem} [pack].{ext}"));
            }
            Some(out)
        }
        Plan::Join { ext, .. } => {
            let stem = split_stem(&file);
            let mut out = parent.join(format!("{stem}.{ext}"));
            if same_filename_ci(&out, &file) {
                // a folder `Game.nsp/` of parts: the file cannot take its name while it exists
                out = parent.join(format!("{stem} [joint].{ext}"));
            }
            Some(out)
        }
    }
}

/// Carries `plan` out into `dest` (written as `<dest>.part`, renamed when whole).
pub fn run(src: &Path, plan: &Plan, dest: &Path, progress: Progress<'_>) -> Result<u64, Error> {
    let part = part_path(dest);
    let _ = fs::remove_file(&part);
    let result = match plan {
        Plan::Ready => return Err(Error::Bad("rien à convertir".into())),
        Plan::Join { parts, .. } => join(parts, &part, progress).and_then(|n| {
            check_whole(&part)?;
            Ok(n)
        }),
        Plan::Reblock { .. } => {
            let f = File::open(src)?;
            let len = f.metadata()?.len();
            let pfs = read_pfs0(&f, 0, len)?;
            let entries: Vec<Item> = pfs
                .entries
                .iter()
                .map(|e| Item {
                    name: e.name.clone(),
                    offset: e.offset,
                    size: e.size,
                })
                .collect();
            write_nsz(&f, &entries, ncz::Envelope::Pfs0, &part, progress)
        }
        Plan::XczToNsz => {
            let f = File::open(src)?;
            let len = f.metadata()?.len();
            let root = hfs0::xci_root_offset(&head(&f, 0x1200)?)
                .ok_or_else(|| Error::Bad("XCI: en-tête HEAD absent".into()))?;
            let entries = secure_entries(&f, root, len)?;
            write_nsz(&f, &entries, ncz::Envelope::Hfs0, &part, progress)
        }
        Plan::WrapNcz => {
            let f = File::open(src)?;
            let len = f.metadata()?.len();
            let raw_name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "contenu.ncz".into());
            let name = if is_ncz_name(&raw_name) {
                lowercase_ext(&raw_name)
            } else {
                format!("{raw_name}.ncz")
            };
            let entries = vec![Item {
                name,
                offset: 0,
                size: len,
            }];
            write_nsz(&f, &entries, ncz::Envelope::Standalone, &part, progress)
        }
        Plan::PackNcaDir { files, .. } => write_pfs0_from_files(files, &part, progress),
    };
    match result {
        Ok(n) => {
            if let Err(e) = fs::rename(&part, dest) {
                let _ = fs::remove_file(&part);
                return Err(e.into());
            }
            Ok(n)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

/// A joined dump is opened before it is kept: a part missing, or still being copied in, gives a file whose own tables
/// point past its end.  The caller removes the parts once it has the result, so a short file must not get that far.
fn check_whole(path: &Path) -> Result<(), Error> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let short = |why: String| {
        Error::Bad(format!(
            "dump incomplet (une partie manque ou est encore en copie) : {why}"
        ))
    };
    match container::detect(&mut f, len).map_err(|e| short(e.to_string()))? {
        container::Kind::Nsp | container::Kind::Nsz { .. } => read_pfs0(&f, 0, len)
            .map(|_| ())
            .map_err(|e| short(e.to_string())),
        container::Kind::Xci { root } => secure_entries(&f, root, len)
            .map(|_| ())
            .map_err(|e| short(e.to_string())),
        _ => Err(short("ni NSP ni XCI".into())),
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

struct Item {
    name: String,
    offset: u64,
    size: u64,
}

fn head(f: &File, len: usize) -> Result<Vec<u8>, Error> {
    let mut b = vec![0u8; len];
    let mut n = 0;
    while n < len {
        match f.read_at(&mut b[n..], n as u64)? {
            0 => break,
            got => n += got,
        }
    }
    b.truncate(n);
    Ok(b)
}

fn read_pfs0(f: &File, at: u64, end: u64) -> Result<Pfs0, Error> {
    let mut h = [0u8; 0x10];
    f.read_exact_at(&mut h, at)?;
    let count = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
    let names = u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64;
    let need = 0x10 + 0x18 * count + names;
    if need > 16 << 20 || count > Pfs0::MAX_ENTRIES as u64 {
        return Err(Error::Bad(format!("table PFS0 de {need} octets, refusée")));
    }
    let mut t = vec![0u8; need as usize];
    f.read_exact_at(&mut t, at)?;
    Ok(Pfs0::parse(&t, end.saturating_sub(at))?)
}

fn read_hfs0(f: &File, at: u64, end: u64) -> Result<hfs0::Hfs0, Error> {
    let mut h = [0u8; 0x10];
    f.read_exact_at(&mut h, at)?;
    let count = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
    let names = u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64;
    let need = 0x10 + 0x40 * count + names;
    if need > 16 << 20 || count > hfs0::Hfs0::MAX_ENTRIES as u64 {
        return Err(Error::Bad(format!("table HFS0 de {need} octets, refusée")));
    }
    let mut t = vec![0u8; need as usize];
    f.read_exact_at(&mut t, at)?;
    Ok(hfs0::Hfs0::parse(&t, end, at)?)
}

/// The entries of an XCI's `secure` partition (absolute offsets).
fn secure_entries(f: &File, root: u64, len: u64) -> Result<Vec<Item>, Error> {
    let top = read_hfs0(f, root, len)?;
    let secure = top
        .find(hfs0::secure_partition_name())
        .ok_or_else(|| Error::Bad("XCI: pas de partition secure".into()))?;
    let inner = read_hfs0(f, secure.offset, secure.offset + secure.size)?;
    Ok(inner
        .partitions
        .into_iter()
        .map(|p| Item {
            name: p.name,
            offset: p.offset,
            size: p.size,
        })
        .collect())
}

/// A PFS0 of `entries` (read from `src`) at `out`: plain entries copied, `.ncz` entries copied when
/// they are already `NCZBLOCK`, re-cut when solid.  Returns the bytes written.
fn write_nsz(
    src: &File,
    entries: &[Item],
    envelope: ncz::Envelope,
    out: &Path,
    progress: Progress<'_>,
) -> Result<u64, Error> {
    let o = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(out)?;

    // header: sizes are only known once written, the header's own length is known now
    let mut names = Vec::new();
    let mut name_off = Vec::with_capacity(entries.len());
    for e in entries {
        name_off.push(names.len() as u32);
        names.extend_from_slice(e.name.as_bytes());
        names.push(0);
    }
    let table = 0x10 + 0x18 * entries.len();
    while !(table + names.len()).is_multiple_of(0x20) {
        names.push(0);
    }
    let data_start = (table + names.len()) as u64;

    // the virtual (decoded) size of every solid entry, for the progress total
    let mut opened: Vec<Option<Ncz>> = Vec::with_capacity(entries.len());
    let mut total = 0u64;
    for e in entries {
        if is_ncz_name(&e.name) {
            let z = Ncz::open_with(src, e.offset, e.size, &e.name, envelope, true)?;
            if matches!(z.layout(), Layout::Solid { .. }) {
                total = total.saturating_add(z.len());
                opened.push(Some(z));
                continue;
            }
        }
        total = total.saturating_add(e.size);
        opened.push(None);
    }

    let mut done = 0u64;
    let mut at = data_start;
    let mut sizes = Vec::with_capacity(entries.len());
    for (e, z) in entries.iter().zip(opened) {
        let start = at;
        match z {
            Some(z) => {
                at = reblock(src, e, &z, &o, at, &mut done, total, progress)?;
            }
            None => {
                copy_range(src, e.offset, e.size, &o, at, &mut done, total, progress)?;
                at += e.size;
            }
        }
        sizes.push(at - start);
    }

    let mut h = Vec::with_capacity(data_start as usize);
    h.extend_from_slice(b"PFS0");
    h.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    h.extend_from_slice(&(names.len() as u32).to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    let mut rel = 0u64;
    for (i, sz) in sizes.iter().enumerate() {
        h.extend_from_slice(&rel.to_le_bytes());
        h.extend_from_slice(&sz.to_le_bytes());
        h.extend_from_slice(&name_off[i].to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        rel += sz;
    }
    h.extend_from_slice(&names);
    o.write_all_at(&h, 0)?;
    o.sync_all()?;
    Ok(at)
}

/// Top-level `.nca`/`.ncz` (plus optional `.tik`/`.cert`/`.xml`) in `dir`, sorted by name.
/// Returns `None` unless `dir` holds **only** such files (hidden ones aside) and at least one `.nca`/`.ncz`: the caller
/// removes the whole folder once packed, so a built `<TitleID>/` folder (`game.tsv`, `ExeFS/`, `RomFS.img`…) or a folder
/// with anything else in it is never taken.
fn nca_dir_files(dir: &Path) -> Option<(Vec<PathBuf>, bool)> {
    if dir
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("part"))
    {
        return None;
    }
    let mut files = Vec::new();
    let mut has_nca = false;
    let mut has_ncz = false;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if !path.is_file() {
            return None;
        }
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "nca" => {
                has_nca = true;
                files.push(path);
            }
            "ncz" => {
                has_ncz = true;
                files.push(path);
            }
            "tik" | "cert" | "xml" => files.push(path),
            _ => return None,
        }
    }
    if !has_nca && !has_ncz {
        return None;
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Some((files, has_ncz))
}

/// Packs loose files (`.nca`, `.ncz`, `.tik`, `.cert`, `.xml`) into a single PFS0 (`.nsp` or `.nsz`),
/// re-cutting any solid `.ncz` into `NCZBLOCK`.
fn write_pfs0_from_files(
    files: &[PathBuf],
    out: &Path,
    progress: Progress<'_>,
) -> Result<u64, Error> {
    let o = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(out)?;

    let mut names = Vec::new();
    let mut name_off = Vec::with_capacity(files.len());
    let mut opened: Vec<(File, Item, Option<Ncz>)> = Vec::with_capacity(files.len());
    let mut total = 0u64;

    for p in files {
        let raw_name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::Bad("nom de fichier absent".into()))?;
        let name = lowercase_ext(&raw_name);
        name_off.push(names.len() as u32);
        names.extend_from_slice(name.as_bytes());
        names.push(0);

        let f = File::open(p)?;
        let size = f.metadata()?.len();
        let item = Item {
            name: name.clone(),
            offset: 0,
            size,
        };
        let mut solid_ncz = None;
        if name.to_ascii_lowercase().ends_with(".ncz") {
            let z = Ncz::open_with(&f, 0, size, &name, ncz::Envelope::Standalone, true)?;
            if matches!(z.layout(), Layout::Solid { .. }) {
                total = total.saturating_add(z.len());
                solid_ncz = Some(z);
            } else {
                total = total.saturating_add(size);
            }
        } else {
            total = total.saturating_add(size);
        }
        opened.push((f, item, solid_ncz));
    }

    let table = 0x10 + 0x18 * files.len();
    while !(table + names.len()).is_multiple_of(0x20) {
        names.push(0);
    }
    let data_start = (table + names.len()) as u64;

    let mut done = 0u64;
    let mut at = data_start;
    let mut sizes = Vec::with_capacity(files.len());
    for (f, item, z) in &opened {
        let start = at;
        match z {
            Some(z) => {
                at = reblock(f, item, z, &o, at, &mut done, total, progress)?;
            }
            None => {
                copy_range(f, 0, item.size, &o, at, &mut done, total, progress)?;
                at += item.size;
            }
        }
        sizes.push(at - start);
    }

    let mut h = Vec::with_capacity(data_start as usize);
    h.extend_from_slice(b"PFS0");
    h.extend_from_slice(&(files.len() as u32).to_le_bytes());
    h.extend_from_slice(&(names.len() as u32).to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    let mut rel = 0u64;
    for (i, sz) in sizes.iter().enumerate() {
        h.extend_from_slice(&rel.to_le_bytes());
        h.extend_from_slice(&sz.to_le_bytes());
        h.extend_from_slice(&name_off[i].to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        rel += sz;
    }
    h.extend_from_slice(&names);
    o.write_all_at(&h, 0)?;
    o.sync_all()?;
    Ok(at)
}

#[allow(clippy::too_many_arguments)]
fn copy_range(
    src: &File,
    from: u64,
    len: u64,
    o: &File,
    to: u64,
    done: &mut u64,
    total: u64,
    progress: Progress<'_>,
) -> Result<(), Error> {
    let mut buf = vec![0u8; COPY.min(len.max(1) as usize)];
    let mut off = 0u64;
    while off < len {
        let n = ((len - off) as usize).min(buf.len());
        src.read_exact_at(&mut buf[..n], from + off)?;
        o.write_all_at(&buf[..n], to + off)?;
        off += n as u64;
        *done += n as u64;
        if !progress(*done, total) {
            return Err(Error::Cancelled);
        }
    }
    Ok(())
}

/// One solid `.ncz` entry written at `at` as `NCZBLOCK`; returns the end offset.
#[allow(clippy::too_many_arguments)]
fn reblock(
    src: &File,
    e: &Item,
    z: &Ncz,
    o: &File,
    at: u64,
    done: &mut u64,
    total: u64,
    progress: Progress<'_>,
) -> Result<u64, Error> {
    // the NCA's first 0x4000 bytes and the section table, exactly as stored
    let table_end = ncz::HEADER_LEN as u64 + 0x10 + 0x40 * z.sections().len() as u64;
    let mut pre = vec![0u8; table_end as usize];
    src.read_exact_at(&mut pre, e.offset)?;
    o.write_all_at(&pre, at)?;

    let body = z.len() - ncz::HEADER_LEN as u64;
    let blocks = body.div_ceil(BLOCK as u64);
    if blocks == 0 || blocks > MAX_BLOCKS {
        return Err(Error::Bad(format!("{}: {body} octets, refusé", e.name)));
    }
    let mut bh = Vec::with_capacity(24);
    bh.extend_from_slice(b"NCZBLOCK");
    bh.extend_from_slice(&[2, 1, 0, BLOCK_EXP]);
    bh.extend_from_slice(&(blocks as u32).to_le_bytes());
    bh.extend_from_slice(&body.to_le_bytes());
    let bh_at = at + table_end;
    o.write_all_at(&bh, bh_at)?;
    let sizes_at = bh_at + bh.len() as u64;
    let mut cursor = sizes_at + 4 * blocks;
    let mut sizes: Vec<u8> = Vec::with_capacity((blocks.min(1 << 16) as usize) * 4);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 6);
    let buf_cap = (BATCH * BLOCK).min(body as usize);

    // Overlap single-threaded solid zstd decoding with multi-threaded block compression + disk
    // writes using two rotating 16 MiB buffers. Channels are created inside `thread::scope` so
    // any early return (cancel or I/O error) drops `full_rx` and `free_tx` before the scope joins
    // the reader thread, preventing deadlock.
    std::thread::scope(|scope| -> Result<(), Error> {
        let (full_tx, full_rx) =
            std::sync::mpsc::sync_channel::<Result<(Vec<u8>, usize), Error>>(1);
        let (free_tx, free_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(2);
        let _ = free_tx.send(vec![0u8; buf_cap]);
        if body > buf_cap as u64 {
            let _ = free_tx.send(vec![0u8; buf_cap]);
        }

        scope.spawn(move || {
            let mut pos = 0u64;
            while pos < body {
                let Ok(mut buf) = free_rx.recv() else {
                    break;
                };
                let n = ((body - pos) as usize).min(buf.len());
                // the stream is read forward only: a solid `.ncz` never restarts
                match z.read_at(ncz::HEADER_LEN as u64 + pos, &mut buf[..n]) {
                    Ok(()) => {
                        pos += n as u64;
                        if full_tx.send(Ok((buf, n))).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = full_tx.send(Err(err.into()));
                        break;
                    }
                }
            }
        });

        while let Ok(batch) = full_rx.recv() {
            let (buf, n) = batch?;
            let chunks: Vec<&[u8]> = buf[..n].chunks(BLOCK).collect();
            let mut packed: Vec<Option<Vec<u8>>> = vec![None; chunks.len()];
            let per = chunks.len().div_ceil(threads);
            std::thread::scope(|s| {
                for (cs, outs) in chunks.chunks(per).zip(packed.chunks_mut(per)) {
                    s.spawn(move || {
                        for (c, out) in cs.iter().zip(outs.iter_mut()) {
                            *out = zstd::bulk::compress(c, LEVEL)
                                .ok()
                                .filter(|zz| zz.len() < c.len());
                        }
                    });
                }
            });
            for (c, p) in chunks.iter().zip(packed) {
                let data: &[u8] = p.as_deref().unwrap_or(c);
                o.write_all_at(data, cursor)?;
                cursor += data.len() as u64;
                sizes.extend_from_slice(&(data.len() as u32).to_le_bytes());
            }
            *done += n as u64;
            if !progress(*done, total) {
                return Err(Error::Cancelled);
            }
            let _ = free_tx.send(buf);
        }
        Ok(())
    })?;
    o.write_all_at(&sizes, sizes_at)?;
    *done += ncz::HEADER_LEN as u64;
    Ok(cursor)
}

fn join(parts: &[PathBuf], out: &Path, progress: Progress<'_>) -> Result<u64, Error> {
    let total: u64 = parts
        .iter()
        .map(|p| fs::metadata(p).map(|m| m.len()))
        .sum::<Result<u64, _>>()?;
    let o = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(out)?;
    let mut at = 0u64;
    let mut done = 0u64;
    for p in parts {
        let f = File::open(p)?;
        let len = f.metadata()?.len();
        copy_range(&f, 0, len, &o, at, &mut done, total, progress)?;
        at += len;
    }
    o.sync_all()?;
    Ok(at)
}

// ---- split dumps ---------------------------------------------------------------------------------

/// The parts of a split dump whose first part is `path`, in order, and the joined file's extension.
/// `None` when `path` is not the first part of one (a later part is `None` too: the first one names
/// the set).  Recognised: `x.xc0`, `x.xc1`… (→ xci) and `x.ns0`… (→ nsp), the SAK / NXDumpTool
/// names; `x.xci.00` / `x.nsp.001` (a numbered suffix after a game extension, from 0 or 1); a folder
/// `x.nsp` / `x.xci` holding `00`, `01`… (the FAT32 "archive bit" layout).
pub fn split_parts(path: &Path) -> Option<(Vec<PathBuf>, String)> {
    let name = path.file_name()?.to_str()?;
    let parent = path.parent()?;
    if is_later_part(path) {
        return None;
    }
    if path.is_dir() {
        let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
        if !GAME_EXTS.contains(&ext.as_str()) {
            return None;
        }
        let parts = numbered(path, 2)?;
        // Refuse if the directory holds anything outside the contiguous `00`, `01`, ... parts
        // (ignoring `.DS_Store`), so neither non-part user files nor parts after a gap are deleted.
        let part_set: std::collections::HashSet<&std::ffi::OsStr> =
            parts.iter().filter_map(|p| p.file_name()).collect();
        let entries = fs::read_dir(path).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            let fname = entry.file_name();
            if fname == ".DS_Store" {
                continue;
            }
            if !part_set.contains(fname.as_os_str()) {
                return None;
            }
        }
        return Some((parts, ext));
    }
    let lower = name.to_ascii_lowercase();
    // `.xc0` / `.ns0` (and `.xcz0`-like names are not a thing: only these two)
    for (pre, ext) in [("xc", "xci"), ("ns", "nsp")] {
        if let Some(stem) = lower.strip_suffix(&format!(".{pre}0")) {
            let stem = &name[..stem.len()];
            let mut parts = vec![path.to_path_buf()];
            for i in 1.. {
                let Some(p) = find_file_ci(parent, &format!("{stem}.{pre}{i}")) else {
                    break;
                };
                parts.push(p);
            }
            return (parts.len() > 1).then_some((parts, ext.to_string()));
        }
    }
    // `game.xci.00` / `game.nsp.001`
    let (base, digits) = lower.rsplit_once('.')?;
    if digits.len() < 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let first = digits.parse::<u32>().ok()?;
    if first > 1 {
        return None;
    }
    let ext = Path::new(base).extension()?.to_str()?.to_string();
    if !GAME_EXTS.contains(&ext.as_str()) {
        return None;
    }
    let stem = &name[..base.len()];
    let width = digits.len();
    let mut parts = vec![path.to_path_buf()];
    for i in first + 1.. {
        let Some(p) = find_file_ci(parent, &format!("{stem}.{i:0width$}")) else {
            break;
        };
        parts.push(p);
    }
    (parts.len() > 1).then_some((parts, ext))
}

/// Whether `path` is a later part of a split dump (`.xc1`, `.ns2`, `.02`, `.002`…, or `.01` /
/// `.001` when a part `.00` / `.000` sits beside it): not a game of its own, the first part stands
/// for the set.
pub fn is_later_part(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let Some((base, tail)) = lower.rsplit_once('.') else {
        return false;
    };
    for pre in ["xc", "ns"] {
        if let Some(d) = tail.strip_prefix(pre)
            && !d.is_empty()
            && d.bytes().all(|b| b.is_ascii_digit())
        {
            return d.parse::<u32>().is_ok_and(|n| n > 0);
        }
    }
    if tail.len() < 2 || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let game = Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| GAME_EXTS.contains(&e));
    match tail.parse::<u32>() {
        Ok(n) if game && n > 1 => true,
        Ok(1) if game => {
            let zero = format!("{}.{}", &name[..base.len()], "0".repeat(tail.len()));
            path.parent()
                .is_some_and(|dir| find_file_ci(dir, &zero).is_some())
        }
        _ => false,
    }
}

const GAME_EXTS: [&str; 4] = ["nsp", "xci", "nsz", "xcz"];

/// The file `name` in `dir`, its case ignored (ASCII): an iPhone's APFS tells `GAME.XC1` from `Game.xc1`, a dump split
/// on Windows or a FAT32 card may name its parts either way.  The real name is returned (exact case first), so the
/// parts removed afterwards are the ones on disk.
pub fn find_file_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut loose = None;
    for e in fs::read_dir(dir).ok()?.flatten() {
        let n = e.file_name();
        let Some(n) = n.to_str() else { continue };
        if n == name || (loose.is_none() && n.eq_ignore_ascii_case(name)) {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            if n == name {
                return Some(p);
            }
            loose = Some(p);
        }
    }
    loose
}

/// `00`, `01`… (at least `min` of them) in the folder `dir`.
fn numbered(dir: &Path, min: usize) -> Option<Vec<PathBuf>> {
    let mut parts = Vec::new();
    for i in 0.. {
        let p = dir.join(format!("{i:02}"));
        if !p.is_file() {
            break;
        }
        parts.push(p);
    }
    (parts.len() >= min).then_some(parts)
}

/// The name of a split set without its part suffix: `Game.xc0` → `Game`, `Game.xci.00` → `Game`,
/// `Game.nsp` (a folder) → `Game`.
fn split_stem(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let cut = |s: &str| name[..s.len()].to_string();
    for pre in [".xc0", ".ns0"] {
        if let Some(s) = lower.strip_suffix(pre) {
            return cut(s);
        }
    }
    let mut base = lower.as_str();
    if let Some((b, d)) = lower.rsplit_once('.')
        && d.bytes().all(|c| c.is_ascii_digit())
    {
        base = b;
    }
    let base = cut(base);
    match Path::new(&base).extension().and_then(|e| e.to_str()) {
        Some(e) if GAME_EXTS.contains(&e.to_ascii_lowercase().as_str()) => Path::new(&base)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string(),
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testgen as g;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "hcvfs-repack-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A body big enough for several blocks and a partial last one, compressible in places.
    fn payload(len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        let mut x = 0x1234_5678u32;
        for (i, b) in v.iter_mut().enumerate() {
            if (i / 4096) % 3 == 0 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                *b = x as u8;
            } else {
                *b = (i % 7) as u8;
            }
        }
        v
    }

    fn nca(len: usize) -> Vec<u8> {
        let mut n = payload(len);
        n[..0x4000].fill(0xA5);
        n
    }

    fn virtual_nca(path: &Path, envelope: ncz::Envelope, xci: bool) -> Vec<Vec<u8>> {
        let f = File::open(path).unwrap();
        let len = f.metadata().unwrap().len();
        let entries: Vec<Item> = if xci {
            let root = hfs0::xci_root_offset(&head(&f, 0x1200).unwrap()).unwrap();
            secure_entries(&f, root, len).unwrap()
        } else {
            read_pfs0(&f, 0, len)
                .unwrap()
                .entries
                .into_iter()
                .map(|e| Item {
                    name: e.name,
                    offset: e.offset,
                    size: e.size,
                })
                .collect()
        };
        entries
            .iter()
            .map(|e| {
                if e.name.ends_with(".ncz") {
                    let z = Ncz::open_with(&f, e.offset, e.size, &e.name, envelope, true).unwrap();
                    let mut b = vec![0u8; z.len() as usize];
                    z.read_at(0, &mut b).unwrap();
                    b
                } else {
                    let mut b = vec![0u8; e.size as usize];
                    f.read_exact_at(&mut b, e.offset).unwrap();
                    b
                }
            })
            .collect()
    }

    #[test]
    fn a_solid_nsz_is_recut_into_blocks_with_the_same_ncas() {
        let d = tmp("solid");
        let a = nca(0x4000 + 3 * BLOCK + 12345);
        let b = nca(0x4000 + 777);
        let src = d.join("Game [0100000000010000][v0].nsz");
        fs::write(
            &src,
            g::pfs0(&[
                ("a.ncz", g::ncz(&a, None)),
                ("x.tik", vec![7u8; 0x2c0]),
                ("b.ncz", g::ncz(&b, Some(14))),
            ]),
        )
        .unwrap();
        let p = plan(&src).unwrap();
        assert_eq!(p, Plan::Reblock { solid: 1 });
        let out = output_path(&src, &p).unwrap();
        assert_eq!(out, d.join("Game [0100000000010000][v0] [blocs].nsz"));
        let mut last = 0;
        run(&src, &p, &out, &mut |done, total| {
            assert!(done <= total && done >= last);
            last = done;
            true
        })
        .unwrap();
        assert_eq!(plan(&out).unwrap(), Plan::Ready);
        assert_eq!(
            virtual_nca(&out, ncz::Envelope::Pfs0, false),
            vec![a, vec![7u8; 0x2c0], b]
        );
        // the result mounts in DirectArchive's sense: no solid entry, proven envelope
        let f = File::open(&out).unwrap();
        assert!(matches!(
            container::detect(&mut f.try_clone().unwrap(), f.metadata().unwrap().len()).unwrap(),
            container::Kind::Nsz { entries: 3, ncz: 2 }
        ));
        assert!(!part_path(&out).exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_xcz_becomes_an_nsz_of_its_secure_partition() {
        let d = tmp("xcz");
        let a = nca(0x4000 + BLOCK + 99);
        let b = nca(0x4000 + 2 * BLOCK);
        let src = d.join("Game.xcz");
        fs::write(
            &src,
            g::xci(&[("a.ncz", g::ncz(&a, Some(16))), ("b.ncz", g::ncz(&b, None))]),
        )
        .unwrap();
        let p = plan(&src).unwrap();
        assert_eq!(p, Plan::XczToNsz);
        let out = output_path(&src, &p).unwrap();
        assert_eq!(out, d.join("Game.nsz"));
        run(&src, &p, &out, &mut |_, _| true).unwrap();
        assert_eq!(plan(&out).unwrap(), Plan::Ready);
        assert_eq!(virtual_nca(&out, ncz::Envelope::Pfs0, false), vec![a, b]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_plain_nsp_and_a_block_nsz_need_nothing() {
        let d = tmp("ready");
        let a = nca(0x4000 + 4096);
        let nsp = d.join("g.nsp");
        fs::write(&nsp, g::pfs0(&[("a.nca", a.clone())])).unwrap();
        assert_eq!(plan(&nsp).unwrap(), Plan::Ready);
        let nsz = d.join("g.nsz");
        fs::write(&nsz, g::pfs0(&[("a.ncz", g::ncz(&a, Some(12)))])).unwrap();
        assert_eq!(plan(&nsz).unwrap(), Plan::Ready);
        let xci = d.join("g.xci");
        fs::write(&xci, g::xci(&[("a.nca", a)])).unwrap();
        assert_eq!(plan(&xci).unwrap(), Plan::Ready);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cancel_leaves_no_file() {
        let d = tmp("cancel");
        let a = nca(0x4000 + 2 * BLOCK);
        let src = d.join("g.nsz");
        fs::write(&src, g::pfs0(&[("a.ncz", g::ncz(&a, None))])).unwrap();
        let p = plan(&src).unwrap();
        let out = output_path(&src, &p).unwrap();
        assert!(matches!(
            run(&src, &p, &out, &mut |_, _| false),
            Err(Error::Cancelled)
        ));
        assert!(!out.exists() && !part_path(&out).exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn reblock_multi_batch_overlapped_matches_bytes_cancels_and_propagates_read_errors() {
        let d = tmp("reblock_overlap");
        // 34 MiB body (> 2 * 16 MiB batches) exercises both rotating buffers across 3 batches.
        let body_len = 2 * BATCH * BLOCK + 2 * BLOCK;
        let a = nca(0x4000 + body_len);
        let solid_ncz = g::ncz(&a, None);
        let src = d.join("big.nsz");
        fs::write(&src, g::pfs0(&[("a.ncz", solid_ncz.clone())])).unwrap();

        let p = plan(&src).unwrap();
        assert_eq!(p, Plan::Reblock { solid: 1 });
        let out = output_path(&src, &p).unwrap();
        let mut batches = 0usize;
        run(&src, &p, &out, &mut |_, _| {
            batches += 1;
            true
        })
        .unwrap();
        assert_eq!(
            batches, 3,
            "expected 3 batches for 34 MiB with 16 MiB batch"
        );
        assert_eq!(plan(&out).unwrap(), Plan::Ready);
        assert_eq!(virtual_nca(&out, ncz::Envelope::Pfs0, false), vec![a]);

        // Cancel after the first batch while the reader thread is already prefetching the second:
        // must exit cleanly without deadlocking and leave no output file.
        let out_cancel = d.join("cancel.nsz");
        let mut seen = 0usize;
        let err = run(&src, &p, &out_cancel, &mut |_, _| {
            seen += 1;
            seen < 1
        })
        .unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err}");
        assert!(!out_cancel.exists() && !part_path(&out_cancel).exists());

        // Truncated solid zstd stream: reader thread hits an NCZ decode error and must propagate
        // it to the caller without hanging.
        let mut bad_ncz = solid_ncz;
        let keep = (0x4000 + 0x10 + 0x40 + 64).min(bad_ncz.len().saturating_sub(1));
        bad_ncz.truncate(keep);
        let bad_src = d.join("bad.nsz");
        fs::write(&bad_src, g::pfs0(&[("a.ncz", bad_ncz)])).unwrap();
        let p_bad = plan(&bad_src).unwrap();
        let out_bad = d.join("bad_out.nsz");
        let err = run(&bad_src, &p_bad, &out_bad, &mut |_, _| true).unwrap_err();
        assert!(
            matches!(err, Error::Ncz(_)),
            "expected Error::Ncz, got {err}"
        );
        assert!(!out_bad.exists() && !part_path(&out_bad).exists());

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn split_dumps_are_found_and_joined_in_order() {
        let d = tmp("split");
        let nsp = g::pfs0(&[("a.nca", nca(0x4000 + 3_000_000))]);
        let xci = g::xci(&[("a.nca", nca(0x4000 + 3_000_000))]);
        let cut = |w: &[u8]| {
            let t = w.len() / 3;
            vec![w[..t].to_vec(), w[t..2 * t].to_vec(), w[2 * t..].to_vec()]
        };
        // upper case on the later parts: an iPhone's APFS is case-sensitive, a Windows split is not
        for (i, piece) in cut(&xci).into_iter().enumerate() {
            let name = if i == 0 {
                "Game.xc0".to_string()
            } else {
                format!("Game.XC{i}")
            };
            fs::write(d.join(name), piece).unwrap();
        }
        for (i, piece) in cut(&nsp).into_iter().enumerate() {
            fs::write(d.join(format!("Other.nsp.{i:02}")), piece).unwrap();
        }
        let folder = d.join("Third.nsp");
        fs::create_dir_all(&folder).unwrap();
        for (i, piece) in cut(&nsp).into_iter().enumerate() {
            fs::write(folder.join(format!("{i:02}")), piece).unwrap();
        }
        for (first, want, whole) in [
            ("Game.xc0", "Game.xci", &xci),
            ("Other.nsp.00", "Other.nsp", &nsp),
            ("Third.nsp", "Third [joint].nsp", &nsp),
        ] {
            let src = d.join(first);
            let p = plan(&src).unwrap();
            let Plan::Join { parts, .. } = &p else {
                panic!("{first}: {p:?}")
            };
            assert_eq!(parts.len(), 3);
            if first == "Game.xc0" {
                // the names on disk, not the ones asked for
                let names: Vec<_> = parts
                    .iter()
                    .map(|p| p.file_name().unwrap().to_owned())
                    .collect();
                assert_eq!(names, ["Game.xc0", "Game.XC1", "Game.XC2"]);
            }
            let out = output_path(&src, &p).unwrap();
            assert_eq!(out, d.join(want));
            run(&src, &p, &out, &mut |_, _| true).unwrap();
            assert_eq!(&fs::read(&out).unwrap(), whole);
        }
        assert!(split_parts(&d.join("Game.xc1")).is_none());
        // `.01` beside a `.00` is a later part: it must not start a set of its own
        assert!(split_parts(&d.join("Other.nsp.01")).is_none());
        let later = |n: &str| is_later_part(&d.join(n));
        assert!(
            later("Game.xc1")
                && later("Other.nsp.02")
                && later("Other.nsp.01")
                && later("x.xci.002")
        );
        assert!(!later("Game.xc0") && !later("Other.nsp.00") && !later("Solo.nsp.001"));
        assert!(!later("Game.nsp") && !later("v1.02"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_dump_missing_its_last_part_is_refused_and_leaves_nothing() {
        let d = tmp("short");
        let xci = g::xci(&[("a.nca", nca(0x4000 + 3_000_000))]);
        let t = xci.len() / 3;
        fs::write(d.join("Game.xc0"), &xci[..t]).unwrap();
        fs::write(d.join("Game.xc1"), &xci[t..2 * t]).unwrap(); // Game.xc2 still being copied
        let src = d.join("Game.xc0");
        let p = plan(&src).unwrap();
        let out = output_path(&src, &p).unwrap();
        let err = run(&src, &p, &out, &mut |_, _| true).unwrap_err();
        assert!(err.to_string().contains("incomplet"), "{err}");
        assert!(!out.exists() && !part_path(&out).exists());
        assert!(d.join("Game.xc0").exists() && d.join("Game.xc1").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_bare_ncz_is_wrapped_into_a_block_nsz() {
        let d = tmp("bare_ncz");
        let a = nca(0x4000 + BLOCK + 512);
        let solid = d.join("SoloSolid.ncz");
        fs::write(&solid, g::ncz(&a, None)).unwrap();
        let p = plan(&solid).unwrap();
        assert_eq!(p, Plan::WrapNcz);
        let out = output_path(&solid, &p).unwrap();
        assert_eq!(out, d.join("SoloSolid.nsz"));
        run(&solid, &p, &out, &mut |_, _| true).unwrap();
        assert_eq!(plan(&out).unwrap(), Plan::Ready);
        assert_eq!(
            virtual_nca(&out, ncz::Envelope::Pfs0, false),
            vec![a.clone()]
        );

        let blocked = d.join("SoloBlock.ncz");
        fs::write(&blocked, g::ncz(&a, Some(14))).unwrap();
        let p2 = plan(&blocked).unwrap();
        assert_eq!(p2, Plan::WrapNcz);
        let out2 = output_path(&blocked, &p2).unwrap();
        run(&blocked, &p2, &out2, &mut |_, _| true).unwrap();
        assert_eq!(plan(&out2).unwrap(), Plan::Ready);
        assert_eq!(virtual_nca(&out2, ncz::Envelope::Pfs0, false), vec![a]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_loose_nca_folder_is_packed_into_nsp_or_nsz() {
        let d = tmp("nca_dir");
        let a = nca(0x4000 + 8192);
        let b = nca(0x4000 + BLOCK + 123);

        // Folder with .nca + .tik -> .nsp
        let dir_nsp = d.join("LooseGame");
        fs::create_dir_all(&dir_nsp).unwrap();
        fs::write(dir_nsp.join("a.nca"), &a).unwrap();
        fs::write(dir_nsp.join("x.tik"), vec![9u8; 0x2c0]).unwrap();
        let p = plan(&dir_nsp).unwrap();
        assert!(matches!(p, Plan::PackNcaDir { has_ncz: false, .. }));
        let out = output_path(&dir_nsp, &p).unwrap();
        assert_eq!(out, d.join("LooseGame.nsp"));
        run(&dir_nsp, &p, &out, &mut |_, _| true).unwrap();
        assert_eq!(plan(&out).unwrap(), Plan::Ready);
        assert_eq!(
            virtual_nca(&out, ncz::Envelope::Pfs0, false),
            vec![a.clone(), vec![9u8; 0x2c0]]
        );

        // Folder with .nca + solid .ncz -> .nsz (reblocked)
        let dir_nsz = d.join("LooseNcz");
        fs::create_dir_all(&dir_nsz).unwrap();
        fs::write(dir_nsz.join("a.nca"), &a).unwrap();
        fs::write(dir_nsz.join("b.ncz"), g::ncz(&b, None)).unwrap();
        let p2 = plan(&dir_nsz).unwrap();
        assert!(matches!(p2, Plan::PackNcaDir { has_ncz: true, .. }));
        let out2 = output_path(&dir_nsz, &p2).unwrap();
        assert_eq!(out2, d.join("LooseNcz.nsz"));
        run(&dir_nsz, &p2, &out2, &mut |_, _| true).unwrap();
        assert_eq!(plan(&out2).unwrap(), Plan::Ready);
        assert_eq!(
            virtual_nca(&out2, ncz::Envelope::Pfs0, false),
            vec![a.clone(), b]
        );

        // A built game folder (what the pipeline writes) or any folder with something else in it is never taken:
        // the whole folder is removed once packed.
        let built = d.join("0100000000010000");
        fs::create_dir_all(built.join("ExeFS")).unwrap();
        fs::write(built.join("game.tsv"), b"title\tx\n").unwrap();
        fs::write(built.join("stray.nca"), b"dummy").unwrap();
        assert_eq!(plan(&built).unwrap(), Plan::Ready);
        let mixed = d.join("Mixed");
        fs::create_dir_all(&mixed).unwrap();
        fs::write(mixed.join("a.nca"), &a).unwrap();
        fs::write(mixed.join("notes.txt"), b"keep me").unwrap();
        assert_eq!(plan(&mixed).unwrap(), Plan::Ready);
        let with_dir = d.join("WithDir");
        fs::create_dir_all(with_dir.join("ExeFS")).unwrap();
        fs::write(with_dir.join("a.nca"), &a).unwrap();
        assert_eq!(plan(&with_dir).unwrap(), Plan::Ready);
        let _ = fs::remove_dir_all(&d);
    }
}
