//! DirectArchive for `.nsp` / `.xci` (and a block-mode `.nsz`): a **DMROMFS2** image whose data stays in the container,
//! plus a **`DMSRC002`** sidecar that says how to read it back.
//!
//! An NCA's RomFS has no raw extent as a `.nup`'s files do ([`crate::romfs_src`]): it is AES-CTR, often LZ4-stored, may be
//! sparse, and an update superposes it on its base. So a segment maps an image range to an offset in the **logical RomFS
//! stream** (what `RomFS.img` would hold), which the host reads through the app's file-system seam
//! (`contracts/hyper_abi.h`, `hyper_fs_ops_t`): [`Mount`], over `hc_vfs::direct`. The engine never sees a key.
//!
//! The image has the DMROMFS1 layout (`crate::romfs`), its data region a **hole**, and each file's image offset is `32 +
//! its offset in the logical RomFS`: one segment covers it all, `image [32, 32 + len) -> logical [0, len)`. The index comes
//! from the RomFS's own tables, children sorted by name bytes and numbered breadth-first, as the host requires.
//!
//! # The sidecar (`<image>.src`, little-endian)
//!
//! ```text
//! 0x00 "DMSRC002"            0x20 u64 tables offset (in the logical RomFS)
//! 0x08 u32 header length 0x60 0x28 u64 tables length
//! 0x0C u32 flags              0x30 [32] SHA-256 of the RomFS tables
//! 0x10 u64 title id           0x50 u32 segment count
//! 0x18 u64 logical length     0x54 u32 string bytes      0x58 u64 reserved (0)
//! 0x60 strings: 4 x { u16 length, bytes }: container, update container ("" when none),
//!      programme NCA (the base when merged), update NCA ("" when none)
//! then segments: { u64 image offset, u64 length, u64 logical offset, u32 source (0), u32 0 }
//! flags: bit 0 merged (base + update), bit 1 LZ4-stored, bit 2 solid .ncz (allowed by the writer),
//!        bit 3 add-on content (DLC): the title id is the DLC's own, the programme NCA string names its Data NCA, no update
//! ```
//!
//! **Paths are relative to Documents**, never absolute ([`crate::romfs_src::documents_root`]). A mount re-checks the
//! identity the sidecar records (title, NCA names, flags, length) and the SHA-256 of the RomFS tables before serving a
//! byte, so a container replaced by another version is refused. **No key is stored**: `prod.keys` is handed to the mount at
//! open.

use crate::error::{Error, Result, bail};
use crate::romfs::{ENT_SIZE, Entry, HEAD_SIZE, layout};
use crate::romfs_src::{IMG_MAGIC_SOURCE, MAX_PATH, documents_root, relative_to};
use hc_keys::Keys;
use hc_vfs::direct::{self, Config, DirectRomFs, Identity, Spec};
use hc_vfs::extract::{self as hx, LogicalRomFs, LogicalSource, Opened, Options};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub const SRC2_MAGIC: &[u8; 8] = b"DMSRC002";
pub const SRC2_HEAD: usize = 0x60;
pub const SRC2_SEG: usize = 32;
pub const FLAG_MERGED: u32 = 1;
pub const FLAG_COMPRESSED: u32 = 2;
pub const FLAG_SOLID_NCZ: u32 = 4;
/// An add-on content (DLC): the RomFS of the Data NCA of the sidecar's title id (`hc_vfs::extract::logical_aoc_romfs`), never merged.
pub const FLAG_AOC: u32 = 8;
const KNOWN_FLAGS: u32 = FLAG_MERGED | FLAG_COMPRESSED | FLAG_SOLID_NCZ | FLAG_AOC;
/// A ceiling on the RomFS tables a descriptor reads (MK8D's are a few MiB).
const MAX_TABLES: u64 = 512 << 20;
/// Name rules of the host's index (`romfs_image.h`).
const MAX_NAME: usize = 0x300;

/// One image range read from the logical RomFS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub img_off: u64,
    pub len: u64,
    pub logical_off: u64,
}

/// A parsed `DMSRC002` sidecar, its paths still as stored (Documents-relative).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    pub flags: u32,
    pub title_id: u64,
    pub logical_len: u64,
    pub tables: (u64, u64),
    pub tables_sha256: [u8; 32],
    pub container: String,
    pub update_container: Option<String>,
    pub program: String,
    pub update: Option<String>,
    pub segments: Vec<Segment>,
}

impl Sidecar {
    /// The identity a mount must find again in the container.
    pub fn identity(&self) -> Identity {
        Identity {
            source: LogicalSource {
                title_id: self.title_id,
                program: self.program.clone(),
                update: self.update.clone(),
                compressed: self.flags & FLAG_COMPRESSED != 0,
                solid_ncz: self.flags & FLAG_SOLID_NCZ != 0,
            },
            len: self.logical_len,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut strings = Vec::new();
        for s in [
            self.container.as_str(),
            self.update_container.as_deref().unwrap_or(""),
            self.program.as_str(),
            self.update.as_deref().unwrap_or(""),
        ] {
            if s.len() > MAX_PATH {
                bail!(
                    "DMSRC002: a {}-byte string does not fit the sidecar",
                    s.len()
                );
            }
            strings.extend_from_slice(&(s.len() as u16).to_le_bytes());
            strings.extend_from_slice(s.as_bytes());
        }
        let mut out =
            Vec::with_capacity(SRC2_HEAD + strings.len() + self.segments.len() * SRC2_SEG);
        out.extend_from_slice(SRC2_MAGIC);
        out.extend_from_slice(&(SRC2_HEAD as u32).to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.title_id.to_le_bytes());
        out.extend_from_slice(&self.logical_len.to_le_bytes());
        out.extend_from_slice(&self.tables.0.to_le_bytes());
        out.extend_from_slice(&self.tables.1.to_le_bytes());
        out.extend_from_slice(&self.tables_sha256);
        out.extend_from_slice(&(self.segments.len() as u32).to_le_bytes());
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&strings);
        let mut prev = 0u64;
        for s in &self.segments {
            if s.img_off < prev || s.len == 0 {
                bail!(
                    "DMSRC002: segments overlap, are unsorted or empty at image offset {:#x}",
                    s.img_off
                );
            }
            if s.logical_off
                .checked_add(s.len)
                .is_none_or(|e| e > self.logical_len)
            {
                bail!("DMSRC002: a segment reads past the logical RomFS");
            }
            prev = s.img_off + s.len;
            out.extend_from_slice(&s.img_off.to_le_bytes());
            out.extend_from_slice(&s.len.to_le_bytes());
            out.extend_from_slice(&s.logical_off.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        Ok(out)
    }

    /// Every number is checked against the bytes before it is used; an unknown flag, a path that is
    /// absolute or climbs out of Documents, or a segment past the logical stream is refused.
    pub fn decode(raw: &[u8]) -> Result<Sidecar> {
        if raw.len() < SRC2_HEAD || &raw[..8] != SRC2_MAGIC {
            bail!("not a DMSRC002 sidecar");
        }
        let u32at = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let u64at = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
        if u32at(8) as usize != SRC2_HEAD {
            bail!("DMSRC002: header length {:#x}", u32at(8));
        }
        let flags = u32at(0xC);
        if flags & !KNOWN_FLAGS != 0 {
            bail!("DMSRC002: unknown flags {flags:#x} (written by a newer build)");
        }
        let nseg = u32at(0x50) as usize;
        let slen = u32at(0x54) as usize;
        let need = SRC2_HEAD as u128 + slen as u128 + nseg as u128 * SRC2_SEG as u128;
        if need != raw.len() as u128 {
            bail!(
                "DMSRC002: {nseg} segments and {slen} string bytes need {need} bytes, the sidecar has {}",
                raw.len()
            );
        }
        let mut strings = Vec::new();
        let mut at = SRC2_HEAD;
        let end = SRC2_HEAD + slen;
        for _ in 0..4 {
            if at + 2 > end {
                bail!("DMSRC002: truncated string table");
            }
            let n = u16::from_le_bytes(raw[at..at + 2].try_into().unwrap()) as usize;
            at += 2;
            if at + n > end {
                bail!("DMSRC002: a string runs past the string table");
            }
            let s = std::str::from_utf8(&raw[at..at + n])
                .map_err(|_| Error::Msg("DMSRC002: a string is not UTF-8".into()))?
                .to_string();
            strings.push(s);
            at += n;
        }
        if at != end {
            bail!("DMSRC002: {} stray bytes in the string table", end - at);
        }
        let logical_len = u64at(0x18);
        let mut segments = Vec::with_capacity(nseg);
        let mut prev = 0u64;
        for k in 0..nseg {
            let r = end + k * SRC2_SEG;
            let s = Segment {
                img_off: u64at(r),
                len: u64at(r + 8),
                logical_off: u64at(r + 16),
            };
            if u32at(r + 24) != 0 || u32at(r + 28) != 0 {
                bail!("DMSRC002: segment {k} names a source this build does not know");
            }
            if s.img_off < prev || s.len == 0 || s.img_off.checked_add(s.len).is_none() {
                bail!("DMSRC002: segment {k} overlaps the previous one or is empty");
            }
            if s.logical_off
                .checked_add(s.len)
                .is_none_or(|e| e > logical_len)
            {
                bail!("DMSRC002: segment {k} reads past the logical RomFS");
            }
            prev = s.img_off + s.len;
            segments.push(s);
        }
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&raw[0x30..0x50]);
        let opt = |s: &String| if s.is_empty() { None } else { Some(s.clone()) };
        let sc = Sidecar {
            flags,
            title_id: u64at(0x10),
            logical_len,
            tables: (u64at(0x20), u64at(0x28)),
            tables_sha256: sha,
            container: strings[0].clone(),
            update_container: opt(&strings[1]),
            program: strings[2].clone(),
            update: opt(&strings[3]),
            segments,
        };
        for p in std::iter::once(&sc.container).chain(sc.update_container.iter()) {
            check_stored_path(p)?;
        }
        if (sc.flags & FLAG_MERGED != 0) != (sc.update.is_some() && sc.update_container.is_some()) {
            bail!("DMSRC002: the merged flag and the update fields disagree");
        }
        if sc.flags & FLAG_AOC != 0
            && (sc.flags & FLAG_MERGED != 0 || sc.update.is_some() || sc.update_container.is_some())
        {
            bail!("DMSRC002: an add-on content descriptor holds no update");
        }
        Ok(sc)
    }
}

/// A stored container path: relative, inside Documents.  The absolute `/var/mobile/...` form (or
/// one that climbs with `..`) is refused, as for `DMSRC001`.
fn check_stored_path(p: &str) -> Result<()> {
    let path = Path::new(p);
    if p.is_empty() || path.is_absolute() {
        bail!(
            "DMSRC002: the sidecar names an absolute or empty container path ({p}), refused: it must be relative to Documents"
        );
    }
    if path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        bail!("DMSRC002: the sidecar's container path climbs out of Documents ({p})");
    }
    Ok(())
}

