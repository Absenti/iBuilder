//! Sparse NCA sections: `SparseInfo` (`FsHeader + 0x148`), the virtual→physical table it points at,
//! and a reader that presents the section as one continuous logical stream.
//!
//! A sparse section does not store its whole payload.  It stores a *table* — a `BKTR` bucket tree
//! whose entries are the same 0x14 packed bytes as a `PatchInfo` indirect entry —
//!
//! ```text
//! 0x00  virtual offset u64      where the range starts in the section's virtual stream
//! 0x08  physical offset u64     where its bytes are, from the section's physical base (storage 0)
//! 0x10  is_zero u32             0 = stored in this NCA's section, 1 = zero-filled, nothing stored
//! ```
//!
//! and a range ends where the next entry's virtual offset starts; the last one ends at the tree's
//! own end offset (`BucketTreeOffsetNode.header.offset`, i.e. the virtual size).  `is_zero == 1`
//! means the range reads as **zeros**, in the clear, with no cipher applied; it does not mean "read
//! it from somewhere else".
//!
//! # `SparseInfo`, exactly as the FS header carries it
//!
//! ```text
//! FsHeader+0x148  table_offset u64        the table's offset, from `physical_offset`
//! FsHeader+0x150  table_size u64          its size
//! FsHeader+0x158  table_header [u8; 16]   "BKTR", version 1, entry_count i32, reserved i32
//! FsHeader+0x168  physical_offset u64     absolute NCA offset of the section's physical base
//! FsHeader+0x170  generation u16          `generation != 0` <=> the section has a sparse layer
//! FsHeader+0x172  reserved [u8; 6]
//! ```
//!
//! The table sits at `physical_offset + table_offset` — **not** inside the section's virtual
//! stream.  A stored entry's bytes sit at `physical_offset + physical_offset(entry) + (rel - virt)`.
//! [`ctr_ex::SparseInfo`] parses the layout and [`SparseInfo::parse_sparse_layer`] reads it without
//! refusing `entry_count == 0` (see below); [`SparseMap::from_sparse_info`] reads and decrypts the
//! table itself.
//!
//! # `physical_offset` (P) is the physical base; `Section::offset()` (S) is not
//!
//! `S = start_block * 0x200` is the section's **virtual** base — the number the CTR counter counts
//! from, and, on a sparse section, the start of an extent that may run past the end of the file.
//! `P = SparseInfo.physical_offset` is where the table and the stored buckets actually are.  On the
//! two samples where they agree (`P == S == 0x1c000`) either would read the same bytes, which is
//! exactly why this needs pinning: on Last Stop's programme NCA (`0100FBF014064000`) they do **not**:
//!
//! ```text
//! section 0: P = 0xbebcc000 (= the NCA's own size)   S = 0x154870000 (2.5 GB past EOF)
//! ```
//!
//! So every physical read is built from P — the table at `P + table_offset`, the storage at `P`,
//! the buckets at `P + entry.physical_offset + (rel - entry.virtual_offset)` ([`SparseImage`]) — and
//! S appears once, as the CTR media offset (`ctr_ex::xor_keystream(.., section_offset + virt, ..)`).
//! `extract`'s `open_sparse` carries the same rule, and
//! `a_sparse_section_is_read_at_its_physical_offset_not_at_its_section_start` is the test that
//! fails if either origin slips back to S.
//!
//! # Three shapes of a section with `generation != 0`
//!
//! * `entry_count == 0`: the **whole section reads as zeros**, in the clear.  There is no table to
//!   read and nothing to decrypt — [`SparseMap::all_zero`] and [`SparseImage::with_len`] present it
//!   as `len` zero bytes.  This is the format's own short form, not a corrupt table.
//! * `entry_count > 0`: the table is `table_size` bytes at `physical_offset + table_offset`, and is
//!   encrypted with AES-128-CTR under the section key with the **low 32 bits of the upper counter
//!   replaced by `(generation as u32) << 16`**, the counter starting at that absolute table offset
//!   ([`ctr_ex::SparseInfo::table_upper`], [`ctr_ex::decrypt_sparse_table`]).
//! * `generation == 0`: no sparse layer at all ([`Error::NoSparseLayer`]).
//!
//! # The counter of the payload is the *virtual* offset
//!
//! A stored bucket is decrypted with the section's own CTR as if it sat at its **virtual** position:
//! the counter block's low half is `section_offset + virtual_offset`, not
//! `section_offset + physical_offset`.  That is what makes padding between buckets free and moving a
//! bucket cost no re-encryption.  `is_zero` buckets are never decrypted: they are zeros.
//!
//! # Reading: two sources, one stream
//!
//! [`SparseImage`] turns the map into a positioned stream over its own storage ([`SectionSource`] or
//! any [`ReadAt`]) plus an optional base image.  Every read is split at bucket edges, so a range that
//! starts in a stored bucket and ends in a `is_zero` one is answered by two sources and comes back as
//! one buffer.  [`SparseImage::source`] says which source answers a given virtual offset.
//!
//! The base is an **opt-in fallback** ([`SparseImage::with_base`]), for the sprint's model of a
//! sparse update laid over its base NCA.  The **default** — and the format's meaning — is that an
//! `is_zero` bucket reads as zeros.  Nothing in the format says an absent bucket comes from a base.
//!
//! # Invariants and the dedicated error
//!
//! The table has two levels: L1 is the offset node (node index, entry-set count, end offset, one
//! start per set) and the entry nodes' own headers; L2 is the entries themselves (strictly
//! ascending virtual offsets, `is_zero` ∈ {0, 1}, spans inside the tree's end, stored bytes inside
//! the section).  A table that breaks any of them is refused as [`Error::UnsupportedSparseNca`] —
//! never a panic, and never a silent read of whatever follows the buckets.
//!
//! # Refused by default: `generation != 0` is not decoded unless asked for
//!
//! The decode is measured now (see the last section), but reading a sparse **base** alone still
//! writes zeros over its `is_zero` spans — and on the measured sample those spans are exactly what
//! the update supplies, the RomFS header included.  So opening an `NcaFsHeader` whose
//! `SparseInfo.generation` (u16 at `+0x170`) is non-zero is refused as
//! [`Error::UnsupportedSparseNca`], naming the NCA and the generation, unless the caller opts in:
//!
//! * [`crate::extract::Options::allow_unproven_sparse`] (a field, so a library call says it), or
//! * the environment variable `HC_VFS_ALLOW_UNPROVEN_SPARSE=1` ([`env_allows_unproven_sparse`]).
//!
//! [`crate::extract::extract_with_update`] opts in for the base it merges: the update's
//! `PatchInfo.indirect` tree is what fills the `is_zero` spans, and the merge is verified by IVFC.
//!
//! [`gate`] is the one place that decision is made; both readers call it before touching a table.
//!
//! # Measured: Jack Move base + update (`010098F0172D4000`, v1.0.3)
//!
//! The first real sparse section this crate decodes, and the numbers every claim above is pinned
//! to (`sparseinfo` prints them; `extract-with-update` verifies the result):
//!
//! * Base programme NCA `7989166a…nca` (59,260,928 bytes), section 1 (RomFS): `generation = 1`,
//!   `entry_count = 140`, table at `physical_offset + table_offset = 0x1c000 + 0x3860000 =
//!   `0x387c000`, `table_size = 0x8000`, `physical_offset = 0x1c000` — **equal to the section's own
//!   start** (`0xe0 * 0x200`), which is why the two candidate table bases agree on this section.
//!   (Section 0 of the same NCA does *not*: `P = 0x3884000` against `S = 0x59f8c000`.)
//! * 140 entries, virtual `0x0..0x59a00000`, end `0x59f70000`: 0x3860000 stored (59,113,472 bytes,
//!   the NCA's whole payload, packed at physical 0), 0x56710000 zero (1,449,769,984 bytes).
//! * The table counter: `ctr[0..4] = SecureValue` (0x2), `ctr[4..8] = generation << 16`
//!   (0x00010000), `ctr[8..16] = (physical_offset + table_offset) >> 4`.  Measured: this counter
//!   gives `BKTR`; the section's unrewritten `UpperCounter` gives noise (`nœud 1740719682`).
//! * The base's RomFS data level is at `0x2e0000` and falls inside entry #0
//!   (`virt 0x0..0x8a0000, is_zero = 1`) — the base alone therefore has **no RomFS header**, which
//!   is exactly why the update is required.
//! * Update programme NCA `37ee6495…nca`, section 1: `EncryptionType = 4` (CTR-Ex), no sparse
//!   layer, `PatchInfo.indirect` = 612 entries covering the same image, 0x326cb70 bytes from the
//!   base and 0x4e9fd290 from the update.  **All 299 `IndirectSource::Base` ranges land entirely
//!   inside stored (`is_zero = 0`) spans of the base's table**, and their offsets are base
//!   **section-virtual** — so reading the base through this module's map is what makes the merge
//!   correct.  `extract_with_update` refuses a pair where a base range would hit an `is_zero` span.
//! * Proof: the merged 1,369,218,168-byte image recomputes the update's full IVFC chain — 6 levels,
//!   83,738 blocks — and its master hash (`6459e8f5…f14d1`) equals the fs-header's.  A wrong sparse
//!   offset, `is_zero` meaning or CTR counter would fail at the first base-supplied block.
//!
//! What remains taken from the reference implementations, not measured: the entry-node geometry
//! above 818 entries (the sample's 140 fit one node) and the `entry_count == 0` all-zero short
//! form.  Both are still covered by synthetic tables only.

#![deny(unsafe_code)]

use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;

use ibuilder_shadersplit::aes::Aes128;

use crate::ctr_ex::{self, BucketTreeHeader, SparseInfo};

