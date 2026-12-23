//! AES-128-CTR-Ex, the `EncryptionType = 4` of a game-update NCA section.
//!
//! CTR-Ex is the CTR of [`crate::ctr`] with two additions, both read out of the section's FS
//! header: the section is cut into **buckets** whose bounds and 32-bit counter values live in a
//! *bucket tree* (`BKTR`), and each bucket's counter is the section's `UpperCounter` with its low
//! 32 bits replaced by that bucket's value.  Bytes at an absolute NCA media offset `o` therefore
//! use the counter block
//!
//! ```text
//! [ BE64(upper) with bytes 4..8 := BE32(bucket value) ][ BE64(o / 0x10) ]
//! ```
//!
//! and the block is incremented as a big-endian 128-bit integer every 16 bytes — the same walk as
//! [`crate::ctr::Ctr`], only with a different starting block.
//!
//! Two different tables carry buckets, and a section uses one of them:
//!
//! * [`PatchInfo`] (`FsHeader + 0x100`): update NCAs.  Two `BucketInfo`s, the *indirect* mapping
//!   (base RomFS → patch RomFS, entry size 0x14: `{ virtual offset u64, physical offset u64,
//!   source u32 }` — no length, a range ends at the next entry's virtual offset, and `source` 0/1
//!   picks base NCA section offset / update section offset; see [`IndirectSource`]) and the
//!   *AES-CTR-Ex* table proper (entry size
//!   0x10: `{ start offset u64, encryption u8, reserved[3], generation u32 }`).  The tables sit at
//!   the end of the section's data and are themselves encrypted with **plain** CTR (the section's
//!   upper counter, no per-bucket value); only the section payload before them is CTR-Ex.
//! * [`SparseInfo`] (`FsHeader + 0x148`): sparse base applications.  Its table lives at an absolute
//!   NCA offset, is decrypted with an upper counter whose own generation field is replaced by
//!   `generation << 16`, and maps virtual to physical offsets.  The sparse *virtual* offset is also
//!   the CTR low half for reads of the sparse layer; that remapping belongs to the IO layer, which
//!   is [`crate::sparse`] — this module only parses the table.
//!
//! # What is verified
//!
//! The `PatchInfo` path is verified against a real update NCA of Mario Kart 8 Deluxe
//! (`d6b077ff7faf99d85179ab145182db0b.nca`, section 0, `EncryptionType = 4`, inside the `secure`
//! partition of a SuperXCI): four buckets, and the RomFS superblock at section offset 0x24000
//! decrypts to `header_size = 0x50` with its four table extents ascending and in range; the string
//! table at 0xa32e00 decrypts to the game's font names (`DFP_GBZY7.TTF`, `DFT_C7.ttc`,
//! `FOT-NewRodinProN-B.otf`).  The bucket values are load-bearing: any other generation gives noise.
//! That test is `#[ignore]`d because it needs the 12 GB image; see `measured_update_section`.
//!
//! The `SparseInfo` layout and table counter are implemented from the format (nxdumptool/LibHac)
//! but **not** verified here: no sparse NCA was available, and this image's FS headers carry an
//! all-zero `SparseInfo`.  The module says so rather than pretending otherwise.

#![deny(unsafe_code)]

use std::fmt;

use ibuilder_shadersplit::aes::Aes128;

use crate::ctr::Ctr;

pub const BKTR_MAGIC: [u8; 4] = *b"BKTR";
pub const BKTR_VERSION: u32 = 1;
pub const FS_HEADER_LEN: usize = 0x200;
/// `FsHeader + 0x100`: two [`BucketInfo`]s, indirect then AES-CTR-Ex.
pub const PATCH_INFO_AT: usize = 0x100;
/// `FsHeader + 0x140`: the section's `UpperCounter`, little-endian `u64`.
pub const UPPER_IV_AT: usize = 0x140;
/// `FsHeader + 0x148`: [`SparseInfo`], for sections with a sparse layer.
pub const SPARSE_INFO_AT: usize = 0x148;
/// `FsHeader + 0x4`: the section's `EncryptionType`.
pub const ENCRYPTION_AT: usize = 0x4;
pub const ENCRYPTION_AES_CTR_EX: u8 = 4;

const ENTRY_LEN: usize = 0x10;
pub(crate) const NODE_LEN: usize = 0x4000;
pub(crate) const NODE_HEADER_LEN: usize = 0x10;
/// `(0x4000 - 0x10) / 0x10`: AES-CTR-Ex entries per entry node.
const ENTRIES_PER_NODE: usize = (NODE_LEN - NODE_HEADER_LEN) / ENTRY_LEN;
/// An `indirect` entry is 0x14 packed bytes: `{ u64 virtual offset, u64 physical offset, u32 source }`.
pub const INDIRECT_ENTRY_LEN: usize = 0x14;
/// `(0x4000 - 0x10) / 0x14` = 818: indirect entries per entry node.
const INDIRECT_PER_NODE: usize = (NODE_LEN - NODE_HEADER_LEN) / INDIRECT_ENTRY_LEN;
/// A ceiling so a corrupt count cannot allocate gigabytes.
pub(crate) const MAX_ENTRIES: u32 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    TooShort {
        need: usize,
        got: usize,
    },
    BadMagic([u8; 4]),
    Version(u32),
    EntryCount(u32),
    SetCount {
        got: u32,
        want: u32,
    },
    Node {
        index: u32,
        want: u32,
    },
    EntryCountMismatch {
        got: usize,
        want: u32,
    },
    NotAscending {
        index: usize,
    },
    Unaligned(u64),
    BadEncryption(u8),
    /// An indirect entry's source word was neither 0 (base) nor 1 (update).
    BadSource(u32),
    OutOfRange {
        offset: u64,
        end: u64,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooShort { need, got } => write!(f, "CTR-Ex: {got} octets, {need} requis"),
            Error::BadMagic(m) => write!(
                f,
                "CTR-Ex: magie {:?}, \"BKTR\" attendu",
                String::from_utf8_lossy(m)
            ),
            Error::Version(v) => write!(f, "CTR-Ex: version de table {v}"),
            Error::EntryCount(n) => write!(f, "CTR-Ex: {n} entrées, refusé"),
            Error::SetCount { got, want } => write!(f, "CTR-Ex: {got} nœuds, {want} attendus"),
            Error::Node { index, want } => write!(f, "CTR-Ex: nœud {index}, {want} attendu"),
            Error::EntryCountMismatch { got, want } => {
                write!(f, "CTR-Ex: {got} entrées lues, {want} annoncées")
            }
            Error::NotAscending { index } => write!(f, "CTR-Ex: entrée {index} non croissante"),
            Error::Unaligned(o) => write!(f, "CTR-Ex: offset 0x{o:x} non aligné sur 16"),
            Error::BadEncryption(b) => write!(f, "CTR-Ex: octet de chiffrement {b}"),
            Error::BadSource(w) => write!(
                f,
                "CTR-Ex: source indirecte {w} (0 = base, 1 = mise à jour)"
            ),
            Error::OutOfRange { offset, end } => {
                write!(
                    f,
                    "CTR-Ex: offset 0x{offset:x} hors de la section (fin 0x{end:x})"
                )
            }
        }
    }
}

impl std::error::Error for Error {}