/// Reads and decodes `<image>.src`.
pub fn read_sidecar(path: &Path) -> Result<Sidecar> {
    let raw = std::fs::read(path).map_err(|e| Error::Msg(format!("{}: {e}", path.display())))?;
    Sidecar::decode(&raw).map_err(|e| Error::Msg(format!("{}: {e}", path.display())))
}

/// The sidecar beside an image: `<image>.src` (the name the host derives with `"%s.src"`).
pub fn sidecar_path(image: &Path) -> PathBuf {
    let mut s = image.as_os_str().to_owned();
    s.push(".src");
    PathBuf::from(s)
}

// ---- the RomFS tree ---------------------------------------------------------------------------------------------

/// One node of the RomFS tree: a directory (children by name) or a file (offset in the logical RomFS, size).
#[derive(Debug, Clone)]
enum Node {
    Dir(BTreeMap<Vec<u8>, Node>),
    File { offset: u64, size: u64 },
}

/// Walks the RomFS directory and file tables (`window` holds the image bytes from `window_start`):
/// the whole tree, empty directories included.  A record outside the window, a loop, a duplicate
/// name or a name the host's index cannot hold is refused, never skipped.
fn romfs_tree(
    header: &hc_vfs::romfs::Header,
    window: &[u8],
    window_start: u64,
) -> Result<BTreeMap<Vec<u8>, Node>> {
    let mut w = Walker {
        header,
        window,
        window_start,
        dirs: HashSet::new(),
        files: HashSet::new(),
    };
    w.dir(0, 0)
}

struct Walker<'a> {
    header: &'a hc_vfs::romfs::Header,
    window: &'a [u8],
    window_start: u64,
    dirs: HashSet<u32>,
    files: HashSet<u32>,
}

impl Walker<'_> {
    fn slice(&self, abs: u64, len: usize) -> Result<&[u8]> {
        abs.checked_sub(self.window_start)
            .and_then(|s| self.window.get(s as usize..(s as usize).checked_add(len)?))
            .ok_or_else(|| {
                Error::Msg(format!(
                    "RomFS: a table record at {abs:#x} is outside the tables"
                ))
            })
    }

    fn u32at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn u64at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    fn name(&self, abs: u64, len: usize) -> Result<Vec<u8>> {
        let n = self.slice(abs, len)?.to_vec();
        if n.is_empty()
            || n.len() > MAX_NAME
            || n.contains(&0)
            || n.contains(&b'/')
            || n == b"."
            || n == b".."
        {
            bail!(
                "RomFS: the name {:?} cannot be an entry of the host's index",
                String::from_utf8_lossy(&n)
            );
        }
        Ok(n)
    }

    fn insert(map: &mut BTreeMap<Vec<u8>, Node>, name: Vec<u8>, node: Node) -> Result<()> {
        if map.contains_key(&name) {
            bail!(
                "RomFS: {:?} is listed twice in one directory",
                String::from_utf8_lossy(&name)
            );
        }
        map.insert(name, node);
        Ok(())
    }

    fn dir(&mut self, off: u32, depth: usize) -> Result<BTreeMap<Vec<u8>, Node>> {
        if depth > 64 {
            bail!("RomFS: directories nested more than 64 deep");
        }
        if !self.dirs.insert(off) {
            bail!("RomFS: directory record {off:#x} is reached twice (a loop)");
        }
        let rec = self.slice(self.header.dir_meta.0 + off as u64, 0x18)?;
        let (child, mut file) = (Self::u32at(rec, 8), Self::u32at(rec, 0xC));
        let mut map = BTreeMap::new();
        while file != u32::MAX {
            if !self.files.insert(file) {
                bail!("RomFS: file record {file:#x} is reached twice (a loop)");
            }
            let at = self.header.file_meta.0 + file as u64;
            let r = self.slice(at, 0x20)?;
            let (sibling, offset, size, nlen) = (
                Self::u32at(r, 4),
                Self::u64at(r, 8),
                Self::u64at(r, 0x10),
                Self::u32at(r, 0x1C) as usize,
            );
            let name = self.name(at + 0x20, nlen)?;
            let offset = self
                .header
                .data
                .checked_add(offset)
                .ok_or_else(|| Error::Msg("RomFS: a file offset overflows".into()))?;
            Self::insert(&mut map, name, Node::File { offset, size })?;
            file = sibling;
        }
        let mut dir = child;
        while dir != u32::MAX {
            let at = self.header.dir_meta.0 + dir as u64;
            let r = self.slice(at, 0x18)?;
            let (sibling, nlen) = (Self::u32at(r, 4), Self::u32at(r, 0x14) as usize);
            let name = self.name(at + 0x18, nlen)?;
            let sub = self.dir(dir, depth + 1)?;
            Self::insert(&mut map, name, Node::Dir(sub))?;
            dir = sibling;
        }
        Ok(map)
    }
}

/// The host's index entries for `root`: breadth-first, each directory's children one run sorted
/// by name bytes (a shorter prefix first, which is `Vec<u8>`'s order), files at `32 + offset`.
fn dm_entries(root: &BTreeMap<Vec<u8>, Node>) -> Vec<Entry> {
    let mut ents = vec![Entry {
        name: vec![],
        node: 0,
        is_dir: true,
        a: 0,
        b: 0,
    }];
    let mut queue: VecDeque<(usize, &BTreeMap<Vec<u8>, Node>)> = VecDeque::from([(0, root)]);
    while let Some((k, dir)) = queue.pop_front() {
        ents[k].a = ents.len() as u64;
        ents[k].b = dir.len() as u64;
        for (name, node) in dir {
            let idx = ents.len();
            match node {
                Node::Dir(sub) => {
                    ents.push(Entry {
                        name: name.clone(),
                        node: 0,
                        is_dir: true,
                        a: 0,
                        b: 0,
                    });
                    queue.push_back((idx, sub));
                }
                Node::File { offset, size } => ents.push(Entry {
                    name: name.clone(),
                    node: 0,
                    is_dir: false,
                    a: (HEAD_SIZE as u64).saturating_add(*offset),
                    b: *size,
                }),
            }
        }
    }
    ents
}

/// Reader callback used to stream a logical RomFS image from an NCA.
pub type StreamFn<'a> = &'a dyn Fn(u64, &mut [u8]) -> std::result::Result<(), String>;
type RomfsTables = ((u64, u64), [u8; 32], BTreeMap<Vec<u8>, Node>);
type RomfsWindow = (hc_vfs::romfs::Header, (u64, u64), Vec<u8>, [u8; 32]);

/// The RomFS tables of a logical stream: header, tables window, its hash, and the tree.
fn read_tables(stream: StreamFn<'_>, len: u64) -> Result<RomfsTables> {
    let (header, (from, to), window, sha) = read_window(stream, len)?;
    let tree = romfs_tree(&header, &window, from)?;
    Ok(((from, to), sha, tree))
}

/// [`read_tables`] without the tree: the header, the tables' range, their bytes and the hash of both
/// (what [`Mount::open`] checks a descriptor against, without building a tree it would drop).
fn read_window(stream: StreamFn<'_>, len: u64) -> Result<RomfsWindow> {
    let mut head = [0u8; hc_vfs::romfs::HEADER_LEN];
    if len < head.len() as u64 {
        bail!("RomFS: an image of {len} bytes has no header");
    }
    stream(0, &mut head).map_err(Error::Msg)?;
    let header = hc_vfs::romfs::Header::parse(&head).map_err(|e| Error::Msg(e.to_string()))?;
    let (from, to) = header.tables();
    if to > len || to - from > MAX_TABLES {
        bail!("RomFS: tables {from:#x}..{to:#x} do not fit an image of {len} bytes");
    }
    let mut window = vec![0u8; (to - from) as usize];
    stream(from, &mut window).map_err(Error::Msg)?;
    let mut h = Sha256::new();
    h.update(head);
    h.update(&window);
    let sha: [u8; 32] = h.finalize().into();
    Ok((header, (from, to), window, sha))
}

fn count(tree: &BTreeMap<Vec<u8>, Node>) -> (usize, usize) {
    let (mut dirs, mut files) = (0, 0);
    for n in tree.values() {
        match n {
            Node::Dir(sub) => {
                dirs += 1;
                let (d, f) = count(sub);
                dirs += d;
                files += f;
            }
            Node::File { .. } => files += 1,
        }
    }
    (dirs, files)
}

/// The DM image of a logical RomFS, before a byte of it is written: the tables (window, hash), the tree's counts, the header (magic
/// `DMROMFS1`) and the index, and `end`, where the data region stops and the index starts (`32 + logical length`).  The descriptor
/// ([`write_descriptor`], DMROMFS2) and the full image ([`write_image`], DMROMFS1) are this layout: the same index, every file at
/// `32 + its offset in the logical RomFS`; only the data region differs (a hole, or the logical stream itself).
struct DmLayout {
    tables: (u64, u64),
    sha: [u8; 32],
    dirs: usize,
    files: usize,
    head: [u8; HEAD_SIZE],
    idx: Vec<u8>,
    end: u64,
}

