//! `HierarchicalSha256`: the integrity layer of a PartitionFS section (the ExeFS), checked bit for
//! bit against the master hash Nintendo signs into the NCA's fs-header.
//!
//! The RomFS sections carry an `IVFC` tree ([`crate::romfs::verify_ivfc`]); the PartitionFS
//! sections carry this simpler two-layer scheme instead.  The fs-header says which one through its
//! `HashType` byte (`FsHeader + 0x3`): `2` = `HierarchicalSha256`, `3` = `HierarchicalIntegrity`
//! (IVFC).  Its hash data (`FsHeader + 0x8`, 0xF8 bytes) is then, as switchbrew's NCA page,
//! hactool (`nca_hierarchical_sha256_superblock_t`) and LibHac (`NcaFsIntegrityInfoSha256`) lay it
//! out:
//!
//! ```text
//! +0x00  master hash   [u8; 0x20]   SHA-256 over the whole hash table (layer 0)
//! +0x20  block size    u32           bytes of data each table entry covers
//! +0x24  layer count   u32           2: the hash table, then the data
//! +0x28  regions       5 * { offset u64, size u64 }   section-relative; only `layer count` used
//! +0x78  reserved      [u8; 0x80]
//! ```
//!
//! and the chain is:
//!
//! ```text
//! master       = SHA-256(section[region0.offset .. +region0.size])          the table, unpadded
//! table[i]     = SHA-256(section[region1.offset + i*block .. +min(block, rest)])
//!                                                       the data, last block **not** padded
//! ```
//!
//! The partial last block is hashed over its real length — the opposite of IVFC, whose blocks are
//! zero-padded — exactly as hactool (`nca_section_check_hash_table(.., full_block = 0)` for a
//! PFS0) and LibHac's `HierarchicalSha256Storage` read it.  Nintendo's own reader (Atmosphère's
//! `NcaFileSystemDriver`) refuses a layer count other than 2 and a block size that is not a power
//! of two; [`HierarchicalSha256::parse`] refuses the same, by name.
//!
//! The data region is where the PFS0 itself starts: [`crate::extract`] cross-checks that the
//! `PFS0` magic it finds is at `region1.offset`, so the layout read here and the one the extractor
//! uses are the same, not two guesses that happen to agree.
//!
//! # Measured (the `extract` / `extract_update` bins, `Options::verify_exefs`)
//!
//! | ExeFS of | block | blocks | table | data (= PFS0) | master |
//! |---|---|---|---|---|---|
//! | Grizzy `bee50f01…nca` (`.nsp`, CTR) | 0x10000 | 1293 | 0x0+0xa1a0 | 0xc000+0x50ca35f | `cd30ec8c…a36e6a22` |
//! | MK8D base `e1ace524…nca` (`.xci`, CTR) | 0x8000 | 474 | 0x0+0x3b40 | 0x4000+0xecaf90 | `0a0471be…ae3ec670` |
//! | MK8D update `818ae1eb…nca` (same `.xci`, the ExeFS `extract_with_update` writes) | 0x8000 | 554 | 0x0+0x4540 | 0x8000+0x114be27 | `f44c32e0…f23f7805` |
//! | South Park `d6d00834…ncz` (`.nsz`, zstd stream) | 0x8000 | 495 | 0x0+0x3de0 | 0x4000+0xf732e4 | `d8d9e5e4…12f83b74` |
//!
//! On all four the table is exactly `blocks * 32` bytes, the data's last block is partial and
//! verifies **unpadded**, and the PFS0 magic sits at the data offset.  A one-byte flip in a clone of
//! Grizzy fails as `couche 1 bloc 700 (offset 0x2bcc000, 0x10000 octets)` in the data and as a
//! master mismatch in the table.

#![deny(unsafe_code)]

use std::fmt;

use sha2::{Digest, Sha256};