fn le_u32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(buf[at..at + 4].try_into().unwrap())
}

fn le_u64(buf: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(buf[at..at + 8].try_into().unwrap())
}

/// `BucketTreeHeader` as stored in an FS header: `"BKTR"`, version, entry count, 4 reserved bytes.
///
/// ```text
/// 0x0 "BKTR"   0x4 version (1)   0x8 entry count   0xC reserved
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BucketTreeHeader {
    pub magic: [u8; 4],
    pub version: u32,
    pub entry_count: u32,
}

impl BucketTreeHeader {
    pub const LEN: usize = 0x10;

    pub fn parse(buf: &[u8]) -> Result<BucketTreeHeader, Error> {
        if buf.len() < Self::LEN {
            return Err(Error::TooShort {
                need: Self::LEN,
                got: buf.len(),
            });
        }
        let magic: [u8; 4] = buf[..4].try_into().unwrap();
        if magic != BKTR_MAGIC {
            return Err(Error::BadMagic(magic));
        }
        let version = le_u32(buf, 4);
        if version > BKTR_VERSION {
            return Err(Error::Version(version));
        }
        let entry_count = le_u32(buf, 8);
        if entry_count == 0 || entry_count > MAX_ENTRIES {
            return Err(Error::EntryCount(entry_count));
        }
        Ok(BucketTreeHeader {
            magic,
            version,
            entry_count,
        })
    }
}

/// One `NcaBucketInfo`: where its table is, how big it is, and the [`BucketTreeHeader`] that says
/// how many entries it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BucketInfo {
    pub offset: u64,
    pub size: u64,
    pub header: BucketTreeHeader,
}

impl BucketInfo {
    pub const LEN: usize = 0x20;

    pub fn parse(buf: &[u8]) -> Result<BucketInfo, Error> {
        if buf.len() < Self::LEN {
            return Err(Error::TooShort {
                need: Self::LEN,
                got: buf.len(),
            });
        }
        Ok(BucketInfo {
            offset: le_u64(buf, 0),
            size: le_u64(buf, 8),
            header: BucketTreeHeader::parse(&buf[0x10..0x20])?,
        })
    }
}

/// `FsHeader + 0x100`, the two bucket trees of an update section.  Offsets are relative to the
/// start of the section's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchInfo {
    /// Virtually recombines the base RomFS with this patch (entries of 0x14 bytes).
    pub indirect: BucketInfo,
    /// The AES-CTR-Ex buckets proper (entries of 0x10 bytes).
    pub aes_ctr_ex: BucketInfo,
}

impl PatchInfo {
    pub const LEN: usize = 0x40;

    /// Parses the patch info of an FS header.  Returns [`Error::BadMagic`] when the header holds no
    /// `BKTR` (a plain CTR/XTS section, whose patch area is zeroed).
    pub fn parse(fs_header: &[u8]) -> Result<PatchInfo, Error> {
        let at = PATCH_INFO_AT;
        if fs_header.len() < at + Self::LEN {
            return Err(Error::TooShort {
                need: at + Self::LEN,
                got: fs_header.len(),
            });
        }
        let indirect = BucketInfo::parse(&fs_header[at..at + 0x20]);
        let aes_ctr_ex = BucketInfo::parse(&fs_header[at + 0x20..at + 0x40]);
        match (indirect, aes_ctr_ex) {
            (Ok(indirect), Ok(aes_ctr_ex)) => Ok(PatchInfo {
                indirect,
                aes_ctr_ex,
            }),
            (Err(e), _) | (_, Err(e)) => Err(e),
        }
    }
}

/// Which storage an `indirect` range is read from.
///
/// Measured on the MK8D update NCA (3647 entries): `0` ranges carry offsets **relative to the base
/// RomFS section's start** (`0xef6c50..0x1aec1eab0`, i.e. inside the base's 7.2 GB section), `1`
/// ranges carry offsets **relative to the update section's start** (`0..0x11fe58380`, up to the
/// indirect table itself).  The two populations are 7,326,008,368 and 4,829,965,776 bytes — the
/// base's RomFS bytes and the update's own payload — and their spans tile the whole virtual section
/// (`0..0x2d48d7200`) with no hole.
///
/// The two are *different* spaces: a base offset counts from the base section (hash layers
/// included), an update offset from the update section, where the update's own bytes are **packed**
/// (independent of where they sit virtually).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndirectSource {
    /// Read from the base NCA's section, at `physical_offset` from the section's start.
    Base,
    /// Read from the update NCA's section, at `physical_offset` from the section's start.
    Update,
}

impl IndirectSource {
    fn from_word(word: u32) -> Result<IndirectSource, Error> {
        match word {
            0 => Ok(IndirectSource::Base),
            1 => Ok(IndirectSource::Update),
            other => Err(Error::BadSource(other)),
        }
    }
}

/// One entry of the `PatchInfo.indirect` tree: `{ virtual offset u64, physical offset u64, source u32 }`,
/// 0x14 packed bytes.  The format stores **no length**: a range ends where the next entry starts (and
/// the last one at the tree's end offset), which is why [`IndirectTable`] keeps the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndirectEntry {
    pub virtual_offset: u64,
    pub physical_offset: u64,
    pub source: IndirectSource,
}

/// A parsed `PatchInfo.indirect` bucket tree: the ranges of a virtual section, in ascending virtual
/// order, each naming the storage its bytes come from.
#[derive(Debug, Clone, Default)]
pub struct IndirectTable {
    entries: Vec<IndirectEntry>,
    end: u64,
}

impl IndirectTable {
    /// `table` must already be decrypted with [`decrypt_table`]; `header` is the `BKTR` header of the
    /// [`BucketInfo`] that describes it.
    pub fn parse(header: &BucketTreeHeader, table: &[u8]) -> Result<IndirectTable, Error> {
        let (nodes, end) = walk_nodes(header, table, INDIRECT_PER_NODE)?;
        let mut entries: Vec<IndirectEntry> = Vec::with_capacity(header.entry_count as usize);
        for node in &nodes {
            let count = le_u32(node, 4) as usize;
            for i in 0..count {
                let at = NODE_HEADER_LEN + i * INDIRECT_ENTRY_LEN;
                let virtual_offset = le_u64(node, at);
                let physical_offset = le_u64(node, at + 8);
                let source = IndirectSource::from_word(le_u32(node, at + 0x10))?;
                if let Some(previous) = entries.last()
                    && virtual_offset <= previous.virtual_offset
                {
                    return Err(Error::NotAscending {
                        index: entries.len(),
                    });
                }
                if virtual_offset >= end {
                    return Err(Error::NotAscending {
                        index: entries.len(),
                    });
                }
                entries.push(IndirectEntry {
                    virtual_offset,
                    physical_offset,
                    source,
                });
            }
        }
        if entries.len() != header.entry_count as usize {
            return Err(Error::EntryCountMismatch {
                got: entries.len(),
                want: header.entry_count,
            });
        }
        Ok(IndirectTable { entries, end })
    }

    /// Reads the indirect table out of `raw_table` (the section bytes at `patch.indirect.offset`),
    /// decrypts it with plain CTR, and parses it.
    pub fn from_patch_info(
        key: &[u8; 16],
        upper: u64,
        section_offset: u64,
        patch: &PatchInfo,
        raw_table: &[u8],
    ) -> Result<IndirectTable, Error> {
        let mut table = raw_table.to_vec();
        decrypt_table(key, upper, section_offset, &patch.indirect, &mut table);
        IndirectTable::parse(&patch.indirect.header, &table)
    }