fn dm_layout(read: StreamFn<'_>, len: u64) -> Result<DmLayout> {
    let (tables, sha, tree) = read_tables(read, len)?;
    let (dirs, files) = count(&tree);
    let ents = dm_entries(&tree);
    for e in ents.iter().filter(|e| !e.is_dir) {
        if (e.a - HEAD_SIZE as u64)
            .checked_add(e.b)
            .is_none_or(|end| end > len)
        {
            bail!(
                "RomFS: {:?} ends past the image ({len} bytes)",
                String::from_utf8_lossy(&e.name)
            );
        }
    }
    let end = (HEAD_SIZE as u64)
        .checked_add(len)
        .ok_or_else(|| Error::Msg(format!("RomFS: image length {len} overflows u64")))?;
    let (head, idx) = layout(&ents, end)?;
    Ok(DmLayout {
        tables,
        sha,
        dirs,
        files,
        head,
        idx,
        end,
    })
}

// ---- writing a descriptor -------------------------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
pub struct DescriptorOptions<'a> {
    /// Write a descriptor for a solid `.ncz` anyway (each backward seek of a mount decompresses
    /// from the stream's start: for measurements, not for a game).
    pub allow_solid_ncz: bool,
    pub say: Option<&'a dyn Fn(&str)>,
    /// The programme's title in a container of several applications (`hc_vfs::extract::Options::title`): `None` describes what `extract` reads by default.  The
    /// sidecar records the title read, and its mount reads that title again.
    pub title: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct DescriptorReport {
    pub image: PathBuf,
    pub sidecar: PathBuf,
    pub identity: Identity,
    pub files: usize,
    pub dirs: usize,
    /// `st_size` of the image (its hole included) and the bytes it really occupies (`st_blocks * 512`).
    pub image_len: u64,
    pub image_allocated: u64,
    pub sidecar_len: u64,
}

/// Writes `image` (DMROMFS2, data region a hole) and `<image>.src` (DMSRC002) for the programme of
/// `container` — merged with the update in `update` when given (the same path for a SuperXCI).
///
/// `container` / `update` may be relative (to `root`, the Documents root) or absolute inside it;
/// the sidecar stores them relative.  Nothing is extracted: the RomFS tables are read through the
/// decoders, every other byte stays in the container.
pub fn write_descriptor(
    root: &Path,
    container: &Path,
    update: Option<&Path>,
    keys: &Keys,
    image: &Path,
    opts: &DescriptorOptions<'_>,
) -> Result<DescriptorReport> {
    write_descriptor_for(
        root,
        container,
        Target::Program { update },
        keys,
        image,
        opts,
    )
}

/// What a descriptor describes: a container's programme (merged with an update when given), or one of its add-on contents (DLC) by title id.
#[derive(Clone, Copy)]
enum Target<'a> {
    Program { update: Option<&'a Path> },
    Aoc(u64),
}

/// [`write_descriptor`] for the add-on content `title_id` of `container` (a `.nsp` of one DLC, or the SuperXCI that holds them all): `image` is `aoc/<index>.img`, its sidecar
/// `<image>.src` names the container (relative to Documents) and the Data NCA.
pub fn write_aoc_descriptor(
    root: &Path,
    container: &Path,
    title_id: u64,
    keys: &Keys,
    image: &Path,
    opts: &DescriptorOptions<'_>,
) -> Result<DescriptorReport> {
    write_descriptor_for(root, container, Target::Aoc(title_id), keys, image, opts)
}

fn write_descriptor_for(
    root: &Path,
    container: &Path,
    target: Target<'_>,
    keys: &Keys,
    image: &Path,
    opts: &DescriptorOptions<'_>,
) -> Result<DescriptorReport> {
    let update = match target {
        Target::Program { update } => update,
        Target::Aoc(_) => None,
    };
    let say = |s: &str| {
        if let Some(f) = opts.say {
            f(s)
        }
    };
    let rel = relative_to(root, container)?;
    let urel = update.map(|u| relative_to(root, u)).transpose()?;
    let full = root.join(&rel);
    let ufull = urel.as_ref().map(|u| root.join(u));
    let quiet = Options::default();
    // the programme's title (a collection of several applications); an add-on content is named by its own id
    let program_opts = Options {
        title: opts.title,
        ..Options::default()
    };
    let fail = |e: hx::Error| Error::Msg(format!("{}: {e}", full.display()));
    let base = Opened::open(&full, keys, &quiet).map_err(fail)?;
    let other = match &ufull {
        Some(u) if *u != full => Some(
            Opened::open(u, keys, &quiet)
                .map_err(|e| Error::Msg(format!("{}: {e}", u.display())))?,
        ),
        _ => None,
    };
    let stream: LogicalRomFs<'_> = match (&ufull, target) {
        (_, Target::Aoc(t)) => hx::logical_aoc_romfs(&base, keys, &quiet, t).map_err(fail)?,
        (None, _) => hx::logical_romfs(&base, keys, &program_opts).map_err(fail)?,
        (Some(_), _) => {
            hx::logical_merged_romfs(&base, other.as_ref().unwrap_or(&base), keys, &program_opts)
                .map_err(fail)?
        }
    };
    let source = stream.source().clone();
    let len = stream.len();
    if source.solid_ncz && !opts.allow_solid_ncz {
        return Err(Error::Msg(
            direct::Error::SolidNcz(
                source
                    .update
                    .clone()
                    .unwrap_or_else(|| source.program.clone()),
            )
            .to_string(),
        ));
    }
    let read = |off: u64, buf: &mut [u8]| stream.read_at(off, buf).map_err(|e| e.to_string());
    let DmLayout {
        tables,
        sha,
        dirs,
        files,
        mut head,
        idx,
        end,
    } = dm_layout(&read, len)?;
    head[..8].copy_from_slice(IMG_MAGIC_SOURCE);
    let merged = ufull.is_some();
    let sidecar = Sidecar {
        flags: (merged as u32 * FLAG_MERGED)
            | (source.compressed as u32 * FLAG_COMPRESSED)
            | (source.solid_ncz as u32 * FLAG_SOLID_NCZ)
            | (matches!(target, Target::Aoc(_)) as u32 * FLAG_AOC),
        title_id: source.title_id,
        logical_len: len,
        tables,
        tables_sha256: sha,
        container: rel.to_string_lossy().into_owned(),
        update_container: urel.as_ref().map(|u| u.to_string_lossy().into_owned()),
        program: source.program.clone(),
        update: source.update.clone(),
        segments: vec![Segment {
            img_off: HEAD_SIZE as u64,
            len,
            logical_off: 0,
        }],
    };
    let raw = sidecar.encode()?;
    // The new image is written whole to `<image>.part` first, then the sidecar replaced, then the
    // image renamed into place: a failed write (a full disk) leaves the old image with its own
    // sidecar, and an image never goes live without the sidecar that makes its hole readable (the
    // host refuses a DMROMFS2 image without one).  The `.part` is removed on any error.
    let src = sidecar_path(image);
    let mut part = image.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    if let Some(dir) = image.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let r = (|| -> Result<()> {
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&part)?;
            f.set_len(end + idx.len() as u64)?;
            f.write_all_at(&idx, end)?;
            f.write_all_at(&head, 0)?;
            f.sync_all().ok();
        }
        hc_core::util::write_atomic(&src, &raw).map_err(|e| Error::Msg(e.to_string()))?;
        std::fs::rename(&part, image)?;
        Ok(())
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    if let Some(dir) = image.parent()
        && let Ok(df) = File::open(dir)
    {
        let _ = df.sync_all();
    }
    let meta = std::fs::metadata(image)?;
    let report = DescriptorReport {
        image: image.to_path_buf(),
        sidecar: src,
        identity: Identity { source, len },
        files,
        dirs,
        image_len: meta.len(),
        image_allocated: meta.blocks() * 512,
        sidecar_len: raw.len() as u64,
    };
    say(&format!(
        "DirectArchive: {} — {} fichiers, {} dossiers, {} octets de RomFS laissés dans {}{}; image {} octets ({} alloués), sidecar {} octets",
        image.display(),
        files,
        dirs,
        len,
        sidecar.container,
        sidecar
            .update_container
            .as_deref()
            .map(|u| format!(" + {u}"))
            .unwrap_or_default(),
        report.image_len,
        report.image_allocated,
        report.sidecar_len
    ));
    Ok(report)
}

/// [`write_descriptor`] against [`documents_root`].
pub fn write_descriptor_in_documents(
    container: &Path,
    update: Option<&Path>,
    keys: &Keys,
    image: &Path,
    opts: &DescriptorOptions<'_>,
) -> Result<DescriptorReport> {
    write_descriptor(&documents_root()?, container, update, keys, image, opts)
}

// ---- the full image (no DirectArchive) ----------------------------------------------------------------------------

/// A free-space probe (`ImageOptions::free_bytes`).
pub type FreeProbe<'a> = &'a dyn Fn(&Path) -> Option<u64>;

#[derive(Clone, Copy, Default)]
pub struct ImageOptions<'a> {
    /// decoding threads (and as many copiers); 0: the machine's cores, at most 8
    pub threads: usize,
    /// `hc_vfs::extract::Options::allow_untested_ncz_envelope`: an `NCZBLOCK` entry of an `.xcz` (XCI/HFS0) is read only when asked
    /// (as the extraction does); a `.nsz` is read without it
    pub allow_untested_ncz_envelope: bool,
    pub say: Option<&'a dyn Fn(&str)>,
    /// polled between chunks: true ends the write (`Error::Cancelled`), the `.part` removed
    pub cancelled: Option<&'a dyn Fn() -> bool>,
    /// the programme's title in a container of several applications (`hc_vfs::extract::Options::title`); `None`: what `extract` reads by default
    pub title: Option<u64>,
    /// free bytes on the volume of a path, as `extract::Options::free_bytes` (default: `statvfs`)
    pub free_bytes: Option<FreeProbe<'a>>,
}

#[derive(Debug, Clone)]
pub struct ImageReport {
    pub image: PathBuf,
    pub identity: Identity,
    pub files: usize,
    pub dirs: usize,
    /// the image's length: `32 + logical length + index`
    pub image_len: u64,
    pub threads: usize,
}

/// The chunk a copier asks the decoders for at a time (4 blocks of 256 KiB).
const COPY_CHUNK: usize = 1 << 20;

