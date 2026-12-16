//! RomFS: the game's asset tree, and the hash layer that hides it.
//!
//! **No magic at the image start** — the header is a table of offsets, so a reader that looks for
//! `IVFC` or `-rom` at offset 0 of the section finds nothing and wrongly concludes the decryption
//! failed.  The `IVFC` lives one layer up: the NCA fs-header's RomFS superblock (fs-header + 0x8,
//! 0x138 bytes) is a *HierarchicalIntegrity* header whose levels give the logical offset of the
//! image inside the section:
//!
//! ```text
//! superblock 0x00 "IVFC"        0x14 max-layers (informational: 7 on real NCAs)
//!            0x04 version      0x18 levels: { u64 logical offset, u64 hash data size,
//!            0x08 master-hash size                 u32 block size (log2), u32 reserved }
//!            0x0C level count                + 0x20 signature salt, master hash at 0xC0
//! ```
//!
//! Only six level headers fit, so the table is walked until it stops being monotonic; the **last
//! level is the data level**, and its `logical offset` is where the RomFS image starts (0x14000 on
//! the measured MK8D and Grizzy control NCAs — five 16 KiB hash blocks before it).
//!
//! The image itself (measured, 0x50-byte header):
//!
//! ```text
//! 0x00 u64 header length (0x50)   0x18 u64 dir-meta offset   0x38 u64 file-meta offset
//! 0x08 u64 dir-hash offset        0x20 u64 dir-meta size     0x40 u64 file-meta size
//! 0x10 u64 dir-hash size          0x28 u64 file-hash offset  0x48 u64 data offset
//! ```
//!
//! `DirMeta` (0x18 + name, offsets relative to the **dir-meta table**): `parent, sibling, child,
//! file, hash`, `u32 name_len`, name padded to 4.  `FileMeta` (0x20 + name, offsets relative to the
//! **file-meta table**): `parent, sibling, u64 offset (from data_offset), u64 size, u32 hash`,
//! `u32 name_len`.  The two bases differ — using the dir-meta base for file entries silently reads
//! directory records as files.  On the measured control NCAs the metadata tables sit *after* the
//! file data (data at image+0x200, tables at image+0x15e4c0), which is why a reader must trust
//! `data_offset` rather than assume an ordering.

#![deny(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;

use sha2::{Digest, Sha256};

pub const HEADER_LEN: usize = 0x50;

/// The RomFS superblock of an NCA fs-header: `"IVFC"` plus up to six level headers and the master
/// hash.
pub const IVFC_MAGIC: [u8; 4] = *b"IVFC";
pub const IVFC_SUPERBLOCK_LEN: usize = 0x138;
pub const IVFC_LEVEL_AT: usize = 0x10;
pub const IVFC_LEVEL_LEN: usize = 0x18;
pub const IVFC_MAX_LEVELS: usize = 6;
/// Where the master hash sits in the superblock.
const IVFC_MASTER_HASH_AT: usize = 0xC0;

#[derive(Debug)]
pub enum RomFsError {
    TooShort(usize),
    /// The fs-header's superblock does not start with `IVFC`; carries what it did start with.
    NoIvfc([u8; 4]),
    /// `header_length` was neither 0x50 nor 0x60.
    BadHeader(u64),
    /// A table or the image starts past the end of what the caller supplied.
    OutOfBounds(u64),
}

impl fmt::Display for RomFsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RomFsError::TooShort(n) => write!(f, "RomFS: en-tête tronqué ({n} octets)"),
            RomFsError::NoIvfc(m) => {
                write!(f, "IVFC: magie inattendue {:?}", String::from_utf8_lossy(m))
            }
            RomFsError::BadHeader(len) => {
                write!(f, "RomFS: longueur d'en-tête {len:#x} inattendue")
            }
            RomFsError::OutOfBounds(at) => write!(f, "RomFS: table hors de l'image (0x{at:x})"),
        }
    }
}

impl std::error::Error for RomFsError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub logical_offset: u64,
    pub hash_data_size: u64,
    pub block_size_log2: u32,
}

impl Level {
    pub fn block_size(&self) -> u64 {
        1u64.checked_shl(self.block_size_log2).unwrap_or(0)
    }
}

/// The integrity header of a RomFS section: one level per hash layer, the last one being the data.
#[derive(Debug, Clone, Default)]
pub struct Ivfc {
    pub levels: Vec<Level>,
    pub master_hash_size: u32,
    pub master_hash: Vec<u8>,
}