    pub fn entries(&self) -> &[IndirectEntry] {
        &self.entries
    }

    /// Where the last range ends: the virtual section's end, as the tree declares it (rounded up to
    /// 0x200 on the measured NCA).
    pub fn end(&self) -> u64 {
        self.end
    }

    /// The virtual half-open span `[start, end)` of entry `index`.
    pub fn span(&self, index: usize) -> (u64, u64) {
        let start = self.entries[index].virtual_offset;
        let end = self
            .entries
            .get(index + 1)
            .map(|e| e.virtual_offset)
            .unwrap_or(self.end);
        (start, end)
    }

    /// The entry covering `offset`, with its span: `Some((index, start, end))`.
    pub fn cover(&self, offset: u64) -> Option<(usize, u64, u64)> {
        let i = self.entries.partition_point(|e| e.virtual_offset <= offset);
        if i == 0 {
            return None;
        }
        let (start, end) = self.span(i - 1);
        if offset < end {
            Some((i - 1, start, end))
        } else {
            None
        }
    }

    /// Bytes each storage provides, over the whole tree.
    pub fn bytes(&self, source: IndirectSource) -> u64 {
        (0..self.entries.len())
            .filter(|i| self.entries[*i].source == source)
            .map(|i| {
                let (start, end) = self.span(i);
                end - start
            })
            .sum()
    }
}

/// `FsHeader + 0x148`, the sparse layer of a base application.
///
/// ```text
/// 0x0 BucketInfo (table offset/size/header)   0x20 physical offset   0x28 generation u16
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparseInfo {
    pub table: BucketInfo,
    /// Absolute NCA offset the table's own offset is relative to (nxdumptool: "relative to the
    /// start of the NCA content file").
    pub physical_offset: u64,
    pub generation: u16,
}

impl SparseInfo {
    pub const LEN: usize = 0x30;

    pub fn parse(fs_header: &[u8]) -> Result<SparseInfo, Error> {
        let at = SPARSE_INFO_AT;
        if fs_header.len() < at + Self::LEN {
            return Err(Error::TooShort {
                need: at + Self::LEN,
                got: fs_header.len(),
            });
        }
        Ok(SparseInfo {
            table: BucketInfo::parse(&fs_header[at..at + 0x20])?,
            physical_offset: le_u64(fs_header, at + 0x20),
            generation: u16::from_le_bytes(fs_header[at + 0x28..at + 0x2A].try_into().unwrap()),
        })
    }

    /// Parses `SparseInfo` for a section that **has** a sparse layer (`generation != 0`), without
    /// refusing `entry_count == 0`.
    ///
    /// The layout is exactly `FsHeader + 0x148`:
    ///
    /// ```text
    /// +0x148 table offset u64   +0x150 table size u64   +0x158 "BKTR"/version/entry_count/reserved
    /// +0x168 physical offset u64   +0x170 generation u16   +0x172 reserved [u8; 6]
    /// ```
    ///
    /// `generation != 0 && entry_count == 0` is a valid sparse layer whose whole section reads as
    /// zeros: [`crate::sparse`] presents it as such, and there is no table to decrypt.  [`parse`]
    /// still refuses a `BKTR` with no entry, because that is not a table — this constructor is the
    /// one the sparse IO layer uses.  `Ok(None)` means `generation == 0` (no sparse layer).
    pub fn parse_sparse_layer(fs_header: &[u8]) -> Result<Option<SparseInfo>, Error> {
        let at = SPARSE_INFO_AT;
        if fs_header.len() < at + Self::LEN {
            return Err(Error::TooShort {
                need: at + Self::LEN,
                got: fs_header.len(),
            });
        }
        let generation = u16::from_le_bytes(fs_header[at + 0x28..at + 0x2A].try_into().unwrap());
        if generation == 0 {
            return Ok(None);
        }
        let raw_header = &fs_header[at + 0x10..at + 0x20];
        let magic: [u8; 4] = raw_header[..4].try_into().unwrap();
        if magic != BKTR_MAGIC {
            return Err(Error::BadMagic(magic));
        }
        let version = le_u32(raw_header, 4);
        if version > BKTR_VERSION {
            return Err(Error::Version(version));
        }
        let entry_count = le_u32(raw_header, 8);
        if entry_count > MAX_ENTRIES {
            return Err(Error::EntryCount(entry_count));
        }
        Ok(Some(SparseInfo {
            table: BucketInfo {
                offset: le_u64(fs_header, at),
                size: le_u64(fs_header, at + 8),
                header: BucketTreeHeader {
                    magic,
                    version,
                    entry_count,
                },
            },
            physical_offset: le_u64(fs_header, at + 0x20),
            generation,
        }))
    }

    /// `generation != 0`: the section has a sparse layer (the format's `ExistsSparseLayer()`).
    pub fn has_sparse_layer(&self) -> bool {
        self.generation != 0
    }

    /// Absolute NCA offset of the sparse table, returning `None` on `u64` overflow.
    pub fn checked_table_offset(&self) -> Option<u64> {
        self.physical_offset.checked_add(self.table.offset)
    }

    /// Absolute NCA offset of the sparse table.
    pub fn table_offset(&self) -> u64 {
        self.physical_offset + self.table.offset
    }

    /// The upper counter used to decrypt the sparse table itself.
    ///
    /// `upper` is the 8-byte `NcaAesCtrUpperIv` at `FsHeader + 0x140` read LE: its low 32 bits are
    /// the section's `Generation`, its high 32 bits the `SecureValue` (`FsHeader + 0x144`).  The
    /// sparse table's counter replaces the Generation word with `generation << 16`, so once the
    /// block is written big-endian the 16 bytes are exactly
    ///
    /// ```text
    /// ctr[0..4]  = SecureValue          (FsHeader + 0x144, u32 LE, written BE)
    /// ctr[4..8]  = generation << 16     (u32, written BE)
    /// ctr[8..16] = (abs_offset >> 4)    (absolute table offset; `counter_block` adds it)
    /// ```
    ///
    /// `abs_offset = SparseInfo.physical_offset + SparseInfo.table.offset`.  Clearing the high half
    /// of `upper` and OR-ing `generation << 16` into the low half is what produces those bytes —
    /// the secure value is the half that survives, never the one replaced.
    pub fn table_upper(&self, upper: u64) -> u64 {
        (upper & 0xFFFF_FFFF_0000_0000) | ((self.generation as u64) << 16)
    }
}

/// The sparse layer's generation (`FsHeader + 0x148 + 0x28`, a little-endian `u16`), readable even
/// when the rest of `SparseInfo` is zeroed: `0` means the section has **no** sparse layer
/// (nxdumptool's `has_sparse_layer = generation != 0`).  Check this before [`SparseInfo::parse`]: a
/// section without a sparse layer has a zeroed bucket header too, and parsing it first would report
/// a bad `BKTR` magic — the wrong problem.
pub fn sparse_generation(fs_header: &[u8]) -> Result<u16, Error> {
    let at = SPARSE_INFO_AT + 0x28;
    fs_header
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes(b.try_into().unwrap()))
        .ok_or(Error::TooShort {
            need: at + 2,
            got: fs_header.len(),
        })
}