/// Writes `image` as a **full DMROMFS1 image** of the programme of `container` (merged with `update` when given, the same path for
/// a SuperXCI). Its index is [`write_descriptor`]'s except the magic (both are [`DmLayout`]), and the data region is the logical
/// RomFS stream itself, shifted by the 32-byte header (its own header and tables sit between the files, unlisted). Copied in 1 MiB
/// chunks by several decoding threads, written to `<image>.part` and renamed; the container may live anywhere (no sidecar names
/// it).
pub fn write_image(
    container: &Path,
    update: Option<&Path>,
    keys: Arc<Keys>,
    image: &Path,
    opts: &ImageOptions<'_>,
) -> Result<ImageReport> {
    write_image_with_progress(container, update, keys, image, opts, None)
}

/// [`write_image`] with a progress callback `(bytes_written, total_romfs_bytes)` invoked on the calling thread.
pub fn write_image_with_progress(
    container: &Path,
    update: Option<&Path>,
    keys: Arc<Keys>,
    image: &Path,
    opts: &ImageOptions<'_>,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<ImageReport> {
    let spec = Spec {
        container: container.to_path_buf(),
        update: update.map(Path::to_path_buf),
        aoc: None,
        title: opts.title,
    };
    write_image_of(spec, keys, image, opts, progress)
}

/// The extraction's free-space check, before a byte of the image is written: its length and the margin. The old image stays until the new one
/// replaces it, so it is not counted as free; a `.part` a killed run left is dropped first (it is written over anyway).
fn check_room(image: &Path, part: &Path, len: u64, opts: &ImageOptions<'_>) -> Result<()> {
    let _ = std::fs::remove_file(part);
    let at = crate::extract::existing_ancestor(image);
    let free = match opts.free_bytes {
        Some(f) => f(&at),
        None => crate::sys::free_bytes(&at),
    };
    let need = len.saturating_add(crate::extract::SPACE_MARGIN);
    match free {
        Some(have) if have < need => bail!(
            "not enough space for {}: about {:.1} GB needed, {:.1} GB free",
            image.display(),
            need as f64 / (1u64 << 30) as f64,
            have as f64 / (1u64 << 30) as f64
        ),
        _ => Ok(()),
    }
}

/// [`write_image`] for a programme whose NCA is one zstd stream (a `.nsz` made without blocks), from its container already open and with no update. Such a
/// stream only reads forward and a RomFS has its tables at its end, so the data goes first, in the stream's order and straight to its place in the image; the
/// tables are then read back from that file. `c` keeps the rest of the stream as it goes by ([`LogicalRomFs::begin_in_order`]), for the ExeFS extracted next.
///
/// `Ok(None)`, with nothing written: not such a programme, or one that does not open (the extraction that follows says why).
pub fn write_image_in_order(
    c: &Opened,
    keys: &Keys,
    image: &Path,
    opts: &ImageOptions<'_>,
) -> Result<Option<ImageReport>> {
    use std::sync::mpsc;
    let cancelled = || opts.cancelled.is_some_and(|f| f());
    if cancelled() {
        return Err(Error::Cancelled);
    }
    let quiet = Options {
        allow_untested_ncz_envelope: opts.allow_untested_ncz_envelope,
        title: opts.title,
        ..Options::default()
    };
    let Ok(stream) = hx::logical_romfs(c, keys, &quiet) else {
        return Ok(None);
    };
    if !stream.begin_in_order() {
        return Ok(None);
    }
    let len = stream.len();
    let identity = Identity {
        source: stream.source().clone(),
        len,
    };
    let data_end = (HEAD_SIZE as u64)
        .checked_add(len)
        .ok_or_else(|| Error::Msg(format!("RomFS: image length {len} overflows u64")))?;
    let mut part = image.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    check_room(image, &part, data_end, opts)?;
    if let Some(dir) = image.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&part)?;
    let r = (|| -> Result<DmLayout> {
        // This thread decodes, the other one writes: two chunks at most wait between them.
        std::thread::scope(|s| -> Result<()> {
            let (full, chunks) = mpsc::sync_channel::<(u64, Vec<u8>)>(1);
            let (done, spare) = mpsc::channel::<Vec<u8>>();
            let file = &file;
            let writer = s.spawn(move || -> std::io::Result<()> {
                for (at, buf) in chunks {
                    file.write_all_at(&buf, at)?;
                    let _ = done.send(buf); // the reader may be over: its buffers go with it
                }
                Ok(())
            });
            let read = || -> Result<()> {
                let mut at = HEAD_SIZE as u64;
                while at < data_end {
                    if cancelled() {
                        return Err(Error::Cancelled);
                    }
                    // up to the next multiple of a chunk in the file, so every write but the first is aligned
                    let end = (at / COPY_CHUNK as u64 + 1) * COPY_CHUNK as u64;
                    let mut buf = spare.try_recv().unwrap_or_default();
                    buf.resize((end.min(data_end) - at) as usize, 0);
                    let rel = at - HEAD_SIZE as u64;
                    stream
                        .read_at(rel, &mut buf)
                        .map_err(|e| Error::Msg(format!("RomFS at {rel:#x}: {e}")))?;
                    let n = buf.len() as u64;
                    if full.send((at, buf)).is_err() {
                        break; // the writer stopped on an error, returned below
                    }
                    at += n;
                }
                Ok(())
            };
            let read = read();
            drop(full);
            writer
                .join()
                .map_err(|_| Error::Msg("RomFS: the writing thread died".into()))??;
            read
        })?;
        let l = dm_layout(
            &|off, buf| {
                file.read_exact_at(buf, HEAD_SIZE as u64 + off)
                    .map_err(|e| e.to_string())
            },
            len,
        )?;
        file.write_all_at(&l.idx, l.end)?;
        file.write_all_at(&l.head, 0)?;
        file.sync_all()?;
        Ok(l)
    })();
    drop(file);
    let l = match r.and_then(|l| {
        std::fs::rename(&part, image)?;
        Ok(l)
    }) {
        Ok(l) => l,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    Ok(Some(ImageReport {
        image: image.to_path_buf(),
        identity,
        files: l.files,
        dirs: l.dirs,
        image_len: l.end + l.idx.len() as u64,
        threads: 1,
    }))
}

/// Writes an empty valid DMROMFS1 image (root directory only, 0 files) atomically via `<image>.part`.
/// Used when a programme NCA has no RomFS section (e.g. ANIMAL WELL 1.0.10, C2-C-2.37).
pub fn write_empty_image(image: &Path) -> Result<u64> {
    use std::io::Write;
    let root = [Entry {
        name: Vec::new(),
        node: 0,
        is_dir: true,
        a: 1,
        b: 0,
    }];
    let (head, idx) = layout(&root, HEAD_SIZE as u64)?;
    if let Some(dir) = image.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut part = image.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let total = (head.len() + idx.len()) as u64;
    let write_res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part)?;
        f.write_all(&head)?;
        f.write_all(&idx)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, image)?;
    Ok(total)
}

/// [`write_image`] for the add-on content `title_id` of `container`: the full DMROMFS1 image of its Data NCA's RomFS (the fallback when DirectArchive is refused).
pub fn write_aoc_image(
    container: &Path,
    title_id: u64,
    keys: Arc<Keys>,
    image: &Path,
    opts: &ImageOptions<'_>,
) -> Result<ImageReport> {
    let spec = Spec {
        container: container.to_path_buf(),
        update: None,
        aoc: Some(title_id),
        title: None,
    };
    write_image_of(spec, keys, image, opts, None)
}