impl Ivfc {
    /// Reads the level table.  The declared level count cannot be trusted (it reads 7 on a real
    /// control NCA while only six 0x18-byte headers fit before the salt), so the table is walked
    /// until a level stops looking like one: zero size, a block size outside 2^9..2^24, or a
    /// logical offset that does not grow.
    pub fn parse(superblock: &[u8]) -> Option<Ivfc> {
        if superblock.len() < IVFC_LEVEL_AT + IVFC_LEVEL_LEN {
            return None;
        }
        if superblock.get(0..4)? != IVFC_MAGIC {
            return None;
        }
        let master_hash_size = u32at(superblock, 0x08)?;
        let mut levels: Vec<Level> = Vec::new();
        let mut previous = 0u64;
        for i in 0..IVFC_MAX_LEVELS {
            let at = IVFC_LEVEL_AT + i * IVFC_LEVEL_LEN;
            let (Some(logical_offset), Some(hash_data_size), Some(block_size_log2)) = (
                u64at(superblock, at),
                u64at(superblock, at + 8),
                u32at(superblock, at + 0x10),
            ) else {
                break;
            };
            let ordered = levels.is_empty() || logical_offset > previous;
            if hash_data_size == 0 || !(9..=24).contains(&block_size_log2) || !ordered {
                break;
            }
            previous = logical_offset;
            levels.push(Level {
                logical_offset,
                hash_data_size,
                block_size_log2,
            });
        }
        if levels.is_empty() {
            return None;
        }
        let size = (master_hash_size as usize).min(0x40);
        let master_hash = superblock
            .get(IVFC_MASTER_HASH_AT..IVFC_MASTER_HASH_AT + size)
            .unwrap_or(&[])
            .to_vec();
        Some(Ivfc {
            levels,
            master_hash_size,
            master_hash,
        })
    }

    /// Where the RomFS image starts, relative to the beginning of the section.
    pub fn data_start(&self) -> usize {
        self.levels
            .last()
            .map(|l| l.logical_offset as usize)
            .unwrap_or(0)
    }

    /// The image's logical length, from the data level (the section is padded past it).
    pub fn data_len(&self) -> u64 {
        self.levels.last().map(|l| l.hash_data_size).unwrap_or(0)
    }
}

/// What [`verify_ivfc`] checked: the chain from the data level up to the master hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IvfcReport {
    /// Hash levels in the superblock, the data level included.
    pub levels: usize,
    /// Blocks hashed over the whole chain (every level, not just the data).
    pub blocks: u64,
    /// Bytes hashed at the data level (the `IVFC` data size).
    pub data_len: u64,
    /// The master hash recomputed from the data, hex.
    pub master: [u8; 32],
    /// Whether it equals the superblock's stored master hash.
    pub master_ok: bool,
}

/// Recomputes the IVFC hash chain of one RomFS section and compares every table with the one above
/// it, ending on the master hash the FS header stores.
///
/// `read(offset, buf)` fills `buf` with `offset`-relative **section** bytes (hash layers included);
/// the caller decides how to decrypt them.  Layout, measured on the Jack Move base/update NCAs and
/// the MK8D control NCAs:
///
/// ```text
/// level i  : logical_offset (its hash table), block_size (chunks of level i+1 it hashes)
/// level n-1: the data level; its region is [logical_offset, +hash_data_size)
/// used[i]  = ceil(used[i+1] / block(i+1)) * 32      (SHA-256 per block, 32-byte entries)
/// master   = SHA-256 over level 0's table zero-padded to its block, vs the superblock's master
/// ```
///
/// IVFC verification reader callback returning a read error message on failure.
pub type IvfcRead<'a> = &'a mut dyn FnMut(u64, &mut [u8]) -> Result<(), String>;