/// A sparse table entry is 0x14 packed bytes, exactly like a `PatchInfo` indirect entry.
pub const SPARSE_ENTRY_LEN: usize = 0x14;
/// `(0x4000 - 0x10) / 0x14` = 818 entries per entry node (nxdumptool's `0x332`).
const ENTRIES_PER_NODE: usize = (ctr_ex::NODE_LEN - ctr_ex::NODE_HEADER_LEN) / SPARSE_ENTRY_LEN;
/// Copy granularity for [`SparseImage::copy_range`].
const CHUNK: usize = 1 << 20;

#[derive(Debug)]
pub enum Error {
    /// A sparse section this crate will not decode: either `generation != 0` (refused by default —
    /// see [`gate`]) or a table that breaks an invariant (L1 offset node or L2 entries), or a shape
    /// this crate does not read.  Dedicated variant: a sparse NCA is never guessed at.
    UnsupportedSparseNca {
        /// `SparseInfo.generation` — the little-endian `u16` at `FsHeader + 0x170`.  `0` when the
        /// refusal is about a table the caller did not pass a generation for.
        generation: u16,
        /// The NCA the section belongs to (`file name (title id)`), when the caller knows it.
        title: String,
        /// The reason, in words.
        why: String,
    },
    /// `SparseInfo` is all zero (`generation == 0`): this section has no sparse layer.
    NoSparseLayer,
    /// A virtual offset inside the image that no bucket covers (a hole in the table).
    NoMapping(u64),
    /// A read past the image's end, or one that starts past it.
    OutOfRange {
        offset: u64,
        len: u64,
        end: u64,
    },
    /// A read or a stored bucket outside the bytes the source actually holds.
    StorageOutOfRange {
        offset: u64,
        len: u64,
        storage: u64,
    },
    /// The logical length asked for is past the sparse table's own end.
    LengthPastMap {
        len: u64,
        end: u64,
    },
    Io(io::Error),
}

impl Error {
    /// A table-invariant refusal: no generation or title to report (the caller has neither).
    fn unsupported(why: impl Into<String>) -> Error {
        Error::UnsupportedSparseNca {
            generation: 0,
            title: String::new(),
            why: why.into(),
        }
    }