/// `FsHeader + 0x3`.
pub const HASH_TYPE_AT: usize = 0x3;
/// `HashType = 2`.
pub const HASH_TYPE_HIERARCHICAL_SHA256: u8 = 2;
/// `HashType = 3` (IVFC, the RomFS case).
pub const HASH_TYPE_HIERARCHICAL_INTEGRITY: u8 = 3;
/// `FsHeader + 0x8`: the hash data.
pub const HASH_DATA_AT: usize = 0x8;
const MASTER_LEN: usize = 0x20;
const BLOCK_SIZE_AT: usize = 0x20;
const LAYER_COUNT_AT: usize = 0x24;
const REGIONS_AT: usize = 0x28;
const REGION_LEN: usize = 0x10;
/// The format reserves five regions; Nintendo uses two.
pub const MAX_REGIONS: usize = 5;
/// The one layer count Nintendo's reader accepts.
pub const LAYER_COUNT: u32 = 2;
/// A ceiling on the hash table this module allocates (a 4 GiB ExeFS in 0x1000 blocks is 32 MiB).
const MAX_TABLE: u64 = 64 << 20;
/// A ceiling on the hash block size: real sections use 0x1000 to 0x10000, and [`verify`] buffers
/// one block, so a header asking for up to 2 GiB is refused instead of allocated.
const MAX_BLOCK_SIZE: u32 = 16 << 20;

/// The `HashType` byte, named.
pub fn hash_type_name(t: u8) -> &'static str {
    match t {
        0 => "Auto",
        1 => "None",
        2 => "HierarchicalSha256",
        3 => "HierarchicalIntegrity",
        4 => "AutoSha3",
        5 => "HierarchicalSha3256",
        6 => "HierarchicalIntegritySha3",
        _ => "inconnu",
    }
}

/// One layer of the scheme: a section-relative extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub offset: u64,
    pub size: u64,
}

impl Region {
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.size)
    }
}

/// The fs-header's `HierarchicalSha256` data, parsed and checked for shape (not yet for content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchicalSha256 {
    pub master_hash: [u8; 32],
    pub block_size: u32,
    /// Layer 0 (the hash table) then layer 1 (the data).
    pub layers: Vec<Region>,
}

/// Why a section's `HierarchicalSha256` was refused or did not verify.  Every variant names where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The fs-header is shorter than the hash data it should carry.
    TooShort { need: usize, got: usize },
    /// `HashType` is not 2: this section is not protected by `HierarchicalSha256`.
    NotHierarchicalSha256 { hash_type: u8 },
    /// A layer count other than 2 (Nintendo's reader refuses those too).
    LayerCount(u32),
    /// A block size of 0 or not a power of two.
    BlockSize(u32),
    /// A layer's extent is outside the section, or the two layers overlap.
    Region {
        layer: usize,
        offset: u64,
        size: u64,
        why: String,
    },
    /// The hash table cannot hold one hash per data block.
    TableTooShort { table: u64, blocks: u64, need: u64 },
    /// SHA-256 of the hash table differs from the fs-header's master hash.
    MasterMismatch {
        table_offset: u64,
        table_len: u64,
        computed: [u8; 32],
        stored: [u8; 32],
    },
    /// SHA-256 of one data block differs from its entry in the hash table.
    BlockMismatch {
        layer: usize,
        block: u64,
        offset: u64,
        len: u64,
        computed: [u8; 32],
        stored: [u8; 32],
    },
    /// The caller's reader failed.
    Read { offset: u64, len: u64, why: String },
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooShort { need, got } => {
                write!(
                    f,
                    "HierarchicalSha256: fs-header de {got} octets, {need} requis"
                )
            }
            Error::NotHierarchicalSha256 { hash_type } => write!(
                f,
                "HierarchicalSha256: HashType {hash_type} ({}) — la section n'est pas protégée par \
                 HierarchicalSha256",
                hash_type_name(*hash_type)
            ),
            Error::LayerCount(n) => write!(
                f,
                "HierarchicalSha256: {n} couches déclarées, {LAYER_COUNT} attendues (table + données)"
            ),
            Error::BlockSize(n) => write!(
                f,
                "HierarchicalSha256: taille de bloc {n:#x} (nulle, non puissance de deux ou plus de \
                 {MAX_BLOCK_SIZE:#x})"
            ),
            Error::Region {
                layer,
                offset,
                size,
                why,
            } => write!(
                f,
                "HierarchicalSha256: couche {layer} (0x{offset:x}+0x{size:x}) : {why}"
            ),
            Error::TableTooShort {
                table,
                blocks,
                need,
            } => write!(
                f,
                "HierarchicalSha256: table de 0x{table:x} octets pour {blocks} blocs (0x{need:x} requis)"
            ),
            Error::MasterMismatch {
                table_offset,
                table_len,
                computed,
                stored,
            } => write!(
                f,
                "HierarchicalSha256: master recalculé {} (table, couche 0, 0x{table_offset:x}+0x{table_len:x}) \
                 != master du fs-header {}",
                hex(computed),
                hex(stored)
            ),
            Error::BlockMismatch {
                layer,
                block,
                offset,
                len,
                computed,
                stored,
            } => write!(
                f,
                "HierarchicalSha256: couche {layer} bloc {block} (offset 0x{offset:x}, 0x{len:x} octets) : \
                 sha256 {} != table de la couche {} {}",
                hex(computed),
                layer - 1,
                hex(stored)
            ),
            Error::Read { offset, len, why } => write!(
                f,
                "HierarchicalSha256: lecture de 0x{offset:x}+0x{len:x} : {why}"
            ),
        }
    }
}