/// A partial final block is zero-padded to the block size, as the format does.  A mismatch is
/// returned with the level, block and both digests — never a silent pass.
pub fn verify_ivfc(ivfc: &Ivfc, read: IvfcRead<'_>) -> Result<IvfcReport, String> {
    let levels = &ivfc.levels;
    let n = levels.len();
    if n < 2 {
        return Err(format!(
            "IVFC: {n} niveau(x), une chaîne en demande au moins 2"
        ));
    }
    if ivfc.master_hash.len() < 32 {
        return Err(format!(
            "IVFC: hash maître de {} octets, 32 attendus",
            ivfc.master_hash.len()
        ));
    }
    const MAX_IVFC_BLOCK: u64 = 64 << 20;
    const TABLE_CHUNK_HASHES: usize = 2048; // 64 KiB of 32-byte SHA-256 digests
    let mut used = vec![0u64; n];
    used[n - 1] = levels[n - 1].hash_data_size;
    if levels[0].block_size() == 0 || levels[0].block_size() > MAX_IVFC_BLOCK {
        return Err(format!(
            "IVFC: niveau 0 de taille de bloc invalide (0x{:x})",
            levels[0].block_size()
        ));
    }
    for i in (0..n - 1).rev() {
        let block = levels[i + 1].block_size();
        if block == 0 || block > MAX_IVFC_BLOCK {
            return Err(format!(
                "IVFC: niveau {} de taille de bloc invalide (0x{:x})",
                i + 1,
                block
            ));
        }
        used[i] = used[i + 1]
            .div_ceil(block)
            .checked_mul(32)
            .ok_or_else(|| format!("IVFC: débordement de taille sur la table du niveau {i}"))?;
        if used[i] > levels[i].hash_data_size {
            return Err(format!(
                "IVFC: table du niveau {i} de 0x{:x} octets, région de 0x{:x}",
                used[i], levels[i].hash_data_size
            ));
        }
        if levels[i].logical_offset.checked_add(used[i]).is_none()
            || levels[i + 1]
                .logical_offset
                .checked_add(used[i + 1])
                .is_none()
        {
            return Err(format!("IVFC: débordement d'offset au niveau {i}"));
        }
    }

    let mut blocks = 0u64;
    let mut table_buf = vec![0u8; TABLE_CHUNK_HASHES * 32];
    for i in (0..n - 1).rev() {
        let block = levels[i + 1].block_size() as usize;
        let mut chunk = vec![0u8; block];
        let mut at = 0u64;
        let mut index = 0u64;
        let mut table_pos = 0u64;
        let mut buf_start = 0u64;
        let mut buf_len = 0usize;
        while at < used[i + 1] {
            let need_off = index * 32;
            if need_off < buf_start || (need_off - buf_start) as usize + 32 > buf_len {
                let rem = (used[i] - need_off) as usize;
                let take_tbl = rem.min(table_buf.len());
                read(
                    levels[i].logical_offset + need_off,
                    &mut table_buf[..take_tbl],
                )?;
                buf_start = need_off;
                buf_len = take_tbl;
                table_pos = need_off + take_tbl as u64;
            }
            let take = ((used[i + 1] - at) as usize).min(block);
            chunk.fill(0);
            read(levels[i + 1].logical_offset + at, &mut chunk[..take])?;
            let mut hash = Sha256::new();
            hash.update(&chunk);
            let digest = hash.finalize();
            let off_in_buf = (need_off - buf_start) as usize;
            let want = &table_buf[off_in_buf..off_in_buf + 32];
            if digest[..] != *want {
                return Err(format!(
                    "IVFC: niveau {} bloc {index} (offset 0x{:x}) : sha256 {} != table du niveau {i} {}",
                    i + 1,
                    levels[i + 1].logical_offset + at,
                    hex(&digest),
                    hex(want)
                ));
            }
            index += 1;
            at += take as u64;
            blocks += 1;
        }
        let mut tail_off = index * 32;
        if tail_off < table_pos {
            let start_in_buf = (tail_off - buf_start) as usize;
            if table_buf[start_in_buf..buf_len].iter().any(|b| *b != 0) {
                return Err(format!(
                    "IVFC: table du niveau {i} plus longue que ses {index} hachages"
                ));
            }
            tail_off = table_pos;
        }
        while tail_off < used[i] {
            let take_tbl = ((used[i] - tail_off) as usize).min(table_buf.len());
            read(
                levels[i].logical_offset + tail_off,
                &mut table_buf[..take_tbl],
            )?;
            if table_buf[..take_tbl].iter().any(|b| *b != 0) {
                return Err(format!(
                    "IVFC: table du niveau {i} plus longue que ses {index} hachages"
                ));
            }
            tail_off += take_tbl as u64;
        }
    }

    // The master hash covers level 0's **block**, zero-padded: the table uses 32 bytes
    // (`used[0]`) but the level's region is a full block, and Nintendo hashes the block.
    // Measured on Jack Move's update: hashing the 0x4000 region reproduces the fs-header's
    // master hash exactly, hashing only the 32 used bytes does not.
    let top_total = levels[0].block_size().max(used[0]);
    let mut hash = Sha256::new();
    let mut top_at = 0u64;
    while top_at < used[0] {
        let take = ((used[0] - top_at) as usize).min(table_buf.len());
        read(levels[0].logical_offset + top_at, &mut table_buf[..take])?;
        hash.update(&table_buf[..take]);
        top_at += take as u64;
    }
    if top_total > used[0] {
        table_buf.fill(0);
        let mut pad = top_total - used[0];
        while pad > 0 {
            let take = (pad as usize).min(table_buf.len());
            hash.update(&table_buf[..take]);
            pad -= take as u64;
        }
    }
    let digest = hash.finalize();
    let mut master = [0u8; 32];
    master.copy_from_slice(&digest);
    let master_ok = master == ivfc.master_hash[..32];
    if !master_ok {
        return Err(format!(
            "IVFC: master recalculé {} (table 0 sur 0x{:x} octets) != stocké {}",
            hex(&master),
            top_total,
            hex(&ivfc.master_hash[..32])
        ));
    }
    Ok(IvfcReport {
        levels: n,
        blocks,
        data_len: used[n - 1],
        master,
        master_ok,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub len: u64,
    pub dir_hash: (u64, u64),
    pub dir_meta: (u64, u64),
    pub file_hash: (u64, u64),
    pub file_meta: (u64, u64),
    pub data: u64,
}

impl Default for Header {
    fn default() -> Header {
        Header {
            len: HEADER_LEN as u64,
            dir_hash: (0, 0),
            dir_meta: (0, 0),
            file_hash: (0, 0),
            file_meta: (0, 0),
            data: 0,
        }
    }
}

impl Header {
    pub fn parse(image: &[u8]) -> Result<Header, RomFsError> {
        if image.len() < HEADER_LEN {
            return Err(RomFsError::TooShort(image.len()));
        }
        let len = u64at(image, 0x00).ok_or(RomFsError::TooShort(image.len()))?;
        if len != HEADER_LEN as u64 && len != 0x60 {
            return Err(RomFsError::BadHeader(len));
        }
        let table = |at: usize| -> (u64, u64) {
            (
                u64at(image, at).unwrap_or(0),
                u64at(image, at + 8).unwrap_or(0),
            )
        };
        let header = Header {
            len,
            dir_hash: table(0x08),
            dir_meta: table(0x18),
            file_hash: table(0x28),
            file_meta: table(0x38),
            data: u64at(image, 0x48).unwrap_or(0),
        };
        // `data_offset` lies inside the image and after the header; the tables may sit either side
        // of it (on real NCAs they follow the data), so only the header's own fields are checked.
        if header.data < len {
            return Err(RomFsError::BadHeader(len));
        }
        Ok(header)
    }

    /// The span covering the four tables, relative to the image start: what a reader has to fetch
    /// when the image is too large to hold whole.
    pub fn tables(&self) -> (u64, u64) {
        let start = self
            .dir_hash
            .0
            .min(self.dir_meta.0)
            .min(self.file_hash.0)
            .min(self.file_meta.0);
        let end = [
            self.dir_hash.0.saturating_add(self.dir_hash.1),
            self.dir_meta.0.saturating_add(self.dir_meta.1),
            self.file_hash.0.saturating_add(self.file_hash.1),
            self.file_meta.0.saturating_add(self.file_meta.1),
        ]
        .into_iter()
        .max()
        .unwrap_or(start);
        (start, end.max(start))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    /// Offset of the file's data from the start of the RomFS image (already includes `data_offset`).
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct RomFs {
    pub entries: Vec<Entry>,
}

fn u32at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn u64at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        b.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

impl RomFs {
    /// Parses a whole image (header at offset 0).
    pub fn parse(image: &[u8]) -> Result<RomFs, RomFsError> {
        let header = Header::parse(image)?;
        RomFs::from_tables(&header, image, 0)
    }

    /// Locates the image through the fs-header's `IVFC` superblock and parses it.  This is the
    /// path the NCA reader uses: no scan, no guessing at a header that has no magic.
    pub fn open(section: &[u8], superblock: &[u8]) -> Result<RomFs, RomFsError> {
        let magic: [u8; 4] = superblock
            .get(0..4)
            .and_then(|m| m.try_into().ok())
            .unwrap_or([0u8; 4]);
        let ivfc = Ivfc::parse(superblock).ok_or(RomFsError::NoIvfc(magic))?;
        let start = ivfc.data_start();
        let image = section
            .get(start..)
            .ok_or(RomFsError::OutOfBounds(start as u64))?;
        RomFs::parse(image)
    }

    /// Parses the tables out of `window`, which starts `window_start` bytes into the image.  Lets a
    /// caller fetch only the metadata of a multi-gigabyte image: table offsets are rebased, and a
    /// record outside the window simply stops the walk.
    pub fn from_tables(
        header: &Header,
        window: &[u8],
        window_start: u64,
    ) -> Result<RomFs, RomFsError> {
        let mut walker = Walker {
            header,
            window,
            window_start,
            depth_limit: 24,
            entries: Vec::new(),
            seen: BTreeSet::new(),
            seen_files: BTreeSet::new(),
        };
        walker.directory(0, "", 0);
        let mut entries = walker.entries;
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(RomFs { entries })
    }

    pub fn find(&self, path: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| {
            e.path
                .trim_start_matches('/')
                .eq_ignore_ascii_case(path.trim_start_matches('/'))
        })
    }

    pub fn total_size(&self) -> u64 {
        self.entries
            .iter()
            .fold(0u64, |acc, e| acc.saturating_add(e.size))
    }
}

struct Walker<'a> {
    header: &'a Header,
    window: &'a [u8],
    window_start: u64,
    depth_limit: usize,
    entries: Vec<Entry>,
    /// Directory offsets already visited, so a corrupt sibling chain cannot loop.
    seen: BTreeSet<u64>,
    /// File record offsets already listed, so a corrupt file sibling chain cannot loop (C-2.6).
    seen_files: BTreeSet<u32>,
}

impl Walker<'_> {
    fn slice(&self, absolute: u64, len: usize) -> Option<&[u8]> {
        let start = absolute.checked_sub(self.window_start)? as usize;
        self.window.get(start..start.checked_add(len)?)
    }

    fn name(&self, absolute: u64, len: usize) -> String {
        self.slice(absolute, len)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }

    /// Walks one directory record: its file chain first, then its child chain depth-first.
    fn directory(&mut self, offset: u64, prefix: &str, depth: usize) {
        if depth > self.depth_limit || !self.seen.insert(offset) {
            return;
        }
        let record = self.header.dir_meta.0.saturating_add(offset);
        let Some(head) = self.slice(record, 0x18) else {
            return;
        };
        let child = u32at(head, 0x08).unwrap_or(u32::MAX);
        let first_file = u32at(head, 0x0C).unwrap_or(u32::MAX);
        let name_len = u32at(head, 0x14).unwrap_or(0) as usize;
        let name = self.name(record.saturating_add(0x18), name_len);
        let here = if name.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}/{name}")
        };

        let mut file = first_file;
        let mut guard = 0;
        while file != u32::MAX && guard < 100_000 {
            guard += 1;
            if !self.seen_files.insert(file) {
                break; // a file record already listed: the sibling chain loops
            }
            let at = self.header.file_meta.0.saturating_add(file as u64);
            let (sibling, file_offset, size, name_len) = match self.slice(at, 0x20) {
                Some(entry) => (
                    u32at(entry, 0x04).unwrap_or(u32::MAX),
                    u64at(entry, 0x08).unwrap_or(0),
                    u64at(entry, 0x10).unwrap_or(0),
                    u32at(entry, 0x1C).unwrap_or(0) as usize,
                ),
                None => break,
            };
            let file_name = self.name(at.saturating_add(0x20), name_len);
            self.entries.push(Entry {
                path: format!("{here}/{file_name}"),
                offset: self.header.data.saturating_add(file_offset),
                size,
            });
            file = sibling;
        }

        let mut directory = child;
        let mut guard = 0;
        while directory != u32::MAX && guard < 100_000 {
            guard += 1;
            if self.seen.contains(&(directory as u64)) {
                break; // a directory already visited: the sibling chain loops
            }
            let at = self.header.dir_meta.0.saturating_add(directory as u64);
            let sibling = match self.slice(at, 0x18) {
                Some(entry) => u32at(entry, 0x04).unwrap_or(u32::MAX),
                None => break,
            };
            self.directory(directory as u64, &here, depth + 1);
            directory = sibling;
        }
    }
}