    /// The **default** answer to a section with `SparseInfo.generation != 0`: the decode is
    /// measured (Jack Move's base, 140 entries, IVFC-verified), but a lone sparse **base** leaves
    /// its `is_zero` spans as zeros — measured, those are the spans its update supplies, RomFS
    /// header included.  So a standalone read is refused by name unless the caller opts in;
    /// `extract-with-update` does, because the update's indirect tree fills those spans.  The
    /// message names the NCA and the generation — the two things a bug report needs — and the two
    /// ways to opt in.
    pub fn unproven(title: impl Into<String>, generation: u16) -> Error {
        Error::UnsupportedSparseNca {
            generation,
            title: title.into(),
            why: "décodage sparse seul refusé (mesuré : les plages is_zero d'une base sont \
                  fournies par sa mise à jour — utiliser extract-with-update) : \
                  Options::allow_unproven_sparse, ou HC_VFS_ALLOW_UNPROVEN_SPARSE=1, pour forcer"
                .into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnsupportedSparseNca {
                generation,
                title,
                why,
            } => {
                if title.is_empty() {
                    write!(
                        f,
                        "NCA sparse non prise en charge (génération {generation}) : {why}"
                    )
                } else {
                    write!(
                        f,
                        "NCA sparse non prise en charge : {title}, section de génération \
                         {generation} : {why}"
                    )
                }
            }
            Error::NoSparseLayer => write!(f, "sparse: SparseInfo vide (generation 0)"),
            Error::NoMapping(at) => write!(f, "sparse: aucune entrée pour l'offset 0x{at:x}"),
            Error::OutOfRange { offset, len, end } => write!(
                f,
                "sparse: lecture de 0x{offset:x}+0x{len:x} hors de l'image (0x{end:x})"
            ),
            Error::StorageOutOfRange {
                offset,
                len,
                storage,
            } => write!(
                f,
                "sparse: 0x{offset:x}+0x{len:x} hors du stockage de la section (0x{storage:x})"
            ),
            Error::LengthPastMap { len, end } => write!(
                f,
                "sparse: longueur 0x{len:x} au-delà de la table (0x{end:x})"
            ),
            Error::Io(e) => write!(f, "sparse: lecture: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ctr_ex::Error> for Error {
    fn from(e: ctr_ex::Error) -> Self {
        // The `BKTR` walk is `ctr_ex`'s; its refusal becomes this module's dedicated error rather
        // than a second, weaker taxonomy a caller would have to know about.
        Error::unsupported(format!("table BKTR: {e}"))
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

// ---- the gate -----------------------------------------------------------------------------------------------

/// The one environment variable that opts into the unproven sparse decode (`=1`).
pub const ALLOW_UNPROVEN_SPARSE_ENV: &str = "HC_VFS_ALLOW_UNPROVEN_SPARSE";

/// Whether a value of [`ALLOW_UNPROVEN_SPARSE_ENV`] means "yes": anything but empty, `0` or
/// `false`.  Split from the lookup so it is testable without mutating the process environment.
pub fn env_flag(value: &str) -> bool {
    let value = value.trim();
    !(value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false"))
}

/// Whether the environment opts in (`HC_VFS_ALLOW_UNPROVEN_SPARSE=1`).  This is the *only* place
/// the variable is read: an explicit field on the caller's options, or this, and nothing else.
pub fn env_allows_unproven_sparse() -> bool {
    std::env::var(ALLOW_UNPROVEN_SPARSE_ENV).is_ok_and(|v| env_flag(&v))
}

/// The decision every `NcaFsHeader` with `SparseInfo.generation != 0` goes through.
///
/// `title` is the NCA's name (and title id, when the caller has it) — it is what makes the refusal
/// actionable.  `allow` is the caller's explicit opt-in (`Options::allow_unproven_sparse`); the
/// environment variable is read by the caller, not here, so a refusal test cannot be flipped by the
/// shell it runs in.
///
/// * `generation == 0`: `Ok(())`, there is no sparse layer and nothing to decide.
/// * `generation != 0`, `!allow`: [`Error::unproven`], naming the title and the generation.
/// * `generation != 0`, `allow`: `Ok(())` — the caller may decode, and the module's docs say what
///   that costs.
pub fn gate(title: &str, generation: u16, allow: bool) -> Result<(), Error> {
    if generation != 0 && !allow {
        return Err(Error::unproven(title, generation));
    }
    Ok(())
}

fn le_u32(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(buf[at..at + 4].try_into().unwrap())
}

fn le_u64(buf: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(buf[at..at + 8].try_into().unwrap())
}

// ---- the table -----------------------------------------------------------------------------------------------

/// One range of a sparse table: where it starts virtually, where its bytes are physically, and
/// whether the range is zero-filled instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparseEntry {
    pub virtual_offset: u64,
    /// Offset of the bytes from the section's physical base (`SparseInfo.physical_offset`); only
    /// meaningful when [`Self::is_zero`] is `false`.
    pub physical_offset: u64,
    /// The table's `is_zero` word: `true` (word 1) means the range reads as zeros and no byte of
    /// the file backs it; `false` (word 0) means the bytes are stored in this NCA's section.
    pub is_zero: bool,
}

impl SparseEntry {
    /// `true` when the range's bytes are in the section (`is_zero == 0`).
    pub fn is_stored(&self) -> bool {
        !self.is_zero
    }
}

/// A parsed sparse table: the virtual ranges of one section, ascending, each naming its storage —
/// or an all-zero section (`generation != 0 && entry_count == 0`), which has no tree at all.
#[derive(Debug, Clone, Default)]
pub struct SparseMap {
    entries: Vec<SparseEntry>,
    end: u64,
    /// The short form: `generation != 0`, `entry_count == 0`; every byte is zero, no table, no
    /// decryption.  Its `end` is 0 until [`SparseImage::with_len`] gives the section its length.
    all_zero: bool,
}

impl SparseMap {
    /// `table` must already be decrypted (see [`SparseMap::from_sparse_info`]); `header` is the
    /// `BKTR` header the FS header's `SparseInfo` carries for it.
    ///
    /// The node walk is [`ctr_ex::walk_nodes`] — the same offset-node/entry-node validation the
    /// `PatchInfo` trees get, with the 0x14-byte entry capacity — so the two tables cannot drift.
    /// Every refusal is [`Error::UnsupportedSparseNca`].
    pub fn parse(header: &BucketTreeHeader, table: &[u8]) -> Result<SparseMap, Error> {
        if header.entry_count == 0 {
            return Err(Error::unsupported(
                "table BKTR à 0 entrée : une section entièrement zéro n'a pas de table",
            ));
        }
        let (nodes, end) = ctr_ex::walk_nodes(header, table, ENTRIES_PER_NODE)?;
        if end == 0 {
            return Err(Error::unsupported("table BKTR de fin 0"));
        }
        let mut entries: Vec<SparseEntry> = Vec::with_capacity(header.entry_count as usize);
        for node in &nodes {
            let count = le_u32(node, 4) as usize;
            for i in 0..count {
                let at = ctr_ex::NODE_HEADER_LEN + i * SPARSE_ENTRY_LEN;
                let virtual_offset = le_u64(node, at);
                let physical_offset = le_u64(node, at + 8);
                let is_zero = match le_u32(node, at + 0x10) {
                    0 => false,
                    1 => true,
                    word => {
                        return Err(Error::unsupported(format!(
                            "entrée {} : is_zero = {word} (0 = stockée, 1 = zéros)",
                            entries.len()
                        )));
                    }
                };
                // L2: the entries must strictly ascend and start inside the tree's end.
                let ordered = entries
                    .last()
                    .is_none_or(|previous| virtual_offset > previous.virtual_offset);
                if !ordered || virtual_offset >= end {
                    return Err(Error::unsupported(format!(
                        "entrée {} non croissante ou au-delà de la fin 0x{end:x} (0x{virtual_offset:x})",
                        entries.len()
                    )));
                }
                entries.push(SparseEntry {
                    virtual_offset,
                    physical_offset,
                    is_zero,
                });
            }
        }
        if entries.len() != header.entry_count as usize {
            return Err(Error::unsupported(format!(
                "{} entrées lues, {} annoncées",
                entries.len(),
                header.entry_count
            )));
        }
        // L2: a stored range must not wrap the physical offset.
        for (i, entry) in entries.iter().enumerate() {
            if entry.is_zero {
                continue;
            }
            let span_end = entries.get(i + 1).map_or(end, |e| e.virtual_offset);
            if entry
                .physical_offset
                .checked_add(span_end - entry.virtual_offset)
                .is_none()
            {
                return Err(Error::unsupported(format!(
                    "entrée {i} : offset physique 0x{:x} qui déborde",
                    entry.physical_offset
                )));
            }
        }
        Ok(SparseMap {
            entries,
            end,
            all_zero: false,
        })
    }

    /// The short form of a sparse section: `generation != 0` and a `BKTR` header with
    /// `entry_count == 0`.  Every byte of the section is zero, in the clear.  `end` is 0: the
    /// caller gives the logical length with [`SparseImage::with_len`] (the FS header's `IVFC`
    /// data size), because a tree with no entry carries none.
    pub fn all_zero() -> SparseMap {
        SparseMap {
            entries: Vec::new(),
            end: 0,
            all_zero: true,
        }
    }

    /// Whether this is the `entry_count == 0` short form (a section that is entirely zeros).
    pub fn is_all_zero(&self) -> bool {
        self.all_zero
    }

    /// Reads the sparse table out of `raw_table` (the NCA bytes at [`SparseInfo::table_offset`]),
    /// decrypts it with the generation-rewritten upper counter, and parses it.
    ///
    /// `raw_table` is the table's own bytes; anything longer is ignored.  `key` is the section key
    /// (key-area slot 2, or the ticket's title key for a rights-id NCA) and `upper` the section's
    /// `UpperCounter` as stored in the FS header — **not** the rewritten one, [`SparseInfo`] applies
    /// it.  A `generation` of 0 is refused as [`Error::NoSparseLayer`]; `generation != 0` with
    /// `entry_count == 0` returns [`SparseMap::all_zero`] **before touching `raw_table`**: the
    /// section has no table and nothing is decrypted.
    pub fn from_sparse_info(
        key: &[u8; 16],
        upper: u64,
        info: &SparseInfo,
        raw_table: &[u8],
    ) -> Result<SparseMap, Error> {
        if info.generation == 0 {
            return Err(Error::NoSparseLayer);
        }
        if info.table.header.entry_count == 0 {
            return Ok(SparseMap::all_zero());
        }
        let size = info.table.size as usize;
        if size == 0 {
            return Err(Error::unsupported(
                "table annoncée avec des entrées mais de taille 0",
            ));
        }
        if raw_table.len() < size {
            return Err(Error::unsupported(format!(
                "table de {size} octets, {} lus",
                raw_table.len()
            )));
        }
        let mut table = raw_table[..size].to_vec();
        ctr_ex::decrypt_sparse_table(key, upper, info, &mut table);
        SparseMap::parse(&info.table.header, &table)
    }

    pub fn entries(&self) -> &[SparseEntry] {
        &self.entries
    }

    /// The virtual end of the section, as the offset node declares it (`0` for an all-zero map,
    /// whose length comes from the caller).
    pub fn end(&self) -> u64 {
        self.end
    }

    /// The first virtual offset the table covers.  `0` for a well-formed table; nxdumptool takes it
    /// as the storage's start, which is why [`SparseImage`] refuses reads below it.
    pub fn start(&self) -> u64 {
        self.entries.first().map_or(0, |e| e.virtual_offset)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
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

    /// The entry covering `virtual_offset`, with its span: `Some((index, start, end))`.
    pub fn cover(&self, virtual_offset: u64) -> Option<(usize, u64, u64)> {
        let i = self
            .entries
            .partition_point(|e| e.virtual_offset <= virtual_offset);
        if i == 0 {
            return None;
        }
        let (start, end) = self.span(i - 1);
        if virtual_offset < end {
            Some((i - 1, start, end))
        } else {
            None
        }
    }

    /// Where the bytes of `virtual_offset` are, **relative to the section's physical base** — or
    /// `None` when no bucket covers it or the covering bucket is `is_zero` (zeros, no bytes).
    pub fn physical_offset(&self, virtual_offset: u64) -> Option<u64> {
        let (i, start, _) = self.cover(virtual_offset)?;
        let entry = self.entries[i];
        if entry.is_zero {
            return None;
        }
        entry.physical_offset.checked_add(virtual_offset - start)
    }

    /// `Some(true)` for an `is_zero` bucket, `Some(false)` for a stored one, `None` when uncovered.
    pub fn is_zero(&self, virtual_offset: u64) -> Option<bool> {
        self.cover(virtual_offset)
            .map(|(i, _, _)| self.entries[i].is_zero)
    }

    /// Bytes the sparse section really stores.
    pub fn stored_bytes(&self) -> u64 {
        self.bytes(false)
    }

    /// Bytes the sparse section answers with zeros instead (`is_zero` ranges).
    pub fn zero_bytes(&self) -> u64 {
        self.bytes(true)
    }

    fn bytes(&self, is_zero: bool) -> u64 {
        (0..self.entries.len())
            .filter(|i| self.entries[*i].is_zero == is_zero)
            .map(|i| {
                let (start, end) = self.span(i);
                end - start
            })
            .sum()
    }

    /// Refuses a table whose stored buckets do not fit in the section's raw storage, naming the
    /// first one that does not.  Run before a byte is read, the way the `PatchInfo` merge does it.
    ///
    /// `storage_size` is what the section physically occupies: for a sparse section nxdumptool
    /// takes `table_offset + table_size` (the payload plus the table at its tail), not the size the
    /// FS entry claims.
    pub fn validate(&self, storage_size: u64) -> Result<(), Error> {
        for (i, entry) in self.entries.iter().enumerate() {
            if entry.is_zero {
                continue;
            }
            let (start, end) = self.span(i);
            let len = end - start;
            if entry.physical_offset.saturating_add(len) > storage_size {
                return Err(Error::StorageOutOfRange {
                    offset: entry.physical_offset,
                    len,
                    storage: storage_size,
                });
            }
        }
        Ok(())
    }
}

// ---- sources -------------------------------------------------------------------------------------------------

/// Positioned bytes, as the sparse reader needs them.
///
/// Implemented for `Vec<u8>`/`&[u8]` (tests, an image already in memory) and by [`SectionSource`]
/// (an NCA section on disk).  **Encryption is the reader's business, not the source's**: a sparse
/// section's stored buckets are decrypted at their *virtual* offset, which the source cannot know.
/// A base image, by contrast, is read at its own offsets and is passed in already readable there.
pub trait ReadAt {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error>;
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ReadAt for Vec<u8> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        read_bytes_at(self, offset, buf)
    }

    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }
}

impl ReadAt for &[u8] {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        read_bytes_at(self, offset, buf)
    }

    fn len(&self) -> u64 {
        (*self).len() as u64
    }
}

/// A memory image read through [`ReadAt`]: bounds first, then a copy.
fn read_bytes_at(bytes: &[u8], offset: u64, buf: &mut [u8]) -> Result<(), Error> {
    let start = usize::try_from(offset).map_err(|_| Error::StorageOutOfRange {
        offset,
        len: buf.len() as u64,
        storage: bytes.len() as u64,
    })?;
    let end = start
        .checked_add(buf.len())
        .ok_or(Error::StorageOutOfRange {
            offset,
            len: buf.len() as u64,
            storage: bytes.len() as u64,
        })?;
    if end > bytes.len() {
        return Err(Error::StorageOutOfRange {
            offset,
            len: buf.len() as u64,
            storage: bytes.len() as u64,
        });
    }
    buf.copy_from_slice(&bytes[start..end]);
    Ok(())
}

/// One NCA section as a source: positioned reads of its raw bytes, no decryption, no seek state.
///
/// `start` is the section's physical base — for a sparse section,
/// `nca_offset + SparseInfo.physical_offset`; `size` is `table_offset + table_size` (the payload
/// plus the table at its tail), which is what the stored offsets are validated against.
pub struct SectionSource<'a> {
    file: &'a File,
    /// Absolute offset of the section's byte 0 in the container.
    start: u64,
    /// The section's raw storage size.
    size: u64,
}

impl<'a> SectionSource<'a> {
    pub fn new(file: &'a File, start: u64, size: u64) -> SectionSource<'a> {
        SectionSource { file, start, size }
    }

    pub fn start(&self) -> u64 {
        self.start
    }
}

impl ReadAt for SectionSource<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let len = buf.len() as u64;
        if offset.checked_add(len).is_none_or(|end| end > self.size) {
            return Err(Error::StorageOutOfRange {
                offset,
                len,
                storage: self.size,
            });
        }
        self.file.read_exact_at(buf, self.start + offset)?;
        Ok(())
    }

    fn len(&self) -> u64 {
        self.size
    }
}

// ---- the reader ----------------------------------------------------------------------------------------------

/// Which storage answers one virtual range, once the image has been opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SparseSource {
    /// A bucket this NCA stores (`is_zero == 0`).
    Stored,
    /// An `is_zero == 1` bucket, read from the base attached with [`SparseImage::with_base`].
    /// This is the sprint's explicit fallback, **not** the format's meaning.
    Base,
    /// An `is_zero == 1` bucket with no base attached: zeros, the default and what the format says.
    Zero,
}