/// The section's `EncryptionType` byte (FS header + 0x4).
pub fn section_encryption(fs_header: &[u8]) -> Result<u8, Error> {
    if fs_header.len() <= ENCRYPTION_AT {
        return Err(Error::TooShort {
            need: ENCRYPTION_AT + 1,
            got: fs_header.len(),
        });
    }
    Ok(fs_header[ENCRYPTION_AT])
}

/// The section's `UpperCounter` (FS header + 0x140), little-endian.
pub fn section_upper_counter(fs_header: &[u8]) -> Result<u64, Error> {
    if fs_header.len() < UPPER_IV_AT + 8 {
        return Err(Error::TooShort {
            need: UPPER_IV_AT + 8,
            got: fs_header.len(),
        });
    }
    Ok(le_u64(fs_header, UPPER_IV_AT))
}

/// Whether a bucket's payload is encrypted (`Enabled`) or stored as-is (`Disabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
    Enabled,
    Disabled,
}

impl Encryption {
    fn from_byte(b: u8) -> Result<Encryption, Error> {
        match b {
            0 => Ok(Encryption::Enabled),
            1 => Ok(Encryption::Disabled),
            other => Err(Error::BadEncryption(other)),
        }
    }

    pub fn is_enabled(self) -> bool {
        self == Encryption::Enabled
    }
}

/// One AES-CTR-Ex bucket: section offsets `[start, end)` use `generation` as the low 32 bits of the
/// counter's upper half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    pub start: u64,
    pub end: u64,
    pub generation: u32,
    pub encryption: Encryption,
}