/// An `.nro` binary (`NRO0` magic at offset `0x10`) discovered in a RomFS tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NroCandidate {
    pub path: String,
    pub offset: u64,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// Scans `entries` for valid `NRO0` modules, computing each candidate's SHA-256 digest.
pub fn scan_nro_entries<F>(entries: &[Entry], mut read: F) -> Vec<NroCandidate>
where
    F: FnMut(u64, &mut [u8]) -> Result<(), String>,
{
    let mut out = Vec::new();
    for e in entries {
        if e.size < 0x80 || !e.path.to_ascii_lowercase().ends_with(".nro") {
            continue;
        }
        let mut head = [0u8; 0x20];
        if read(e.offset, &mut head).is_err() || &head[0x10..0x14] != b"NRO0" {
            continue;
        }
        if e.size > 64 << 20 {
            continue;
        }
        let mut data = vec![0u8; e.size as usize];
        if read(e.offset, &mut data).is_err() {
            continue;
        }
        let digest: [u8; 32] = Sha256::digest(&data).into();
        out.push(NroCandidate {
            path: e.path.clone(),
            offset: e.offset,
            size: e.size,
            sha256: digest,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put64(b: &mut [u8], at: usize, v: u64) {
        b[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// Lays out an image the way a packer does, but with the metadata after the data as the
    /// measured control NCAs have it: root holds `a.bin`, the subdirectory `sub` holds `b.bin`.
    fn image() -> Vec<u8> {
        let mut image = vec![0u8; 0x120];
        let dir_meta = 0x50u64;
        let dir_meta_size = 0x34u64;
        let file_meta = dir_meta + dir_meta_size;
        let file_meta_size = 0x50u64;
        let data = 0x100u64;

        put64(&mut image, 0x00, 0x50);
        put64(&mut image, 0x08, dir_meta);
        put64(&mut image, 0x18, dir_meta);
        put64(&mut image, 0x20, dir_meta_size);
        put64(&mut image, 0x28, file_meta);
        put64(&mut image, 0x38, file_meta);
        put64(&mut image, 0x40, file_meta_size);
        put64(&mut image, 0x48, data);

        // Directory 0: root, empty name, child 0x18, first file 0.
        let root = dir_meta as usize;
        put32(&mut image, root, 0);
        put32(&mut image, root + 0x04, u32::MAX);
        put32(&mut image, root + 0x08, 0x18);
        put32(&mut image, root + 0x0C, 0);
        put32(&mut image, root + 0x10, u32::MAX);
        put32(&mut image, root + 0x14, 0);
        // Directory 0x18: "sub", its first file is 0x28.
        let sub = root + 0x18;
        put32(&mut image, sub, 0);
        put32(&mut image, sub + 0x04, u32::MAX);
        put32(&mut image, sub + 0x08, u32::MAX);
        put32(&mut image, sub + 0x0C, 0x28);
        put32(&mut image, sub + 0x10, u32::MAX);
        put32(&mut image, sub + 0x14, 3);
        image[sub + 0x18..sub + 0x1B].copy_from_slice(b"sub");

        // File 0: "a.bin", 5 bytes at data+0, the only file of the root.
        let a = file_meta as usize;
        put32(&mut image, a, 0);
        put32(&mut image, a + 0x04, u32::MAX);
        put64(&mut image, a + 0x08, 0);
        put64(&mut image, a + 0x10, 5);
        put32(&mut image, a + 0x18, u32::MAX);
        put32(&mut image, a + 0x1C, 5);
        image[a + 0x20..a + 0x25].copy_from_slice(b"a.bin");
        // File 0x28: "b.bin" in "sub", 3 bytes at data+8.
        let b = a + 0x28;
        put32(&mut image, b, 0x18);
        put32(&mut image, b + 0x04, u32::MAX);
        put64(&mut image, b + 0x08, 8);
        put64(&mut image, b + 0x10, 3);
        put32(&mut image, b + 0x18, u32::MAX);
        put32(&mut image, b + 0x1C, 5);
        image[b + 0x20..b + 0x25].copy_from_slice(b"b.bin");

        image[data as usize..data as usize + 5].copy_from_slice(b"hello");
        image[data as usize + 8..data as usize + 11].copy_from_slice(b"XYZ");
        image
    }

    /// `levels` is what a real superblock holds: six headers, the last one being the data level.
    fn superblock(levels: &[(u64, u64, u32)], master: [u8; 32]) -> Vec<u8> {
        let mut b = vec![0u8; IVFC_SUPERBLOCK_LEN];
        b[0..4].copy_from_slice(&IVFC_MAGIC);
        put32(&mut b, 0x04, 0x20000);
        put32(&mut b, 0x08, 0x20);
        // The measured NCAs declare 7 here while only six headers exist: the walk ignores it.
        put32(&mut b, 0x0C, 7);
        for (i, (offset, size, block)) in levels.iter().enumerate() {
            let at = IVFC_LEVEL_AT + i * IVFC_LEVEL_LEN;
            put64(&mut b, at, *offset);
            put64(&mut b, at + 8, *size);
            put32(&mut b, at + 0x10, *block);
        }
        b[IVFC_MASTER_HASH_AT..IVFC_MASTER_HASH_AT + 0x20].copy_from_slice(&master);
        b
    }

    #[test]
    fn tables_does_not_wrap_on_huge_table_spans() {
        let mut h = Header::parse(&{
            let mut b = vec![0u8; HEADER_LEN];
            put64(&mut b, 0, HEADER_LEN as u64);
            put64(&mut b, 0x48, HEADER_LEN as u64);
            b
        })
        .unwrap();
        h.dir_hash = (0x10, u64::MAX);
        h.dir_meta = (0x20, 0x10);
        h.file_hash = (0x30, 0x10);
        h.file_meta = (0x40, 0x10);
        let (start, end) = h.tables();
        assert_eq!(start, 0x10);
        assert_eq!(end, u64::MAX);
    }

    #[test]
    fn a_truncated_image_is_refused() {
        assert!(matches!(
            RomFs::parse(&[0u8; 8]),
            Err(RomFsError::TooShort(8))
        ));
        // A full-size buffer whose header length is nonsense is refused, not walked as if empty.
        assert!(matches!(
            RomFs::parse(&[0u8; 0x100]),
            Err(RomFsError::BadHeader(0))
        ));
    }

    /// The two bases matter: file records live at the file-meta table, directory records at the
    /// dir-meta table.  Reading both from one base is what made the first version list nothing.
    #[test]
    fn lists_paths_sizes_and_data_offsets() {
        let image = image();
        let romfs = RomFs::parse(&image).unwrap();
        let paths: Vec<&str> = romfs.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/a.bin", "/sub/b.bin"]);

        let a = romfs.find("a.bin").unwrap();
        assert_eq!((a.offset, a.size), (0x100, 5));
        assert_eq!(
            &image[a.offset as usize..(a.offset + a.size) as usize],
            b"hello"
        );

        let b = romfs.find("/sub/b.bin").unwrap();
        assert_eq!((b.offset, b.size), (0x108, 3));
        assert_eq!(
            &image[b.offset as usize..(b.offset + b.size) as usize],
            b"XYZ"
        );
        assert_eq!(romfs.total_size(), 8);
    }

    /// C-2.6: a file sibling chain that loops back on itself, and a directory sibling chain that
    /// loops, are each walked once instead of up to 100 000 times.
    #[test]
    fn sibling_cycles_are_walked_once() {
        let mut image = image();
        let file_meta = 0x50 + 0x34;
        // a.bin's sibling is itself; sub's sibling is itself
        put32(&mut image, file_meta + 0x04, 0);
        put32(&mut image, 0x50 + 0x18 + 0x04, 0x18);
        let romfs = RomFs::parse(&image).unwrap();
        let paths: Vec<&str> = romfs.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/a.bin", "/sub/b.bin"]);
    }

    /// The image is only findable through the fs-header's IVFC levels: the section starts with the
    /// hash layers, and the last level's logical offset is the header.
    #[test]
    fn opens_the_image_through_the_ivfc_levels() {
        let image = image();
        let ivfc = superblock(
            &[
                (0, 0x1000, 14),
                (0x1000, 0x1000, 14),
                (0x2000, image.len() as u64, 14),
            ],
            [0xAB; 32],
        );

        let parsed = Ivfc::parse(&ivfc).expect("levels");
        assert_eq!(parsed.levels.len(), 3);
        assert_eq!(parsed.data_start(), 0x2000);
        assert_eq!(parsed.data_len(), image.len() as u64);
        assert_eq!(parsed.master_hash, vec![0xAB; 32]);

        let mut section = vec![0u8; 0x2000];
        section.extend_from_slice(&image);
        let romfs = RomFs::open(&section, &ivfc).unwrap();
        assert_eq!(romfs.entries.len(), 2);
        assert!(romfs.find("control.nacp").is_none());
        assert_eq!(romfs.find("sub/b.bin").unwrap().size, 3);

        // A superblock that is not an IVFC header is named, not silently treated as offset 0.
        assert!(matches!(
            RomFs::open(&section, &[0u8; 0x138]),
            Err(RomFsError::NoIvfc(_))
        ));
        assert!(Ivfc::parse(&[0u8; 0x40]).is_none());
        // An image start past the section is refused rather than clamped to the end.
        assert!(matches!(
            RomFs::open(&section[..0x1000], &ivfc),
            Err(RomFsError::OutOfBounds(_))
        ));
    }

    /// A reader that only fetched the metadata of a large image must get the same tree: every
    /// internal offset is rebased on `window_start`.
    #[test]
    fn parses_a_metadata_window_without_the_file_data() {
        let image = image();
        let header = Header::parse(&image).unwrap();
        let (start, end) = header.tables();
        assert_eq!((start, end), (0x50, 0x50 + 0x34 + 0x50));

        let window = &image[start as usize..end as usize];
        let romfs = RomFs::from_tables(&header, window, start).unwrap();
        let paths: Vec<&str> = romfs.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/a.bin", "/sub/b.bin"]);
        assert_eq!(romfs.find("a.bin").unwrap().offset, 0x100);
    }

    /// The IVFC chain on a synthetic three-level section: two 0x200 data blocks, their hashes in
    /// level 1, that table's one hash in level 0, and the master hash over it.  `verify_ivfc` must
    /// recompute every link; a flipped data byte must fail at the right level and block.
    #[test]
    fn the_ivfc_chain_is_recomputed_to_the_master_hash() {
        use sha2::{Digest, Sha256};
        let sha = |bytes: &[u8]| -> [u8; 32] {
            let mut h = Sha256::new();
            h.update(bytes);
            h.finalize().into()
        };
        let block = 0x200usize;
        let data = vec![0x5Au8; 2 * block];
        let mut level1 = Vec::new();
        for chunk in data.chunks(block) {
            level1.extend_from_slice(&sha(chunk));
        }
        assert_eq!(level1.len(), 64);
        let mut padded = vec![0u8; block];
        padded[..level1.len()].copy_from_slice(&level1);
        let level0 = sha(&padded);
        let mut top = vec![0u8; block];
        top[..32].copy_from_slice(&level0);
        let master = sha(&top);

        let mut section = vec![0u8; 0x800];
        section[..32].copy_from_slice(&level0);
        section[0x200..0x240].copy_from_slice(&level1);
        section[0x400..].copy_from_slice(&data);

        let ivfc = superblock(
            &[
                (0, 0x200, 9),
                (0x200, 0x200, 9),
                (0x400, data.len() as u64, 9),
            ],
            master,
        );
        let ivfc = Ivfc::parse(&ivfc).unwrap();
        {
            let mut read = |off: u64, buf: &mut [u8]| {
                let at = off as usize;
                buf.copy_from_slice(&section[at..at + buf.len()]);
                Ok(())
            };
            let report = verify_ivfc(&ivfc, &mut read).unwrap();
            assert_eq!(report.levels, 3);
            assert_eq!(report.data_len, data.len() as u64);
            assert_eq!(report.blocks, 3, "1 bloc de table + 2 blocs de données");
            assert!(report.master_ok, "master {}", hex(&report.master));
        }

        // One flipped byte in the data: the first data block's hash no longer matches level 1.
        section[0x400] ^= 0xFF;
        let mut read = |off: u64, buf: &mut [u8]| {
            let at = off as usize;
            buf.copy_from_slice(&section[at..at + buf.len()]);
            Ok(())
        };
        let err = verify_ivfc(&ivfc, &mut read).unwrap_err();
        assert!(err.contains("niveau 2 bloc 0"), "{err}");
        assert!(err.contains("sha256"), "{err}");
    }

    #[test]
    fn scans_nro_candidates_and_skips_non_nro() {
        let mut nro = vec![0u8; 0x100];
        nro[0x10..0x14].copy_from_slice(b"NRO0");
        let other = vec![0x11u8; 0x100];
        let mut blob = nro.clone();
        blob.extend_from_slice(&other);
        let entries = vec![
            Entry {
                path: "/plugins/mod.nro".into(),
                offset: 0,
                size: nro.len() as u64,
            },
            Entry {
                path: "/plugins/fake.nro".into(),
                offset: nro.len() as u64,
                size: other.len() as u64,
            },
            Entry {
                path: "/data.bin".into(),
                offset: 0,
                size: nro.len() as u64,
            },
        ];
        let found = scan_nro_entries(&entries, |off, buf| {
            let at = off as usize;
            buf.copy_from_slice(&blob[at..at + buf.len()]);
            Ok(())
        });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "/plugins/mod.nro");
    }
}