/// How a sparse section's stored bytes are encrypted, if at all.
enum Cipher {
    None,
    /// AES-128-CTR: the section's `UpperCounter`, and the *virtual* offset as the counter's low
    /// half.  The keystream is [`ctr_ex`]'s (`xor_keystream`), which handles an unaligned start —
    /// a bucket may begin anywhere, unlike [`crate::ctr::Ctr`], whose media offset must be a
    /// multiple of 16.
    Ctr {
        cipher: Box<Aes128>,
        upper: u64,
    },
}

/// Where the section's raw bytes come from: a borrow (tests, a section already in memory) or a
/// boxed [`ReadAt`] the image owns (an NCA section on disk, whose source is built on the fly).
enum UpdateSource<'a> {
    Shared(&'a dyn ReadAt),
    Owned(Box<dyn ReadAt + 'a>),
}

impl ReadAt for UpdateSource<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        match self {
            UpdateSource::Shared(s) => s.read_at(offset, buf),
            UpdateSource::Owned(s) => s.read_at(offset, buf),
        }
    }

    fn len(&self) -> u64 {
        match self {
            UpdateSource::Shared(s) => s.len(),
            UpdateSource::Owned(s) => s.len(),
        }
    }
}

/// A sparse section as one logical stream over its own storage (and an optional base).
///
/// ```
/// # use hc_vfs::sparse::{SparseImage, SparseMap};
/// # fn demo(map: SparseMap, update: Vec<u8>, base: Vec<u8>) {
/// let image = SparseImage::open(&update, map).unwrap().with_base(&base);
/// let mut buf = [0u8; 0x10];
/// image.read_at(0x1000, &mut buf).unwrap();
/// # }
/// ```
///
/// Reads are positioned and split at bucket edges; nothing is cached between calls, so a 7 GB
/// section costs what is read, not what is mapped.
pub struct SparseImage<'a> {
    update: UpdateSource<'a>,
    base: Option<&'a dyn ReadAt>,
    map: SparseMap,
    /// The logical length: the table's end, unless clipped by [`SparseImage::with_len`].
    len: u64,
    /// Where the section starts in the NCA; the CTR media offset counts from here.
    section_offset: u64,
    /// For `AesCtrSkipLayerHash` (5, FW 14.0.0+): virtual offsets in `0..skip_hash_end` are the
    /// unencrypted hash layers and are left untouched by [`Self::decrypt`]. `0` otherwise.
    skip_hash_end: u64,
    cipher: Cipher,
}

impl<'a> SparseImage<'a> {
    /// A sparse section over its own storage only: `is_zero` buckets read as zeros.
    ///
    /// Every stored bucket is checked against the source's length first ([`SparseMap::validate`]),
    /// so a table pointing outside the section is refused here rather than mid-copy.
    pub fn open(update: &'a dyn ReadAt, map: SparseMap) -> Result<SparseImage<'a>, Error> {
        SparseImage::over(UpdateSource::Shared(update), map)
    }

    /// The same, over a source the image owns: the shape `extract` uses for a section on disk
    /// ([`SectionSource`] borrows the file, and the image can then live in the same struct).
    pub fn open_owned(
        update: Box<dyn ReadAt + 'a>,
        map: SparseMap,
    ) -> Result<SparseImage<'a>, Error> {
        SparseImage::over(UpdateSource::Owned(update), map)
    }

    fn over(update: UpdateSource<'a>, map: SparseMap) -> Result<SparseImage<'a>, Error> {
        map.validate(update.len())?;
        let len = map.end();
        Ok(SparseImage {
            update,
            base: None,
            map,
            len,
            section_offset: 0,
            skip_hash_end: 0,
            cipher: Cipher::None,
        })
    }

    /// Decrypts stored buckets with AES-128-CTR: `key` is the section key, `upper` the FS header's
    /// `UpperCounter`, `section_offset` the section's offset inside the NCA.  The counter's low half
    /// is `section_offset + virtual offset` — the point of a sparse layer.
    pub fn ctr(mut self, key: &[u8; 16], upper: u64, section_offset: u64) -> SparseImage<'a> {
        self.cipher = Cipher::Ctr {
            cipher: Box::new(Aes128::new(key)),
            upper,
        };
        self.section_offset = section_offset;
        self
    }