impl std::error::Error for Error {}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn le_u64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

impl HierarchicalSha256 {
    /// Reads the hash data of one **fs-header** (the 0x200 bytes at `0x400 + i * 0x200` of the
    /// decrypted NCA header).  Refuses a `HashType` other than 2, a layer count other than 2 and a
    /// block size that is 0, not a power of two or above [`MAX_BLOCK_SIZE`]; the regions are
    /// bounded by [`Self::check`].
    pub fn parse(fs_header: &[u8]) -> Result<HierarchicalSha256, Error> {
        let need = HASH_DATA_AT + REGIONS_AT + MAX_REGIONS * REGION_LEN;
        if fs_header.len() < need {
            return Err(Error::TooShort {
                need,
                got: fs_header.len(),
            });
        }
        let hash_type = fs_header[HASH_TYPE_AT];
        if hash_type != HASH_TYPE_HIERARCHICAL_SHA256 {
            return Err(Error::NotHierarchicalSha256 { hash_type });
        }
        let d = &fs_header[HASH_DATA_AT..];
        let mut master_hash = [0u8; 32];
        master_hash.copy_from_slice(&d[..MASTER_LEN]);
        let block_size = le_u32(d, BLOCK_SIZE_AT);
        let count = le_u32(d, LAYER_COUNT_AT);
        if count != LAYER_COUNT {
            return Err(Error::LayerCount(count));
        }
        if block_size == 0 || !block_size.is_power_of_two() || block_size > MAX_BLOCK_SIZE {
            return Err(Error::BlockSize(block_size));
        }
        let layers = (0..count as usize)
            .map(|i| {
                let at = REGIONS_AT + i * REGION_LEN;
                Region {
                    offset: le_u64(d, at),
                    size: le_u64(d, at + 8),
                }
            })
            .collect();
        Ok(HierarchicalSha256 {
            master_hash,
            block_size,
            layers,
        })
    }

    /// The hash table (layer 0).
    pub fn table(&self) -> Region {
        self.layers[0]
    }

    /// The protected data (layer 1): where the PFS0 starts and how long it is.
    pub fn data(&self) -> Region {
        self.layers[self.layers.len() - 1]
    }

    /// Data blocks the table must hash: `ceil(data.size / block_size)`.
    pub fn blocks(&self) -> u64 {
        self.data().size.div_ceil(self.block_size as u64)
    }

    /// Bounds every layer by the section's length, refuses overlapping layers and a table too
    /// short for the data.  `verify` calls it first; it is public so a caller can refuse a header
    /// before reading anything.
    pub fn check(&self, section_len: u64) -> Result<(), Error> {
        for (layer, r) in self.layers.iter().enumerate() {
            if r.size == 0 {
                return Err(Error::Region {
                    layer,
                    offset: r.offset,
                    size: r.size,
                    why: "vide".into(),
                });
            }
            if r.offset
                .checked_add(r.size)
                .is_none_or(|end| end > section_len)
            {
                return Err(Error::Region {
                    layer,
                    offset: r.offset,
                    size: r.size,
                    why: format!("hors de la section (0x{section_len:x} octets)"),
                });
            }
        }
        let (table, data) = (self.table(), self.data());
        if table.offset < data.end() && data.offset < table.end() {
            return Err(Error::Region {
                layer: 1,
                offset: data.offset,
                size: data.size,
                why: format!(
                    "chevauche la table (0x{:x}+0x{:x})",
                    table.offset, table.size
                ),
            });
        }
        let need = self.blocks().checked_mul(32).ok_or_else(|| Error::Region {
            layer: 0,
            offset: table.offset,
            size: table.size,
            why: format!("nombre de blocs ({}) trop grand", self.blocks()),
        })?;
        if table.size < need {
            return Err(Error::TableTooShort {
                table: table.size,
                blocks: self.blocks(),
                need,
            });
        }
        if table.size > MAX_TABLE {
            return Err(Error::Region {
                layer: 0,
                offset: table.offset,
                size: table.size,
                why: format!("table de plus de 0x{MAX_TABLE:x} octets, refusée"),
            });
        }
        Ok(())
    }
}