fn write_image_of(
    spec: Spec,
    keys: Arc<Keys>,
    image: &Path,
    opts: &ImageOptions<'_>,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<ImageReport> {
    let container = spec.container.clone();
    let container = container.as_path();
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let say = |s: &str| {
        if let Some(f) = opts.say {
            f(s)
        }
    };
    let cancelled = || opts.cancelled.is_some_and(|f| f());
    if cancelled() {
        return Err(Error::Cancelled);
    }
    let threads = match opts.threads {
        0 => std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8),
        n => n,
    };
    // A solid .ncz is one zstd stream: read forward once, by one thread (direct then decodes with one worker).
    let cfg = Config {
        workers: threads,
        cache_blocks: 64.max(threads * 8),
        allow_solid_ncz: true,
        allow_untested_ncz_envelope: opts.allow_untested_ncz_envelope,
        ..Config::default()
    };
    let romfs = DirectRomFs::open_with(&spec, keys, cfg, None)
        .map_err(|e| Error::Msg(format!("{}: {e}", container.display())))?;
    let identity = romfs.identity().clone();
    let len = romfs.len();
    let copiers = if identity.source.solid_ncz {
        1
    } else {
        threads.max(1)
    };
    let fill = |off: u64, buf: &mut [u8]| -> std::result::Result<(), String> {
        let mut done = 0;
        while done < buf.len() {
            match romfs.read_at(off + done as u64, &mut buf[done..]) {
                Ok(0) => {
                    return Err(format!(
                        "the RomFS stream ends at {:#x}, {} bytes short",
                        off + done as u64,
                        buf.len() - done
                    ));
                }
                Ok(n) => done += n,
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    };
    let DmLayout {
        dirs,
        files,
        head,
        idx,
        end,
        ..
    } = dm_layout(&fill, len)?;
    let mut part = image.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    check_room(image, &part, end + idx.len() as u64, opts)?;
    if let Some(dir) = image.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&part)?;
    let r = (|| -> Result<()> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        file.set_len(end + idx.len() as u64)?;
        let next = AtomicU64::new(0);
        let copied = AtomicU64::new(0);
        let halt = AtomicBool::new(false);
        let first: Mutex<Option<Error>> = Mutex::new(None);
        let running = std::sync::atomic::AtomicUsize::new(copiers);
        if let Some(p) = progress {
            p(0, len);
        }
        let fail = |e: Error| {
            first
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get_or_insert(e);
            halt.store(true, Ordering::Relaxed);
        };
        // Partition the file region `[0 .. HEAD_SIZE + len)` into `COPY_CHUNK`-aligned file
        // slices (`0`, `1 MiB`, `2 MiB`, ...) so no two threads ever `pwrite` the same 4 KiB /
        // 16 KiB APFS page of the sparse file (C-8.4.1: unaligned `HEAD_SIZE + k * COPY_CHUNK`
        // writes overlapped on `[k * 1 MiB .. k * 1 MiB + 4 KiB)` and raced on APFS zero-fill).
        let data_end = HEAD_SIZE as u64 + len;
        std::thread::scope(|s| {
            for _ in 0..copiers {
                s.spawn(|| {
                    let mut buf = vec![0u8; COPY_CHUNK];
                    while !halt.load(Ordering::Relaxed) {
                        let file_off = next.fetch_add(COPY_CHUNK as u64, Ordering::Relaxed);
                        if file_off >= data_end {
                            break;
                        }
                        let chunk_end = (file_off + COPY_CHUNK as u64).min(data_end);
                        let write_len = (chunk_end - file_off) as usize;
                        let (romfs_off, romfs_n, dst_start) = if file_off == 0 {
                            buf[..HEAD_SIZE].copy_from_slice(&head);
                            (0u64, write_len - HEAD_SIZE, HEAD_SIZE)
                        } else {
                            (file_off - HEAD_SIZE as u64, write_len, 0)
                        };
                        let r = fill(romfs_off, &mut buf[dst_start..dst_start + romfs_n])
                            .map_err(|e| {
                                Error::Msg(format!(
                                    "{}: RomFS at {romfs_off:#x}: {e}",
                                    container.display()
                                ))
                            })
                            .and_then(|()| {
                                file.write_all_at(&buf[..write_len], file_off)
                                    .map_err(Error::from)
                            });
                        match r {
                            Ok(()) => {
                                copied.fetch_add(romfs_n as u64, Ordering::Relaxed);
                            }
                            Err(e) => fail(e),
                        }
                    }
                    running.fetch_sub(1, Ordering::Release);
                });
            }
            // the cancellation and progress callbacks are the caller's (not shareable with the copiers): polled here
            let mut last_reported = 0u64;
            while running.load(Ordering::Acquire) > 0 {
                if !halt.load(Ordering::Relaxed) && cancelled() {
                    fail(Error::Cancelled);
                }
                if let Some(p) = progress {
                    let now = copied.load(Ordering::Relaxed).min(len);
                    if now != last_reported {
                        last_reported = now;
                        p(now, len);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        if let Some(e) = first.into_inner().unwrap_or_else(|p| p.into_inner()) {
            return Err(e);
        }
        file.write_all_at(&idx, end)?;
        file.write_all_at(&head, 0)?;
        file.sync_all().ok();
        if let Some(p) = progress {
            p(len, len);
        }
        Ok(())
    })();
    drop(file);
    if let Err(e) = r.and_then(|()| std::fs::rename(&part, image).map_err(Error::from)) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let report = ImageReport {
        image: image.to_path_buf(),
        identity,
        files,
        dirs,
        image_len: end + idx.len() as u64,
        threads: copiers,
    };
    say(&format!(
        "RomFS image: {} — DMROMFS1, {} files, {} directories, {} bytes of RomFS ({}), {} bytes, {} decoding threads",
        image.display(),
        files,
        dirs,
        len,
        report.identity,
        report.image_len,
        copiers
    ));
    Ok(report)
}

// ---- mounting one -----------------------------------------------------------------------------------------------

/// A DMROMFS2 image's sidecar, mounted: image offsets in, bytes of the logical RomFS out.
pub struct Mount {
    sidecar: Sidecar,
    romfs: DirectRomFs,
}

impl Mount {
    /// Opens `sidecar` (a `DMSRC002` file), resolves its paths against `root`, mounts the
    /// container(s) with `keys`, and checks the identity and the tables hash it records.
    pub fn open(root: &Path, sidecar: &Path, keys: Arc<Keys>, cfg: Config) -> Result<Mount> {
        let sc = read_sidecar(sidecar)?;
        let spec = Spec {
            container: root.join(&sc.container),
            update: sc.update_container.as_ref().map(|u| root.join(u)),
            aoc: (sc.flags & FLAG_AOC != 0).then_some(sc.title_id),
            // the title the descriptor was written for: in a container of several applications, that one's programme (for a container of one, the
            // chooser restricted to the title it chose picks the same NCAs again, so an older descriptor mounts as before)
            title: (sc.flags & FLAG_AOC == 0).then_some(sc.title_id),
        };
        let cfg = Config {
            allow_solid_ncz: sc.flags & FLAG_SOLID_NCZ != 0,
            ..cfg
        };
        let want = sc.identity();
        let romfs = DirectRomFs::open_with(&spec, keys, cfg, Some(&want))
            .map_err(|e| Error::Msg(format!("{}: {e}", sidecar.display())))?;
        let read = |off: u64, buf: &mut [u8]| match romfs.read_at(off, buf) {
            Ok(n) if n == buf.len() => Ok(()),
            Ok(n) => Err(format!("{n} octets lus sur {}", buf.len())),
            Err(e) => Err(e.to_string()),
        };
        let (_, tables, _, sha) = read_window(&read, romfs.len())
            .map_err(|e| Error::Msg(format!("{}: {e}", sidecar.display())))?;
        if tables != sc.tables || sha != sc.tables_sha256 {
            bail!(
                "{}: the RomFS tables of {} are not the ones this descriptor was written for: refused (write the descriptor again)",
                sidecar.display(),
                spec.container.display()
            );
        }
        Ok(Mount { sidecar: sc, romfs })
    }

    /// [`Mount::open`] against [`documents_root`] and the default [`Config`].
    pub fn open_in_documents(sidecar: &Path, keys: Arc<Keys>) -> Result<Mount> {
        Mount::open(&documents_root()?, sidecar, keys, Config::default())
    }

    pub fn sidecar(&self) -> &Sidecar {
        &self.sidecar
    }

    pub fn romfs(&self) -> &DirectRomFs {
        &self.romfs
    }

    /// The end of the mapped image (the last segment's end): no file of the index reaches past it.
    pub fn image_end(&self) -> u64 {
        self.sidecar
            .segments
            .last()
            .map(|s| s.img_off + s.len)
            .unwrap_or(0)
    }

    /// Fills `buf` from image offset `img_off`, segment by segment.  Returns the bytes read (fewer
    /// at the end of the mapped image); a read that starts in no segment is an error.
    pub fn read_image_at(&self, img_off: u64, buf: &mut [u8]) -> Result<usize> {
        let segs = &self.sidecar.segments;
        let mut done = 0usize;
        while done < buf.len() {
            let at = img_off + done as u64;
            let k = segs.partition_point(|s| s.img_off <= at);
            let s = match k.checked_sub(1).map(|i| segs[i]) {
                Some(s) if at < s.img_off + s.len => s,
                _ if done > 0 => break,
                _ => bail!("image offset {at:#x} is in no segment of the descriptor"),
            };
            let rel = at - s.img_off;
            let take = ((s.len - rel) as usize).min(buf.len() - done);
            let got = self
                .romfs
                .read_at(s.logical_off + rel, &mut buf[done..done + take])
                .map_err(|e| Error::Msg(e.to_string()))?;
            done += got;
            if got < take {
                break;
            }
        }
        Ok(done)
    }
}

/// `{path: (is dir, image offset, size)}` of a DMROMFS2 (or DMROMFS1) image's index, depth-first:
/// what the host will serve, for the tools and the tests.
pub fn image_index(img: &Path) -> Result<Vec<(String, bool, u64, u64)>> {
    let f = File::open(img)?;
    let len = f.metadata()?.len();
    let mut h = [0u8; HEAD_SIZE];
    f.read_exact_at(&mut h, 0)?;
    if &h[..8] != IMG_MAGIC_SOURCE && &h[..8] != crate::romfs::MAGIC {
        bail!("{}: not a RomFS image", img.display());
    }
    let ioff = u64::from_le_bytes(h[8..16].try_into().unwrap());
    let isz = u64::from_le_bytes(h[16..24].try_into().unwrap());
    let cnt = u64::from_le_bytes(h[24..32].try_into().unwrap()) as usize;
    if ioff < HEAD_SIZE as u64
        || ioff.checked_add(isz).is_none_or(|e| e > len)
        || isz > crate::romfs::MAX_INDEX
    {
        bail!("{}: the index is not inside the image", img.display());
    }
    let mut raw = vec![0u8; isz as usize];
    f.read_exact_at(&mut raw, ioff)?;
    if cnt == 0 || (cnt as u128) * (ENT_SIZE as u128) > raw.len() as u128 {
        bail!("{}: {cnt} entries do not fit the index", img.display());
    }
    let pool = &raw[cnt * ENT_SIZE..];
    let ent = |k: usize| {
        let r = &raw[k * ENT_SIZE..(k + 1) * ENT_SIZE];
        (
            u64::from_le_bytes(r[..8].try_into().unwrap()),
            u64::from_le_bytes(r[8..16].try_into().unwrap()),
            u32::from_le_bytes(r[16..20].try_into().unwrap()) as usize,
            u16::from_le_bytes(r[20..22].try_into().unwrap()) as usize,
            r[22],
        )
    };
    let mut out = Vec::new();
    // an entry is marked when it is queued, not when it is reached: a damaged index whose directories list overlapping ranges queued every
    // range again under each directory (and its ever longer paths) before the first repeat was popped, memory growing with the cube of the count
    let mut seen = vec![false; cnt];
    seen[0] = true;
    let mut todo = vec![(0usize, String::new())];
    while let Some((k, path)) = todo.pop() {
        let (a, b, _, _, t) = ent(k);
        if t == 0 {
            if !path.is_empty() {
                out.push((path.clone(), true, 0, 0));
            }
            if a.checked_add(b).is_none_or(|e| e > cnt as u64) {
                bail!("{}: entry {k}'s children run past the index", img.display());
            }
            for c in (a as usize..(a + b) as usize).rev() {
                if std::mem::replace(&mut seen[c], true) {
                    bail!("{}: entry {c} reached twice", img.display());
                }
                let (_, _, no, nl, _) = ent(c);
                let name = pool.get(no..no + nl).ok_or_else(|| {
                    Error::Msg(format!("{}: a name is outside the pool", img.display()))
                })?;
                todo.push((c, format!("{path}/{}", String::from_utf8_lossy(name))));
            }
        } else {
            out.push((path, false, a, b));
        }
    }
    Ok(out)
}

/// The name of the RomFS listing [`write_manifest`] writes beside a descriptor (nx_extract's name for the same format).
pub const MANIFEST: &str = "romfs_manifest.tsv";

/// Files a dump tool leaves in a RomFS that are not the game's (the profile's `romfs_image.ARTIFACTS`).
const LISTING_ARTIFACTS: [&str; 1] = [".listing"];

/// The image's files in the order the profile walks a DMROMFS1 image (`ibuilder-profile`'s
/// `romfs::Image::walk`): a directory's files in index order, then each of its sub-directories in
/// index order, recursively.  `(path, image offset, size)`.
pub fn walk_order(img: &Path) -> Result<Vec<(String, u64, u64)>> {
    let index = image_index(img)?;
    // children in index order, per parent path ("" is the root): image_index lists a directory's
    // children in index order, each followed by its own subtree
    let mut children: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (k, (path, ..)) in index.iter().enumerate() {
        let parent = path
            .rsplit_once('/')
            .map(|(p, _)| p.to_string())
            .unwrap_or_default();
        children.entry(parent).or_default().push(k);
    }
    let mut out = Vec::new();
    // directories still to list; each is listed whole, then its sub-directories in order (pushed reversed)
    let mut stack = vec![String::new()];
    while let Some(dir) = stack.pop() {
        let kids = children.get(&dir).map(Vec::as_slice).unwrap_or(&[]);
        let mut subdirs = Vec::new();
        for &k in kids {
            let (path, is_dir, a, b) = &index[k];
            if *is_dir {
                subdirs.push(path.clone());
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or("");
            if LISTING_ARTIFACTS.contains(&name) {
                continue;
            }
            out.push((path.clone(), *a, *b));
        }
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(out)
}

/// Writes `out` as the profile's RomFS listing of the DMROMFS2 `image` (`path<TAB>size<TAB>hex of
/// the first 32 bytes`, one line per file, in [`walk_order`]): what the profile reads from a full
/// `RomFS.img`, without it.  The first bytes of every file are read through `mount` by `threads`
/// readers, which doubles as a proof that the descriptor mounts and serves data before the chain
/// relies on it.  Returns the number of files.
pub fn write_manifest(image: &Path, mount: &Mount, out: &Path, threads: usize) -> Result<usize> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let files = walk_order(image)?;
    let next = AtomicUsize::new(0);
    let heads: Vec<Mutex<Vec<u8>>> = files.iter().map(|_| Mutex::new(Vec::new())).collect();
    let failed: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= files.len() || failed.lock().unwrap().is_some() {
                        return;
                    }
                    let (path, a, b) = &files[k];
                    let mut head = vec![0u8; (*b).min(32) as usize];
                    match mount.read_image_at(*a, &mut head) {
                        Ok(n) if n == head.len() => *heads[k].lock().unwrap() = head,
                        Ok(n) => {
                            *failed.lock().unwrap() = Some(format!(
                                "{path}: {n} of {} bytes read through the mount",
                                head.len()
                            ))
                        }
                        Err(e) => *failed.lock().unwrap() = Some(format!("{path}: {e}")),
                    }
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().unwrap() {
        bail!("{}: {e}", image.display());
    }
    let mut text = String::new();
    for ((path, _, size), head) in files.iter().zip(heads) {
        let hex = ibuilder_shadersplit::bytes::hex(&head.into_inner().unwrap());
        text.push_str(&format!("{path}\t{size}\t{hex}\n"));
    }
    let mut part = out.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    std::fs::write(&part, text)?;
    std::fs::rename(&part, out)?;
    Ok(files.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hc_vfs::testgen as g;

    /// A damaged index where each directory lists every entry after it: refused at the first entry listed twice, before anything grows
    #[test]
    fn an_index_with_overlapping_directories_is_refused_at_once() {
        let d = std::env::temp_dir().join(format!("nup-index-overlap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let cnt = 5000usize;
        let mut idx = Vec::new();
        for i in 0..cnt {
            let (a, b, t) = if i + 1 < cnt {
                ((i + 1) as u64, (cnt - i - 1) as u64, 0u8)
            } else {
                (0, 0, 1)
            };
            idx.extend_from_slice(&a.to_le_bytes());
            idx.extend_from_slice(&b.to_le_bytes());
            idx.extend_from_slice(&0u32.to_le_bytes());
            idx.extend_from_slice(&1u16.to_le_bytes());
            idx.push(t);
            idx.push(0);
        }
        idx.push(b'x');
        let mut img = crate::romfs::MAGIC.to_vec();
        img.extend_from_slice(&(HEAD_SIZE as u64).to_le_bytes());
        img.extend_from_slice(&(idx.len() as u64).to_le_bytes());
        img.extend_from_slice(&(cnt as u64).to_le_bytes());
        img.extend_from_slice(&idx);
        let p = d.join("RomFS.img");
        std::fs::write(&p, &img).unwrap();
        let t0 = std::time::Instant::now();
        let e = image_index(&p).unwrap_err().to_string();
        assert!(e.contains("reached twice"), "{e}");
        assert!(t0.elapsed().as_secs() < 5, "{:?}", t0.elapsed());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn tmp(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("nup-nca-{}-{tag}-{n}", std::process::id()));
        std::fs::create_dir_all(d.join("games")).unwrap();
        d
    }

    fn cfg() -> Config {
        Config {
            workers: 2,
            block: 4096,
            cache_blocks: 16,
            readahead: 2,
            allow_solid_ncz: false,
            allow_untested_ncz_envelope: false,
        }
    }

    fn sha(b: &[u8]) -> String {
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    }

    /// Writes the descriptor, mounts it, and checks every file of the index against the image
    /// `want` (the RomFS the full extraction writes), plus the empty directories.
    fn round_trip(
        root: &Path,
        container: &str,
        update: Option<&str>,
        want: &[u8],
    ) -> DescriptorReport {
        let image = root.join("extract/RomFS.img");
        let report = write_descriptor(
            root,
            Path::new(container),
            update.map(Path::new),
            &g::keys(),
            &image,
            &DescriptorOptions::default(),
        )
        .unwrap();
        assert_eq!(report.identity.len, want.len() as u64);
        let oracle = hc_vfs::romfs::RomFs::parse(want).unwrap();
        assert_eq!(report.files, oracle.entries.len());
        // The data region is a hole.  APFS fills a hole of a few MiB when both ends of the file
        // are written (measured: 0.9 MB and 4 MB images allocate in full, 20 MB ones 56 KiB), so
        // only the header and index are guaranteed here; the real containers show the hole.
        assert!(
            report.image_len > 32 + want.len() as u64,
            "header + data region + index"
        );
        let head = std::fs::read(&image).unwrap();
        assert!(
            head[32..32 + want.len()].iter().all(|&b| b == 0),
            "the data region holds nothing"
        );
        assert!(report.sidecar_len < 4096, "{report:?}");
        let raw = std::fs::read(&report.sidecar).unwrap();
        let stored = String::from_utf8_lossy(&raw);
        assert!(
            !stored.contains(&*root.to_string_lossy()),
            "an absolute path leaked into the sidecar"
        );

        let mount = Mount::open(root, &report.sidecar, Arc::new(g::keys()), cfg()).unwrap();
        let index = image_index(&image).unwrap();
        let files: Vec<_> = index.iter().filter(|e| !e.1).collect();
        assert_eq!(files.len(), oracle.entries.len());
        for (path, _, a, b) in files {
            let o = oracle
                .entries
                .iter()
                .find(|e| &e.path == path)
                .unwrap_or_else(|| panic!("{path} not in the oracle"));
            assert_eq!(*b, o.size, "{path}");
            let mut got = vec![0u8; *b as usize];
            assert_eq!(mount.read_image_at(*a, &mut got).unwrap(), got.len());
            assert_eq!(
                sha(&got),
                sha(&want[o.offset as usize..(o.offset + o.size) as usize]),
                "{path}"
            );
        }
        let dirs: Vec<&str> = index.iter().filter(|e| e.1).map(|e| e.0.as_str()).collect();
        assert!(
            dirs.contains(&"/empty_dir") && dirs.contains(&"/a/b/also_empty"),
            "{dirs:?}"
        );
        report
    }

    /// A collection of two applications in one container: a descriptor written for the non-default one records its title, and its mount reads that title's
    /// merged RomFS (not the default application's, which the container would give without a title); the default one's descriptor mounts too.  The full
    /// image of the same title holds the same bytes.
    #[test]
    fn a_collection_title_descriptor_mounts_its_own_romfs() {
        const A: u64 = 0x0100_0000_000A_0000;
        const B: u64 = 0x0100_0000_000B_0000;
        let a = g::title_set(A, "a0", "Game A", 300_000, 0x50000, false);
        let b = g::title_set(B, "b0", "Game B", 1_000, 0x30000, false);
        let root = tmp("collection");
        let mut entries = b.entries();
        entries.extend(a.entries());
        std::fs::write(root.join("games/Collection.nsp"), g::pfs0_owned(&entries)).unwrap();
        let c = Path::new("games/Collection.nsp");
        for (title, set) in [(Some(B), &b), (None, &a)] {
            let image = root.join(format!("extract-{title:?}/RomFS.img"));
            let r = write_descriptor(
                &root,
                c,
                Some(c),
                &g::keys(),
                &image,
                &DescriptorOptions {
                    title,
                    ..DescriptorOptions::default()
                },
            )
            .unwrap();
            assert_eq!(r.identity.source.title_id, set.app);
            assert_eq!(
                r.identity.source.update.as_deref(),
                Some(set.update.0.as_str())
            );
            let mount = Mount::open(&root, &r.sidecar, Arc::new(g::keys()), cfg()).unwrap();
            assert_eq!(mount.sidecar().title_id, set.app);
            let mut got = vec![0u8; mount.romfs().len() as usize];
            assert_eq!(mount.romfs().read_at(0, &mut got).unwrap(), got.len());
            assert_eq!(got, set.image, "{:016X}", set.app);

            let full = root.join(format!("full-{title:?}.img"));
            let f = write_image(
                &root.join(c),
                Some(&root.join(c)),
                Arc::new(g::keys()),
                &full,
                &ImageOptions {
                    title,
                    ..ImageOptions::default()
                },
            )
            .unwrap();
            assert_eq!(f.identity.source.title_id, set.app);
            let bytes = std::fs::read(&full).unwrap();
            assert_eq!(&bytes[32..32 + set.image.len()], &set.image[..]);
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sidecar_round_trip_and_refusals() {
        let sc = Sidecar {
            flags: FLAG_MERGED | FLAG_COMPRESSED,
            title_id: 0x0100_1111_2222_3333,
            logical_len: 1000,
            tables: (10, 20),
            tables_sha256: [7; 32],
            container: "games/a.xci".into(),
            update_container: Some("games/a.xci".into()),
            program: "base.nca".into(),
            update: Some("update.nca".into()),
            segments: vec![Segment {
                img_off: 32,
                len: 1000,
                logical_off: 0,
            }],
        };
        let raw = sc.encode().unwrap();
        assert_eq!(Sidecar::decode(&raw).unwrap(), sc);
        // truncated, unknown flag, absolute path, a segment past the stream
        assert!(Sidecar::decode(&raw[..raw.len() - 1]).is_err());
        let mut bad = raw.clone();
        bad[0xC] |= 0x80;
        assert!(
            Sidecar::decode(&bad)
                .unwrap_err()
                .to_string()
                .contains("flags")
        );
        let abs = Sidecar {
            container: "/var/mobile/Containers/Data/Application/X/Documents/games/a.xci".into(),
            ..sc.clone()
        };
        let err = Sidecar::decode(&abs.encode().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("absolute"), "{err}");
        let up = Sidecar {
            container: "../a.xci".into(),
            ..sc.clone()
        };
        assert!(Sidecar::decode(&up.encode().unwrap()).is_err());
        let long = Sidecar {
            segments: vec![Segment {
                img_off: 32,
                len: 1001,
                logical_off: 0,
            }],
            ..sc.clone()
        };
        assert!(long.encode().is_err());
        let not = Sidecar {
            flags: 0,
            ..sc.clone()
        };
        assert!(
            Sidecar::decode(&not.encode().unwrap()).is_err(),
            "merged flag without being merged"
        );
        // an add-on content (DLC): its own flag, no update; the flag together with an update is refused
        let aoc = Sidecar {
            flags: FLAG_AOC,
            update_container: None,
            update: None,
            program: "data.nca".into(),
            ..sc.clone()
        };
        assert_eq!(Sidecar::decode(&aoc.encode().unwrap()).unwrap(), aoc);
        let both = Sidecar {
            flags: FLAG_AOC | FLAG_MERGED,
            ..sc
        };
        assert!(
            Sidecar::decode(&both.encode().unwrap())
                .unwrap_err()
                .to_string()
                .contains("add-on content")
        );
    }

    #[test]
    fn a_plain_nsp_descriptor_mounts_and_serves_every_file() {
        let root = tmp("plain");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        std::fs::write(
            root.join("games/game.nsp"),
            g::pfs0(&[("prog.nca", g::program_nca(g::exefs(b"MAIN"), &image))]),
        )
        .unwrap();
        let r = round_trip(&root, "games/game.nsp", None, &image);
        let sc = read_sidecar(&r.sidecar).unwrap();
        assert_eq!(sc.container, "games/game.nsp");
        assert_eq!(sc.flags, 0);
        assert_eq!(
            sc.segments,
            vec![Segment {
                img_off: 32,
                len: image.len() as u64,
                logical_off: 0
            }]
        );

        // The profile's listing, through the mount: every file, its size and first 32 bytes, in the
        // order the profile walks an image (a directory's files, then its sub-directories, by name).
        let mount = Mount::open(&root, &r.sidecar, Arc::new(g::keys()), cfg()).unwrap();
        let out = root.join("extract").join(MANIFEST);
        let n = write_manifest(&r.image, &mount, &out, 3).unwrap();
        let oracle = hc_vfs::romfs::RomFs::parse(&image).unwrap();
        assert_eq!(n, oracle.entries.len());
        let text = std::fs::read_to_string(&out).unwrap();
        let rows: Vec<(String, u64, String)> = text
            .lines()
            .map(|l| {
                let c: Vec<&str> = l.split('\t').collect();
                (c[0].to_string(), c[1].parse().unwrap(), c[2].to_string())
            })
            .collect();
        for (path, size, hex) in &rows {
            let o = oracle.entries.iter().find(|e| &e.path == path).unwrap();
            assert_eq!(*size, o.size, "{path}");
            let want: String = image[o.offset as usize..(o.offset + o.size.min(32)) as usize]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(*hex, want, "{path}");
        }
        // the walk, recomputed from the paths alone: files of a directory sorted, then its sub-directories sorted
        fn walk(paths: &[&str], dir: &str, out: &mut Vec<String>) {
            let mut files = std::collections::BTreeSet::new();
            let mut dirs = std::collections::BTreeSet::new();
            for p in paths {
                if let Some(rest) = p.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) {
                    match rest.split_once('/') {
                        Some((d, _)) => dirs.insert(d.to_string()),
                        None => files.insert(rest.to_string()),
                    };
                }
            }
            out.extend(files.iter().map(|f| format!("{dir}/{f}")));
            for d in dirs {
                walk(paths, &format!("{dir}/{d}"), out);
            }
        }
        let paths: Vec<&str> = oracle.entries.iter().map(|e| e.path.as_str()).collect();
        let mut want = Vec::new();
        walk(&paths, "", &mut want);
        assert_eq!(rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), want);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_lz4_nsp_and_a_merged_xci_mount_and_serve_every_file() {
        let root = tmp("lz4");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        std::fs::write(
            root.join("games/lz4.nsp"),
            g::pfs0(&[(
                "prog.nca",
                g::compressed_program_nca(g::exefs(b"MAIN"), &image, 0x1000),
            )]),
        )
        .unwrap();
        let r = round_trip(&root, "games/lz4.nsp", None, &image);
        assert!(r.identity.source.compressed);
        std::fs::remove_dir_all(root.join("extract")).ok();

        let (base, update, merged) = g::merged_pair(&files, &empty);
        std::fs::write(
            root.join("games/super.xci"),
            g::xci(&[("base.nca", base), ("update.nca", update)]),
        )
        .unwrap();
        let r = round_trip(&root, "games/super.xci", Some("games/super.xci"), &merged);
        let sc = read_sidecar(&r.sidecar).unwrap();
        assert_eq!(sc.flags & FLAG_MERGED, FLAG_MERGED);
        assert_eq!(sc.update.as_deref(), Some("update.nca"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Bytes no compressor shortens to nothing, different everywhere: a misplaced chunk shows.
    fn noise(seed: u64, len: usize) -> Vec<u8> {
        let mut x = seed | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 32) as u8 & 0x3F
            })
            .collect()
    }

    /// A programme of one zstd stream: its image is written by a single forward decode, the ExeFS behind it is then read (table, data, table again) without another one, and every
    /// byte is what the two separate readers write.
    #[test]
    fn a_solid_nsz_is_written_in_the_order_of_its_stream() {
        let root = tmp("in-order");
        let main = noise(7, 6 << 20);
        let rom = g::romfs(
            &[
                ("a/big.bin", noise(11, (5 << 20) + 123)),
                ("a/empty", Vec::new()),
                ("z.bin", noise(13, 3 << 20)),
            ],
            &["void"],
        );
        let last = g::program_nca_for_ncz_exefs_last(&main, &rom);
        let first = g::program_nca_for_ncz(g::exefs(&main), &rom);
        for (tag, nca) in [("exefs-last", last), ("exefs-first", first)] {
            let nsz = root.join(format!("games/{tag}.nsz"));
            std::fs::write(&nsz, g::pfs0(&[("prog.ncz", g::ncz(&nca, None))])).unwrap();
            let keys = Arc::new(g::keys());
            let mut opts = Options::default().without_romfs();
            opts.verify_exefs = tag == "exefs-last";
            // the oracle: two readers, each with its own container
            let old = root.join(format!("{tag}-old"));
            hx::extract_to_with(&nsz, &keys, &old, &opts).unwrap();
            let o = ImageOptions::default();
            let want = write_image(&nsz, None, keys.clone(), &old.join("RomFS.img"), &o).unwrap();

            let c = Opened::open(&nsz, &keys, &opts).unwrap();
            let new = root.join(format!("{tag}-new"));
            let img = new.join("RomFS.img");
            let got = write_image_in_order(&c, &keys, &img, &o)
                .unwrap()
                .expect("a solid programme");
            assert_eq!(
                (got.files, got.dirs, got.image_len, &got.identity),
                (want.files, want.dirs, want.image_len, &want.identity)
            );
            hx::extract_opened_with(&c, &keys, &new, &opts).unwrap();
            assert_eq!(
                c.solid_restarts(),
                2,
                "{tag}: the image's header, then one pass"
            );
            for f in ["RomFS.img", "ExeFS/main", "ExeFS/main.npdm"] {
                assert_eq!(
                    sha(&std::fs::read(new.join(f)).unwrap()),
                    sha(&std::fs::read(old.join(f)).unwrap()),
                    "{tag}/{f}"
                );
            }
            assert!(!new.join("RomFS.img.part").exists());
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// Anything else is left to [`write_image`], untouched: random reads are free, or the image is not a run of the stream.
    #[test]
    fn only_a_solid_programme_is_written_in_the_order_of_its_stream() {
        let root = tmp("in-order-not");
        let (files, empty) = g::sample_files();
        let rom = g::romfs(&files, &empty);
        let nca = g::program_nca_for_ncz(g::exefs(b"MAIN"), &rom);
        let cases = [
            (
                "plain.nsp",
                "prog.nca",
                g::program_nca(g::exefs(b"MAIN"), &rom),
            ),
            ("blocks.nsz", "prog.ncz", g::ncz(&nca, Some(14))),
            (
                "lz4.nsp",
                "prog.nca",
                g::compressed_program_nca(g::exefs(b"MAIN"), &rom, 0x4000),
            ),
        ];
        for (name, entry, bytes) in cases {
            let path = root.join("games").join(name);
            std::fs::write(&path, g::pfs0(&[(entry, bytes)])).unwrap();
            let c = Opened::open(&path, &g::keys(), &Options::default()).unwrap();
            let img = root.join("out/RomFS.img");
            let r = write_image_in_order(&c, &g::keys(), &img, &ImageOptions::default()).unwrap();
            assert!(r.is_none() && !root.join("out").exists(), "{name}");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// Stopped half way or cut short, it leaves neither the image nor its `.part`, and an image already there stays as it was.
    #[test]
    fn an_image_cancelled_or_damaged_in_order_leaves_nothing() {
        let root = tmp("in-order-stop");
        let rom = g::romfs(&[("big.bin", noise(3, 9 << 20))], &[]);
        let nca = g::program_nca_for_ncz_exefs_last(b"MAIN", &rom);
        let ncz = g::ncz(&nca, None);
        let nsz = root.join("games/solid.nsz");
        std::fs::write(&nsz, g::pfs0(&[("prog.ncz", ncz.clone())])).unwrap();
        let img = root.join("extract/RomFS.img");
        std::fs::create_dir_all(root.join("extract")).unwrap();
        std::fs::write(&img, b"earlier").unwrap();
        let open = |p: &Path| Opened::open(p, &g::keys(), &Options::default()).unwrap();
        let asked = std::cell::Cell::new(0);
        let cancelled = || {
            asked.set(asked.get() + 1);
            asked.get() > 4
        };
        let o = ImageOptions {
            cancelled: Some(&cancelled),
            ..Default::default()
        };
        let r = write_image_in_order(&open(&nsz), &g::keys(), &img, &o);
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        assert!(asked.get() > 4);

        // the middle of the stream overwritten, over several zstd blocks: the frame no longer decodes
        let mut bad = ncz;
        let mid = bad.len() / 2;
        bad[mid..mid + (1 << 20)].fill(0xFF);
        let damaged = root.join("games/damaged.nsz");
        std::fs::write(&damaged, g::pfs0(&[("prog.ncz", bad)])).unwrap();
        let r = write_image_in_order(&open(&damaged), &g::keys(), &img, &ImageOptions::default());
        assert!(
            matches!(&r, Err(Error::Msg(m)) if m.contains("RomFS at")),
            "{r:?}"
        );
        assert!(!root.join("extract/RomFS.img.part").exists());
        assert_eq!(std::fs::read(&img).unwrap(), b"earlier");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_image_with_no_room_for_it_is_refused_before_anything_is_written() {
        let root = tmp("no-room");
        let rom = g::romfs(&[("big.bin", noise(3, 1 << 20))], &[]);
        let solid = g::ncz(&g::program_nca_for_ncz_exefs_last(b"MAIN", &rom), None);
        let nsz = root.join("games/solid.nsz");
        std::fs::write(&nsz, g::pfs0(&[("prog.ncz", solid)])).unwrap();
        let nsp = root.join("games/plain.nsp");
        let plain = g::program_nca(g::exefs(b"MAIN"), &rom);
        std::fs::write(&nsp, g::pfs0(&[("prog.nca", plain)])).unwrap();
        let img = root.join("extract/RomFS.img");
        let part = root.join("extract/RomFS.img.part");
        let full = |_: &Path| Some(10u64 << 20);
        let o = ImageOptions {
            free_bytes: Some(&full),
            ..Default::default()
        };
        let open = || Opened::open(&nsz, &g::keys(), &Options::default()).unwrap();
        let refused = |r: Result<bool>| {
            assert!(
                matches!(&r, Err(Error::Msg(m)) if m.starts_with("not enough space for ")),
                "{r:?}"
            );
        };
        refused(write_image_in_order(&open(), &g::keys(), &img, &o).map(|r| r.is_some()));
        refused(write_image(&nsp, None, Arc::new(g::keys()), &img, &o).map(|_| true));
        assert!(!root.join("extract").exists(), "nothing was written");
        // an image already there stays as it was
        std::fs::create_dir_all(root.join("extract")).unwrap();
        std::fs::write(&img, b"earlier").unwrap();
        refused(write_image_in_order(&open(), &g::keys(), &img, &o).map(|r| r.is_some()));
        refused(write_image(&nsp, None, Arc::new(g::keys()), &img, &o).map(|_| true));
        assert_eq!(std::fs::read(&img).unwrap(), b"earlier");
        assert!(!part.exists());
        // with room, both are written
        let room = |_: &Path| Some(u64::MAX);
        let o = ImageOptions {
            free_bytes: Some(&room),
            ..Default::default()
        };
        write_image_in_order(&open(), &g::keys(), &img, &o)
            .unwrap()
            .expect("a solid programme");
        write_image(&nsp, None, Arc::new(g::keys()), &img, &o).unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    /// The container moved under the descriptor (another version at the same path): the mount
    /// refuses it rather than reading through the old index.  A container outside Documents is
    /// refused when writing.  A solid `.ncz` is refused unless allowed.
    #[test]
    fn a_replaced_container_an_outside_path_and_a_solid_ncz_are_refused() {
        let root = tmp("refuse");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let game = root.join("games/game.nsp");
        std::fs::write(
            &game,
            g::pfs0(&[("prog.nca", g::program_nca(g::exefs(b"MAIN"), &image))]),
        )
        .unwrap();
        let img = root.join("extract/RomFS.img");
        let r = write_descriptor(
            &root,
            &game,
            None,
            &g::keys(),
            &img,
            &DescriptorOptions::default(),
        )
        .unwrap();
        // same NCA name, same length, other bytes in the tables: only the hash catches it
        let mut other = image.clone();
        let last = other.len() - 1;
        other[last] ^= 0x55;
        std::fs::write(
            &game,
            g::pfs0(&[("prog.nca", g::program_nca(g::exefs(b"MAIN"), &other))]),
        )
        .unwrap();
        let err = Mount::open(&root, &r.sidecar, Arc::new(g::keys()), cfg())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("not the ones"), "{err}");

        let outside = std::env::temp_dir().join("nup-nca-outside.nsp");
        let err = write_descriptor(
            &root,
            &outside,
            None,
            &g::keys(),
            &img,
            &DescriptorOptions::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("outside Documents"), "{err}");

        let nca = g::program_nca_for_ncz(g::exefs(b"MAIN"), &image);
        std::fs::write(
            root.join("games/solid.nsz"),
            g::pfs0(&[("prog.ncz", g::ncz(&nca, None))]),
        )
        .unwrap();
        let err = write_descriptor(
            &root,
            Path::new("games/solid.nsz"),
            None,
            &g::keys(),
            &img,
            &DescriptorOptions::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("solid"), "{err}");
        let allowed = DescriptorOptions {
            allow_solid_ncz: true,
            say: None,
            title: None,
        };
        let r = write_descriptor(
            &root,
            Path::new("games/solid.nsz"),
            None,
            &g::keys(),
            &img,
            &allowed,
        )
        .unwrap();
        let m = Mount::open(&root, &r.sidecar, Arc::new(g::keys()), cfg()).unwrap();
        assert_eq!(m.romfs().workers(), 1);
        let mut head = vec![0u8; 8];
        m.read_image_at(32 + 0x200, &mut head).unwrap();
        assert_eq!(&head, b"OLD-DATA");
        std::fs::remove_dir_all(&root).ok();
    }

    /// The tree walker agrees with `hc_vfs::romfs` on every file (paths, offsets, sizes) and adds
    /// the empty directories; the index is breadth-first with byte-sorted runs, as the host checks.
    #[test]
    fn the_index_is_the_romfs_tree_sorted_breadth_first() {
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let read = |off: u64, buf: &mut [u8]| {
            buf.copy_from_slice(&image[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        let (_, _, tree) = read_tables(&read, image.len() as u64).unwrap();
        let ents = dm_entries(&tree);
        assert_eq!(ents[0].a, 1);
        // every directory's run is sorted by bytes ("Zeta" < "a" < "data.bin" < "empty_dir" < "sound")
        for d in ents.iter().filter(|e| e.is_dir) {
            let run = &ents[d.a as usize..(d.a + d.b) as usize];
            assert!(run.windows(2).all(|w| w[0].name < w[1].name));
        }
        let root: Vec<String> = ents[1..1 + ents[0].b as usize]
            .iter()
            .map(|e| String::from_utf8_lossy(&e.name).into())
            .collect();
        assert_eq!(root, ["Zeta", "a", "data.bin", "empty_dir", "sound"]);
        let oracle = hc_vfs::romfs::RomFs::parse(&image).unwrap();
        let mut offsets: Vec<(u64, u64)> = ents
            .iter()
            .filter(|e| !e.is_dir)
            .map(|e| (e.a - 32, e.b))
            .collect();
        let mut want: Vec<(u64, u64)> = oracle.entries.iter().map(|e| (e.offset, e.size)).collect();
        offsets.sort();
        want.sort();
        assert_eq!(offsets, want);
        // a duplicate name is refused, not skipped
        let dup = g::romfs(&[("x.bin", vec![1]), ("x.bin", vec![2])], &[]);
        let read = |off: u64, buf: &mut [u8]| {
            buf.copy_from_slice(&dup[off as usize..off as usize + buf.len()]);
            Ok(())
        };
        assert!(
            read_tables(&read, dup.len() as u64)
                .unwrap_err()
                .to_string()
                .contains("twice")
        );
    }

    #[test]
    fn image_index_rejects_wrapping_entry_count() {
        let path =
            std::env::temp_dir().join(format!("ibuilder-nup-g2-5-{}.img", std::process::id()));
        // 32-byte DMROMFS1 header + 24-byte index, with cnt = 0xAAAA_AAAA_AAAA_AAAB
        // so cnt * 24 wraps to 8 <= 24 on 64-bit without u128 check.
        let mut img = vec![0u8; HEAD_SIZE + ENT_SIZE];
        img[..8].copy_from_slice(b"DMROMFS1");
        img[8..16].copy_from_slice(&(HEAD_SIZE as u64).to_le_bytes());
        img[16..24].copy_from_slice(&(ENT_SIZE as u64).to_le_bytes());
        img[24..32].copy_from_slice(&0xAAAA_AAAA_AAAA_AAABu64.to_le_bytes());
        std::fs::write(&path, &img).unwrap();
        let err = image_index(&path).unwrap_err().to_string();
        let _ = std::fs::remove_file(&path);
        assert!(
            err.contains("do not fit the index"),
            "unexpected error: {err}"
        );
    }
}