    /// For `AesCtrSkipLayerHash` (5, FW 14.0.0+): leaves virtual offsets `< skip_hash_end`
    /// plaintext instead of XORing them with the AES-CTR keystream.
    pub fn with_skip_hash_end(mut self, skip_hash_end: u64) -> SparseImage<'a> {
        self.skip_hash_end = skip_hash_end;
        self
    }

    /// Reads `is_zero` buckets from `base` at the same virtual offset instead of returning zeros.
    ///
    /// This is an **explicit fallback** for the sprint's sparse-update-over-base model.  The
    /// default, and the format's meaning, is [`SparseSource::Zero`]: call this only when a base is
    /// really known to stand behind the section.
    pub fn with_base(mut self, base: &'a dyn ReadAt) -> SparseImage<'a> {
        self.base = Some(base);
        self
    }

    /// Gives the logical length.  For a table it cannot exceed the tree's end; for the all-zero
    /// short form (`entry_count == 0`) it is the only source of length, so it is free.
    pub fn with_len(mut self, len: u64) -> Result<SparseImage<'a>, Error> {
        if len > self.map.end() && !self.map.is_all_zero() {
            return Err(Error::LengthPastMap {
                len,
                end: self.map.end(),
            });
        }
        self.len = len;
        Ok(self)
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn map(&self) -> &SparseMap {
        &self.map
    }

    /// Which source answers `virtual_offset`: `Stored`, `Base` (`is_zero`, a base is attached) or
    /// `Zero` (`is_zero`, no base).  `None` when the offset is outside `0..len` or no bucket covers
    /// it.  An all-zero section answers `Zero` everywhere.
    pub fn source(&self, virtual_offset: u64) -> Option<SparseSource> {
        if virtual_offset >= self.len {
            return None;
        }
        if self.map.is_all_zero() {
            return Some(SparseSource::Zero);
        }
        let (i, _, _) = self.map.cover(virtual_offset)?;
        Some(if self.map.entries()[i].is_zero {
            if self.base.is_some() {
                SparseSource::Base
            } else {
                SparseSource::Zero
            }
        } else {
            SparseSource::Stored
        })
    }

    /// Decrypts `buf`, which starts at `virt` — the media offset the counter uses.
    fn decrypt(&self, virt: u64, buf: &mut [u8]) {
        let (virt, buf) = if self.skip_hash_end > 0 {
            let end = virt.saturating_add(buf.len() as u64);
            if end <= self.skip_hash_end {
                return;
            }
            if virt < self.skip_hash_end {
                let plain = (self.skip_hash_end - virt) as usize;
                (self.skip_hash_end, &mut buf[plain..])
            } else {
                (virt, buf)
            }
        } else {
            (virt, buf)
        };
        match &self.cipher {
            Cipher::None => {}
            Cipher::Ctr { cipher, upper } => {
                ctr_ex::xor_keystream(cipher, *upper, None, self.section_offset + virt, buf)
            }
        }
    }

    /// Fills `buf` with the image's bytes at `offset`, splitting at every bucket edge.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let len = buf.len() as u64;
        if offset > self.len || len > self.len - offset {
            return Err(Error::OutOfRange {
                offset,
                len,
                end: self.len,
            });
        }
        if self.map.is_all_zero() {
            // `generation != 0 && entry_count == 0`: zeros, in the clear, even with a cipher set.
            buf.fill(0);
            return Ok(());
        }
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let (i, start, span_end) = self.map.cover(at).ok_or(Error::NoMapping(at))?;
            let n = ((span_end - at) as usize).min(buf.len() - done);
            let entry = self.map.entries()[i];
            let chunk = &mut buf[done..done + n];
            if entry.is_zero {
                // The format's zero storage: no AES-CTR, no source read.  The opt-in base, when
                // one was attached, is the only thing that can answer instead.
                match self.base {
                    Some(base) => base.read_at(at, chunk)?,
                    None => chunk.fill(0),
                }
            } else {
                let physical = entry.physical_offset.checked_add(at - start).ok_or(
                    Error::StorageOutOfRange {
                        offset: entry.physical_offset,
                        len: n as u64,
                        storage: self.update.len(),
                    },
                )?;
                self.update.read_at(physical, chunk)?;
                self.decrypt(at, chunk);
            }
            done += n;
        }
        Ok(())
    }

    /// `len` bytes at `offset`, as a buffer.
    pub fn read_bytes(&self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut out = vec![0u8; len];
        self.read_at(offset, &mut out)?;
        Ok(out)
    }

    /// Streams `len` bytes at `offset` into `w`, one chunk at a time.
    pub fn copy_range(&self, offset: u64, len: u64, w: &mut dyn Write) -> Result<u64, Error> {
        let mut scratch = vec![0u8; len.min(CHUNK as u64) as usize];
        let mut done = 0u64;
        while done < len {
            let n = (len - done).min(CHUNK as u64) as usize;
            self.read_at(offset + done, &mut scratch[..n])?;
            w.write_all(&scratch[..n])?;
            done += n as u64;
        }
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctr::Ctr;

    fn header(entry_count: u32) -> BucketTreeHeader {
        BucketTreeHeader {
            magic: ctr_ex::BKTR_MAGIC,
            version: ctr_ex::BKTR_VERSION,
            entry_count,
        }
    }

    /// A decrypted sparse table the way an NCA stores it: offset node, then entry nodes of
    /// 0x14-byte `{ virtual, physical, is_zero }` entries.
    fn build_table(end: u64, entries: &[(u64, u64, u32)]) -> Vec<u8> {
        let sets = entries.len().div_ceil(ENTRIES_PER_NODE);
        let mut table = vec![0u8; ctr_ex::NODE_LEN * (1 + sets)];
        table[0..4].copy_from_slice(&0u32.to_le_bytes());
        table[4..8].copy_from_slice(&(sets as u32).to_le_bytes());
        table[8..16].copy_from_slice(&end.to_le_bytes());
        for k in 0..sets {
            let start = entries[k * ENTRIES_PER_NODE].0;
            table[0x10 + 8 * k..0x18 + 8 * k].copy_from_slice(&start.to_le_bytes());
        }
        for k in 0..sets {
            let base = ctr_ex::NODE_LEN * (1 + k);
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
                let (virtual_offset, physical_offset, is_zero) = entries[k * ENTRIES_PER_NODE + i];
                let at = base + ctr_ex::NODE_HEADER_LEN + i * SPARSE_ENTRY_LEN;
                table[at..at + 8].copy_from_slice(&virtual_offset.to_le_bytes());
                table[at + 8..at + 16].copy_from_slice(&physical_offset.to_le_bytes());
                table[at + 0x10..at + 0x14].copy_from_slice(&is_zero.to_le_bytes());
            }
        }
        table
    }

    /// The three-bucket table every test below reads through:
    /// `[0, 0x4000)` stored at 0x1000, `[0x4000, 0x8000)` `is_zero`, `[0x8000, 0xC000)` at 0x5000.
    /// The two stored ranges tile the storage (`0x1000..0x9000`) without overlapping, as a real
    /// table does.
    fn three_buckets() -> (SparseMap, u64) {
        let table = build_table(
            0xC000,
            &[(0, 0x1000, 0), (0x4000, 0, 1), (0x8000, 0x5000, 0)],
        );
        (SparseMap::parse(&header(3), &table).unwrap(), 0x9000)
    }

    fn pattern(seed: u8, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i % 251) as u8))
            .collect()
    }

    /// Compares two buffers and names the first byte that differs: a 16 KB `assert_eq!` dump names
    /// nothing useful.
    #[track_caller]
    fn assert_same(got: &[u8], want: &[u8]) {
        assert_eq!(got.len(), want.len(), "longueurs");
        if let Some(i) = got.iter().zip(want).position(|(a, b)| a != b) {
            panic!(
                "premier octet différent à 0x{i:x}: 0x{:02x} au lieu de 0x{:02x}",
                got[i], want[i]
            );
        }
    }

    /// `FsHeader + 0x148..0x178`, laid out exactly as the spec names it: table offset/size, the
    /// `BKTR` header, the physical base, then `generation` as a **u16**.
    fn sparse_fs(
        table_offset: u64,
        table_size: u64,
        entry_count: u32,
        physical_offset: u64,
        generation: u16,
        upper: u64,
    ) -> Vec<u8> {
        let mut fs = vec![0u8; 0x200];
        let at = ctr_ex::SPARSE_INFO_AT;
        fs[at..at + 8].copy_from_slice(&table_offset.to_le_bytes());
        fs[at + 8..at + 16].copy_from_slice(&table_size.to_le_bytes());
        fs[at + 0x10..at + 0x14].copy_from_slice(&ctr_ex::BKTR_MAGIC);
        fs[at + 0x14..at + 0x18].copy_from_slice(&ctr_ex::BKTR_VERSION.to_le_bytes());
        fs[at + 0x18..at + 0x1C].copy_from_slice(&entry_count.to_le_bytes());
        fs[at + 0x20..at + 0x28].copy_from_slice(&physical_offset.to_le_bytes());
        fs[at + 0x28..at + 0x2A].copy_from_slice(&generation.to_le_bytes());
        fs[ctr_ex::UPPER_IV_AT..ctr_ex::UPPER_IV_AT + 8].copy_from_slice(&upper.to_le_bytes());
        fs
    }

    /// Point 1: every field of `SparseInfo` is where the spec says, `generation` is a u16 and it is
    /// the layer's marker.
    #[test]
    fn sparse_info_layout_matches_the_fs_header_offsets() {
        let fs = sparse_fs(0x1234, 0x8000, 7, 0x40_0000, 0x0102, 0x0000_0004_0000_0015);
        let info = ctr_ex::SparseInfo::parse_sparse_layer(&fs)
            .unwrap()
            .unwrap();
        assert_eq!(info.table.offset, 0x1234, "FsHeader + 0x148");
        assert_eq!(info.table.size, 0x8000, "FsHeader + 0x150");
        assert_eq!(
            info.table.header.magic,
            ctr_ex::BKTR_MAGIC,
            "FsHeader + 0x158"
        );
        assert_eq!(info.table.header.version, 1, "FsHeader + 0x15C");
        assert_eq!(info.table.header.entry_count, 7, "FsHeader + 0x160");
        assert_eq!(info.physical_offset, 0x40_0000, "FsHeader + 0x168");
        assert_eq!(info.generation, 0x0102, "FsHeader + 0x170, u16");
        assert!(info.has_sparse_layer());
        assert_eq!(info.table_offset(), 0x40_0000 + 0x1234);
        assert_eq!(ctr_ex::sparse_generation(&fs).unwrap(), 0x0102);

        // A zeroed generation is no layer, even with a well-formed BKTR header.
        let none = sparse_fs(0, 0, 0, 0, 0, 0);
        assert!(
            ctr_ex::SparseInfo::parse_sparse_layer(&none)
                .unwrap()
                .is_none()
        );
        assert_eq!(ctr_ex::sparse_generation(&none).unwrap(), 0);
    }

    /// Point 2: `generation != 0 && entry_count == 0` is a section that is **entirely zeros**, in
    /// the clear.  No table is read, nothing is decrypted — even with a cipher attached.
    #[test]
    fn generation_set_with_no_entry_is_a_whole_zero_section() {
        let fs = sparse_fs(0x8000, 0, 0, 0x40_0000, 3, 0x0000_0002_0000_0015);
        let info = ctr_ex::SparseInfo::parse_sparse_layer(&fs)
            .unwrap()
            .unwrap();
        assert_eq!(info.table.header.entry_count, 0);

        // `raw_table` is empty on purpose: the table must not be touched at all.
        let map = SparseMap::from_sparse_info(&[0x77; 16], 0x15, &info, &[]).unwrap();
        assert!(map.is_all_zero());
        assert!(map.entries().is_empty());
        assert_eq!(map.end(), 0);

        let storage = pattern(0xEE, 0x2000);
        let image = SparseImage::open(&storage, map)
            .unwrap()
            .ctr(&[0x77; 16], 0x0000_0002_0000_0015, 0x40_0000)
            .with_len(0x1234)
            .unwrap();
        assert_eq!(image.len(), 0x1234);
        let got = image.read_bytes(0, 0x1234).unwrap();
        assert!(
            got.iter().all(|b| *b == 0),
            "la section doit être entièrement zéro"
        );
        assert_eq!(image.source(0), Some(SparseSource::Zero));
        assert_eq!(image.source(0x1234), None);
        assert!(matches!(
            image.read_at(0x1234, &mut [0u8; 1]),
            Err(Error::OutOfRange { .. })
        ));
    }

    #[test]
    fn three_buckets_map_virtual_to_physical() {
        let (map, _) = three_buckets();
        assert_eq!(map.end(), 0xC000);
        assert_eq!(map.start(), 0);
        assert_eq!(map.entries().len(), 3);
        assert_eq!(map.span(0), (0, 0x4000));
        assert_eq!(map.span(1), (0x4000, 0x8000));
        assert_eq!(map.span(2), (0x8000, 0xC000));

        assert!(!map.entries()[0].is_zero);
        assert!(map.entries()[1].is_zero, "le bucket du milieu est is_zero");
        assert!(map.entries()[2].is_stored());

        // Stored buckets translate one-to-one; `is_zero` has no physical side at all.
        assert_eq!(map.physical_offset(0), Some(0x1000));
        assert_eq!(map.physical_offset(0x2345), Some(0x1000 + 0x2345));
        assert_eq!(map.physical_offset(0x4000), None);
        assert_eq!(map.physical_offset(0x7FFF), None);
        assert_eq!(map.physical_offset(0x8000), Some(0x5000));
        assert_eq!(map.physical_offset(0xBFFF), Some(0x5000 + 0x3FFF));
        assert_eq!(map.physical_offset(0xC000), None, "au-delà de la table");

        assert_eq!(map.is_zero(0x3FFF), Some(false));
        assert_eq!(map.is_zero(0x4000), Some(true));
        assert_eq!(map.is_zero(0xC000), None);
        assert_eq!(map.stored_bytes(), 0x8000);
        assert_eq!(map.zero_bytes(), 0x4000);

        // A cover at an edge belongs to the entry that starts there.
        assert_eq!(map.cover(0x3FFF), Some((0, 0, 0x4000)));
        assert_eq!(map.cover(0x4000), Some((1, 0x4000, 0x8000)));
    }

    /// Point 4, with the explicit fallback: a stored bucket is read at its physical offset; an
    /// `is_zero` bucket is zeros by default, or the base at the same virtual offset when
    /// [`SparseImage::with_base`] was asked for.
    #[test]
    fn is_zero_buckets_are_zeros_or_the_opt_in_base() {
        let (map, storage) = three_buckets();
        let update = pattern(0x10, storage as usize);
        let base = pattern(0xA0, 0xC000);

        // Default: zeros.  No byte of the base is consulted.
        let zeros = SparseImage::open(&update, map.clone()).unwrap();
        let mut buf = [0xFFu8; 0x40];
        zeros.read_at(0x4000, &mut buf).unwrap();
        assert!(buf.iter().all(|b| *b == 0), "le stockage zéro doit être lu");
        assert_eq!(zeros.source(0x4000), Some(SparseSource::Zero));
        assert_eq!(zeros.read_bytes(0, 0x10).unwrap(), &update[0x1000..0x1010]);
        assert_eq!(
            zeros.read_bytes(0, 0xC000).unwrap()[0x4000..0x8000],
            vec![0u8; 0x4000][..]
        );

        // Explicit fallback: the base answers the absent buckets.
        let image = SparseImage::open(&update, map).unwrap().with_base(&base);
        assert_eq!(image.len(), 0xC000);
        let mut expected = Vec::new();
        expected.extend_from_slice(&update[0x1000..0x5000]);
        expected.extend_from_slice(&base[0x4000..0x8000]);
        expected.extend_from_slice(&update[0x5000..0x9000]);
        assert_eq!(image.read_bytes(0, 0xC000).unwrap(), expected);

        assert_eq!(image.source(0x3FFF), Some(SparseSource::Stored));
        assert_eq!(image.source(0x4000), Some(SparseSource::Base));
        assert_eq!(image.source(0x7FFF), Some(SparseSource::Base));
        assert_eq!(image.source(0x8000), Some(SparseSource::Stored));
        assert_eq!(image.source(0xC000), None);
    }

    /// One read that starts in a stored bucket and ends in an `is_zero` one: two sources, one buffer.
    #[test]
    fn a_read_across_a_bucket_edge_splits_between_sources() {
        let (map, storage) = three_buckets();
        let update = pattern(0x10, storage as usize);
        let base = pattern(0xA0, 0xC000);
        let image = SparseImage::open(&update, map).unwrap().with_base(&base);

        let across = image.read_bytes(0x3FF0, 0x20).unwrap();
        assert_eq!(&across[..0x10], &update[0x4FF0..0x5000]);
        assert_eq!(&across[0x10..], &base[0x4000..0x4010]);

        // And back out of the `is_zero` bucket into the stored one.
        let across = image.read_bytes(0x7FF8, 0x10).unwrap();
        assert_eq!(&across[..0x8], &base[0x7FF8..0x8000]);
        assert_eq!(&across[0x8..], &update[0x5000..0x5008]);

        // A read that starts inside a bucket does not read the bucket's head.
        let tail = image.read_bytes(0xBFF0, 0x10).unwrap();
        assert_eq!(tail, &update[0x8FF0..0x9000]);

        // Without a base the same window is stored bytes then zeros, with no decrypt on the zeros.
        let image = SparseImage::open(&update, three_buckets().0).unwrap();
        let across = image.read_bytes(0x3FF0, 0x20).unwrap();
        assert_eq!(&across[..0x10], &update[0x4FF0..0x5000]);
        assert_eq!(&across[0x10..], &[0u8; 0x10][..]);
    }

    /// The counter's low half is `section_offset + virtual offset`: the bytes a bucket stores at
    /// physical `p` decrypt as if they sat at virtual `v`.  An `is_zero` bucket is not decrypted at
    /// all.  Sealed with `ctr::Ctr` at the section start, so the two CTR routines are checked
    /// against each other.
    #[test]
    fn stored_buckets_use_the_virtual_offset_as_the_counter() {
        let key = [0x5Au8; 16];
        let upper = 0x0000_0004_0000_0015u64;
        let section_offset = 0x40000u64;
        let (map, storage) = three_buckets();
        let plain = pattern(0x3C, 0xC000);
        let mut sealed = vec![0u8; storage as usize];
        // Bucket 0: virtual 0..0x4000, physical 0x1000..0x5000.
        sealed[0x1000..0x5000].copy_from_slice(&plain[0..0x4000]);
        Ctr::decrypt(&key, upper, section_offset, &mut sealed[0x1000..0x5000]);
        // Bucket 2: virtual 0x8000..0xC000, physical 0x5000..0x9000.
        sealed[0x5000..0x9000].copy_from_slice(&plain[0x8000..0xC000]);
        Ctr::decrypt(
            &key,
            upper,
            section_offset + 0x8000,
            &mut sealed[0x5000..0x9000],
        );

        let image = SparseImage::open(&sealed, map)
            .unwrap()
            .ctr(&key, upper, section_offset);
        assert_same(&image.read_bytes(0, 0x4000).unwrap(), &plain[..0x4000]);
        assert_same(
            &image.read_bytes(0x8000, 0x4000).unwrap(),
            &plain[0x8000..0xC000],
        );

        // The `is_zero` bucket comes back as zeros even though the cipher is on and the storage
        // there holds ciphertext-looking bytes.
        let zeros = image.read_bytes(0x4000, 0x4000).unwrap();
        assert!(zeros.iter().all(|b| *b == 0));

        // Unaligned reads land on the same keystream bytes.
        assert_same(
            &image.read_bytes(0x123, 0x21).unwrap(),
            &plain[0x123..0x144],
        );
        assert_same(
            &image.read_bytes(0x3FFF, 1).unwrap(),
            &plain[0x3FFF..0x4000],
        );

        // Had the reader used the physical offset, byte 0 of the image would decrypt to something
        // else: the counter would start at 0x1000 instead of 0.
        let mut wrong = sealed.clone();
        Ctr::decrypt(
            &key,
            upper,
            section_offset + 0x1000,
            &mut wrong[0x1000..0x5000],
        );
        assert_ne!(&wrong[0x1000..0x1010], &plain[..0x10]);
    }

    #[test]
    fn skip_hash_end_leaves_hash_layer_plaintext_and_decrypts_data_layer() {
        let key = [0x5Au8; 16];
        let upper = 0x0000_0004_0000_0015u64;
        let section_offset = 0x40000u64;
        let skip_hash_end = 0x2000u64;
        let (map, storage) = three_buckets();
        let plain = pattern(0x3C, 0xC000);
        let mut sealed = vec![0u8; storage as usize];
        // Bucket 0 covers virtual 0..0x4000 at physical 0x1000..0x5000:
        // [0..skip_hash_end) stays plaintext, [skip_hash_end..0x4000) is encrypted at its virtual offset.
        sealed[0x1000..0x5000].copy_from_slice(&plain[0..0x4000]);
        Ctr::decrypt(
            &key,
            upper,
            section_offset + skip_hash_end,
            &mut sealed[0x1000 + skip_hash_end as usize..0x5000],
        );
        // Bucket 2 covers virtual 0x8000..0xC000 (> skip_hash_end): fully encrypted.
        sealed[0x5000..0x9000].copy_from_slice(&plain[0x8000..0xC000]);
        Ctr::decrypt(
            &key,
            upper,
            section_offset + 0x8000,
            &mut sealed[0x5000..0x9000],
        );

        let image = SparseImage::open(&sealed, map)
            .unwrap()
            .ctr(&key, upper, section_offset)
            .with_skip_hash_end(skip_hash_end);

        // Entirely inside plaintext hash layer.
        assert_same(&image.read_bytes(0, 0x2000).unwrap(), &plain[..0x2000]);
        // Straddling the skip_hash_end boundary.
        assert_same(
            &image.read_bytes(0x1800, 0x1000).unwrap(),
            &plain[0x1800..0x2800],
        );
        // Entirely inside encrypted data layer across buckets (including is_zero middle).
        assert_same(
            &image.read_bytes(0x2000, 0x2000).unwrap(),
            &plain[0x2000..0x4000],
        );
        assert!(
            image
                .read_bytes(0x4000, 0x4000)
                .unwrap()
                .iter()
                .all(|b| *b == 0)
        );
        assert_same(
            &image.read_bytes(0x8000, 0x4000).unwrap(),
            &plain[0x8000..0xC000],
        );
    }

    #[test]
    fn reads_past_the_end_are_refused() {
        let (map, storage) = three_buckets();
        let update = pattern(0x10, storage as usize);
        let image = SparseImage::open(&update, map).unwrap();

        assert!(matches!(
            image.read_at(0xBFFF, &mut [0u8; 2]),
            Err(Error::OutOfRange { .. })
        ));
        assert!(matches!(
            image.read_at(0xC000, &mut [0u8; 1]),
            Err(Error::OutOfRange { .. })
        ));
        assert!(matches!(
            image.read_at(0xC001, &mut [0u8; 0]),
            Err(Error::OutOfRange { .. })
        ));
        // An empty read at the end is not past it.
        assert!(image.read_at(0xC000, &mut []).is_ok());
        assert!(matches!(
            image.read_bytes(0, 0xC001),
            Err(Error::OutOfRange { .. })
        ));
        // Clipping to the IVFC data size keeps the same rule.
        let image = image.with_len(0x1000).unwrap();
        assert!(matches!(
            image.read_at(0xFFF, &mut [0u8; 2]),
            Err(Error::OutOfRange { .. })
        ));
        assert!(matches!(
            image.with_len(0xC001),
            Err(Error::LengthPastMap { .. })
        ));
    }

    #[test]
    fn a_hole_in_the_table_is_refused() {
        // The table starts at 0x1000: nothing maps below it, even though the read is inside `len`.
        let table = build_table(0x3000, &[(0x1000, 0, 0), (0x2000, 0, 1)]);
        let map = SparseMap::parse(&header(2), &table).unwrap();
        assert_eq!(map.start(), 0x1000);
        let update = vec![0u8; 0x3000];
        let image = SparseImage::open(&update, map).unwrap();
        assert!(matches!(
            image.read_at(0x800, &mut [0u8; 1]),
            Err(Error::NoMapping(0x800))
        ));
        assert!(image.read_at(0x1000, &mut [0u8; 1]).is_ok());
    }

    /// Point 5: a bad `is_zero` word and broken L1/L2 invariants are the dedicated error, never a
    /// panic and never a silent read.
    #[test]
    fn broken_invariants_are_unsupported_sparse_nca() {
        // L2: is_zero is 0 or 1, nothing else.
        let bad = build_table(0x4000, &[(0, 0, 2), (0x2000, 0, 1)]);
        assert!(matches!(
            SparseMap::parse(&header(2), &bad),
            Err(Error::UnsupportedSparseNca { .. })
        ));

        // L2: entries must strictly ascend.
        let bad = build_table(0x4000, &[(0x2000, 0, 0), (0, 0, 1)]);
        assert!(matches!(
            SparseMap::parse(&header(2), &bad),
            Err(Error::UnsupportedSparseNca { .. })
        ));

        let good = build_table(0x4000, &[(0, 0, 0), (0x2000, 0, 1)]);
        // L1: the announced entry count must match the nodes.
        assert!(matches!(
            SparseMap::parse(&header(3), &good),
            Err(Error::UnsupportedSparseNca { .. })
        ));
        // L1: the entry node is missing.
        assert!(matches!(
            SparseMap::parse(&header(2), &good[..ctr_ex::NODE_LEN]),
            Err(Error::UnsupportedSparseNca { .. })
        ));
        // L1: the tree's end cannot be below the last entry's start.
        let bad = build_table(0x1000, &[(0, 0, 0), (0x2000, 0, 1)]);
        assert!(matches!(
            SparseMap::parse(&header(2), &bad),
            Err(Error::UnsupportedSparseNca { .. })
        ));
        // An L1 offset node whose set count disagrees with the header.
        let mut bad = good.clone();
        bad[4..8].copy_from_slice(&2u32.to_le_bytes());
        assert!(matches!(
            SparseMap::parse(&header(2), &bad),
            Err(Error::UnsupportedSparseNca { .. })
        ));
        // A header that announces no entry is not a table (the all-zero short form is
        // `from_sparse_info`'s job, not `parse`'s).
        assert!(matches!(
            SparseMap::parse(&header(0), &good),
            Err(Error::UnsupportedSparseNca { .. })
        ));
    }

    /// More than 818 entries: the walk must cross into the second entry node, with the 0x14-byte
    /// capacity the sparse table shares with the indirect one.
    #[test]
    fn a_sparse_table_over_two_entry_nodes_is_walked() {
        let entries: Vec<(u64, u64, u32)> = (0..819u64)
            .map(|i| (i * 0x200, i * 0x200, (i & 1) as u32))
            .collect();
        let end = 819 * 0x200;
        let table = build_table(end, &entries);
        let map = SparseMap::parse(&header(819), &table).unwrap();
        assert_eq!(map.entries().len(), 819);
        assert_eq!(map.entries()[818].virtual_offset, 818 * 0x200);
        assert_eq!(map.span(818), (818 * 0x200, end));
        assert_eq!(map.cover(818 * 0x200 + 1), Some((818, 818 * 0x200, end)));
        assert!(map.entries()[1].is_zero);
        assert!(map.entries()[2].is_stored());
    }

    /// A bucket pointing past the section is refused when the image is opened, not mid-copy.
    #[test]
    fn a_bucket_past_the_section_is_refused_before_reading() {
        // [0x8000, 0xC000) is stored at 0x5000, so it needs 0x9000 bytes of section.
        let (map, storage) = three_buckets();
        let short = vec![0u8; storage as usize - 0x10];
        assert!(matches!(
            SparseImage::open(&short, map.clone()),
            Err(Error::StorageOutOfRange { .. })
        ));
        assert!(map.validate(storage).is_ok());
        assert!(matches!(
            map.validate(0x1000),
            Err(Error::StorageOutOfRange { offset: 0x1000, .. })
        ));
    }

    /// Point 1: a section with a sparse layer is refused **by default**, and the message names the
    /// title and the generation.  The two opt-ins are the only ways through, and the environment
    /// flag is parsed here (a test cannot set it: `set_var` is `unsafe` in edition 2024, and this
    /// crate denies unsafe).
    #[test]
    fn a_sparse_generation_is_refused_by_default_unless_explicitly_allowed() {
        let title = "prog.nca (0100DFA027504000)";
        // No layer: nothing to decide, whatever the option says.
        assert!(gate(title, 0, false).is_ok());
        assert!(gate(title, 0, true).is_ok());

        let err = gate(title, 7, false).unwrap_err();
        assert!(
            matches!(err, Error::UnsupportedSparseNca { generation: 7, .. }),
            "{err}"
        );
        let text = err.to_string();
        for needle in [
            "prog.nca",
            "0100DFA027504000",
            "génération 7",
            "allow_unproven_sparse",
            "HC_VFS_ALLOW_UNPROVEN_SPARSE=1",
        ] {
            assert!(
                text.contains(needle),
                "le message doit citer {needle:?}: {text}"
            );
        }
        println!("refus par défaut : {text}");

        // The explicit field: the same section decodes.
        assert!(gate(title, 7, true).is_ok());

        // The environment value, parsed without touching the process environment.
        for yes in ["1", "yes", " true ", "TRUE"] {
            assert!(env_flag(yes), "{yes:?}");
        }
        for no in ["", "0", "false", "FALSE", " "] {
            assert!(!env_flag(no), "{no:?}");
        }
    }

    /// An all-zero `SparseInfo` is the marking of a section *without* a sparse layer; saying so is
    /// better than reporting the zeroed `BKTR` header as a bad magic.
    #[test]
    fn a_zero_sparse_info_is_not_a_sparse_layer() {
        let fs = vec![0u8; 0x200];
        assert_eq!(ctr_ex::sparse_generation(&fs).unwrap(), 0);
        assert!(
            ctr_ex::SparseInfo::parse_sparse_layer(&fs)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            ctr_ex::SparseInfo::parse(&fs),
            Err(ctr_ex::Error::BadMagic(_))
        ));

        // A well-formed bucket header with generation 0 still names no layer.
        let fs = sparse_fs(0, 0x8000, 1, 0, 0, 0);
        let info = ctr_ex::SparseInfo::parse(&fs).unwrap();
        assert_eq!(info.generation, 0);
        assert!(!info.has_sparse_layer());
        assert!(matches!(
            SparseMap::from_sparse_info(&[0u8; 16], 0, &info, &[]),
            Err(Error::NoSparseLayer)
        ));
    }

    /// Point 3: the table is decrypted at its own absolute offset, with `(generation << 16)` written
    /// over the **low 32 bits** of the FS header's upper counter.  Sealing a table is calling
    /// `decrypt_sparse_table` once (CTR is its own inverse); the wrong counter must not parse.
    #[test]
    fn the_table_counter_replaces_the_low_32_bits_with_the_generation() {
        let plain = build_table(0x6000, &[(0, 0x800, 0), (0x3000, 0, 1)]);
        let table_offset = 0x9000u64;
        let physical_offset = 0x4000u64;
        let upper = 0x0000_0004_0000_0015u64;
        let fs = sparse_fs(
            table_offset - physical_offset,
            plain.len() as u64,
            2,
            physical_offset,
            7,
            upper,
        );
        let info = ctr_ex::SparseInfo::parse_sparse_layer(&fs)
            .unwrap()
            .unwrap();
        assert_eq!(info.table_offset(), table_offset);
        // The FS header at 0x140 stores [Generation u32 LE = 0x15][SecureValue u32 LE = 4];
        // the sparse counter keeps the secure value and replaces the generation word.
        let before = ctr_ex::counter_block(upper, None, table_offset);
        let rewritten = info.table_upper(upper);
        assert_eq!(rewritten, 0x0000_0004_0007_0000);
        // The counter block itself: bytes 0..4 are the upper counter's high half, 4..8 are
        // `generation << 16` big-endian, 8.. are the table's own offset / 0x10.
        let block = ctr_ex::counter_block(rewritten, None, table_offset);
        assert_eq!(&block[..4], &upper.to_be_bytes()[..4]);
        assert_eq!(&block[4..8], &(7u32 << 16).to_be_bytes());
        assert_eq!(&block[8..], &(table_offset / 0x10).to_be_bytes());

        // Pinned in hex (Rule 3 of the review): SecureValue 4, generation 7, absolute offset 0x9000.
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(&before), "00000004000000150000000000000900");
        assert_eq!(
            hex(&block),
            "00000004000700000000000000000900",
            "ctr[0..4] = SecureValue BE, ctr[4..8] = (generation << 16) BE, ctr[8..] = abs>>4"
        );
        println!(
            "compteur sparse avant/après : {} -> {}",
            hex(&before),
            hex(&block)
        );

        let key = [0x77u8; 16];
        let mut sealed = plain.clone();
        ctr_ex::decrypt_sparse_table(&key, upper, &info, &mut sealed);
        assert_ne!(sealed, plain, "la table doit vraiment être chiffrée");

        let map = SparseMap::from_sparse_info(&key, upper, &info, &sealed).unwrap();
        assert_eq!(map.end(), 0x6000);
        assert_eq!(map.entries().len(), 2);
        assert_eq!(map.physical_offset(0x100), Some(0x900));
        assert_eq!(map.physical_offset(0x3000), None);

        // With the raw (unrewritten) upper counter the bytes are noise: the BKTR walk fails.
        assert!(matches!(
            SparseMap::from_sparse_info(&key, 0, &info, &sealed),
            Err(Error::UnsupportedSparseNca { .. })
        ));
        // A table shorter than `SparseInfo` says is refused before any decryption.
        assert!(matches!(
            SparseMap::from_sparse_info(&key, upper, &info, &sealed[..0x10]),
            Err(Error::UnsupportedSparseNca { .. })
        ));
    }

    /// A file-backed section source: reads are positioned and bounded by the section's raw size.
    #[test]
    fn a_file_section_is_a_bounded_source() {
        let bytes = pattern(0x44, 0x400);
        let path = std::env::temp_dir().join(format!("hc-vfs-sparse-{}.bin", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let source = SectionSource::new(&file, 0x100, 0x200);
        assert_eq!(source.len(), 0x200);
        let mut head = [0u8; 4];
        source.read_at(0, &mut head).unwrap();
        assert_eq!(head, bytes[0x100..0x104]);
        let mut buf = [0u8; 8];
        assert!(matches!(
            source.read_at(0x200, &mut buf),
            Err(Error::StorageOutOfRange { .. })
        ));
        std::fs::remove_file(&path).ok();
    }

    /// An owned section source (the shape `extract` uses): same bytes, same bounds.
    #[test]
    fn an_owned_section_source_reads_the_same_bytes() {
        let bytes = pattern(0x55, 0x4000);
        let path =
            std::env::temp_dir().join(format!("hc-vfs-sparse-owned-{}.bin", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let table = build_table(0x4000, &[(0, 0x0, 0), (0x2000, 0x2000, 0)]);
        let map = SparseMap::parse(&header(2), &table).unwrap();
        let image =
            SparseImage::open_owned(Box::new(SectionSource::new(&file, 0, 0x4000)), map).unwrap();
        assert_eq!(image.len(), 0x4000);
        assert_same(&image.read_bytes(0, 0x2000).unwrap(), &bytes[..0x2000]);
        std::fs::remove_file(&path).ok();
    }

    /// A read over the whole image through `copy_range` matches `read_bytes`, chunking or not.
    #[test]
    fn copy_range_streams_the_same_bytes() {
        let (map, storage) = three_buckets();
        let update = pattern(0x10, storage as usize);
        let base = pattern(0xA0, 0xC000);
        let image = SparseImage::open(&update, map).unwrap().with_base(&base);
        let mut out = Vec::new();
        assert_eq!(image.copy_range(0x100, 0x8000, &mut out).unwrap(), 0x8000);
        assert_eq!(out, image.read_bytes(0x100, 0x8000).unwrap());
    }

    /// Measured on the only card image at hand: no section carries a sparse layer.  Needs the
    /// 12 GB file:
    ///
    /// ```text
    /// HC_CTR_EX_XCI=…xci HC_CTR_EX_KEYS=…/prod.keys \
    ///   cargo test -p hc-vfs --release sparse -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "lit un XCI réel (HC_CTR_EX_XCI, HC_CTR_EX_KEYS)"]
    fn measured_card_image_has_no_sparse_section() {
        use std::io::{Read, Seek, SeekFrom};

        let (Ok(xci), Ok(keys_path)) = (
            std::env::var("HC_CTR_EX_XCI"),
            std::env::var("HC_CTR_EX_KEYS"),
        ) else {
            eprintln!("HC_CTR_EX_XCI / HC_CTR_EX_KEYS absents, test sauté");
            return;
        };
        let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path).unwrap()).unwrap();
        let header_key = keys
            .get(crate::nca::HEADER_KEY)
            .and_then(|k| k.as32())
            .copied()
            .unwrap();
        let mut file = File::open(&xci).unwrap();
        let file_len = file.metadata().unwrap().len();

        let mut head = [0u8; 0x400];
        file.read_exact(&mut head).unwrap();
        let root = crate::hfs0::xci_root_offset(&head).expect("XCI HEAD");
        let mut raw = vec![0u8; 0x4000];
        file.seek(SeekFrom::Start(root)).unwrap();
        file.read_exact(&mut raw).unwrap();
        let top = crate::hfs0::Hfs0::parse(&raw, file_len, root).unwrap();

        let (mut ncas, mut sections, mut sparse, mut patch) = (0u32, 0u32, 0u32, 0u32);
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
            for entry in &hfs.partitions {
                let Ok(header) = crate::nca::Header::read_at(&file, entry.offset, &header_key)
                else {
                    continue;
                };
                ncas += 1;
                for section in header.sections() {
                    if section.start_block == 0 || section.end_block == 0 {
                        continue;
                    }
                    sections += 1;
                    let fs = &header.raw
                        [crate::nca::FS_HEADER_AT + section.index * crate::nca::FS_HEADER_STRIDE..]
                        [..0x200];
                    // `SparseInfo.generation`, the u16 that marks a sparse layer.
                    if ctr_ex::sparse_generation(fs).unwrap_or(0) != 0 {
                        sparse += 1;
                    }
                    // `PatchInfo.indirect`'s BKTR header.
                    if fs[ctr_ex::PATCH_INFO_AT + 0x10..ctr_ex::PATCH_INFO_AT + 0x14]
                        == ctr_ex::BKTR_MAGIC
                    {
                        patch += 1;
                    }
                }
            }
        }
        println!("{ncas} NCA, {sections} sections, {sparse} sparse, {patch} avec PatchInfo");
        assert!(ncas > 0, "aucune NCA lue");
        assert!(patch > 0, "aucun PatchInfo: ce n'est pas l'image du sprint");
        assert_eq!(
            sparse, 0,
            "une section sparse existe dans ce fichier: le module peut être mesuré dessus"
        );
    }

    /// The measurement the rule rests on, re-run on the file itself: on Last Stop's programme NCA,
    /// section 0 carries `SparseInfo.physical_offset` (P) **different** from its own start (S), and
    /// its section-table blocks are a *virtual* extent that runs past EOF.  Any physical read built
    /// from S is therefore impossible, which is why P is the only physical origin.
    ///
    /// ```text
    /// HC_VFS_LASTOP_NSP=…/Last\ Stop…nsp HC_VFS_LASTOP_KEYS=…/prod.keys \
    ///   cargo test -p hc-vfs --release last_stop -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "lit le NSP réel de Last Stop (HC_VFS_LASTOP_NSP, HC_VFS_LASTOP_KEYS)"]
    fn measured_last_stop_has_p_ne_s_on_section_zero() {
        let (Ok(nsp), Ok(keys_path)) = (
            std::env::var("HC_VFS_LASTOP_NSP"),
            std::env::var("HC_VFS_LASTOP_KEYS"),
        ) else {
            eprintln!("HC_VFS_LASTOP_NSP / HC_VFS_LASTOP_KEYS absents, test sauté");
            return;
        };
        let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path).unwrap()).unwrap();
        let hk = keys
            .get(crate::nca::HEADER_KEY)
            .and_then(|k| k.as32())
            .copied()
            .unwrap();
        let file = File::open(&nsp).unwrap();
        let file_len = file.metadata().unwrap().len();
        let head = read_head(&file, 0, 0x8000);
        let pfs = crate::Pfs0::parse(&head, file_len).unwrap();
        // The biggest `.nca` is the programme.
        let entry = pfs
            .entries
            .iter()
            .filter(|e| e.name.ends_with(".nca"))
            .max_by_key(|e| e.size)
            .unwrap();
        let header = crate::nca::Header::read_at(&file, entry.offset, &hk).unwrap();
        assert_eq!(header.title_id, 0x0100_FBF0_1406_4000);

        let sections = header.sections();
        let fs = |s: &crate::nca::Section| {
            header.raw[crate::nca::FS_HEADER_AT + s.index * crate::nca::FS_HEADER_STRIDE..][..0x200]
                .to_vec()
        };
        // Section 0 (ExeFS): P != S, and S is 2.5 GB past the end of the file.
        let s0 = sections.iter().find(|s| s.index == 0).unwrap();
        let info0 = SparseInfo::parse_sparse_layer(&fs(s0)).unwrap().unwrap();
        assert_eq!(info0.generation, 1);
        assert_eq!(
            info0.table.header.entry_count, 0,
            "forme courte : section toute zéro"
        );
        assert_eq!(info0.physical_offset, 0xbebc_c000, "P, à l'octet près");
        assert_eq!(s0.offset(), 0x1_5487_0000, "S = start_block * 0x200");
        assert_ne!(info0.physical_offset, s0.offset(), "P != S, le fait mesuré");
        assert_eq!(
            info0.physical_offset, header.size,
            "P est la taille de la NCA"
        );
        assert!(
            entry.offset + s0.offset() > file_len,
            "S est au-delà de la fin du fichier"
        );
        println!(
            "Last Stop s0 : P = 0x{:x} (= taille NCA), S = 0x{:x}, fichier 0x{:x} — P {} S",
            info0.physical_offset,
            s0.offset(),
            file_len,
            if info0.physical_offset == s0.offset() {
                "=="
            } else {
                "!="
            }
        );

        // Section 1 (RomFS): P == S == 0x1c000 — the case where S would have worked, and the reason
        // the two were easy to confuse.
        let s1 = sections.iter().find(|s| s.index == 1).unwrap();
        let info1 = SparseInfo::parse_sparse_layer(&fs(s1)).unwrap().unwrap();
        assert_eq!(info1.physical_offset, 0x1_c000);
        assert_eq!(info1.physical_offset, s1.offset());
        assert_eq!(info1.table.header.entry_count, 980);
        assert_eq!(info1.table_offset(), 0xbebc_0000);
        assert_eq!(info1.table.size, 0xc000);
        println!(
            "Last Stop s1 : P = S = 0x{:x}, 980 entrées, table à 0x{:x}",
            info1.physical_offset,
            info1.table_offset()
        );
    }

    /// `len` bytes at `offset`, positioned: the ignored tests read a container without seeking.
    fn read_head(file: &File, offset: u64, len: usize) -> Vec<u8> {
        use std::os::unix::fs::FileExt;
        let mut buf = vec![0u8; len];
        file.read_exact_at(&mut buf, offset).unwrap();
        buf
    }
}