/// What [`verify`] checked, with the same shape as [`crate::romfs::IvfcReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sha256Report {
    /// Layers in the fs-header (2: table + data).
    pub layers: usize,
    pub block_size: u32,
    /// The hash table's extent in the section.
    pub table: Region,
    /// The data's extent in the section: the PFS0.
    pub data: Region,
    /// Data blocks hashed and compared.
    pub blocks: u64,
    /// The table bytes past the last hash (the table is sized to a whole region), and whether
    /// they are all zero.  Reported, not refused: the master hash covers them anyway.
    pub table_tail: u64,
    pub table_tail_zero: bool,
    /// The master hash recomputed from the table.
    pub master: [u8; 32],
    /// Whether it equals the fs-header's (always `true` in an `Ok`: a mismatch is an `Err`).
    pub master_ok: bool,
}

/// Recomputes the whole chain of one section and compares it with the fs-header.
///
/// `read(offset, buf)` fills `buf` with **section-relative** plaintext (the caller decrypts, or
/// reads a `.ncz` stream that is already plain); `section_len` bounds every layer.  Data is read
/// one block at a time, so the cost in memory is one block plus the table.
///
/// Hash verification reader callback returning a read error message on failure.
pub type Sha256Read<'a> = &'a mut dyn FnMut(u64, &mut [u8]) -> Result<(), String>;