impl Bucket {
    pub fn len(&self) -> u64 {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

/// The 16-byte AES-CTR block CTR-Ex uses: `BE64(upper)`, with `BE32(generation)` written over bytes
/// 4..8 when the section is CTR-Ex, then `BE64(media offset / 0x10)`.
pub fn counter_block(upper: u64, generation: Option<u32>, media_offset: u64) -> [u8; 16] {
    let mut block = [0u8; 16];
    block[..8].copy_from_slice(&upper.to_be_bytes());
    block[8..].copy_from_slice(&(media_offset / 0x10).to_be_bytes());
    if let Some(generation) = generation {
        block[4..8].copy_from_slice(&generation.to_be_bytes());
    }
    block
}

/// XORs `buf` with the CTR keystream whose block at `media_offset & !0xF` is `counter_block(..)`.
/// Handles an unaligned start by skipping into the first keystream block.  The keystream is made
/// in batches by [`crate::ctr::xor_keystream_from`] (same counter rule: +1 per 16-byte block).
pub(crate) fn xor_keystream(
    cipher: &Aes128,
    upper: u64,
    generation: Option<u32>,
    media_offset: u64,
    buf: &mut [u8],
) {
    let skip = (media_offset & 0xF) as usize;
    let mut counter = counter_block(upper, generation, media_offset & !0xF);
    crate::ctr::xor_keystream_from(cipher, &mut counter, skip, buf);
}

/// Decrypts a `PatchInfo` bucket tree table in place.  Tables inside the section are plain CTR:
/// the section's upper counter, no per-bucket generation.
pub fn decrypt_table(
    key: &[u8; 16],
    upper: u64,
    section_offset: u64,
    bucket: &BucketInfo,
    raw: &mut [u8],
) {
    Ctr::decrypt(key, upper, section_offset + bucket.offset, raw);
}

/// Decrypts a `SparseInfo` table in place (before it can be parsed).  Not exercised by the measured
/// image; see the module notes.
pub fn decrypt_sparse_table(key: &[u8; 16], upper: u64, sparse: &SparseInfo, raw: &mut [u8]) {
    xor_keystream(
        &Aes128::new(key),
        sparse.table_upper(upper),
        None,
        sparse.table_offset(),
        raw,
    );
}

/// A parsed AES-CTR-Ex section: the section key, its upper counter, its media offset, and its
/// buckets.  Reads are positioned: `decrypt_range` only touches the bytes asked for.
pub struct CtrEx {
    cipher: Aes128,
    upper: u64,
    section_offset: u64,
    buckets: Vec<Bucket>,
}

impl CtrEx {
    /// `table` must already be decrypted with [`decrypt_table`]; `header` is the `BKTR` header from
    /// the [`BucketInfo`] that describes it.
    pub fn new(
        key: &[u8; 16],
        upper: u64,
        section_offset: u64,
        header: &BucketTreeHeader,
        table: &[u8],
    ) -> Result<CtrEx, Error> {
        let buckets = parse_buckets(header, table)?;
        Ok(CtrEx {
            cipher: Aes128::new(key),
            upper,
            section_offset,
            buckets,
        })
    }

    /// Reads the AES-CTR-Ex table out of `raw_table` (the section bytes at
    /// `patch.aes_ctr_ex.offset`), decrypts it with plain CTR, and parses its buckets.
    pub fn from_patch_info(
        key: &[u8; 16],
        upper: u64,
        section_offset: u64,
        patch: &PatchInfo,
        raw_table: &[u8],
    ) -> Result<CtrEx, Error> {
        let mut table = raw_table.to_vec();
        decrypt_table(key, upper, section_offset, &patch.aes_ctr_ex, &mut table);
        CtrEx::new(key, upper, section_offset, &patch.aes_ctr_ex.header, &table)
    }

    pub fn buckets(&self) -> &[Bucket] {
        &self.buckets
    }

    pub fn start(&self) -> u64 {
        self.buckets.first().map_or(0, |b| b.start)
    }

    /// End of the last bucket: where the CTR-Ex storage stops and the bucket tables begin.
    pub fn end(&self) -> u64 {
        self.buckets.last().map_or(0, |b| b.end)
    }

    fn bucket_index(&self, offset: u64) -> Option<usize> {
        let i = self.buckets.partition_point(|b| b.start <= offset);
        if i == 0 {
            return None;
        }
        if offset < self.buckets[i - 1].end {
            Some(i - 1)
        } else {
            None
        }
    }

    /// Decrypts `buf` in place, `buf` starting at section-relative `offset`.  Splits at bucket edges.
    pub fn decrypt_range(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::OutOfRange {
                offset,
                end: self.end(),
            })?;
        if end > self.end() {
            return Err(Error::OutOfRange {
                offset,
                end: self.end(),
            });
        }
        let mut pos = 0usize;
        while pos < buf.len() {
            let at = offset + pos as u64;
            let index = self.bucket_index(at).ok_or(Error::OutOfRange {
                offset: at,
                end: self.end(),
            })?;
            let bucket = &self.buckets[index];
            let n = ((bucket.end - at) as usize).min(buf.len() - pos);
            if bucket.encryption.is_enabled() {
                xor_keystream(
                    &self.cipher,
                    self.upper,
                    Some(bucket.generation),
                    self.section_offset + at,
                    &mut buf[pos..pos + n],
                );
            }
            pos += n;
        }
        Ok(())
    }

    /// Decrypts the section's whole CTR-Ex payload (`[start, end)`).  The `BKTR` tables at the tail
    /// are *not* part of it and stay as they are.
    pub fn decrypt_section(&self, section: &mut [u8]) -> Result<(), Error> {
        let start = self.start();
        let end = self.end();
        if (section.len() as u64) < end {
            return Err(Error::TooShort {
                need: end as usize,
                got: section.len(),
            });
        }
        self.decrypt_range(start, &mut section[start as usize..end as usize])
    }
}

/// Parses the offset node and every entry node of an AES-CTR-Ex table.
///
/// ```text
/// 0x0000 offset node: { index u32, entry-set count u32, end offset u64, then that many u64 starts }
/// 0x4000 entry node:  { index u32, count u32, end offset u64, count * 0x10-byte entries }
/// ```
fn parse_buckets(header: &BucketTreeHeader, table: &[u8]) -> Result<Vec<Bucket>, Error> {
    let (nodes, end) = walk_nodes(header, table, ENTRIES_PER_NODE)?;
    let mut buckets: Vec<Bucket> = Vec::with_capacity(header.entry_count as usize);
    for node in &nodes {
        let count = le_u32(node, 4) as usize;
        for i in 0..count {
            let at = NODE_HEADER_LEN + i * ENTRY_LEN;
            let start = le_u64(node, at);
            let encryption = Encryption::from_byte(node[at + 8])?;
            let generation = le_u32(node, at + 0xC);
            if start & 0xF != 0 {
                return Err(Error::Unaligned(start));
            }
            if let Some(previous) = buckets.last() {
                if start <= previous.start {
                    return Err(Error::NotAscending {
                        index: buckets.len(),
                    });
                }
            } else if start != le_u64(nodes[0], NODE_HEADER_LEN) {
                return Err(Error::NotAscending { index: 0 });
            }
            if start >= end {
                return Err(Error::NotAscending {
                    index: buckets.len(),
                });
            }
            buckets.push(Bucket {
                start,
                end,
                generation,
                encryption,
            });
        }
    }

    if buckets.len() != header.entry_count as usize {
        return Err(Error::EntryCountMismatch {
            got: buckets.len(),
            want: header.entry_count,
        });
    }
    // Every bucket ends where the next one starts; the last one ends at the offset node's end.
    for i in 0..buckets.len() - 1 {
        buckets[i].end = buckets[i + 1].start;
    }
    for (i, bucket) in buckets.iter().enumerate() {
        if bucket.start >= bucket.end {
            return Err(Error::NotAscending { index: i });
        }
    }
    Ok(buckets)
}

/// The offset node and entry nodes of a bucket tree, validated: node indices, counts, and the
/// ascending chain of node end offsets (`starts[set + 1]`, or the tree's end for the last node).
///
/// `capacity` is how many entries fit in one node — `0x10`-byte AES-CTR-Ex entries and `0x14`-byte
/// indirect entries fit different counts, so the caller says which.
pub(crate) fn walk_nodes<'t>(
    header: &BucketTreeHeader,
    table: &'t [u8],
    capacity: usize,
) -> Result<(Vec<&'t [u8]>, u64), Error> {
    if table.len() < NODE_LEN {
        return Err(Error::TooShort {
            need: NODE_LEN,
            got: table.len(),
        });
    }
    if le_u32(table, 0) != 0 {
        return Err(Error::Node {
            index: le_u32(table, 0),
            want: 0,
        });
    }
    let set_count = le_u32(table, 4);
    let end = le_u64(table, 8);
    let want_sets = header.entry_count.div_ceil(capacity as u32);
    if set_count != want_sets {
        return Err(Error::SetCount {
            got: set_count,
            want: want_sets,
        });
    }
    let needed = NODE_LEN + set_count as usize * NODE_LEN;
    if table.len() < needed {
        return Err(Error::TooShort {
            need: needed,
            got: table.len(),
        });
    }
    let starts: Vec<u64> = (0..set_count as usize)
        .map(|k| le_u64(table, NODE_HEADER_LEN + 8 * k))
        .collect();

    let mut nodes = Vec::with_capacity(set_count as usize);
    for (set, start) in starts.iter().enumerate() {
        let node = &table[NODE_LEN + set * NODE_LEN..NODE_LEN + (set + 1) * NODE_LEN];
        let index = le_u32(node, 0);
        let count = le_u32(node, 4);
        if index != set as u32 {
            return Err(Error::Node {
                index,
                want: set as u32,
            });
        }
        if count == 0 || count as usize > capacity {
            return Err(Error::EntryCount(count));
        }
        if set + 1 < set_count as usize && count as usize != capacity {
            return Err(Error::EntryCount(count));
        }
        let expected = if set + 1 < set_count as usize {
            starts[set + 1]
        } else {
            end
        };
        if le_u64(node, 8) != expected {
            return Err(Error::NotAscending { index: set });
        }
        if *start >= expected {
            return Err(Error::NotAscending { index: set });
        }
        nodes.push(node);
    }
    Ok((nodes, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(entry_count: u32) -> BucketTreeHeader {
        BucketTreeHeader {
            magic: BKTR_MAGIC,
            version: BKTR_VERSION,
            entry_count,
        }
    }

    /// Builds a decrypted table the way an NCA stores it: offset node, then entry nodes.
    fn build_table(end: u64, entries: &[(u64, u8, u32)]) -> Vec<u8> {
        let sets = entries.len().div_ceil(ENTRIES_PER_NODE);
        let mut table = vec![0u8; NODE_LEN * (1 + sets)];
        table[0..4].copy_from_slice(&0u32.to_le_bytes());
        table[4..8].copy_from_slice(&(sets as u32).to_le_bytes());
        table[8..16].copy_from_slice(&end.to_le_bytes());
        for k in 0..sets {
            let start = entries[k * ENTRIES_PER_NODE].0;
            table[0x10 + 8 * k..0x18 + 8 * k].copy_from_slice(&start.to_le_bytes());
        }
        for k in 0..sets {
            let base = NODE_LEN * (1 + k);
            let n = (entries.len() - k * ENTRIES_PER_NODE).min(ENTRIES_PER_NODE);
            let node_end = if k + 1 < sets {
                entries[(k + 1) * ENTRIES_PER_NODE].0
            } else {
                end
            };
            table[base..base + 4].copy_from_slice(&(k as u32).to_le_bytes());
            table[base + 4..base + 8].copy_from_slice(&(n as u32).to_le_bytes());
            table[base + 8..base + 16].copy_from_slice(&node_end.to_le_bytes());
            for i in 0..n {
                let (offset, encryption, generation) = entries[k * ENTRIES_PER_NODE + i];
                let at = base + NODE_HEADER_LEN + i * ENTRY_LEN;
                table[at..at + 8].copy_from_slice(&offset.to_le_bytes());
                table[at + 8] = encryption;
                table[at + 0xC..at + 0x10].copy_from_slice(&generation.to_le_bytes());
            }
        }
        table
    }

    /// Builds a decrypted indirect table the way an NCA stores it: offset node, then entry nodes of
    /// 0x14-byte `{ virtual, physical, source }` entries.
    fn build_indirect(end: u64, entries: &[(u64, u64, u32)]) -> Vec<u8> {
        let sets = entries.len().div_ceil(INDIRECT_PER_NODE);
        let mut table = vec![0u8; NODE_LEN * (1 + sets)];
        table[0..4].copy_from_slice(&0u32.to_le_bytes());
        table[4..8].copy_from_slice(&(sets as u32).to_le_bytes());
        table[8..16].copy_from_slice(&end.to_le_bytes());
        for k in 0..sets {
            let start = entries[k * INDIRECT_PER_NODE].0;
            table[0x10 + 8 * k..0x18 + 8 * k].copy_from_slice(&start.to_le_bytes());
        }
        for k in 0..sets {
            let base = NODE_LEN * (1 + k);
            let n = (entries.len() - k * INDIRECT_PER_NODE).min(INDIRECT_PER_NODE);
            let node_end = if k + 1 < sets {
                entries[(k + 1) * INDIRECT_PER_NODE].0
            } else {
                end
            };
            table[base..base + 4].copy_from_slice(&(k as u32).to_le_bytes());
            table[base + 4..base + 8].copy_from_slice(&(n as u32).to_le_bytes());
            table[base + 8..base + 16].copy_from_slice(&node_end.to_le_bytes());
            for i in 0..n {
                let (virtual_offset, physical_offset, source) = entries[k * INDIRECT_PER_NODE + i];
                let at = base + NODE_HEADER_LEN + i * INDIRECT_ENTRY_LEN;
                table[at..at + 8].copy_from_slice(&virtual_offset.to_le_bytes());
                table[at + 8..at + 16].copy_from_slice(&physical_offset.to_le_bytes());
                table[at + 0x10..at + 0x14].copy_from_slice(&source.to_le_bytes());
            }
        }
        table
    }

    /// The 0x14-byte entry: its source says which storage, and its length is the next entry's
    /// virtual offset (nothing is stored).  Values are the shape the MK8D update NCA has.
    #[test]
    fn indirect_entries_carry_their_source_and_span() {
        let table = build_indirect(
            0x8000,
            &[(0, 0xef6c50, 0), (0x2000, 0x100, 1), (0x6000, 0x3000, 1)],
        );
        let indirect = IndirectTable::parse(&header(3), &table).unwrap();
        assert_eq!(indirect.end(), 0x8000);
        assert_eq!(indirect.entries().len(), 3);
        assert_eq!(indirect.span(0), (0, 0x2000));
        assert_eq!(indirect.span(2), (0x6000, 0x8000));
        assert_eq!(indirect.entries()[0].source, IndirectSource::Base);
        assert_eq!(indirect.entries()[1].source, IndirectSource::Update);
        assert_eq!(indirect.entries()[1].physical_offset, 0x100);

        assert_eq!(indirect.cover(0), Some((0, 0, 0x2000)));
        assert_eq!(indirect.cover(0x1FFF), Some((0, 0, 0x2000)));
        assert_eq!(indirect.cover(0x2000), Some((1, 0x2000, 0x6000)));
        assert_eq!(indirect.cover(0x7FFF), Some((2, 0x6000, 0x8000)));
        assert_eq!(indirect.cover(0x8000), None);
        assert_eq!(indirect.bytes(IndirectSource::Base), 0x2000);
        assert_eq!(indirect.bytes(IndirectSource::Update), 0x6000);
    }

    /// More than 818 entries: the walk must cross into the second entry node.
    #[test]
    fn an_indirect_table_over_two_nodes_is_walked() {
        let entries: Vec<(u64, u64, u32)> = (0..819u64)
            .map(|i| (i * 0x200, i * 0x200, (i & 1) as u32))
            .collect();
        let end = 819 * 0x200;
        let table = build_indirect(end, &entries);
        let indirect = IndirectTable::parse(&header(819), &table).unwrap();
        assert_eq!(indirect.entries().len(), 819);
        assert_eq!(indirect.entries()[818].virtual_offset, 818 * 0x200);
        assert_eq!(indirect.span(818), (818 * 0x200, end));
        assert_eq!(
            indirect.cover(818 * 0x200 + 1),
            Some((818, 818 * 0x200, end))
        );
    }

    #[test]
    fn an_indirect_table_with_a_bad_source_or_order_is_refused() {
        let good = build_indirect(0x4000, &[(0, 0, 0), (0x2000, 0, 1)]);
        // Source 2 is neither base nor update: named, not guessed.
        let bad = build_indirect(0x4000, &[(0, 0, 2), (0x2000, 0, 1)]);
        assert!(matches!(
            IndirectTable::parse(&header(2), &bad),
            Err(Error::BadSource(2))
        ));
        // A second entry that does not move forward.
        let bad = build_indirect(0x4000, &[(0x2000, 0, 0), (0, 0, 1)]);
        assert!(matches!(
            IndirectTable::parse(&header(2), &bad),
            Err(Error::NotAscending { .. })
        ));
        // Three entries announced, two stored.
        assert!(matches!(
            IndirectTable::parse(&header(3), &good),
            Err(Error::SetCount { .. }) | Err(Error::EntryCountMismatch { .. })
        ));
        assert!(matches!(
            IndirectTable::parse(&header(2), &good[..NODE_LEN]),
            Err(Error::TooShort { .. })
        ));
    }

    #[test]
    fn bucket_tree_header_checks_magic_version_and_count() {
        let mut raw = [0u8; 0x10];
        raw[..4].copy_from_slice(b"BKTR");
        raw[4..8].copy_from_slice(&1u32.to_le_bytes());
        raw[8..12].copy_from_slice(&4u32.to_le_bytes());
        let h = BucketTreeHeader::parse(&raw).unwrap();
        assert_eq!(h.entry_count, 4);

        raw[0] = b'X';
        assert!(matches!(
            BucketTreeHeader::parse(&raw),
            Err(Error::BadMagic(_))
        ));
        raw[0] = b'B';
        raw[4..8].copy_from_slice(&2u32.to_le_bytes());
        assert!(matches!(
            BucketTreeHeader::parse(&raw),
            Err(Error::Version(2))
        ));
        raw[4..8].copy_from_slice(&1u32.to_le_bytes());
        raw[8..12].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            BucketTreeHeader::parse(&raw),
            Err(Error::EntryCount(0))
        ));
        assert!(matches!(
            BucketTreeHeader::parse(&raw[..8]),
            Err(Error::TooShort { .. })
        ));
    }

    #[test]
    fn patch_info_reads_both_buckets_and_the_upper_counter() {
        let mut fs = vec![0u8; FS_HEADER_LEN];
        fs[ENCRYPTION_AT] = ENCRYPTION_AES_CTR_EX;
        fs[UPPER_IV_AT..UPPER_IV_AT + 8].copy_from_slice(&0x0000_0004_0000_0015u64.to_le_bytes());
        for (i, (offset, size, count)) in [(0xa62a00u64, 0x8000u64, 15u32), (0xa6aa00, 0x8000, 4)]
            .into_iter()
            .enumerate()
        {
            let at = PATCH_INFO_AT + i * 0x20;
            fs[at..at + 8].copy_from_slice(&offset.to_le_bytes());
            fs[at + 8..at + 16].copy_from_slice(&size.to_le_bytes());
            fs[at + 0x10..at + 0x14].copy_from_slice(b"BKTR");
            fs[at + 0x14..at + 0x18].copy_from_slice(&1u32.to_le_bytes());
            fs[at + 0x18..at + 0x1C].copy_from_slice(&count.to_le_bytes());
        }
        let patch = PatchInfo::parse(&fs).unwrap();
        assert_eq!(patch.aes_ctr_ex.offset, 0xa6aa00);
        assert_eq!(patch.aes_ctr_ex.header.entry_count, 4);
        assert_eq!(patch.indirect.header.entry_count, 15);
        assert_eq!(section_encryption(&fs).unwrap(), 4);
        assert_eq!(section_upper_counter(&fs).unwrap(), 0x0000_0004_0000_0015);

        let zeros = vec![0u8; FS_HEADER_LEN];
        assert!(matches!(PatchInfo::parse(&zeros), Err(Error::BadMagic(_))));
    }

    #[test]
    fn sparse_info_counter_rewrites_the_generation_word() {
        let mut fs = vec![0u8; FS_HEADER_LEN];
        let at = SPARSE_INFO_AT;
        fs[at..at + 8].copy_from_slice(&0x1234u64.to_le_bytes());
        fs[at + 8..at + 16].copy_from_slice(&0x4000u64.to_le_bytes());
        fs[at + 0x10..at + 0x14].copy_from_slice(b"BKTR");
        fs[at + 0x14..at + 0x18].copy_from_slice(&1u32.to_le_bytes());
        fs[at + 0x18..at + 0x1C].copy_from_slice(&2u32.to_le_bytes());
        fs[at + 0x20..at + 0x28].copy_from_slice(&0x9000u64.to_le_bytes());
        fs[at + 0x28..at + 0x2A].copy_from_slice(&7u16.to_le_bytes());
        let sparse = SparseInfo::parse(&fs).unwrap();
        assert_eq!(sparse.table_offset(), 0x9000 + 0x1234);
        assert_eq!(
            sparse.table_upper(0x0000_0004_0000_0015),
            0x0000_0004_0007_0000
        );
    }

    #[test]
    fn buckets_cover_the_table_and_carry_their_generation() {
        let table = build_table(0x1000, &[(0, 0, 0x15), (0x200, 0, 4), (0x800, 1, 0x13)]);
        let ctr = CtrEx::new(
            &[0x33; 16],
            0x0000_0004_0000_0015,
            0x4000,
            &header(3),
            &table,
        )
        .unwrap();
        assert_eq!(ctr.start(), 0);
        assert_eq!(ctr.end(), 0x1000);
        let b = ctr.buckets();
        assert_eq!((b[0].start, b[0].end, b[0].generation), (0, 0x200, 0x15));
        assert_eq!((b[1].start, b[1].end, b[1].generation), (0x200, 0x800, 4));
        assert_eq!(
            (b[2].start, b[2].end, b[2].generation),
            (0x800, 0x1000, 0x13)
        );
        assert!(!b[2].encryption.is_enabled());
    }

    #[test]
    fn a_second_entry_node_is_walked() {
        let mut entries: Vec<(u64, u8, u32)> =
            (0..0x400u64).map(|i| (i * 0x10, 0, i as u32)).collect();
        // Reserve the last bucket's end past every start.
        let end = 0x400 * 0x10;
        entries.truncate(0x400);
        let table = build_table(end, &entries);
        let ctr = CtrEx::new(&[0u8; 16], 0, 0, &header(0x400), &table).unwrap();
        assert_eq!(ctr.buckets().len(), 0x400);
        assert_eq!(ctr.buckets()[0x3FF].start, 0x3FF0);
        assert_eq!(ctr.end(), end);
    }

    #[test]
    fn a_short_or_lying_table_is_refused() {
        let good = build_table(0x1000, &[(0, 0, 1), (0x800, 0, 2)]);
        assert!(matches!(
            CtrEx::new(&[0u8; 16], 0, 0, &header(2), &good[..0x1000]),
            Err(Error::TooShort { .. })
        ));
        // Claim three entries where the table holds two.
        assert!(matches!(
            CtrEx::new(&[0u8; 16], 0, 0, &header(3), &good),
            Err(Error::SetCount { .. }) | Err(Error::EntryCountMismatch { .. })
        ));
        // A table whose buckets are not ascending.
        let bad = build_table(0x1000, &[(0x800, 0, 1), (0, 0, 2)]);
        assert!(matches!(
            CtrEx::new(&[0u8; 16], 0, 0, &header(2), &bad),
            Err(Error::NotAscending { .. })
        ));
    }

    #[test]
    fn decryption_uses_the_bucket_value_and_round_trips() {
        let table = build_table(0x800, &[(0, 0, 0x15), (0x400, 0, 4)]);
        let key = [0x5Au8; 16];
        let upper = 0x0000_0004_0000_0015;
        let ctr = CtrEx::new(&key, upper, 0x4000, &header(2), &table).unwrap();

        let mut plain = vec![0u8; 0x600];
        for (i, b) in plain.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut sealed = plain.clone();
        // CTR is its own inverse: sealing through the same API gives the ciphertext.
        ctr.decrypt_range(0, &mut sealed).unwrap();
        assert_ne!(sealed, plain);
        // The first 0x400 bytes used generation 0x15; different bytes on each side of 0x400.
        let mut other = sealed.clone();
        xor_keystream(
            &Aes128::new(&key),
            upper,
            Some(4),
            0x4000 + 0x400,
            &mut other[0x400..0x500],
        );
        assert_ne!(&other[0x400..0x500], &sealed[0x400..0x500]);

        ctr.decrypt_range(0, &mut sealed).unwrap();
        assert_eq!(sealed, plain);
    }

    #[test]
    fn disabled_buckets_and_unaligned_reads_behave() {
        let table = build_table(0x400, &[(0, 1, 7)]);
        let ctr = CtrEx::new(&[0x11; 16], 0, 0, &header(1), &table).unwrap();
        let plain = vec![0xABu8; 0x100];
        let mut buf = plain.clone();
        ctr.decrypt_range(0x10, &mut buf[0x10..]).unwrap();
        assert_eq!(buf, plain);

        // Same keystream whether the range starts aligned or one byte in.
        let table = build_table(0x400, &[(0, 0, 3)]);
        let ctr = CtrEx::new(&[0x11; 16], 0, 0, &header(1), &table).unwrap();
        let mut a = [0u8; 0x41];
        ctr.decrypt_range(0, &mut a).unwrap();
        let mut b = [0u8; 0x41];
        ctr.decrypt_range(1, &mut b[1..]).unwrap();
        assert_eq!(&b[1..], &a[1..]);
        assert!(matches!(
            ctr.decrypt_range(0x400, &mut [0u8; 1]),
            Err(Error::OutOfRange { .. })
        ));
    }

    /// The per-bucket counter must be exactly the plain CTR block with bytes 4..8 replaced; compare
    /// against `Ctr` for the no-generation case so the two modules cannot drift.
    #[test]
    fn counter_agrees_with_plain_ctr() {
        let key = [0x7Cu8; 16];
        let upper = 0x0000_0001_0000_0002;
        let offset = 0x12340u64;
        let mut a: Vec<u8> = (0..0x123).map(|i| (i % 253) as u8).collect();
        let mut b = a.clone();
        Ctr::decrypt(&key, upper, offset, &mut a);
        xor_keystream(&Aes128::new(&key), upper, None, offset, &mut b);
        assert_eq!(a, b);

        let block = counter_block(upper, Some(0xABCD), offset);
        assert_eq!(&block[..4], &[0x00, 0x00, 0x00, 0x01]);
        assert_eq!(&block[4..8], &0xABCDu32.to_be_bytes());
        assert_eq!(&block[8..], &(offset / 0x10).to_be_bytes());
    }

    #[test]
    fn the_full_section_api_stops_at_the_bucket_tables() {
        let end = 0x800u64;
        let table = build_table(end, &[(0, 0, 1), (0x400, 0, 2)]);
        let ctr = CtrEx::new(&[0x22; 16], 0, 0, &header(2), &table).unwrap();
        let mut section = vec![0u8; end as usize + 0x100];
        let before = section.clone();
        ctr.decrypt_section(&mut section).unwrap();
        assert_ne!(&section[..end as usize], &before[..end as usize]);
        assert_eq!(&section[end as usize..], &before[end as usize..]);
        assert!(matches!(
            ctr.decrypt_section(&mut section[..0x100]),
            Err(Error::TooShort { .. })
        ));
    }

    /// The measured Mario Kart 8 Deluxe update NCA: 4 buckets, RomFS header at 0x24000, font names in
    /// the string table at 0xa32e00.  Needs the 12 GB image:
    ///
    /// ```text
    /// HC_CTR_EX_XCI=…xci HC_CTR_EX_KEYS=…/prod.keys \
    ///   cargo test -p hc-vfs --release ctr_ex -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "lit un XCI réel (HC_CTR_EX_XCI, HC_CTR_EX_KEYS)"]
    fn measured_update_section() {
        use std::fs::File;
        use std::io::{Read, Seek, SeekFrom};

        let (Ok(xci), Ok(keys_path)) = (
            std::env::var("HC_CTR_EX_XCI"),
            std::env::var("HC_CTR_EX_KEYS"),
        ) else {
            eprintln!("HC_CTR_EX_XCI / HC_CTR_EX_KEYS absents, test sauté");
            return;
        };
        let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path).unwrap()).unwrap();
        let mut file = File::open(&xci).unwrap();
        let file_len = file.metadata().unwrap().len();

        let mut head = [0u8; 0x400];
        file.read_exact(&mut head).unwrap();
        let root = crate::hfs0::xci_root_offset(&head).expect("XCI HEAD");
        let mut raw = vec![0u8; 0x4000];
        file.seek(SeekFrom::Start(root)).unwrap();
        file.read_exact(&mut raw).unwrap();
        let top = crate::hfs0::Hfs0::parse(&raw, file_len, root).unwrap();

        let mut nca = None;
        for partition in &top.partitions {
            let mut table = vec![0u8; 0x4000];
            if file.seek(SeekFrom::Start(partition.offset)).is_err()
                || file.read_exact(&mut table).is_err()
            {
                continue;
            }
            let Ok(hfs) = crate::hfs0::Hfs0::parse(&table, file_len, partition.offset) else {
                continue;
            };
            if let Some(entry) = hfs
                .partitions
                .iter()
                .find(|p| p.name.starts_with("d6b077ff"))
            {
                nca = Some(entry.clone());
                break;
            }
        }
        let nca = nca.expect("NCA d6b077ff dans le XCI");
        let header_key = keys
            .get(crate::nca::HEADER_KEY)
            .and_then(|k| k.as32())
            .copied()
            .unwrap();
        let header = crate::nca::Header::read(&mut file, nca.offset, &header_key).unwrap();
        let section = header
            .sections()
            .into_iter()
            .find(|s| s.encryption == 4)
            .expect("section CTR-Ex");
        let fs = &header.raw
            [crate::nca::FS_HEADER_AT + section.index * crate::nca::FS_HEADER_STRIDE..]
            [..FS_HEADER_LEN];
        let patch = PatchInfo::parse(fs).expect("PatchInfo");
        assert_eq!(patch.aes_ctr_ex.header.entry_count, 4);

        let key = header
            .content_key(&keys, 2)
            .expect("clé de contenu, slot 2");
        let upper = section.upper_counter(&header);
        let mut table = vec![0u8; patch.aes_ctr_ex.size as usize];
        file.seek(SeekFrom::Start(
            nca.offset + section.offset() + patch.aes_ctr_ex.offset,
        ))
        .unwrap();
        file.read_exact(&mut table).unwrap();
        let ctr = CtrEx::from_patch_info(&key, upper, section.offset(), &patch, &table).unwrap();

        let buckets: Vec<(u64, u64, u32)> = ctr
            .buckets()
            .iter()
            .map(|b| (b.start, b.end, b.generation))
            .collect();
        println!(
            "upper={upper:#018x} section=0x{:x} buckets={buckets:08x?}",
            section.offset()
        );
        assert_eq!(
            buckets,
            vec![
                (0, 0x1c0, 0x15),
                (0x1c0, 0xa32e00, 4),
                (0xa32e00, 0xa62860, 0x13),
                (0xa62860, 0xa62a00, 0x15)
            ]
        );

        // The RomFS superblock follows the hierarchical hash table at section offset 0x24000.  Its
        // header is a table of extents: size 0x50, four ascending (offset, size) pairs.
        let mut romfs = [0u8; 0x50];
        file.seek(SeekFrom::Start(nca.offset + section.offset() + 0x24000))
            .unwrap();
        file.read_exact(&mut romfs).unwrap();
        ctr.decrypt_range(0x24000, &mut romfs).unwrap();
        println!(
            "romfs header: {}",
            romfs.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        assert_eq!(u64::from_le_bytes(romfs[0..8].try_into().unwrap()), 0x50);
        let extents: Vec<u64> = (0..4)
            .flat_map(|i| {
                let at = 8 + i * 16;
                let off = u64::from_le_bytes(romfs[at..at + 8].try_into().unwrap());
                let size = u64::from_le_bytes(romfs[at + 8..at + 16].try_into().unwrap());
                [off, size]
            })
            .collect();
        // A patch RomFS header references the *virtual* patched image, so these offsets are larger
        // than this NCA's physical section; what must hold is that they are 4-aligned, ascending
        // and non-empty -- which noise never is.
        for pair in extents.chunks(2) {
            assert_eq!(pair[0] & 0x3, 0, "{pair:x?}");
            assert!(pair[1] > 0, "{pair:x?}");
        }
        let starts: Vec<u64> = extents.chunks(2).map(|p| p[0]).collect();
        assert!(starts.windows(2).all(|w| w[0] < w[1]), "{starts:x?}");

        // The physical RomFS string table, third bucket: the game's font file names, readable only
        // with generation 0x13.
        let mut names = [0u8; 0x200];
        file.seek(SeekFrom::Start(nca.offset + section.offset() + 0xa32e00))
            .unwrap();
        file.read_exact(&mut names).unwrap();
        ctr.decrypt_range(0xa32e00, &mut names).unwrap();
        println!(
            "string table: {:?}",
            String::from_utf8_lossy(&names[..0x60])
        );
        for expected in [
            &b"DFP_GBZY7.TTF"[..],
            b"DFT_C7.ttc",
            b"FOT-NewRodinProN-B.otf",
        ] {
            assert!(
                names.windows(expected.len()).any(|w| w == expected),
                "{}",
                String::from_utf8_lossy(expected)
            );
        }
    }
}