/// Checks the full hash hierarchy in two steps: first the master hash over the table, then every
/// data block against its table entry.
///
/// Order: the master hash over the table first (a table that is not Nintendo's is refused before
/// a single data block is trusted to it), then every data block against its table entry.  The
/// first mismatch is returned with its layer, block, offset, length and both digests.
pub fn verify(
    h: &HierarchicalSha256,
    section_len: u64,
    read: Sha256Read<'_>,
) -> Result<Sha256Report, Error> {
    h.check(section_len)?;
    let (table_r, data_r) = (h.table(), h.data());
    let mut table = vec![0u8; table_r.size as usize];
    read(table_r.offset, &mut table).map_err(|why| Error::Read {
        offset: table_r.offset,
        len: table_r.size,
        why,
    })?;
    let master: [u8; 32] = Sha256::digest(&table).into();
    if master != h.master_hash {
        return Err(Error::MasterMismatch {
            table_offset: table_r.offset,
            table_len: table_r.size,
            computed: master,
            stored: h.master_hash,
        });
    }

    let block = h.block_size as u64;
    let blocks = h.blocks();
    // One block, but never more than the data: a section smaller than its block size holds less.
    let mut buf = vec![0u8; block.min(data_r.size) as usize];
    for i in 0..blocks {
        let offset = data_r.offset + i * block;
        let len = block.min(data_r.size - i * block);
        let chunk = &mut buf[..len as usize];
        read(offset, chunk).map_err(|why| Error::Read { offset, len, why })?;
        // The real length, never padded: hactool's `full_block = 0` and LibHac agree, and the
        // real ExeFS sections only verify this way.
        let computed: [u8; 32] = Sha256::digest(&*chunk).into();
        let stored: [u8; 32] = table[(i * 32) as usize..(i * 32 + 32) as usize]
            .try_into()
            .unwrap();
        if computed != stored {
            return Err(Error::BlockMismatch {
                layer: 1,
                block: i,
                offset,
                len,
                computed,
                stored,
            });
        }
    }
    let tail = &table[(blocks * 32) as usize..];
    Ok(Sha256Report {
        layers: h.layers.len(),
        block_size: h.block_size,
        table: table_r,
        data: data_r,
        blocks,
        table_tail: tail.len() as u64,
        table_tail_zero: tail.iter().all(|b| *b == 0),
        master,
        master_ok: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }

    /// A section the way a packer lays one out: the hash table at 0, the data at `data_at`, the
    /// fs-header pointing at both.  The data's last block is short on purpose.
    fn section(block: u32, data_len: usize, data_at: u64) -> (Vec<u8>, Vec<u8>) {
        let data: Vec<u8> = (0..data_len).map(|i| (i * 31 % 251) as u8).collect();
        let mut table = Vec::new();
        for chunk in data.chunks(block as usize) {
            table.extend_from_slice(&sha(chunk));
        }
        let mut sec = vec![0u8; data_at as usize + data_len];
        sec[..table.len()].copy_from_slice(&table);
        sec[data_at as usize..].copy_from_slice(&data);

        let mut fs = vec![0u8; 0x200];
        fs[HASH_TYPE_AT] = HASH_TYPE_HIERARCHICAL_SHA256;
        let d = HASH_DATA_AT;
        fs[d..d + 32].copy_from_slice(&sha(&table));
        fs[d + BLOCK_SIZE_AT..d + BLOCK_SIZE_AT + 4].copy_from_slice(&block.to_le_bytes());
        fs[d + LAYER_COUNT_AT..d + LAYER_COUNT_AT + 4].copy_from_slice(&2u32.to_le_bytes());
        let r = d + REGIONS_AT;
        fs[r..r + 8].copy_from_slice(&0u64.to_le_bytes());
        fs[r + 8..r + 16].copy_from_slice(&(table.len() as u64).to_le_bytes());
        fs[r + 16..r + 24].copy_from_slice(&data_at.to_le_bytes());
        fs[r + 24..r + 32].copy_from_slice(&(data_len as u64).to_le_bytes());
        (fs, sec)
    }

    fn reader(sec: &[u8]) -> impl FnMut(u64, &mut [u8]) -> Result<(), String> + '_ {
        move |off, buf| {
            let at = off as usize;
            let src = sec.get(at..at + buf.len()).ok_or("hors section")?;
            buf.copy_from_slice(src);
            Ok(())
        }
    }

    #[test]
    fn the_chain_is_recomputed_to_the_master_hash() {
        let (fs, sec) = section(0x200, 0x200 * 3 + 0x45, 0x200);
        let h = HierarchicalSha256::parse(&fs).unwrap();
        assert_eq!(h.blocks(), 4);
        let report = verify(&h, sec.len() as u64, &mut reader(&sec)).unwrap();
        assert_eq!(report.blocks, 4);
        assert_eq!(
            report.data,
            Region {
                offset: 0x200,
                size: 0x645
            }
        );
        assert_eq!(report.table_tail, 0);
        assert!(report.master_ok);
        assert_eq!(report.master, h.master_hash);
    }

    /// The largest block size accepted, over data far smaller: one short block, verified.
    #[test]
    fn a_block_larger_than_the_data_verifies_as_one_short_block() {
        let (fs, sec) = section(MAX_BLOCK_SIZE, 0x345, 0x200);
        let h = HierarchicalSha256::parse(&fs).unwrap();
        assert_eq!(h.blocks(), 1);
        let report = verify(&h, sec.len() as u64, &mut reader(&sec)).unwrap();
        assert_eq!(report.blocks, 1);
        assert!(report.master_ok);
    }

    /// The last block is hashed over its real length: zero-padding it (the IVFC rule) must fail.
    #[test]
    fn the_last_block_is_not_padded() {
        let (mut fs, mut sec) = section(0x200, 0x200 + 0x10, 0x200);
        let mut padded = sec[0x400..].to_vec();
        padded.resize(0x200, 0);
        let entry = sha(&padded);
        sec[32..64].copy_from_slice(&entry);
        let master = sha(&sec[..64]);
        fs[HASH_DATA_AT..HASH_DATA_AT + 32].copy_from_slice(&master);
        let h = HierarchicalSha256::parse(&fs).unwrap();
        let err = verify(&h, sec.len() as u64, &mut reader(&sec)).unwrap_err();
        assert!(
            matches!(
                err,
                Error::BlockMismatch {
                    layer: 1,
                    block: 1,
                    offset: 0x400,
                    len: 0x10,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn one_flipped_data_byte_is_named_by_layer_block_and_offset() {
        let (fs, mut sec) = section(0x200, 0x200 * 3 + 0x45, 0x200);
        sec[0x200 + 0x200 * 2 + 7] ^= 0x01;
        let h = HierarchicalSha256::parse(&fs).unwrap();
        let err = verify(&h, sec.len() as u64, &mut reader(&sec)).unwrap_err();
        match &err {
            Error::BlockMismatch {
                layer,
                block,
                offset,
                len,
                ..
            } => {
                assert_eq!((*layer, *block, *offset, *len), (1, 2, 0x600, 0x200));
            }
            other => panic!("{other}"),
        }
        let text = err.to_string();
        assert!(text.contains("couche 1 bloc 2 (offset 0x600"), "{text}");
    }

    #[test]
    fn one_flipped_table_byte_fails_the_master_hash() {
        let (fs, mut sec) = section(0x200, 0x400, 0x200);
        sec[5] ^= 0x80;
        let h = HierarchicalSha256::parse(&fs).unwrap();
        let err = verify(&h, sec.len() as u64, &mut reader(&sec)).unwrap_err();
        assert!(
            matches!(
                err,
                Error::MasterMismatch {
                    table_offset: 0,
                    table_len: 64,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn shapes_nintendo_refuses_are_refused_by_name() {
        let (fs, sec) = section(0x200, 0x400, 0x200);

        let mut bad = fs.clone();
        bad[HASH_TYPE_AT] = HASH_TYPE_HIERARCHICAL_INTEGRITY;
        assert_eq!(
            HierarchicalSha256::parse(&bad),
            Err(Error::NotHierarchicalSha256 { hash_type: 3 })
        );

        let mut bad = fs.clone();
        bad[HASH_DATA_AT + LAYER_COUNT_AT] = 3;
        assert_eq!(HierarchicalSha256::parse(&bad), Err(Error::LayerCount(3)));

        let mut bad = fs.clone();
        bad[HASH_DATA_AT + BLOCK_SIZE_AT..HASH_DATA_AT + BLOCK_SIZE_AT + 4]
            .copy_from_slice(&0x300u32.to_le_bytes());
        assert_eq!(
            HierarchicalSha256::parse(&bad),
            Err(Error::BlockSize(0x300))
        );

        // A 2 GiB block is a power of two, but `verify` would allocate it: refused by its size.
        let mut bad = fs.clone();
        bad[HASH_DATA_AT + BLOCK_SIZE_AT..HASH_DATA_AT + BLOCK_SIZE_AT + 4]
            .copy_from_slice(&0x8000_0000u32.to_le_bytes());
        assert_eq!(
            HierarchicalSha256::parse(&bad),
            Err(Error::BlockSize(0x8000_0000))
        );

        assert!(matches!(
            HierarchicalSha256::parse(&fs[..0x40]),
            Err(Error::TooShort { .. })
        ));

        // A data region past the section's end is refused before anything is read.
        let h = HierarchicalSha256::parse(&fs).unwrap();
        let mut never = |_: u64, _: &mut [u8]| -> Result<(), String> { panic!("lu") };
        assert!(matches!(
            verify(&h, sec.len() as u64 - 1, &mut never),
            Err(Error::Region { layer: 1, .. })
        ));

        // A table smaller than one hash per block.
        let mut small = h.clone();
        small.layers[0].size = 32;
        assert!(matches!(
            small.check(sec.len() as u64),
            Err(Error::TableTooShort {
                blocks: 2,
                need: 64,
                ..
            })
        ));

        // Overlapping layers.
        let mut overlap = h.clone();
        overlap.layers[1].offset = 0x20;
        assert!(matches!(
            overlap.check(sec.len() as u64),
            Err(Error::Region { layer: 1, .. })
        ));

        // Block count * 32 overflowing u64 must be refused rather than wrapping.
        let mut huge = h.clone();
        huge.block_size = 1;
        huge.layers[0].offset = 0;
        huge.layers[0].size = 64;
        huge.layers[1].offset = 64;
        huge.layers[1].size = 1u64 << 59;
        assert!(matches!(
            huge.check(u64::MAX),
            Err(Error::Region { layer: 0, .. })
        ));
    }
}
