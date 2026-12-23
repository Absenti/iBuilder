//! Stage 1 of the chain: a `.nsp` / `.xci` into the `extract/` folder the rest of the pipeline
//! reads, without the C# app and without a `.nup` in between.
//!
//! ```text
//! <out>/ExeFS/{main, main.npdm, rtld, sdk, subsdk0, ...}   the programme NCA's PartitionFS
//! <out>/RomFS.img                                          its RomFS image, byte for byte
//! <out>/control.nacp, <out>/icon.jpg                       the control NCA's RomFS
//! ```
//!
//! What it does, in order: identify the container ([`crate::container`], so a `.nsz`/`.xcz` is
//! refused with its reason rather than half-read), list its NCAs as **extents** of the container
//! (PFS0 for a `.nsp`; the root HFS0's `secure` partition, itself an HFS0, for a `.xci`), decrypt
//! each NCA header, then pick the **programme** NCA (ContentType 0) and the **control** NCA (2).
//!
//! A program NCA holds two sections: 0 is the ExeFS (PartitionFS), 1 the RomFS.  Both are read
//! through [`SectionReader`], which decrypts per read and never holds more than one 4 MiB chunk: a
//! 7 GB RomFS costs 7 GB of `pread` plus 7 GB of write, never 7 GB of RAM.  The image start is
//! **located** through the fs-header's `IVFC` levels (see [`crate::romfs`]), never guessed.
//!
//! # Four ways a section can be stored
//!
//! * plain AES-CTR (the usual case): the image is a contiguous run of the section;
//! * a **delta** (`PatchInfo`, an update's RomFS): its header describes the *virtual* patched image,
//!   so its offsets run past the physical section (see `ctr_ex`'s measured section).  Writing those
//!   bytes as `RomFS.img` would produce an image whose own tables point outside it, so such a
//!   programme is passed over and, if it is the only one, named in the error;
//! * **sparse** (`SparseInfo`, a sparse base application): only part of the payload is stored, and
//!   the rest (`is_zero` buckets) reads as zeros.  [`Image`] presents it through [`crate::sparse`]'s
//!   [`SparseImage`]: stored buckets are decrypted with the section's CTR at their *virtual*
//!   offsets, `is_zero` buckets come back as zeros without any cipher, and the written image has the
//!   `IVFC` data length with zeros where the section stores nothing.  A `generation != 0` section
//!   with `entry_count == 0` is entirely zeros.  There is no base: `extract` writes what this NCA
//!   holds (that is the format's meaning of `is_zero`), and a broken table is refused as
//!   `sparse::Error::UnsupportedSparseNca` rather than guessed at.
//!
//!   **A `generation != 0` section is refused by default**, not because the decode is unmeasured
//!   (Jack Move's base, 140 entries, is decoded and IVFC-verified), but because a lone base's
//!   `is_zero` spans are the spans its update supplies: writing them as zeros gives an image whose
//!   RomFS header is zeros.  [`Image::open`] asks [`crate::sparse::gate`] before touching a table:
//!   the refusal is `sparse::Error::UnsupportedSparseNca`, and its message names the NCA (file and
//!   title id) and the generation.  The decode stays reachable behind
//!   [`Options::allow_unproven_sparse`] or `HC_VFS_ALLOW_UNPROVEN_SPARSE=1`, and
//!   [`extract_with_update`] turns it on for the base it merges.  The contiguous [`SectionReader`]
//!   (ExeFS, CNMT) refuses a sparse section whatever the option says: it has no remap, so it would
//!   serve the gap.
//! * **compressed** (`CompressionInfo`, firmware 12.0.0+): the section carries a bucket tree
//!   (`BKTR`) of 0x18-byte entries — `{virtual offset, physical offset, type, level, physical
//!   size}` — whose blocks are stored raw (type 0), as zeros (type 1) or as raw **LZ4 blocks**
//!   (type 3, `LZ4_decompress_safe` semantics), each decompressing to the exact distance to the
//!   next entry (or the offset node's end for the last one) and each read with its own `physical
//!   size`, never the gap to the next physical offset.  Grizzy's RomFS is one: 1.32 GB stored for
//!   a 2.5 GB image.  The tree's node count is the offset node's `entry_set_count`
//!   (`0x4000 * (1 + entry_set_count) <= table_size`), never `table_size / 0x4000 - 1`: real
//!   files reserve unused nodes after the last entry set.  [`Image`] presents both cases as one
//!   logical byte stream, so the RomFS code below does not care which it got.
//!
//! # Why internal compression stays supported (no `UnsupportedCompressedNcaSection`)
//!
//! A symmetric refusal for `CompressionInfo` (`FsHeader + 0x178`) was proposed, on the same
//! "unproven, so refuse" logic as the sparse gate.  It is **not** applied, because this case is
//! already decoded and measured — refusing it would be a regression, not a guard:
//!
//! * **Grizzy and the Lemmings** (`0100DFA027504000`, v0): RomFS section stored LZ4 in **1.32 GB**,
//!   `RomFS.img` written in **2.50 GB** — the whole image read block by block through
//!   [`Compression::block`].
//! * **Mario Kart 8 Deluxe** (v4.0.0, SuperXCI): RomFS section of **7.21 GB** stored, for the
//!   **12.13 GB** image this module's base + update merge writes.
//!
//! What that support is: a `BKTR` tree of 0x18-byte entries at the section's tail (blocks stored
//! raw, as zeros, or as raw LZ4 blocks), read through the section's own cipher, decoded block by
//! block into the logical stream ([`Image::copy_range`]) — no full expansion in RAM, no temporary
//! file.  What it is *not*: block types other than 0, 1 and 3 are refused by name
//! (`bloc comprimé de type {k}`), never guessed; a `CompressionInfo` beside a CTR-Ex update section
//! is refused (the two layouts are not composable, `open_merge`); and a compressed **base** in a
//! merge is refused because indirect offsets are section offsets, which a compressed base does not
//! have.  Measured on Grizzy: 37,714 entries over **56 entry sets** (`0x4000 * 57 = 0xE4000` bytes
//! of tree for a `table_size` of `0xE8000` — one unused node in the tail), so the multi-node walk
//! and the `table_size`-larger-than-the-tree case are exercised by a real file, not only by the
//! synthetic fixtures.
//!
//! # Two program NCAs in one container, and the merged RomFS
//!
//! A merged card (a "SuperXCI") carries the base game *and* its update in the same `secure`
//! partition, so two ContentType-0 NCAs share one title id.  [`extract_to`] prefers a programme
//! whose RomFS is self-contained (its tables end inside its image) and logs the ones it passed
//! over: an update's delta section describes the *merged* image, so on its own it cannot be written.
//!
//! [`extract_with_update`] takes the pair instead.  Its **ExeFS, `main.npdm`, IVFC tree and
//! `CompressionInfo` all come from the update NCA, never from the base**: some `[v0]` titles ship a
//! base whose ExeFS section is entirely zeros (`entry_count == 0`) and boot only through the
//! update's ExeFS.  [`write_exefs`] is handed the update NCA, so a zeroed base cannot leak empty
//! modules into the output; passed to [`extract_to`] alone, that base is refused as
//! [`Error::ExeFsEmpty`], naming the cause (the update).  The update's `PatchInfo.indirect` bucket tree
//! tiles the whole virtual section with 0x14-byte entries `{ virtual offset u64, physical offset
//! u64, source u32 }` — no stored length (a range ends at the next entry's virtual offset) and a
//! `source` of 0 for the base NCA or 1 for the update, each `physical_offset` counting from the
//! start of its own RomFS section (the update's own bytes are packed there, independent of their
//! virtual position).  The output is the logical image, read
//! range by range from whichever NCA holds the bytes.  Measured on MK8D v4.0.0: 3647 ranges,
//! 7,326,008,368 bytes from the base and 4,829,965,776 from the update, for a 12,132,167,960-byte
//! image.
//!
//! When the update comes from a `.ncz` (an `.nsz`/`.xcz` container), the tree is read **in the
//! clear**: `nsz` decrypted the payload and the `BKTR` tables before compressing them, so past
//! 0x4000 the decompressed stream replaces every decryption layer — the section's plain CTR and
//! `PatchInfo.aes_ctr_ex` alike.  [`open_merge`] therefore reads the indirect table through
//! [`crate::ncz::Ncz::read_at`] and parses it without applying CTR; decrypting it again would xor
//! plaintext with the keystream and feed `BKTR` noise to the walk.  The section payload follows the
//! same rule (`Cipher::None` on a `.ncz` body, see [`SectionReader::open`]).
//!
//! **A sparse base is opened with the sparse decode on** ([`open_merge`]), because the update's
//! tree is exactly what fills the base's `is_zero` spans: measured on Jack Move, all 299
//! `source = 0` ranges land inside stored spans of the base's 140-entry table, and a range over an
//! `is_zero` span is refused rather than served as zeros.  With [`Options::verify_ivfc`] the merge
//! is then proven: the whole virtual section (hash tables included) is re-read through the indirect
//! tree, the IVFC chain is recomputed and the master hash compared with the update's fs-header —
//! 6 levels, 83,738 blocks, `6459e8f5…` on Jack Move.  `extract-with-update` turns that check on.
//!
//! # ExeFS integrity: `HierarchicalSha256`
//!
//! With [`Options::verify_exefs`] the ExeFS section is proven before a module is written: its
//! fs-header's `HierarchicalSha256` data ([`crate::hierarchical_sha256`]) gives a hash table and
//! the PFS0's extent; the table's SHA-256 must equal the master hash Nintendo stores, and every
//! data block must equal its table entry.  The `PFS0` the extractor finds must start exactly at the
//! data layer's offset.  A mismatch is [`Error::ExeFsHash`], naming the NCA, the section, the layer,
//! the block and its offset.  In base + update mode the ExeFS — and so the check — is the
//! **update's**.  The `extract` and `extract-with-update` bins and the chain's stage 1 turn it on.
//!
//! # Refused by name: `NCZBLOCK` in an `.xcz`
//!
//! * A `.ncz` whose body is `NCZBLOCK` decodes by default in a PFS0 (`.nsz`, proven on a real
//!   `nsz -C -B` file) and as a bare `.ncz`.  Inside an XCI/HFS0 (`.xcz`) it is refused as
//!   [`crate::ncz::Error::UntestedNczBlockEnvelope`], naming the entry and the container kind,
//!   unless [`Options::allow_untested_ncz_envelope`] or `HC_VFS_ALLOW_UNTESTED_NCZBLOCK=1`: the
//!   stream is proven, the XCI envelope walk is proven on synthetic images only.  The XCI reader
//!   routes the `*.ncz` entries of its partitions to the NCZ decoder like a PFS0 does, hands the
//!   decoder exactly the HFS0 entry's `(offset, size)`, and requires neither a GameCard signature
//!   nor the header's size/hash fields (`0x138`/`0x140`) to match after recompression: integrity
//!   is the HierarchicalSha256/IVFC inside each NCA.
//! * `AesCtrSkipLayerHash` (5) and `AesCtrExSkipLayerHash` (6), firmware 14.0.0+, are decoded by
//!   this crate (proven on synthetic fixtures only so far).

#![deny(unsafe_code)]

use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hc_keys::Keys;

use crate::container::{self, Kind};
use crate::ctr::Ctr;
use crate::ctr_ex::{self, CtrEx, IndirectSource, IndirectTable, PatchInfo};
use crate::hierarchical_sha256::{self, HierarchicalSha256, Sha256Report};
use crate::nca::{
    self, Content, EncryptionType, FS_HEADER_AT, FS_HEADER_STRIDE, HEADER_KEY, Header, Section,
};
use crate::ncz::{self, Ncz};
use crate::romfs;
use crate::sparse::{SectionSource, SparseImage, SparseMap};
use crate::xts::Xts;
use crate::{Pfs0, hfs0};

/// The ExeFS folder's name under the output directory.
pub const EXEFS: &str = "ExeFS";
/// The RomFS image's name under the output directory.
pub const ROMFS_IMG: &str = "RomFS.img";
/// The control data's name under the output directory.
pub const CONTROL_NACP: &str = "control.nacp";
/// The icon's name under the output directory.
pub const ICON: &str = "icon.jpg";
/// The offline HTML manual folder's name under the output directory (`<out>/html/html<n>/`).
pub const HTML_DIR: &str = "html";

/// Copy granularity: the largest buffer one read decrypts and writes.
const CHUNK: usize = 4 << 20;
/// A ceiling on a metadata table (PFS0/HFS0 tables, a RomFS table window, a bucket tree).
const MAX_TABLE: u64 = 256 << 20;
/// A ceiling on the sniff window of an ExeFS/CNMT section.
const MAX_SNIFF: u64 = 1 << 20;
/// The section's fs header is 0x200 bytes.
const FS_HEADER_LEN: usize = 0x200;
/// `FsHeader + 0x178`: `CompressionInfo` (FW 12.0.0+), `{ table offset u64, table size u64,
/// BKTR header 0x10, reserved u64 }`.
const COMPRESSION_INFO_AT: usize = 0x178;
/// A compression bucket tree's nodes are 0x4000 bytes and its entries 0x18.
const BKTR_NODE: usize = 0x4000;
const BKTR_ENTRY: usize = 0x18;
/// Nintendo's `CompressedStorage` is built with `block_size_max = 64_KB` and refuses an LZ4 block
/// whose `physical size` exceeds it; stored (0) and zero (1) blocks are not bounded by it.
const LZ4_STORED_MAX: u32 = 64 << 10;
/// LZ4 expands by at most 255:1, so a 64 KiB block cannot decode to more than 16 MiB: a larger
/// virtual span is a corrupt tree, refused before it is allocated.
const LZ4_DECODED_MAX: u64 = (LZ4_STORED_MAX as u64) << 8;
const BKTR_MAGIC: [u8; 4] = *b"BKTR";

// ---- errors ----------------------------------------------------------------------------------------------------

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Container(crate::Error),
    Nca(nca::Error),
    Ncz(ncz::Error),
    RomFs(romfs::RomFsError),
    CtrEx(ctr_ex::Error),
    /// A sparse section that this module could not read (see `crate::sparse`).
    Sparse(crate::sparse::Error),
    /// A key the container needs is not in `prod.keys`.
    NoKey(String),
    /// No ContentType-0 NCA in the container.
    NoProgram,
    /// A program NCA, but no section that holds a PartitionFS.
    NoExeFs(String),
    /// The program's ExeFS section is empty (all zeros).  Some `[v0]` titles ship their ExeFS only
    /// in the update NCA; the base alone has nothing to boot and nothing to extract.  Named
    /// separately from [`Error::NoExeFs`] so the refusal says *why* and what to do.
    ExeFsEmpty(String),
    /// A program NCA, but no readable RomFS section.
    NoRomFs(String),
    /// Recognised, not implemented (compressed container, section encryption, delta RomFS).
    Unsupported(String),
    /// A section encrypted `AesCtrSkipLayerHash` (5) or `AesCtrExSkipLayerHash` (6), firmware
    /// 14.0.0+ (blueprint §2.2.5), for a reader that cannot serve it.  [`SectionReader`] can, so
    /// nothing here returns it today.
    UnsupportedSkipLayerHash {
        /// `file name (title id)`.
        nca: String,
        section: usize,
        encryption: EncryptionType,
    },
    /// The ExeFS section's `HierarchicalSha256` chain did not verify (blueprint §5.1.1).
    ExeFsHash {
        /// `file name (title id)`.
        nca: String,
        section: usize,
        error: Box<hierarchical_sha256::Error>,
    },
    /// The container is malformed in a way the lower layers do not name.
    Bad(String),
    /// [`Options::title`] names a title no programme NCA of the container(s) carries; `applications`
    /// are the ones its base CNMTs list.
    NoSuchTitle {
        title: u64,
        applications: Vec<u64>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "lecture: {e}"),
            Error::Container(e) => write!(f, "conteneur: {e}"),
            Error::Nca(e) => write!(f, "NCA: {e}"),
            Error::Ncz(e) => write!(f, "NCZ: {e}"),
            Error::RomFs(e) => write!(f, "RomFS: {e}"),
            Error::CtrEx(e) => write!(f, "CTR-Ex: {e}"),
            Error::Sparse(e) => write!(f, "{e}"),
            Error::NoKey(k) => write!(f, "clé absente de prod.keys : {k}"),
            Error::NoProgram => write!(f, "aucune NCA programme (ContentType 0) dans le conteneur"),
            Error::NoExeFs(n) => write!(
                f,
                "{n}: aucune section PartitionFS (ExeFS sous forme de PFS0)"
            ),
            Error::ExeFsEmpty(n) => write!(
                f,
                "{n}: ExeFS vide (section entièrement en zéros) — ce titre ne fournit son ExeFS \
                 que dans sa mise à jour ; extraire avec extract_with_update (base + update)"
            ),
            Error::NoRomFs(n) => write!(f, "{n}: aucune section RomFS lisible"),
            Error::Unsupported(what) => write!(f, "non pris en charge: {what}"),
            Error::UnsupportedSkipLayerHash {
                nca,
                section,
                encryption,
            } => write!(
                f,
                "{nca}: section {section} chiffrée en {encryption} [14.0.0+] — non prise en charge \
                 (couches de hachage en clair, jamais rencontré dans le corpus)"
            ),
            Error::ExeFsHash {
                nca,
                section,
                error,
            } => {
                write!(f, "{nca}: ExeFS (section {section}) INVALIDE — {error}")
            }
            Error::Bad(what) => write!(f, "{what}"),
            Error::NoSuchTitle {
                title,
                applications,
            } => write!(
                f,
                "aucune NCA programme du titre {title:016X} dans le conteneur ; applications : {}",
                if applications.is_empty() {
                    "aucune (pas de CNMT de base)".to_string()
                } else {
                    applications
                        .iter()
                        .map(|a| format!("{a:016X}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<crate::Error> for Error {
    fn from(e: crate::Error) -> Self {
        Error::Container(e)
    }
}

impl From<nca::Error> for Error {
    fn from(e: nca::Error) -> Self {
        Error::Nca(e)
    }
}

impl From<ncz::Error> for Error {
    fn from(e: ncz::Error) -> Self {
        Error::Ncz(e)
    }
}

impl From<romfs::RomFsError> for Error {
    fn from(e: romfs::RomFsError) -> Self {
        Error::RomFs(e)
    }
}

impl From<ctr_ex::Error> for Error {
    fn from(e: ctr_ex::Error) -> Self {
        Error::CtrEx(e)
    }
}

impl From<crate::sparse::Error> for Error {
    fn from(e: crate::sparse::Error) -> Self {
        Error::Sparse(e)
    }
}

// ---- what came out ------------------------------------------------------------------------------------------

/// One file written, with the bytes it took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub name: String,
    pub bytes: u64,
}

/// A ContentType-0 NCA the chooser looked at, and what it found inside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub generation: u8,
    pub bytes: u64,
    /// The RomFS image's length, when the NCA has a readable RomFS section.
    pub romfs: Option<u64>,
    /// Its image is LZ4-compressed (`CompressionInfo`), so fewer bytes are stored.
    pub compressed: bool,
    /// Whether that image is self-contained (writable as `RomFS.img`), as opposed to a delta patch.
    pub complete: bool,
    pub chosen: bool,
}

/// How a merged `RomFS.img` was assembled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    /// The base programme NCA the ranges were read from.
    pub base: String,
    /// The update programme NCA whose `PatchInfo.indirect` tree describes the superposition.
    pub update: String,
    /// Indirect ranges, and the bytes each storage provided.
    pub entries: usize,
    pub from_base: u64,
    pub from_update: u64,
    /// The logical image's length: the update's IVFC data size.
    pub len: u64,
}

/// How a sparse `RomFS` section was presented: the table's generation and the byte split between
/// what the NCA stores and what the `is_zero` buckets answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparseRead {
    pub generation: u16,
    /// Table entries (`0` for the `entry_count == 0` short form: the whole section is zeros).
    pub entries: usize,
    /// Bytes read from the section's stored buckets.
    pub stored: u64,
    /// Bytes answered as zeros (`is_zero` buckets, or the whole section).
    pub zeros: u64,
}

/// What [`extract_to`] wrote.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// `"NSP"`, `"NSZ"`, `"NCZ"`, `"XCI"` or `"XCZ"`.
    pub kind: &'static str,
    pub title_id: u64,
    /// The title version of the programme actually written (`0x40000` = 4.0.0): the CNMT that
    /// lists that NCA gives it.  `None` when no CNMT of the container references it.
    pub version: Option<u32>,
    pub program: String,
    pub program_generation: u8,
    pub control: Option<String>,
    pub exefs: Vec<Written>,
    pub romfs: Option<Written>,
    /// Set when the chosen programme NCA has no RomFS section (e.g. ANIMAL WELL 1.0.10): even when
    /// `skip_romfs` is set, callers know not to expect a RomFS stream and to write an empty image.
    pub no_romfs: bool,
    /// The RomFS image was stored LZ4-compressed; `romfs.bytes` is the decompressed length.
    pub romfs_compressed: bool,
    /// The `CompressionInfo` the image was read through: entries, `table_size` and the bytes the
    /// tree actually uses.  `None` for a plain or sparse section.
    pub compression: Option<CompressionRead>,
    /// Set when the RomFS section is sparse (`SparseInfo.generation != 0`): the read went through
    /// `crate::sparse`, `is_zero` ranges came back as zeros, and there was no base.
    pub romfs_sparse: Option<SparseRead>,
    /// Set when the image came from a base + update pair ([`extract_with_update`]).
    pub merge: Option<Merge>,
    /// Set by [`extract_with_update`] when `Options::verify_ivfc` asked for the strong check: the
    /// merged section's IVFC chain, recomputed and compared with the update's master hash.
    pub ivfc: Option<romfs::IvfcReport>,
    /// Set when `Options::verify_exefs` asked for it: the ExeFS section's `HierarchicalSha256`
    /// chain, recomputed and compared with its fs-header's master hash (the update's ExeFS in base
    /// + update mode).
    pub exefs_hash: Option<Sha256Report>,
    pub control_nacp: Option<u64>,
    pub icon: Option<u64>,
    /// Number of `Content::Manual` (HtmlDocument / LegalInformation) NCAs extracted into
    /// `<out>/html/html<n>/` when [`Options::extract_html`] is set.
    pub html_ncas: usize,
    /// Integrity / hash-check failures tolerated because [`Options::allow_damaged`] was set.
    pub damaged: Vec<String>,
    pub candidates: Vec<Candidate>,
}

impl Report {
    /// The NCA the chooser kept for the programme slot.
    pub fn chosen(&self) -> Option<&Candidate> {
        self.candidates.iter().find(|c| c.chosen)
    }
}

/// Where the log lines go.  No logger is the default: a library call stays silent.
#[derive(Clone, Copy, Default)]
pub struct Options<'a> {
    pub say: Option<&'a dyn Fn(&str)>,
    /// Decode a section whose `SparseInfo.generation != 0` instead of refusing it.
    ///
    /// **Off by default.**  The crate has never read a real sparse section (0 of 12 NCAs, 15
    /// sections, measured), so a `generation != 0` section is refused as
    /// [`crate::sparse::Error::UnsupportedSparseNca`], naming the NCA and the generation.  Turn
    /// this on only for a synthetic fixture, or the day a real sample proves the decode.  The
    /// environment can say the same thing without a code change: `HC_VFS_ALLOW_UNPROVEN_SPARSE=1`.
    pub allow_unproven_sparse: bool,
    /// Recompute the merged RomFS's IVFC hash chain and compare it with the update FS header's
    /// master hash, after a base + update extraction.  **Off by default**: it reads the whole
    /// merged section a second time (1.37 GB on Jack Move, ~3 s).  `extract-with-update` turns it
    /// on; a caller that wants the proof asks for it.
    pub verify_ivfc: bool,
    /// Recompute the ExeFS section's `HierarchicalSha256` chain and compare it with the master hash
    /// of its fs-header before writing a module (blueprint §5.1.1).  Off in `Options::default()`
    /// so a library call keeps its cost; the bins and the chain's stage 1 turn it on.  An ExeFS is
    /// tens of MB: the cost is one extra read of it.
    pub verify_exefs: bool,
    /// Decode an `NCZBLOCK` `.ncz` that sits in an envelope no real file has exercised: the
    /// XCI/HFS0 of an `.xcz`.
    ///
    /// **Off by default**: the block stream is proven (a real `nsz -C -B` file, in a PFS0, needs no
    /// opt-in), but the XCI envelope is proven on synthetic images only, so an `.xcz`'s `NCZBLOCK`
    /// entry is refused as [`crate::ncz::Error::UntestedNczBlockEnvelope`], naming the entry and
    /// the container kind.  The environment can say the same thing:
    /// `HC_VFS_ALLOW_UNTESTED_NCZBLOCK=1`.
    pub allow_untested_ncz_envelope: bool,
    /// Write everything **but** `RomFS.img`: the ExeFS (verified when asked), the control data and
    /// the icon.  For a caller that serves the RomFS another way (DirectArchive: a DMROMFS2
    /// descriptor whose data stays in the container, `ibuilder_nup::romfs_nca`).  The programme
    /// is still chosen, and a merge still opened, exactly as for a full extraction; only the RomFS
    /// bytes are not copied, and `Report::romfs` stays `None`.  Off by default.
    pub skip_romfs: bool,
    /// The title to build, in a container that holds several (a "SuperNSP" of a collection, see
    /// [`applications`]): the programme NCAs considered are those whose header names this title id,
    /// and the update merged is the CTR-Ex programme of **this** title, never another's.  Usually an
    /// application id (a base CNMT's `0x80` id); a sub-programme's id (`application + n`) picks that
    /// programme.  `None` (the default): a container with one application (or none listed) reads
    /// exactly as it always has; one with several builds the default application
    /// ([`default_application_id`]).  A title the container does not hold is
    /// [`Error::NoSuchTitle`].
    pub title: Option<u64>,
    /// Tolerate NCA integrity / hash-check failures (zeroed or damaged media blocks, e.g. Super
    /// Mario Galaxy's base NSP) by logging the failure, recording it in [`Report::damaged`], and
    /// writing the bytes as read instead of aborting (`nx_extract --allow-damaged`).
    ///
    /// **Off by default.**  Corrupt container or filesystem tables that prevent listing entries
    /// still fail.
    pub allow_damaged: bool,
    /// Extract offline HTML manual (`Content::Manual` / HtmlDocument) NCAs for the selected title
    /// into `<out>/html/html<n>/` (`nx_extract --html`).  **Off by default.**
    pub extract_html: bool,
}

impl<'a> Options<'a> {
    pub fn with_say(say: &'a dyn Fn(&str)) -> Options<'a> {
        Options {
            say: Some(say),
            allow_unproven_sparse: false,
            verify_ivfc: false,
            verify_exefs: false,
            allow_untested_ncz_envelope: false,
            skip_romfs: false,
            title: None,
            allow_damaged: false,
            extract_html: false,
        }
    }

    /// Tolerate hash-check failures and write damaged data as read (chainable): see
    /// [`Options::allow_damaged`].
    pub fn allowing_damaged(self) -> Options<'a> {
        Options {
            allow_damaged: true,
            ..self
        }
    }

    /// Extract offline HTML manual NCAs into `<out>/html/html<n>/` (chainable): see
    /// [`Options::extract_html`].
    pub fn with_html(self) -> Options<'a> {
        Options {
            extract_html: true,
            ..self
        }
    }

    /// Build the title `title` of a container that holds several (chainable): see [`Options::title`].
    pub fn for_title(self, title: Option<u64>) -> Options<'a> {
        Options { title, ..self }
    }

    /// Leave `RomFS.img` out (chainable): see [`Options::skip_romfs`].
    pub fn without_romfs(self) -> Options<'a> {
        Options {
            skip_romfs: true,
            ..self
        }
    }

    /// Ask for the ExeFS `HierarchicalSha256` proof (chainable).
    pub fn with_exefs_verification(self) -> Options<'a> {
        Options {
            verify_exefs: true,
            ..self
        }
    }

    /// The explicit opt-in for an `NCZBLOCK` entry in an untested envelope (an `.xcz`), chainable.
    pub fn allowing_untested_ncz_envelope(self) -> Options<'a> {
        Options {
            allow_untested_ncz_envelope: true,
            ..self
        }
    }

    /// The field, or the environment variable — combined here only, as for the sparse opt-in.
    fn allows_untested_ncz_envelope(&self) -> bool {
        self.allow_untested_ncz_envelope || ncz::env_allows_untested_ncz_envelope()
    }

    /// Ask [`extract_with_update`] to prove the merged image against the update's IVFC master hash.
    pub fn with_ivfc_verification(self) -> Options<'a> {
        Options {
            verify_ivfc: true,
            ..self
        }
    }

    /// The explicit sparse opt-in, chainable: `Options::with_say(&say).allowing_unproven_sparse()`.
    pub fn allowing_unproven_sparse(self) -> Options<'a> {
        Options {
            allow_unproven_sparse: true,
            ..self
        }
    }

    /// The field, or the environment variable — the one place both are combined, so a caller can
    /// never see two different answers.
    fn allows_unproven_sparse(&self) -> bool {
        self.allow_unproven_sparse || crate::sparse::env_allows_unproven_sparse()
    }

    fn say(&self, line: impl AsRef<str>) {
        if let Some(f) = self.say {
            f(line.as_ref());
        }
    }
}

// ---- container walking -------------------------------------------------------------------------------------

/// One NCA, as an extent of the container.
#[derive(Debug, Clone)]
struct NcaRef {
    name: String,
    offset: u64,
    size: u64,
    /// The entry is a `.ncz`: its bytes are a compressed NCA, read through [`crate::ncz`].
    ncz: bool,
    /// What holds the entry: the gate on an `NCZBLOCK` body depends on it.
    envelope: ncz::Envelope,
}

/// A ticket, as an extent of the container: its title key decrypts a rights-id NCA's sections.
#[derive(Debug, Clone, Copy)]
struct Ticket {
    offset: u64,
    size: u64,
}

/// Where a (RSA-2048, the only layout the reader takes) ticket keeps its title key type and its rights id.
const TICKET_TITLE_KEY_TYPE_AT: u64 = 0x281;
const TICKET_RIGHTS_ID_AT: u64 = 0x2A0;

impl Ticket {
    /// The rights id the ticket itself holds (`0x2A0`), `None` when it is too short or unreadable.
    fn embedded_rights_id(&self, f: &File) -> Option<[u8; 16]> {
        if self.size < TICKET_RIGHTS_ID_AT + 16 {
            return None;
        }
        let mut id = [0u8; 16];
        f.read_exact_at(&mut id, self.offset + TICKET_RIGHTS_ID_AT)
            .ok()?;
        Some(id)
    }

    /// The title key for the NCA of rights id `rights_id`: only a common ticket (`title_key_type == 0`) is read, and one
    /// that names another rights id is refused (C-2.8). The signature is not checked.
    fn read_title_key(
        &self,
        f: &File,
        keys: &Keys,
        revision: u8,
        rights_id: [u8; 16],
    ) -> Result<[u8; 16], Error> {
        if self.size < TICKET_RIGHTS_ID_AT + 16 {
            return Err(Error::Bad(format!(
                "ticket .tik trop court ({:#x} octets)",
                self.size
            )));
        }
        let mut kind = [0u8; 1];
        f.read_exact_at(&mut kind, self.offset + TICKET_TITLE_KEY_TYPE_AT)?;
        if kind[0] != 0 {
            return Err(Error::Unsupported(format!(
                "ticket personnalisé (title_key_type = {}) : seul un ticket commun est lisible, \
                 la clé titre d'un ticket personnalisé est chiffrée pour une console",
                kind[0]
            )));
        }
        // An all-zero rights id says nothing (synthetic tickets); any other must be the NCA's.
        if let Some(id) = self.embedded_rights_id(f)
            && id != [0u8; 16]
            && id != rights_id
        {
            return Err(Error::Bad(format!(
                "ticket .tik pour le rights id {}, pas celui de la NCA ({})",
                crate::hierarchical_sha256::hex(&id),
                crate::hierarchical_sha256::hex(&rights_id)
            )));
        }
        let kek = keys.titlekek(revision).map_err(|_| {
            Error::NoKey(format!(
                "prod.keys trop anciennes (clé de titre génération {revision:02x}, titlekek_{revision:02x}, absente : mets à jour prod.keys depuis une console plus récente)"
            ))
        })?;
        let mut block = [0u8; 16];
        f.read_exact_at(&mut block, self.offset + 0x180)?;
        ibuilder_shadersplit::aes::Aes128::new(&kek).decrypt_block(&mut block);
        Ok(block)
    }
}

struct Pack {
    kind: &'static str,
    ncas: Vec<NcaRef>,
    ticket: Option<Ticket>,
    /// Every `<rights id>.tik` of the container, by rights id (the DLC of a SuperXCI each have their own): what an add-on content's NCA is opened with.
    tickets: Vec<([u8; 16], Ticket)>,
}

/// The rights id a ticket's file name spells (`<32 hex>.tik`).
fn ticket_rights_id(name: &str) -> Option<[u8; 16]> {
    let stem = name.strip_suffix(".tik")?;
    if stem.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(stem.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// A PFS0 table living at `at`, whose data cannot run past `end` (the region's own end).
fn pfs_table(f: &File, at: u64, end: u64) -> Result<Pfs0, Error> {
    let mut head = [0u8; 0x10];
    f.read_exact_at(&mut head, at)?;
    let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
    let names = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
    let need = 0x10 + 0x18 * count + names;
    if need > MAX_SNIFF {
        return Err(Error::Bad(format!("table PFS0 de {need} octets, refusée")));
    }
    let mut table = vec![0u8; need as usize];
    f.read_exact_at(&mut table, at)?;
    Ok(Pfs0::parse(&table, end - at)?)
}

/// An HFS0 table living at `at`, whose entries cannot run past `end`.
fn hfs_table(f: &File, at: u64, end: u64) -> Result<hfs0::Hfs0, Error> {
    let mut head = [0u8; 0x10];
    f.read_exact_at(&mut head, at)?;
    let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
    let names = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
    let need = 0x10 + 0x40 * count + names;
    if need > MAX_SNIFF {
        return Err(Error::Bad(format!("table HFS0 de {need} octets, refusée")));
    }
    let mut table = vec![0u8; need as usize];
    f.read_exact_at(&mut table, at)?;
    Ok(hfs0::Hfs0::parse(&table, end, at)?)
}

/// The `.nsp` path: the container *is* a PFS0 of NCAs plus one `.tik`.
fn read_nsp(f: &File, len: u64, opts: &Options<'_>) -> Result<Pack, Error> {
    let pfs = pfs_table(f, 0, len)?;
    let mut ncas = Vec::new();
    let mut ticket = None;
    let mut tickets = Vec::new();
    for e in &pfs.entries {
        if let (true, Some(id)) = (e.name.ends_with(".tik"), ticket_rights_id(&e.name)) {
            tickets.push((
                id,
                Ticket {
                    offset: e.offset,
                    size: e.size,
                },
            ));
        }
        if e.name.ends_with(".nca") || e.name.ends_with(".ncz") {
            ncas.push(NcaRef {
                name: e.name.clone(),
                offset: e.offset,
                size: e.size,
                ncz: e.name.ends_with(".ncz"),
                envelope: ncz::Envelope::Pfs0,
            });
        } else if e.name.ends_with(".tik") && ticket.is_none() {
            ticket = Some(Ticket {
                offset: e.offset,
                size: e.size,
            });
        }
    }
    opts.say(format!(
        "extract: NSP — {} entrées, {} NCA ({} compressées), ticket {}",
        pfs.entries.len(),
        ncas.len(),
        ncas.iter().filter(|n| n.ncz).count(),
        if ticket.is_some() {
            "présent"
        } else {
            "absent"
        }
    ));
    Ok(Pack {
        kind: "NSP",
        ncas,
        ticket,
        tickets,
    })
}

/// The `.xci` path: `HEAD` at 0x100 gives the root HFS0's offset; each partition (`secure`,
/// `normal`, `update`) is itself an HFS0 of NCAs.  The game lives in `secure`.
fn read_xci(f: &File, len: u64, root: u64, opts: &Options<'_>) -> Result<Pack, Error> {
    let top = hfs_table(f, root, len)?;
    let names: Vec<&str> = top.partitions.iter().map(|p| p.name.as_str()).collect();
    opts.say(format!(
        "extract: XCI — HFS0 racine à 0x{root:x}, partitions {}",
        names.join(", ")
    ));

    // A ticket may sit in any partition (`secure` in a card dump): one small table read each.
    let mut ticket = None;
    let mut tickets: Vec<([u8; 16], Ticket)> = Vec::new();
    let mut parts: Vec<(String, Vec<NcaRef>)> = Vec::new();
    for p in &top.partitions {
        let inner = match hfs_table(f, p.offset, p.offset + p.size) {
            Ok(h) => h,
            Err(e) => {
                opts.say(format!("extract: [{}] table illisible ({e})", p.name));
                continue;
            }
        };
        let mut ncas = Vec::new();
        for e in &inner.partitions {
            if let (true, Some(id)) = (e.name.ends_with(".tik"), ticket_rights_id(&e.name)) {
                tickets.push((
                    id,
                    Ticket {
                        offset: e.offset,
                        size: e.size,
                    },
                ));
            }
            // `*.ncz` entries (an `.xcz`) go to the NCZ decoder exactly like a PFS0's: the slice is
            // the HFS0 entry's own `(offset, size)`, so what follows it (another entry, an
            // `NSZKEEP1` trailer) is never read.
            if e.name.ends_with(".nca") || e.name.ends_with(".ncz") {
                ncas.push(NcaRef {
                    name: e.name.clone(),
                    offset: e.offset,
                    size: e.size,
                    ncz: e.name.ends_with(".ncz"),
                    envelope: ncz::Envelope::Hfs0,
                });
            } else if e.name.ends_with(".tik") && ticket.is_none() {
                ticket = Some(Ticket {
                    offset: e.offset,
                    size: e.size,
                });
            }
        }
        opts.say(format!(
            "extract: [{}] {} fichiers",
            p.name,
            inner.partitions.len()
        ));
        parts.push((p.name.clone(), ncas));
    }

    // `secure` first (the game), then `normal`, then `update`: the first with NCAs wins.
    let order = [hfs0::secure_partition_name(), "normal", "update"];
    let chosen = order
        .iter()
        .find_map(|wanted| parts.iter().find(|(n, v)| n == wanted && !v.is_empty()))
        .or_else(|| parts.iter().find(|(_, v)| !v.is_empty()))
        .ok_or_else(|| Error::Bad("XCI: aucune partition ne contient de NCA".into()))?;
    opts.say(format!(
        "extract: XCI — partition {} retenue ({} NCA)",
        chosen.0,
        chosen.1.len()
    ));
    let compressed = chosen.1.iter().filter(|n| n.ncz).count();
    if compressed > 0 {
        opts.say(format!(
            "extract: XCZ — {compressed} .ncz (zstd), lus comme une NCA virtuelle"
        ));
    }
    Ok(Pack {
        kind: if compressed > 0 { "XCZ" } else { "XCI" },
        ncas: chosen.1.clone(),
        ticket,
        tickets,
    })
}

// ---- the section reader --------------------------------------------------------------------------------------

/// An NCA with its decrypted header, still at its place in the container — or, for a `.ncz` entry,
/// its header plus the virtual reader that serves the body.
struct NcaEntry {
    r: NcaRef,
    h: Header,
    /// `Some` when the entry is compressed: every body read goes through it, already plaintext.
    body: Option<Arc<Ncz>>,
}

/// Where a section's bytes come from: the container itself (encrypted, to be decrypted per read) or
/// a `.ncz` virtual NCA (plaintext, never decrypted).
enum Reads<'a> {
    File(&'a File),
    Ncz(Arc<Ncz>),
}

impl Reads<'_> {
    /// `at` counts from the NCA's byte 0 in both cases: the container offset for a plain entry, the
    /// virtual NCA offset for a compressed one.
    fn read(&self, at: u64, buf: &mut [u8]) -> Result<(), Error> {
        match self {
            Reads::File(f) => Ok(f.read_exact_at(buf, at)?),
            Reads::Ncz(n) => Ok(n.read_at(at, buf)?),
        }
    }
}

enum Cipher {
    /// `EncryptionType = 1`: the section is stored as it is.
    None,
    /// `EncryptionType = 3`: AES-CTR, one key, one upper counter.
    Ctr { key: [u8; 16], upper: u64 },
    /// `EncryptionType = 4`: AES-CTR-Ex, the counters come from the bucket tree.
    CtrEx(Box<CtrEx>),
    /// `EncryptionType = 2`: AES-XTS with the key area's first two slots.
    Xts(Box<Xts>),
}

/// Positioned, decrypting reads of one section.  Every call is one `pread` (plus, for a misaligned
/// small read, one extra aligned one); nothing is held between calls.  A `.ncz` entry's sections are
/// already decrypted in its stream, so they are read plain (`Cipher::None`) and no key is touched.
struct SectionReader<'a> {
    reads: Reads<'a>,
    /// The NCA's offset in `reads`' address space: its place in the container, or 0 for a `.ncz`.
    nca: u64,
    section: Section,
    cipher: Cipher,
    /// For `AesCtrSkipLayerHash` (5, FW 14.0.0+): bytes in `0..skip_hash_end` are the unencrypted
    /// hash layers (IVFC levels 0..N-2, or PFS0 hash table) and are left untouched by
    /// [`Self::decrypt`]. `0` for all other encryption types, `AesCtrExSkipLayerHash` (6)
    /// included: see [`skip_layer_hash_boundary`].
    skip_hash_end: u64,
}

fn is_ctr_ex(encryption: u8) -> bool {
    encryption == ctr_ex::ENCRYPTION_AES_CTR_EX
        || encryption == EncryptionType::AES_CTR_EX_SKIP_LAYER_HASH
}

/// Section-relative byte offset where encryption begins for an `AesCtrSkipLayerHash` (5) section
/// (FW 14.0.0+): the hash layers before this boundary are stored in plaintext, while the data layer
/// at and after it is encrypted with normal AES-CTR counters.
///
/// Type 6 (`AesCtrExSkipLayerHash`) has no such boundary.  Its section is a *packed* patch, whose
/// physical offsets are not the IVFC's virtual ones: which ranges are plaintext is said entry by
/// entry by the AES-CTR-Ex table, and [`CtrEx`] honours it.  Applying the IVFC boundary there would
/// leave the first encrypted bytes of the patch undecrypted.
fn skip_layer_hash_boundary(fs: &[u8], section: Section) -> Result<u64, Error> {
    if section.encryption != EncryptionType::AES_CTR_SKIP_LAYER_HASH {
        return Ok(0);
    }
    match section.fs_type {
        0 => {
            let ivfc =
                romfs::Ivfc::parse(&fs[8..8 + romfs::IVFC_SUPERBLOCK_LEN]).ok_or_else(|| {
                    Error::Bad(format!(
                        "section {} SkipLayerHash sans superbloc IVFC",
                        section.index
                    ))
                })?;
            Ok(ivfc.data_start() as u64)
        }
        1 => {
            let h = HierarchicalSha256::parse(fs).map_err(|e| {
                Error::Bad(format!(
                    "section {} SkipLayerHash sans table HierarchicalSha256: {e}",
                    section.index
                ))
            })?;
            Ok(h.layers[1].offset)
        }
        _ => Ok(0),
    }
}

/// The content key of one key-area slot: the NCA's own key area (KAEK by generation), or, for a
/// rights-id NCA, its ticket's title key.
fn section_key(
    f: &File,
    keys: &Keys,
    header: &Header,
    slot: usize,
    ticket: Option<Ticket>,
) -> Result<[u8; 16], Error> {
    if let Some(k) = header.content_key(keys, slot) {
        return Ok(k);
    }
    if !header.has_rights_id() {
        let rev = header.master_revision();
        let kind = match header.kaek_index {
            0 => "application",
            1 => "ocean",
            2 => "system",
            _ => "application",
        };
        return Err(Error::NoKey(format!(
            "prod.keys trop anciennes (key_area_key_{kind}_{rev:02x} absente : mets à jour prod.keys depuis une console plus récente)"
        )));
    }
    let ticket = ticket.ok_or_else(|| {
        Error::NoKey("ticket .tik (NCA à rights id sans ticket dans le conteneur)".into())
    })?;
    ticket.read_title_key(f, keys, header.master_revision(), header.rights_id())
}

impl<'a> SectionReader<'a> {
    fn open(
        f: &'a File,
        nca: &NcaEntry,
        section: Section,
        keys: &Keys,
        ticket: Option<Ticket>,
    ) -> Result<SectionReader<'a>, Error> {
        let fs = &nca.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
        let upper = section.upper_counter(&nca.h);
        // A sparse section is a *map*, not a contiguous run: this reader would serve the gap
        // bytes, so it never reads one.  `Image::open_sparse` is the only reader for it, and it is
        // opt-in (see [`Options::allow_unproven_sparse`]); a section opened here must have
        // `generation == 0`.
        let generation = ctr_ex::sparse_generation(fs)?;
        if generation != 0 {
            return Err(Error::Sparse(crate::sparse::Error::UnsupportedSparseNca {
                generation,
                title: format!("{} ({:016X})", nca.r.name, nca.h.title_id),
                why: format!(
                    "section {} ouverte par le lecteur contigu (ExeFS/CNMT) : un remap sparse y est \
                     impossible",
                    section.index
                ),
            }));
        }
        // A `.ncz` body is the NCA **already decrypted**: applying the section's cipher again would
        // turn plaintext into noise, so it is read as it comes and the section's numbers are only
        // wanted for their layout.
        let compressed = nca.body.is_some();
        // A plain NCA's section must end inside the NCA's own entry (C-2.7): past it are the
        // container's next entries. (A `.ncz` body is bounded by its own virtual reader.)
        if !compressed
            && section
                .offset()
                .checked_add(section.size())
                .is_none_or(|end| end > nca.r.size)
        {
            return Err(Error::Bad(format!(
                "{}: section {} (0x{:x}+0x{:x}) hors de l'entrée ({} octets)",
                nca.r.name,
                section.index,
                section.offset(),
                section.size(),
                nca.r.size
            )));
        }
        let cipher = if compressed {
            Cipher::None
        } else {
            match section.encryption {
                1 => Cipher::None,
                2 => {
                    // XTS: the key area's slots 0 and 1, data key then tweak key.
                    let a = section_key(f, keys, &nca.h, 0, ticket)?;
                    let b = section_key(f, keys, &nca.h, 1, ticket)?;
                    let mut key = [0u8; 32];
                    key[..16].copy_from_slice(&a);
                    key[16..].copy_from_slice(&b);
                    Cipher::Xts(Box::new(Xts::new(&key)))
                }
                3 | EncryptionType::AES_CTR_SKIP_LAYER_HASH => Cipher::Ctr {
                    key: section_key(f, keys, &nca.h, 2, ticket)?,
                    upper,
                },
                4 | EncryptionType::AES_CTR_EX_SKIP_LAYER_HASH => {
                    // CTR-Ex (and CTR-Ex SkipLayerHash): slot 2 as well.
                    let key = section_key(f, keys, &nca.h, 2, ticket)?;
                    let patch = PatchInfo::parse(fs)?;
                    let table = &patch.aes_ctr_ex;
                    if table.size == 0 || table.size > MAX_TABLE {
                        return Err(Error::Unsupported(format!(
                            "{}: table BKTR de {} octets",
                            nca.r.name, table.size
                        )));
                    }
                    if table.offset.saturating_add(table.size) > section.size() {
                        return Err(Error::Bad(format!(
                            "{}: table BKTR (0x{:x}+0x{:x}) hors de la section",
                            nca.r.name, table.offset, table.size
                        )));
                    }
                    let mut raw = vec![0u8; table.size as usize];
                    f.read_exact_at(&mut raw, nca.r.offset + section.offset() + table.offset)?;
                    Cipher::CtrEx(Box::new(CtrEx::from_patch_info(
                        &key,
                        upper,
                        section.offset(),
                        &patch,
                        &raw,
                    )?))
                }
                other => {
                    return Err(Error::Unsupported(format!(
                        "{}: section {} chiffrée en {}",
                        nca.r.name,
                        section.index,
                        EncryptionType::from_byte(other)
                    )));
                }
            }
        };
        let reads = match &nca.body {
            Some(n) => Reads::Ncz(n.clone()),
            None => Reads::File(f),
        };
        // A compressed NCA's offsets are already virtual: every read below adds 0 to them.
        let nca_base = if compressed { 0 } else { nca.r.offset };
        let skip_hash_end = if compressed {
            0
        } else {
            skip_layer_hash_boundary(fs, section)?
        };
        Ok(SectionReader {
            reads,
            nca: nca_base,
            section,
            cipher,
            skip_hash_end,
        })
    }

    /// CTR needs 16-byte alignment, XTS a whole 0x200 sector.
    fn align(&self) -> u64 {
        if matches!(self.cipher, Cipher::Xts(_)) {
            0x200
        } else {
            0x10
        }
    }

    /// Decrypts `buf`, which starts `rel` bytes into the section.
    fn decrypt(&self, rel: u64, buf: &mut [u8]) -> Result<(), Error> {
        let (rel, buf) = if self.skip_hash_end > 0 {
            let end = rel.saturating_add(buf.len() as u64);
            if end <= self.skip_hash_end {
                return Ok(());
            }
            if rel < self.skip_hash_end {
                let plain = (self.skip_hash_end - rel) as usize;
                (self.skip_hash_end, &mut buf[plain..])
            } else {
                (rel, buf)
            }
        } else {
            (rel, buf)
        };
        match &self.cipher {
            Cipher::None => Ok(()),
            Cipher::Ctr { key, upper } => {
                Ctr::decrypt(key, *upper, self.section.offset() + rel, buf);
                Ok(())
            }
            Cipher::CtrEx(c) => Ok(c.decrypt_range(rel, buf)?),
            Cipher::Xts(x) => {
                x.decrypt((self.section.offset() + rel) / 0x200, buf);
                Ok(())
            }
        }
    }

    /// `len` bytes at `rel`, decrypted: the aligned span is read, the extra edges are dropped.
    fn read_bytes(&self, rel: u64, len: usize) -> Result<Vec<u8>, Error> {
        let align = self.align();
        let base = rel - rel % align;
        let skip = (rel - base) as usize;
        let span = skip + len;
        let read_span = if matches!(self.cipher, Cipher::Xts(_)) {
            span.next_multiple_of(16)
        } else {
            span
        };
        if base
            .checked_add(read_span as u64)
            .is_none_or(|end| end > self.section.size())
        {
            return Err(Error::Bad(format!(
                "lecture de 0x{rel:x}+0x{len:x} hors de la section ({} octets)",
                self.section.size()
            )));
        }
        let mut buf = vec![0u8; read_span];
        self.reads
            .read(self.nca + self.section.offset() + base, &mut buf)?;
        self.decrypt(base, &mut buf)?;
        buf.truncate(span);
        buf.drain(..skip);
        Ok(buf)
    }

    /// Streams `len` bytes at `rel` into `w`, one decrypted chunk at a time.
    fn copy_range(&self, rel: u64, len: u64, w: &mut dyn Write) -> Result<u64, Error> {
        let align = self.align();
        // Sized for this range, not a whole chunk: most ranges are a few KiB (IVFC, DirectArchive).
        let mut scratch = vec![0u8; len.min(CHUNK as u64) as usize + 0x200 + 16];
        let mut done = 0u64;
        while done < len {
            let n = (len - done).min(CHUNK as u64) as usize;
            let at = rel
                .checked_add(done)
                .ok_or_else(|| Error::Bad(format!("lecture de 0x{rel:x}+0x{len:x} : déborde")))?;
            let base = at - at % align;
            let skip = (at - base) as usize;
            let span = skip + n;
            let read_span = if matches!(self.cipher, Cipher::Xts(_)) {
                span.next_multiple_of(16)
            } else {
                span
            };
            if base
                .checked_add(read_span as u64)
                .is_none_or(|end| end > self.section.size())
            {
                return Err(Error::Bad(format!(
                    "lecture de 0x{at:x}+0x{n:x} hors de la section ({} octets)",
                    self.section.size()
                )));
            }
            self.reads.read(
                self.nca + self.section.offset() + base,
                &mut scratch[..read_span],
            )?;
            self.decrypt(base, &mut scratch[..read_span])?;
            w.write_all(&scratch[skip..span])?;
            done += n as u64;
        }
        Ok(len)
    }
}

// ---- compressed sections -------------------------------------------------------------------------------------

/// One entry of a `CompressionInfo` bucket tree: `{ virtual offset s64, physical offset s64,
/// compression type u8, level s8, reserved [u8; 2], physical size u32 }` — 0x18 bytes, not the
/// 0x14 of a sparse/indirect entry.
#[derive(Debug, Clone, Copy)]
struct CompEntry {
    virt: u64,
    phys: u64,
    kind: u8,
    phys_size: u32,
}

/// The block map of a compressed section, and the logical image length it ends at.
#[derive(Debug, Clone)]
struct Compression {
    entries: Vec<CompEntry>,
    len: u64,
    /// `CompressionInfo.table_size` exactly as the FS header carries it.  On real titles it is
    /// routinely larger than the tree: the last entry set can be followed by unused nodes.
    table_size: u64,
    /// Bytes the tree really occupies: `0x4000 * (1 + entry_set_count)`.
    tree_bytes: u64,
}

/// What a compressed section's `CompressionInfo` cost, for the report: the reader never trusts
/// `table_size` to count nodes, and this is the visible proof of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressionRead {
    /// L2 entries read (`BKTR.entry_count`).
    pub entries: usize,
    /// `CompressionInfo.table_size`, as stored (`FsHeader + 0x180`).
    pub table_size: u64,
    /// `0x4000 * (1 + entry_set_count)`: the bytes the tree uses, tail excluded.
    pub tree_bytes: u64,
    /// Bytes the blocks actually store: `physical size` for an LZ4 block, the virtual span for a
    /// `type 0` block, nothing for `type 1` (`0xFFFFFFFF` sentinels never leak into the total).
    pub stored: u64,
}

impl Compression {
    /// The entry covering `offset`, and the offset the next one starts at (the image's end for the last).
    fn find(&self, offset: u64) -> Option<(usize, u64)> {
        let i = self.entries.partition_point(|e| e.virt <= offset);
        if i == 0 {
            return None;
        }
        let next = self.entries.get(i).map(|e| e.virt).unwrap_or(self.len);
        Some((i - 1, next))
    }

    fn read(&self) -> CompressionRead {
        let stored = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| match e.kind {
                // LZ4: the bytes actually stored are `phys_size`; `0xFFFFFFFF` and other junk on a
                // `type 0` entry must never leak into the total.
                3 => e.phys_size as u64,
                1 => 0,
                _ => self.span(i),
            })
            .sum();
        CompressionRead {
            entries: self.entries.len(),
            table_size: self.table_size,
            tree_bytes: self.tree_bytes,
            stored,
        }
    }

    /// The virtual length of entry `i`: the gap to the next entry, or the tree's end for the last.
    fn span(&self, i: usize) -> u64 {
        let next = self.entries.get(i + 1).map_or(self.len, |e| e.virt);
        next - self.entries[i].virt
    }
}

/// `CompressionInfo` of a section, when it carries a bucket tree and that tree is readable.
///
/// # Why `table_size` does not count the nodes
///
/// `table_size` (`FsHeader + 0x180`) is the size of the stored tail the header points at, and on
/// real titles it is often **larger** than the tree: the last entry node can be followed by unused
/// nodes.  Counting nodes as `table_size / 0x4000 - 1` would therefore walk entries that are not
/// there (and mis-size the table on every title with slack).  The node count is the L1 offset
/// node's `entry_set_count`, a `u32` LE at `+0x04`; the only size invariant is
/// `0x4000 * (1 + entry_set_count) <= table_size`, and the bytes past that tree are ignored.
///
/// # Entry layout
///
/// Each L2 entry is 0x18 bytes: `{ virtual offset u64, physical offset u64, compression type u8,
/// level i8, reserved [u8; 2], physical size u32 }`.  A block's **decompressed** length is the gap
/// to the next entry's virtual offset — the offset node's end offset for the last one — exactly,
/// with no rounding to 64 KiB.  Its **stored** length for LZ4 is `physical size`, never
/// `next.physical offset - physical offset`.
fn parse_compression(
    mut read_bytes: impl FnMut(u64, usize) -> Result<Vec<u8>, Error>,
    fs: &[u8],
    hash_start: u64,
) -> Result<Option<Compression>, Error> {
    let at = COMPRESSION_INFO_AT;
    let table_off = u64::from_le_bytes(fs[at..at + 8].try_into().unwrap());
    let table_size = u64::from_le_bytes(fs[at + 8..at + 16].try_into().unwrap());
    let magic: [u8; 4] = fs[at + 0x10..at + 0x14].try_into().unwrap();
    let count = u32::from_le_bytes(fs[at + 0x18..at + 0x1C].try_into().unwrap());
    if magic != BKTR_MAGIC || table_size == 0 || count == 0 {
        return Ok(None);
    }
    if table_size > MAX_TABLE {
        return Err(Error::Unsupported(format!(
            "table de compression de {table_size} octets"
        )));
    }
    if table_size < BKTR_NODE as u64 {
        return Err(Error::Bad(format!(
            "table de compression de 0x{table_size:x} octets : plus courte qu'un nœud d'offsets \
             (0x{BKTR_NODE:x})"
        )));
    }
    // Only the offset node is read first: it alone says how many entry nodes exist, and `table_size`
    // may reserve more than the tree uses.
    let table_at = hash_start
        .checked_add(table_off)
        .and_then(|at| at.checked_add(BKTR_NODE as u64).map(|_| at))
        .ok_or_else(|| Error::Bad("table de compression : offset qui déborde".into()))?;
    let mut table = read_bytes(table_at, BKTR_NODE)?;
    let le32 = |at: usize| u32::from_le_bytes(table[at..at + 4].try_into().unwrap());
    let sets = le32(4) as usize;
    let len = u64::from_le_bytes(table[8..16].try_into().unwrap());
    if le32(0) != 0 || sets == 0 || len == 0 {
        return Err(Error::Bad("nœud d'offsets de compression invalide".into()));
    }
    let tree_bytes = (BKTR_NODE as u64)
        .checked_mul(1 + sets as u64)
        .ok_or_else(|| Error::Bad("table de compression : nombre de nœuds qui déborde".into()))?;
    if tree_bytes > table_size {
        return Err(Error::Bad(format!(
            "table de compression : {sets} jeux d'entrées demandent 0x{tree_bytes:x} octets, \
             table_size = 0x{table_size:x} — table_size ne peut pas compter les nœuds"
        )));
    }
    // `count` is a `u32` of the header, only compared with the entries after the walk: one that
    // `sets` nodes cannot hold is refused here, before it sizes an allocation (up to ~100 GB).
    let capacity = (BKTR_NODE - 0x10) / BKTR_ENTRY;
    if count as u64 > sets as u64 * capacity as u64 {
        return Err(Error::Bad(format!(
            "table de compression : {count} entrées annoncées, {sets} nœuds en tiennent au plus {}",
            sets as u64 * capacity as u64
        )));
    }
    // The entry nodes, exactly — never the unused tail `table_size` may reserve.
    table.extend(read_bytes(table_at + BKTR_NODE as u64, BKTR_NODE * sets)?);
    let mut entries = Vec::with_capacity(count as usize);
    let mut previous: Option<u64> = None;
    for set in 0..sets {
        let node = &table[BKTR_NODE * (1 + set)..BKTR_NODE * (2 + set)];
        let n = u32::from_le_bytes(node[4..8].try_into().unwrap()) as usize;
        if u32::from_le_bytes(node[0..4].try_into().unwrap()) as usize != set || n > capacity {
            return Err(Error::Bad(format!(
                "nœud d'entrées de compression {set} invalide"
            )));
        }
        for i in 0..n {
            let e = 0x10 + i * BKTR_ENTRY;
            let virt = u64::from_le_bytes(node[e..e + 8].try_into().unwrap());
            // L2: strictly ascending, and every block starts inside the tree's own end offset.
            if virt >= len || previous.is_some_and(|p| virt <= p) {
                return Err(Error::Bad(format!(
                    "entrée de compression {} non croissante ou au-delà de la fin 0x{len:x} \
                     (0x{virt:x})",
                    entries.len()
                )));
            }
            previous = Some(virt);
            entries.push(CompEntry {
                virt,
                phys: u64::from_le_bytes(node[e + 8..e + 16].try_into().unwrap()),
                kind: node[e + 0x10],
                phys_size: u32::from_le_bytes(node[e + 0x14..e + 0x18].try_into().unwrap()),
            });
        }
    }
    if entries.len() != count as usize {
        return Err(Error::Bad(format!(
            "{} entrées de compression lues, {count} annoncées",
            entries.len()
        )));
    }
    Ok(Some(Compression {
        entries,
        len,
        table_size,
        tree_bytes,
    }))
}

/// An LZ4 block (`LZ4_decompress_safe` semantics: no frame, no size prefix), decoded to exactly
/// `out_len` bytes.  Literals are copied; a match may overlap the bytes it produces.
fn lz4_block(src: &[u8], out_len: usize) -> Result<Vec<u8>, Error> {
    let mut out: Vec<u8> = Vec::with_capacity(out_len);
    let mut i = 0usize;
    let byte = |i: usize| -> Result<u8, Error> {
        src.get(i)
            .copied()
            .ok_or_else(|| Error::Bad("bloc LZ4 tronqué".into()))
    };
    loop {
        if i >= src.len() {
            break; // a block ends with its last sequence
        }
        let token = byte(i)?;
        i += 1;
        let mut literals = (token >> 4) as usize;
        if literals == 15 {
            loop {
                let b = byte(i)?;
                i += 1;
                literals += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        if i + literals > src.len() {
            return Err(Error::Bad("bloc LZ4: littéraux hors du bloc".into()));
        }
        out.extend_from_slice(&src[i..i + literals]);
        i += literals;
        if out.len() > out_len {
            return Err(Error::Bad(format!("bloc LZ4: plus de {out_len} octets")));
        }
        if i == src.len() {
            break; // the last sequence carries no match
        }
        let offset = u16::from_le_bytes([byte(i)?, byte(i + 1)?]) as usize;
        i += 2;
        let mut matches = (token & 0x0F) as usize;
        if matches == 15 {
            loop {
                let b = byte(i)?;
                i += 1;
                matches += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        matches += 4;
        if offset == 0 || offset > out.len() {
            return Err(Error::Bad(format!("bloc LZ4: distance {offset} invalide")));
        }
        if out.len() + matches > out_len {
            return Err(Error::Bad(format!("bloc LZ4: plus de {out_len} octets")));
        }
        let from = out.len() - offset;
        for k in 0..matches {
            let b = out[from + k];
            out.push(b);
        }
    }
    if out.len() != out_len {
        return Err(Error::Bad(format!(
            "bloc LZ4 de {} octets, {out_len} attendus",
            out.len()
        )));
    }
    Ok(out)
}

/// A sparse section as `extract` reads it: the logical stream plus what the read cost.
struct SparseBody<'a> {
    image: SparseImage<'a>,
    read: SparseRead,
}

/// A section's content as a logical byte stream: decrypted, and decompressed block by block when
/// the section carries a `CompressionInfo`, or remapped through its sparse table when it carries a
/// `SparseInfo`.
struct Image<'a> {
    /// The section reader, for a plain or compressed section.  `None` for a sparse one.
    reader: Option<SectionReader<'a>>,
    /// The sparse stream, for a sparse section (`SparseInfo.generation != 0`).  `None` otherwise.
    sparse: Option<Box<SparseBody<'a>>>,
    /// Where logical offset 0 lives in the section (the IVFC data level).
    base: u64,
    /// The logical length: the IVFC data size, or the compressed image's own end.
    len: u64,
    compression: Option<Compression>,
}

/// Sparse storage backed by a decrypted `.ncz` virtual NCA stream.
struct NczSectionSource {
    ncz: Arc<Ncz>,
    base: u64,
    len: u64,
}

impl crate::sparse::ReadAt for NczSectionSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), crate::sparse::Error> {
        let end = offset.checked_add(buf.len() as u64).ok_or(
            crate::sparse::Error::StorageOutOfRange {
                offset,
                len: buf.len() as u64,
                storage: self.len,
            },
        )?;
        if end > self.len {
            return Err(crate::sparse::Error::StorageOutOfRange {
                offset,
                len: buf.len() as u64,
                storage: self.len,
            });
        }
        let at = self
            .base
            .checked_add(offset)
            .ok_or(crate::sparse::Error::StorageOutOfRange {
                offset,
                len: buf.len() as u64,
                storage: self.len,
            })?;
        self.ncz
            .read_at(at, buf)
            .map_err(|e| crate::sparse::Error::Io(std::io::Error::other(e.to_string())))
    }

    fn len(&self) -> u64 {
        self.len
    }
}

/// Copies `len` logical bytes at `rel` from a compressed (`CompressionInfo`) image whose underlying
/// compressed storage starts at section/virtual offset `base`.
fn copy_compressed_range(
    c: &Compression,
    base: u64,
    rel: u64,
    len: u64,
    w: &mut dyn Write,
    mut read_phys: impl FnMut(u64, usize) -> Result<Vec<u8>, Error>,
) -> Result<u64, Error> {
    if rel.checked_add(len).is_none_or(|end| end > c.len) {
        return Err(Error::Bad(format!(
            "lecture de 0x{rel:x}+0x{len:x} hors de l'image ({} octets)",
            c.len
        )));
    }
    let mut done = 0u64;
    while done < len {
        let at = rel + done;
        let (i, next) = c
            .find(at)
            .ok_or_else(|| Error::Bad(format!("aucun bloc pour l'offset 0x{at:x}")))?;
        let n = (next - at).min(len - done);
        let e = c.entries[i];
        let from = at - e.virt;
        let span = next
            .checked_sub(e.virt)
            .ok_or_else(|| Error::Bad(format!("bloc comprimé {i} de taille négative")))?;
        if from.checked_add(n).is_none_or(|end| end > span) {
            return Err(Error::Bad(format!(
                "bloc 0x{:x} plus court qu'annoncé",
                e.virt
            )));
        }
        let phys = |off: u64| {
            base.checked_add(e.phys)
                .and_then(|p| p.checked_add(off))
                .ok_or_else(|| {
                    Error::Bad(format!("bloc comprimé {i} : offset physique qui déborde"))
                })
        };
        match e.kind {
            // 0: stored as it is at its physical offset
            0 => {
                let mut copied = 0u64;
                while copied < n {
                    let k = (n - copied).min(CHUNK as u64);
                    w.write_all(&read_phys(phys(from + copied)?, k as usize)?)?;
                    copied += k;
                }
            }
            // 1: zeros
            1 => {
                std::io::copy(&mut std::io::Read::take(std::io::repeat(0), n), w)?;
            }
            // 3: LZ4 — `physical_size` compressed bytes, `span` decompressed
            3 => {
                if e.phys_size > LZ4_STORED_MAX || span > LZ4_DECODED_MAX {
                    return Err(Error::Bad(format!(
                        "bloc LZ4 {i} de 0x{:x} octets stockés pour 0x{span:x} décodés \
                         (au plus 0x{LZ4_STORED_MAX:x} et 0x{LZ4_DECODED_MAX:x})",
                        e.phys_size
                    )));
                }
                let src = read_phys(phys(0)?, e.phys_size as usize)?;
                let data = lz4_block(&src, span as usize)?;
                w.write_all(&data[from as usize..(from + n) as usize])?;
            }
            k => return Err(Error::Unsupported(format!("bloc comprimé de type {k}"))),
        }
        done += n;
    }
    Ok(len)
}

impl<'a> Image<'a> {
    fn open(
        f: &'a File,
        nca: &NcaEntry,
        section: Section,
        keys: &Keys,
        ticket: Option<Ticket>,
        opts: &Options<'_>,
    ) -> Result<Image<'a>, Error> {
        Self::open_inner(f, nca, section, keys, ticket, opts, true)
    }

    /// Opens the raw (pre-compression) section: used by [`open_merge`] because `IndirectStorage`
    /// layers raw base and patch sections, and `CompressionInfo` is applied after the merge.
    fn open_raw(
        f: &'a File,
        nca: &NcaEntry,
        section: Section,
        keys: &Keys,
        ticket: Option<Ticket>,
        opts: &Options<'_>,
    ) -> Result<Image<'a>, Error> {
        Self::open_inner(f, nca, section, keys, ticket, opts, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn open_inner(
        f: &'a File,
        nca: &NcaEntry,
        section: Section,
        keys: &Keys,
        ticket: Option<Ticket>,
        opts: &Options<'_>,
        parse_comp: bool,
    ) -> Result<Image<'a>, Error> {
        let fs = &nca.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
        let ivfc = romfs::Ivfc::parse(&fs[8..8 + romfs::IVFC_SUPERBLOCK_LEN]).ok_or_else(|| {
            Error::Bad(format!(
                "{}: section {} sans superbloc IVFC",
                nca.r.name, section.index
            ))
        })?;
        let base = ivfc.data_start() as u64;
        // `generation != 0` <=> the section has a sparse layer: its buckets are a map, not a
        // contiguous run, and `crate::sparse` is the reader.  The IVFC data level still gives the
        // logical image's start and length.
        //
        // It is refused unless the caller opts in — not because the decode is unmeasured (it is:
        // Jack Move's base, 140 entries, verified by IVFC), but because a base's `is_zero` spans
        // are **not its data**: measured, they are exactly the spans the update's indirect tree
        // supplies.  Writing them as zeros gives an image whose RomFS header is zeros, so a lone
        // sparse base is refused by name and [`extract_with_update`] is the path that reads one.
        let generation = ctr_ex::sparse_generation(fs)?;
        if generation != 0 {
            let title = format!("{} ({:016X})", nca.r.name, nca.h.title_id);
            crate::sparse::gate(&title, generation, opts.allows_unproven_sparse())?;
            opts.say(format!(
                "extract: {title}: section {} sparse de génération {generation} — décodage forcé \
                 (Options::allow_unproven_sparse / HC_VFS_ALLOW_UNPROVEN_SPARSE) : les plages \
                 is_zero seront des zéros",
                section.index
            ));
            return Self::open_sparse(f, nca, section, keys, ticket, fs, base, ivfc.data_len());
        }
        let len = ivfc.data_len();
        let reader = SectionReader::open(f, nca, section, keys, ticket)?;
        let compression = if parse_comp {
            parse_compression(|at, n| reader.read_bytes(at, n), fs, base)?
        } else {
            None
        };
        let len = match &compression {
            Some(c) => c.len,
            None => len,
        };
        if len == 0 {
            return Err(Error::Bad(format!(
                "{}: section {} vide",
                nca.r.name, section.index
            )));
        }
        let end = base.checked_add(len).ok_or_else(|| {
            Error::Bad(format!(
                "{}: section {} IVFC déborde (base=0x{:x} len=0x{:x})",
                nca.r.name, section.index, base, len
            ))
        })?;
        // no `end <= section.size()` test here: an update section stores only the patch while its IVFC spans the whole
        // patched image (`open_merge`); whether the image fits is decided where it is read (`fits`, the merge ranges)
        let _ = end;
        Ok(Image {
            reader: Some(reader),
            sparse: None,
            base,
            len,
            compression,
        })
    }

    /// A sparse section: the table at `SparseInfo.physical_offset + table_offset`, the stored
    /// buckets at `physical_offset + physical`, `is_zero` buckets as zeros (no base: `extract`
    /// writes the section's own image, and the format says zeros).
    ///
    /// # The physical origin is P, never S
    ///
    /// `S = section.offset()` (`start_block * 0x200`) is the section's **virtual** base: it is what
    /// the CTR counter counts from, and on a sparse section its extent may lie past the end of the
    /// file.  `P = SparseInfo.physical_offset` is where the table and the stored buckets really are.
    /// Measured on Last Stop's programme NCA (`0100FBF014064000`), section 0: `P = 0xbebcc000`
    /// (equal to the NCA's own size) while `S = 0x154870000`, past EOF — the two are *not*
    /// interchangeable, and a read at `S` cannot even be served.  So every physical offset below is
    /// built from `P`: the table at `P + table.offset`, the storage at `P`, and the buckets at
    /// `P + entry.physical_offset + (rel - entry.virtual_offset)` ([`SparseImage`] does that last
    /// one).  `S` appears exactly once, as the CTR media offset, because a stored bucket is
    /// encrypted at its virtual position.
    #[allow(clippy::too_many_arguments)]
    fn open_sparse(
        f: &'a File,
        nca: &NcaEntry,
        section: Section,
        keys: &Keys,
        ticket: Option<Ticket>,
        fs: &[u8],
        base: u64,
        len: u64,
    ) -> Result<Image<'a>, Error> {
        let info = ctr_ex::SparseInfo::parse_sparse_layer(fs)?.ok_or_else(|| {
            Error::Bad(format!(
                "{}: section {} annoncée sparse sans SparseInfo",
                nca.r.name, section.index
            ))
        })?;
        if len == 0 {
            return Err(Error::Bad(format!(
                "{}: section {} vide",
                nca.r.name, section.index
            )));
        }
        let _ = base.checked_add(len).ok_or_else(|| {
            Error::Bad(format!(
                "{}: section {} IVFC déborde (base=0x{:x} len=0x{:x})",
                nca.r.name, section.index, base, len
            ))
        })?;
        let compressed_ncz = nca.body.is_some();
        let map = if info.table.header.entry_count == 0 {
            // `generation != 0 && entry_count == 0`: the whole section is zeros, in the clear.
            // Nothing is read and nothing is decrypted.
            SparseMap::all_zero()
        } else {
            if !compressed_ncz {
                match section.encryption {
                    // Plain, AES-CTR, and AES-CTR SkipLayerHash.
                    1 | 3 | EncryptionType::AES_CTR_SKIP_LAYER_HASH => {}
                    other => {
                        return Err(Error::Unsupported(format!(
                            "{}: section {} sparse chiffrée en {}",
                            nca.r.name,
                            section.index,
                            EncryptionType::from_byte(other)
                        )));
                    }
                }
            }
            let size = info.table.size;
            if size == 0 {
                return Err(crate::sparse::Error::UnsupportedSparseNca {
                    generation: info.generation,
                    title: format!("{} ({:016X})", nca.r.name, nca.h.title_id),
                    why: "table annoncée avec des entrées mais de taille 0".into(),
                }
                .into());
            }
            if size > MAX_TABLE {
                return Err(Error::Unsupported(format!(
                    "{}: table sparse de {size} octets",
                    nca.r.name
                )));
            }
            let table_at = info.checked_table_offset().ok_or_else(|| {
                Error::Bad(format!(
                    "{}: table sparse déborde (P=0x{:x} + 0x{:x})",
                    nca.r.name, info.physical_offset, info.table.offset
                ))
            })?;
            if !compressed_ncz
                && table_at
                    .checked_add(size)
                    .is_none_or(|end| end > nca.r.size)
            {
                return Err(Error::Bad(format!(
                    "{}: table sparse (0x{table_at:x}+0x{size:x}) hors de la NCA",
                    nca.r.name
                )));
            }
            let mut raw = vec![0u8; size as usize];
            if let Some(ncz) = &nca.body {
                ncz.read_at(table_at, &mut raw)?;
                SparseMap::parse(&info.table.header, &raw)?
            } else {
                f.read_exact_at(&mut raw, nca.r.offset + table_at)?;
                if section.encryption == 1 {
                    SparseMap::parse(&info.table.header, &raw)?
                } else {
                    let key = section_key(f, keys, &nca.h, 2, ticket)?;
                    let upper = section.upper_counter(&nca.h);
                    SparseMap::from_sparse_info(&key, upper, &info, &raw)?
                }
            }
        };
        let storage_size = info
            .table
            .offset
            .checked_add(info.table.size)
            .ok_or_else(|| Error::Bad(format!("{}: taille de stockage qui déborde", nca.r.name)))?;
        // P, the section's physical base — not `section.offset()` (see this function's doc).
        let physical_base = info.physical_offset;
        // An all-zero section stores nothing, so its base is only a number: measured on Last Stop,
        // section 0 has `physical_offset == the NCA's own size`, exactly at the end, and must not be
        // refused for it.  Only a section that really stores bytes has an extent to bound.
        if !compressed_ncz
            && !map.is_all_zero()
            && physical_base
                .checked_add(storage_size)
                .is_none_or(|end| end > nca.r.size)
        {
            return Err(Error::Bad(format!(
                "{}: base physique P = 0x{physical_base:x} + 0x{storage_size:x} hors de la NCA",
                nca.r.name
            )));
        }
        let read = SparseRead {
            generation: info.generation,
            entries: map.entries().len(),
            stored: map.stored_bytes(),
            zeros: if map.is_all_zero() {
                len
            } else {
                map.zero_bytes()
            },
        };
        let source: Box<dyn crate::sparse::ReadAt + 'a> = match &nca.body {
            Some(ncz) => Box::new(NczSectionSource {
                ncz: ncz.clone(),
                base: physical_base,
                len: storage_size,
            }),
            None => Box::new(SectionSource::new(
                f,
                nca.r.offset + physical_base,
                storage_size,
            )),
        };
        let image = SparseImage::open_owned(source, map)?;
        // The table's virtual stream covers the section from byte 0, hash pads included; the
        // *image* starts at the IVFC data level.  So the stream's length is `base + len`, and a
        // table that stops before the image is a broken one, not a hole to fill silently.
        if !image.map().is_all_zero() && image.map().end() < base + len {
            return Err(Error::Bad(format!(
                "{}: table sparse jusqu'à 0x{:x}, image jusqu'à 0x{:x}",
                nca.r.name,
                image.map().end(),
                base + len
            )));
        }
        let image = if !compressed_ncz
            && matches!(
                section.encryption,
                3 | EncryptionType::AES_CTR_SKIP_LAYER_HASH
            ) {
            let key = section_key(f, keys, &nca.h, 2, ticket)?;
            let upper = section.upper_counter(&nca.h);
            // `section.offset()` is S, the *virtual* base: the counter of a stored bucket is
            // `S + its virtual offset`, even though the bytes were read at P.
            let image = image.ctr(&key, upper, section.offset());
            if section.encryption == EncryptionType::AES_CTR_SKIP_LAYER_HASH {
                image.with_skip_hash_end(base)
            } else {
                image
            }
        } else {
            image
        };
        let image = image.with_len(base + len)?;
        Ok(Image {
            reader: None,
            sparse: Some(Box::new(SparseBody { image, read })),
            base,
            len,
            compression: None,
        })
    }

    fn compressed(&self) -> bool {
        self.compression.is_some()
    }

    /// The `CompressionInfo` this image is read through, for the report.
    fn compression_read(&self) -> Option<CompressionRead> {
        self.compression.as_ref().map(Compression::read)
    }

    /// Whether the section is sparse (read through `crate::sparse`).
    fn sparse(&self) -> bool {
        self.sparse.is_some()
    }

    /// For a sparse image, whether `[rel, rel + len)` (image-relative) is entirely backed by
    /// **stored** buckets — no `is_zero` span in the way.  `None` for a plain or compressed image.
    ///
    /// Measured on the Jack Move base: all 299 `IndirectSource::Base` ranges of the update's
    /// indirect tree land inside stored spans of the base's sparse table.  A `Base` range over an
    /// `is_zero` span would serve zeros where the game's bytes are, so [`open_merge`] refuses that
    /// pair rather than writing a plausible-looking wrong image.
    ///
    /// An all-zero base (the `entry_count == 0` short form, no entries) stores nothing, and a byte
    /// no bucket covers is not stored either: both are `Some(false)`, never `None`, so the refusal
    /// above runs instead of a merge that reads silent zeros.
    fn sparse_stored(&self, rel: u64, len: u64) -> Option<bool> {
        let s = self.sparse.as_ref()?;
        if len > 0 && s.image.map().is_all_zero() {
            return Some(false);
        }
        let mut at = self.base + rel;
        let end = at.saturating_add(len);
        while at < end {
            let Some((i, _, span_end)) = s.image.map().cover(at) else {
                return Some(false);
            };
            if s.image.map().entries()[i].is_zero {
                return Some(false);
            }
            at = span_end;
        }
        Some(true)
    }

    /// What the sparse read cost: `None` for a plain or compressed section.
    fn sparse_read(&self) -> Option<SparseRead> {
        self.sparse.as_ref().map(|s| s.read)
    }

    /// Writes `[from, from + n)` of entry `i`'s decoded block to `w`; `next` is the offset the
    /// following entry starts at.
    ///
    fn read_bytes(&self, rel: u64, len: usize) -> Result<Vec<u8>, Error> {
        if let Some(s) = &self.sparse {
            // The sparse table's virtual offsets start at the section, not at the image.
            let at = self
                .base
                .checked_add(rel)
                .ok_or_else(|| Error::Bad("offset IVFC hors bornes".into()))?;
            return Ok(s.image.read_bytes(at, len)?);
        }
        match &self.compression {
            None => {
                let at = self
                    .base
                    .checked_add(rel)
                    .ok_or_else(|| Error::Bad("offset IVFC hors bornes".into()))?;
                self.reader
                    .as_ref()
                    .ok_or_else(|| Error::Bad("section sans lecteur".into()))?
                    .read_bytes(at, len)
            }
            Some(_) => {
                let mut out = Vec::with_capacity(len);
                self.copy_range(rel, len as u64, &mut out)?;
                Ok(out)
            }
        }
    }

    /// Copies `len` bytes at a **section** offset (hash levels included, `self.base` not added):
    /// what an indirect tree names when a base range covers the base's IVFC hash levels.  Only a
    /// plain or sparse section has that layout; a compressed one is refused by [`open_merge`].
    fn copy_section(&self, at: u64, len: u64, w: &mut dyn Write) -> Result<u64, Error> {
        if let Some(s) = &self.sparse {
            return Ok(s.image.copy_range(at, len, w)?);
        }
        match &self.compression {
            None => self
                .reader
                .as_ref()
                .ok_or_else(|| Error::Bad("section sans lecteur".into()))?
                .copy_range(at, len, w),
            Some(_) => Err(Error::Unsupported(
                "lecture au niveau section d'une image compressée".into(),
            )),
        }
    }

    fn copy_range(&self, rel: u64, len: u64, w: &mut dyn Write) -> Result<u64, Error> {
        if let Some(s) = &self.sparse {
            return Ok(s.image.copy_range(self.base + rel, len, w)?);
        }
        match &self.compression {
            None => self
                .reader
                .as_ref()
                .ok_or_else(|| Error::Bad("section sans lecteur".into()))?
                .copy_range(self.base + rel, len, w),
            Some(c) => {
                let reader = self.reader.as_ref().ok_or_else(|| {
                    Error::Bad("bloc comprimé dans une section sans lecteur".into())
                })?;
                copy_compressed_range(c, self.base, rel, len, w, |at, n| reader.read_bytes(at, n))
            }
        }
    }
}

// ---- RomFS of an NCA ----------------------------------------------------------------------------------------

/// Where a program/control NCA's RomFS image is, and whether it can be written whole.
struct RomFacts<'a> {
    image: Image<'a>,
    /// The image's four tables, relative to its start.
    tables: (u64, u64),
    /// The image's own tables end inside it and the image ends inside the section: the delta case
    /// (an update RomFS) fails both.
    complete: bool,
}

fn romfs_facts<'a>(
    f: &'a File,
    nca: &NcaEntry,
    keys: &Keys,
    ticket: Option<Ticket>,
    opts: &Options<'_>,
) -> Result<RomFacts<'a>, Error> {
    let section = nca
        .h
        .romfs_section()
        .ok_or_else(|| Error::NoRomFs(nca.r.name.clone()))?;
    let image = Image::open(f, nca, section, keys, ticket, opts)?;
    let head = image.read_bytes(0, romfs::HEADER_LEN)?;
    let header = romfs::Header::parse(&head)?;
    let tables = header.tables();
    // A compressed image is a logical stream, and a sparse one only stores part of its payload:
    // both are self-contained by construction, whatever the section's physical size.
    let fits = image.compressed()
        || image.sparse()
        || image
            .base
            .checked_add(image.len)
            .is_some_and(|end| end <= section.size());
    let complete = fits && tables.1 <= image.len;
    Ok(RomFacts {
        image,
        tables,
        complete,
    })
}

// ---- choosing the NCAs ---------------------------------------------------------------------------------------

/// Rank and pick the program NCA: a writable RomFS first, then a program with no RomFS data
/// section (assets embedded in ExeFS, e.g. ANIMAL WELL), then the highest key generation, then size.
/// With `title`, only the programmes of that title id are candidates (same ranking among them, so
/// the title of the unfiltered choice picks that same NCA again).
fn choose_program<'a>(
    src: &'a Source,
    keys: &Keys,
    opts: &Options<'_>,
    title: Option<u64>,
) -> Result<(usize, Vec<Candidate>, Option<RomFacts<'a>>), Error> {
    let mut candidates = Vec::new();
    // candidate position -> its index in `src.ncas`
    let mut source: Vec<usize> = Vec::new();
    let mut facts: Vec<Option<RomFacts<'a>>> = Vec::new();
    let mut best: Option<(usize, (u8, u8, u8, u64))> = None;
    for (i, n) in src.ncas.iter().enumerate() {
        if n.h.content != Content::Program {
            continue;
        }
        if title.is_some_and(|t| n.h.title_id != t) {
            continue;
        }
        let no_romfs_section = n.h.romfs_section().is_none();
        let found = if no_romfs_section {
            opts.say(format!(
                "extract: {}: aucune section RomFS (données embarquées dans l'ExeFS)",
                n.r.name
            ));
            None
        } else {
            match romfs_facts(&src.f, n, keys, src.ticket_for(n), opts) {
                Ok(x) => Some(x),
                Err(e) => {
                    // A broken sparse table is a refusal of its own (`UnsupportedSparseNca`), not a
                    // candidate to pass over: report it instead of hiding it behind "illisible".
                    if matches!(e, Error::Sparse(_) | Error::UnsupportedSkipLayerHash { .. }) {
                        opts.say(format!("extract: {}: {e}", n.r.name));
                        return Err(e);
                    }
                    // A CTR-Ex RomFS is an update's delta: its header describes the *merged* image, so
                    // there is nothing self-contained to read here.
                    let why = if n.h.romfs_section().is_some_and(|s| is_ctr_ex(s.encryption)) {
                        "image delta (section CTR-Ex) : rien d'auto-contenu à écrire".to_string()
                    } else {
                        format!("RomFS illisible ({e})")
                    };
                    opts.say(format!("extract: {}: {why}", n.r.name));
                    None
                }
            }
        };
        let candidate = Candidate {
            name: n.r.name.clone(),
            generation: n.h.generation,
            bytes: n.r.size,
            romfs: found.as_ref().map(|x| x.image.len),
            compressed: found
                .as_ref()
                .map(|x| x.image.compressed())
                .unwrap_or(false),
            complete: no_romfs_section || found.as_ref().map(|x| x.complete).unwrap_or(false),
            chosen: false,
        };
        opts.say(format!(
            "extract: candidat programme {} gen {} ({}), RomFS {}{} — {}",
            candidate.name,
            candidate.generation,
            gigabytes(candidate.bytes),
            candidate
                .romfs
                .map(gigabytes)
                .unwrap_or_else(|| "absent".into()),
            if candidate.compressed { " LZ4" } else { "" },
            match &found {
                Some(x) => format!(
                    "image de {} octets, tables 0x{:x}..0x{:x} ; {}",
                    x.image.len,
                    x.tables.0,
                    x.tables.1,
                    if x.complete {
                        "image complète"
                    } else {
                        "image delta (tables hors de l'image) : écartée pour RomFS.img"
                    }
                ),
                None if no_romfs_section => "programme sans section RomFS (RomFS vide)".into(),
                None => "RomFS illisible".into(),
            }
        ));
        let score = (
            candidate.complete as u8,
            candidate.romfs.is_some() as u8,
            candidate.generation,
            candidate.bytes,
        );
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((candidates.len(), score));
        }
        candidates.push(candidate);
        facts.push(found);
        source.push(i);
    }
    let (position, _) = best.ok_or(Error::NoProgram)?;
    candidates[position].chosen = true;
    if !candidates[position].complete && !opts.skip_romfs {
        return Err(Error::Unsupported(format!(
            "{}: la seule NCA programme n'a pas de RomFS auto-contenu (delta, sparse ou illisible) — \
             ce titre fournit son image dans sa mise à jour : extraire avec `extract-with-update` \
             (base + update). Une base sparse (Section 1 `SparseInfo`, generation != 0) ne contient \
             que les plages réécrites par l'update ; ses plages `is_zero` (dont l'en-tête RomFS) \
             viennent de la mise à jour",
            src.ncas[source[position]].r.name
        )));
    }
    let found = facts[position].take();
    Ok((source[position], candidates, found))
}

/// The control NCA: same title as the program, else any; then one `listed` names (the update's
/// own control, when base and update are one file and both controls carry the title); the highest
/// key generation wins.
fn choose_control(ncas: &[NcaEntry], title: u64, listed: &[[u8; 16]]) -> Option<usize> {
    let mut best: Option<(usize, (u8, u8, u8))> = None;
    for (i, n) in ncas.iter().enumerate() {
        if n.h.content != Content::Control {
            continue;
        }
        let named = content_id(&n.r.name).is_some_and(|id| listed.contains(&id));
        let score = ((n.h.title_id == title) as u8, named as u8, n.h.generation);
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i)
}

/// A `PackagedContentMeta` (`*.cnmt`): the title it describes, its version, and the content ids it
/// lists.  The header has **no magic** — it starts with the title id (switchbrew's
/// `PackagedContentMetaHeader`), which is why a reader that looks for `"CNMT"` finds nothing.
#[derive(Debug, Clone)]
struct Cnmt {
    /// The meta's own title id (`PackagedContentMetaHeader.Id`): a Patch's is `application | 0x800`.
    id: u64,
    /// The title the version belongs to: a Patch meta (`0x81`) names its application in the
    /// extended header, every other kind describes its own id.
    title: u64,
    kind: u8,
    version: u32,
    /// `PackagedContentInfo.ContentId`: the NCA file names (first 16 bytes of their SHA-256).
    contents: Vec<[u8; 16]>,
    /// `(ContentId, ContentType)` from each `PackagedContentInfo` (offset +0x36: 4 = HtmlDocument,
    /// 5 = LegalInformation).
    content_types: Vec<([u8; 16], u8)>,
    /// The application a Patch (`0x81`) or an AddOnContent (`0x82`) meta belongs to: the first u64 of its extended header.
    application: Option<u64>,
}

/// `PackagedContentMetaHeader` (0x20) + extended header + `ContentCount * 0x38` content infos.
fn cnmt_of(
    f: &File,
    keys: &Keys,
    nca: &NcaEntry,
    ticket: Option<Ticket>,
) -> Result<Option<Cnmt>, Error> {
    let Some(section) = nca
        .h
        .sections()
        .into_iter()
        .find(|s| s.start_block != 0 && s.is_partition_fs())
    else {
        return Ok(None);
    };
    let reader = SectionReader::open(f, nca, section, keys, ticket)?;
    let window = reader.read_bytes(0, section.size().min(MAX_SNIFF) as usize)?;
    let Some(at) = window.windows(4).position(|w| w == b"PFS0") else {
        return Ok(None);
    };
    let pfs = Pfs0::parse(&window[at..], section.size() - at as u64)?;
    let Some(entry) = pfs.entries.iter().find(|e| e.name.ends_with(".cnmt")) else {
        return Ok(None);
    };
    if entry.size < 0x20 {
        return Err(Error::Bad(format!(
            "{}: CNMT de {} octets, 32 attendus",
            nca.r.name, entry.size
        )));
    }
    let first = reader.read_bytes(at as u64 + entry.offset, 0x20)?;
    let id = u64::from_le_bytes(first[0..8].try_into().unwrap());
    let version = u32::from_le_bytes(first[8..12].try_into().unwrap());
    let kind = first[0x0C];
    let extended = u16::from_le_bytes(first[0x0E..0x10].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes(first[0x10..0x12].try_into().unwrap()) as usize;
    // A title id, a version and a sane header: that is what makes this a CNMT, not a magic.
    if id == 0 || version > 0x00FF_FFFF || extended > 0x1000 || count > 0x400 {
        return Ok(None);
    }
    let want = 0x20 + extended + count * 0x38;
    if want as u64 > entry.size {
        return Err(Error::Bad(format!(
            "{}: CNMT de {} octets, {want} attendus",
            nca.r.name, entry.size
        )));
    }
    let body = reader.read_bytes(at as u64 + entry.offset, want)?;
    let title = if kind == 0x81 && extended >= 8 {
        u64::from_le_bytes(body[0x20..0x28].try_into().unwrap())
    } else {
        id
    };
    let mut contents = Vec::with_capacity(count);
    let mut content_types = Vec::with_capacity(count);
    for i in 0..count {
        let at = 0x20 + extended + i * 0x38;
        let cid: [u8; 16] = body[at + 0x20..at + 0x30].try_into().unwrap();
        let ctype = body[at + 0x36];
        contents.push(cid);
        content_types.push((cid, ctype));
    }
    let application = (matches!(kind, 0x81 | 0x82) && extended >= 8)
        .then(|| u64::from_le_bytes(body[0x20..0x28].try_into().unwrap()));
    Ok(Some(Cnmt {
        id,
        title,
        kind,
        version,
        contents,
        content_types,
        application,
    }))
}

/// The content id an NCA's file name spells: its first 32 hex characters.
fn content_id(name: &str) -> Option<[u8; 16]> {
    let hex = name.split('.').next().unwrap_or("");
    if hex.len() < 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// A container opened once, its NCAs read as extents of it.
struct Source {
    f: File,
    kind: &'static str,
    ncas: Vec<NcaEntry>,
    ticket: Option<Ticket>,
    /// every ticket by rights id (see [`Pack::tickets`])
    tickets: Vec<([u8; 16], Ticket)>,
}

impl Source {
    /// The ticket an NCA is opened with: the one named by its rights id when the container has it, else the container's
    /// first `.tik` only when the rights id it holds is the NCA's (C-2.8: never a blind fallback). `None` for an NCA
    /// without a rights id (its key area holds its keys).
    fn ticket_for(&self, nca: &NcaEntry) -> Option<Ticket> {
        if !nca.h.has_rights_id() {
            return None;
        }
        let id = nca.h.rights_id();
        if let Some((_, t)) = self.tickets.iter().find(|(r, _)| *r == id) {
            return Some(*t);
        }
        self.ticket
            .filter(|t| t.embedded_rights_id(&self.f) == Some(id))
    }
}

/// Opens a `.nsp`/`.xci`, refuses what it cannot read, and decrypts every NCA header.
fn open_source(container: &Path, keys: &Keys, opts: &Options<'_>) -> Result<Source, Error> {
    let f = File::open(container)?;
    let len = f.metadata()?.len();
    let mut probe = f.try_clone()?;
    let pack = match container::detect(&mut probe, len)? {
        Kind::Nsp => read_nsp(&f, len, opts)?,
        Kind::Nsz { entries, ncz } => {
            let mut pack = read_nsp(&f, len, opts)?;
            pack.kind = "NSZ";
            opts.say(format!(
                "extract: NSZ — {entries} entrées, {ncz} .ncz (zstd), les autres NCA stockées claires"
            ));
            pack
        }
        Kind::Ncz => {
            // A bare `.ncz`: one compressed NCA, named after the file it sits in.
            let name = container
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "contenu.ncz".into());
            opts.say(format!("extract: NCZ — une seule NCA compressée ({name})"));
            Pack {
                kind: "NCZ",
                ncas: vec![NcaRef {
                    name,
                    offset: 0,
                    size: len,
                    ncz: true,
                    envelope: ncz::Envelope::Standalone,
                }],
                ticket: None,
                tickets: Vec::new(),
            }
        }
        Kind::Xci { root } => read_xci(&f, len, root, opts)?,
        Kind::Unknown => return Err(Error::Bad("conteneur non reconnu".into())),
    };
    opts.say(format!("extract: {} — {}", pack.kind, gigabytes(len)));

    let header_key = *keys
        .get(HEADER_KEY)
        .and_then(|k| k.as32())
        .ok_or_else(|| Error::NoKey("header_key (32 octets)".into()))?;
    let mut ncas = Vec::new();
    for r in &pack.ncas {
        if r.size < nca::HEADER_LEN as u64 {
            opts.say(format!(
                "extract: {}: entrée de {} octets, plus courte qu'un en-tête NCA",
                r.name, r.size
            ));
            continue;
        }
        let h = match Header::read_at(&f, r.offset, &header_key) {
            Ok(h) => h,
            Err(e) => {
                opts.say(format!("extract: {}: en-tête illisible ({e})", r.name));
                continue;
            }
        };
        if !r.ncz {
            ncas.push(NcaEntry {
                r: r.clone(),
                h,
                body: None,
            });
            continue;
        }
        // A compressed NCA: the entry's first 0x4000 bytes were the header just decrypted, so the
        // only thing to add is the virtual reader for the body, and one cross-check — the length the
        // section spans tile must be the length the header announces.
        match Ncz::open_with(
            &f,
            r.offset,
            r.size,
            &r.name,
            r.envelope,
            opts.allows_untested_ncz_envelope(),
        ) {
            Ok(n) => {
                if n.len() != h.size {
                    opts.say(format!(
                        "extract: {}: les sections font {} octets, l'en-tête en annonce {} — ignorée",
                        r.name,
                        n.len(),
                        h.size
                    ));
                    continue;
                }
                let layout = match n.layout() {
                    ncz::Layout::Solid { stream } => {
                        format!("flux zstd continu de {stream} octets")
                    }
                    ncz::Layout::Blocks { block_size, blocks } => {
                        format!("{blocks} blocs de {block_size} octets")
                    }
                };
                opts.say(format!(
                    "extract: {} — NCZ lu : {} sections, {layout}, {} octets décompressés",
                    r.name,
                    n.sections().len(),
                    n.len()
                ));
                ncas.push(NcaEntry {
                    r: r.clone(),
                    h,
                    body: Some(Arc::new(n)),
                });
            }
            // A refusal by name is the answer, not an entry to pass over: hiding it would end in a
            // vague "no programme" further down.
            Err(
                e @ (ncz::Error::UntestedNczBlockEnvelope { .. }
                | ncz::Error::UnsupportedSectionTable { .. }),
            ) => {
                opts.say(format!("extract: {}: {e}", r.name));
                return Err(Error::Ncz(e));
            }
            Err(e) => opts.say(format!("extract: {}: NCZ illisible ({e})", r.name)),
        }
    }
    opts.say(format!(
        "extract: {} NCA lisibles — {}",
        ncas.len(),
        ncas.iter()
            .map(|n| format!("{} {}", n.h.content.label(), n.h.title_id))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    Ok(Source {
        f,
        kind: pack.kind,
        ncas,
        ticket: pack.ticket,
        tickets: pack.tickets,
    })
}

/// The CNMTs (meta NCAs) of a container: each title's version, and the NCAs it lists.
fn read_cnmts(src: &Source, keys: &Keys, opts: &Options<'_>) -> Vec<Cnmt> {
    let mut cnmts = Vec::new();
    for n in src.ncas.iter().filter(|n| n.h.content == Content::Meta) {
        match cnmt_of(&src.f, keys, n, src.ticket_for(n)) {
            Ok(Some(c)) => {
                opts.say(format!(
                    "extract: CNMT {} — titre {:016X} type {:#04x}, version {}.{}.{}, {} contenus",
                    n.r.name,
                    c.title,
                    c.kind,
                    c.version >> 16,
                    (c.version >> 8) & 0xFF,
                    c.version & 0xFF,
                    c.contents.len()
                ));
                cnmts.push(c);
            }
            Ok(None) => opts.say(format!(
                "extract: CNMT {}: en-tête de méta illisible",
                n.r.name
            )),
            Err(e) => opts.say(format!("extract: CNMT {}: {e}", n.r.name)),
        }
    }
    cnmts
}

/// The version of one programme NCA: the CNMT that lists it, else the title's base meta.
fn program_version(cnmts: &[Cnmt], nca: &NcaEntry) -> Option<u32> {
    content_id(&nca.r.name)
        .and_then(|id| {
            cnmts
                .iter()
                .filter(|c| c.title == nca.h.title_id && c.contents.contains(&id))
                .map(|c| c.version)
                .max()
        })
        .or_else(|| {
            cnmts
                .iter()
                .filter(|c| c.title == nca.h.title_id && c.kind == 0x80)
                .map(|c| c.version)
                .max()
        })
        .or_else(|| {
            // a sub-programme (`application + n`): its application's CNMT lists it, under the application's id
            content_id(&nca.r.name).and_then(|id| {
                cnmts
                    .iter()
                    .filter(|c| c.contents.contains(&id))
                    .map(|c| c.version)
                    .max()
            })
        })
}

// ---- writing -------------------------------------------------------------------------------------------------

fn part_path(dst: &Path) -> PathBuf {
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dst.with_file_name(format!("{name}.part"))
}

/// Writes `dst` in one step: `<dst>.part`, then a rename over it, so a reader never sees half a file.
fn write_streamed(
    dst: &Path,
    body: impl FnOnce(&mut dyn Write) -> Result<u64, Error>,
) -> Result<u64, Error> {
    let part = part_path(dst);
    let run = |part: &Path| -> Result<u64, Error> {
        let mut file = File::create(part)?;
        let mut buffered = std::io::BufWriter::with_capacity(1 << 20, &mut file);
        body(&mut buffered)?;
        buffered.flush()?;
        drop(buffered);
        Ok(file.metadata()?.len())
    };
    match run(&part) {
        Ok(n) => {
            fs::rename(&part, dst)?;
            Ok(n)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

fn gigabytes(n: u64) -> String {
    format!("{:.2} Go", n as f64 / 1e9)
}

fn remove_if_present(p: &Path) {
    let _ = fs::remove_file(p);
}

/// The program NCA's ExeFS section into `<out>/ExeFS/`, every entry except dot-named ones.
///
/// **Only this NCA's ExeFS is read** — in base+update mode the caller passes the *update* NCA, and
/// the base is never consulted: some `[v0]` titles have an ExeFS section that is entirely zeros
/// (`PFS0.entry_count == 0`, the sparse short form or a zeroed section) and boot solely through
/// the update's ExeFS.  A zeroed section is refused as [`Error::ExeFsEmpty`], naming the cause,
/// rather than producing empty or truncated files.
fn write_exefs(
    f: &File,
    keys: &Keys,
    nca: &NcaEntry,
    ticket: Option<Ticket>,
    out: &Path,
    report: &mut Report,
    opts: &Options<'_>,
) -> Result<(), Error> {
    let sections = nca.h.sections();
    let section = sections
        .iter()
        .copied()
        .find(|s| s.start_block != 0 && s.is_partition_fs());
    let Some(section) = section else {
        // A PartitionFS slot that exists but has no extent is the empty-ExeFS shape too.
        if sections.iter().any(|s| s.is_partition_fs()) {
            return Err(Error::ExeFsEmpty(nca.r.name.clone()));
        }
        return Err(Error::NoExeFs(nca.r.name.clone()));
    };
    if section.size() == 0 {
        return Err(Error::ExeFsEmpty(nca.r.name.clone()));
    }
    opts.say(format!(
        "extract: ExeFS depuis {} (gen {}, section {})",
        nca.r.name, nca.h.generation, section.index
    ));
    let reader = SectionReader::open(f, nca, section, keys, ticket)?;
    let proven = if opts.verify_exefs {
        match verify_exefs_section(&reader, nca, section, opts) {
            Ok(proof) => Some(proof),
            Err(e) if opts.allow_damaged => {
                opts.say(format!(
                    "extract: ExeFS endommagé toléré (--allow-damaged) : {e}"
                ));
                report.damaged.push(format!("ExeFS: {e}"));
                None
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };

    // The PartitionFS starts at the section's first bytes on every measured NCA, but a hash block in
    // front of it costs nothing to tolerate: the magic is looked for, once.
    let mut window = reader.read_bytes(0, section.size().min(MAX_SNIFF) as usize)?;
    let at = window
        .windows(4)
        .position(|w| w == b"PFS0")
        .ok_or_else(|| {
            if window.iter().all(|b| *b == 0) {
                // `generation != 0 && entry_count == 0` (or a zeroed section): the whole section
                // reads as zeros, in the clear.  That is a title whose ExeFS lives in the update.
                Error::ExeFsEmpty(nca.r.name.clone())
            } else {
                Error::NoExeFs(format!("{} (aucun PFS0 dans la section 0)", nca.r.name))
            }
        })?;
    let pfs = loop {
        match Pfs0::parse(&window[at..], section.size() - at as u64) {
            Ok(p) => break p,
            Err(crate::Error::TooShort(_))
                if (window.len() as u64) < section.size().min(MAX_TABLE) =>
            {
                let want = ((window.len() * 4) as u64)
                    .min(section.size())
                    .min(MAX_TABLE) as usize;
                if want <= window.len() {
                    return Err(Error::Bad("ExeFS: table PFS0 illisible".into()));
                }
                window = reader.read_bytes(0, want)?;
            }
            Err(e) => return Err(e.into()),
        }
    };
    if let Some(proof) = proven {
        // The extractor's PFS0 and the hash scheme's data layer must be the same bytes: otherwise
        // the proof would be about something other than what is written.
        if at as u64 != proof.data.offset {
            return Err(Error::ExeFsHash {
                nca: format!("{} ({:016X})", nca.r.name, nca.h.title_id),
                section: section.index,
                error: Box::new(hierarchical_sha256::Error::Region {
                    layer: 1,
                    offset: proof.data.offset,
                    size: proof.data.size,
                    why: format!("le PFS0 est à 0x{at:x}, pas au début de la couche de données"),
                }),
            });
        }
        report.exefs_hash = Some(proof);
    }

    let dir = out.join(EXEFS);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    for entry in &pfs.entries {
        let name = entry.name.trim();
        if name.starts_with('.') {
            continue; // the packer's own bookkeeping files, not code modules
        }
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == ".." {
            return Err(Error::Bad(format!("nom ExeFS invalide: {name:?}")));
        }
        let bytes = write_streamed(&dir.join(name), |w| {
            reader.copy_range(at as u64 + entry.offset, entry.size, w)
        })?;
        opts.say(format!("extract: ExeFS/{name} — {bytes} octets"));
        report.exefs.push(Written {
            name: name.into(),
            bytes,
        });
    }
    if report.exefs.is_empty() {
        return Err(Error::Bad(format!("{}: ExeFS vide", nca.r.name)));
    }
    Ok(())
}

/// Blueprint §5.1.1: the ExeFS section's `HierarchicalSha256` chain, recomputed through the same
/// reader that writes the modules (decrypted, or a `.ncz` stream read plain), against the master
/// hash of the NCA's fs-header.  Logs the result; a failure is [`Error::ExeFsHash`].
fn verify_exefs_section(
    reader: &SectionReader<'_>,
    nca: &NcaEntry,
    section: Section,
    opts: &Options<'_>,
) -> Result<Sha256Report, Error> {
    let named = || format!("{} ({:016X})", nca.r.name, nca.h.title_id);
    let fs = &nca.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    let fail = |error: hierarchical_sha256::Error| {
        let e = Error::ExeFsHash {
            nca: named(),
            section: section.index,
            error: Box::new(error),
        };
        opts.say(format!("extract: {e}"));
        e
    };
    let h = HierarchicalSha256::parse(fs).map_err(fail)?;
    let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        let got = reader
            .read_bytes(off, buf.len())
            .map_err(|e| e.to_string())?;
        buf.copy_from_slice(&got);
        Ok(())
    };
    let report = hierarchical_sha256::verify(&h, section.size(), &mut read).map_err(fail)?;
    opts.say(format!(
        "extract: ExeFS HierarchicalSha256 — {} : {} blocs de 0x{:x}, table 0x{:x}+0x{:x}, \
         données 0x{:x}+0x{:x}, master {} == celui du fs-header",
        named(),
        report.blocks,
        report.block_size,
        report.table.offset,
        report.table.size,
        report.data.offset,
        report.data.size,
        hierarchical_sha256::hex(&report.master)
    ));
    Ok(report)
}

/// Minimal valid empty Switch RomFS image (root directory only, no files): written for a program
/// that embeds all assets in its code modules and has no RomFS data section (ANIMAL WELL 1.0.10).
fn empty_romfs_image() -> Vec<u8> {
    let data_start = 0x200u64;
    let dir_meta = data_start;
    let dir_meta_size = 0x18u64;
    let file_meta = dir_meta + dir_meta_size;
    let mut img = vec![0u8; file_meta as usize];
    let put64 = |b: &mut [u8], at: usize, v: u64| b[at..at + 8].copy_from_slice(&v.to_le_bytes());
    let put32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put64(&mut img, 0x00, romfs::HEADER_LEN as u64);
    put64(&mut img, 0x08, dir_meta);
    put64(&mut img, 0x10, dir_meta_size);
    put64(&mut img, 0x18, dir_meta);
    put64(&mut img, 0x20, dir_meta_size);
    put64(&mut img, 0x28, file_meta);
    put64(&mut img, 0x30, 0);
    put64(&mut img, 0x38, file_meta);
    put64(&mut img, 0x40, 0);
    put64(&mut img, 0x48, data_start);
    let d = dir_meta as usize;
    put32(&mut img, d + 0x04, u32::MAX);
    put32(&mut img, d + 0x08, u32::MAX);
    put32(&mut img, d + 0x0C, u32::MAX);
    put32(&mut img, d + 0x10, u32::MAX);
    img
}

/// Writes an empty valid RomFS image when a program has no data section (ANIMAL WELL 1.0.10).
fn write_empty_romfs(
    nca: &NcaEntry,
    out: &Path,
    report: &mut Report,
    opts: &Options<'_>,
) -> Result<(), Error> {
    let img = empty_romfs_image();
    let path = out.join(ROMFS_IMG);
    let bytes = write_streamed(&path, |w| {
        w.write_all(&img)?;
        Ok(img.len() as u64)
    })?;
    report.romfs = Some(Written {
        name: ROMFS_IMG.into(),
        bytes,
    });
    opts.say(format!(
        "extract: {ROMFS_IMG} — {bytes} octets (RomFS vide : {} n'a pas de section de données)",
        nca.r.name
    ));
    Ok(())
}

/// The program NCA's RomFS image into `<out>/RomFS.img`.
fn write_romfs(
    nca: &NcaEntry,
    facts: &RomFacts<'_>,
    out: &Path,
    report: &mut Report,
    opts: &Options<'_>,
) -> Result<(), Error> {
    let path = out.join(ROMFS_IMG);
    let bytes = write_streamed(&path, |w| facts.image.copy_range(0, facts.image.len, w))?;
    report.romfs = Some(Written {
        name: ROMFS_IMG.into(),
        bytes,
    });
    report.romfs_compressed = facts.image.compressed();
    report.compression = facts.image.compression_read();
    if let Some(c) = report.compression {
        opts.say(format!(
            "extract: CompressionInfo — {} entrées, table_size 0x{:x}, arbre 0x{:x} \
             ({} nœuds utilisés), 0x{:x} octets stockés",
            c.entries,
            c.table_size,
            c.tree_bytes,
            c.tree_bytes / BKTR_NODE as u64,
            c.stored
        ));
    }
    report.romfs_sparse = facts.image.sparse_read();
    let sparse = match &report.romfs_sparse {
        Some(s) if s.entries == 0 => format!(
            " (section sparse, génération {} : tout en zéros, {} octets)",
            s.generation, s.zeros
        ),
        Some(s) => format!(
            " (section sparse, génération {} : {} entrées, {} stockés, {} de zéros)",
            s.generation,
            s.entries,
            gigabytes(s.stored),
            gigabytes(s.zeros)
        ),
        None => String::new(),
    };
    opts.say(format!(
        "extract: {ROMFS_IMG} — {bytes} octets{} depuis {}{sparse}",
        if facts.image.compressed() {
            " (décompressé)"
        } else {
            ""
        },
        nca.r.name
    ));
    Ok(())
}

// ---- base + update: the logical RomFS ------------------------------------------------------------

/// A RomFS image superposed from two NCAs.
///
/// The update's `PatchInfo.indirect` tree tiles the **whole virtual section**, not just the changed
/// part: each range names its storage, either the base NCA's section or the update's, with the
/// offset counting from that section's start.  Measured on the MK8D v4.0.0 update: 3647
/// ranges, 7,326,008,368 bytes from the base and 4,829,965,776 from the update, covering
/// `0..0x2d48d7200` with no hole.  A range's length is the next range's virtual offset.
struct Merged<'a> {
    /// The base RomFS, read raw (pre-compression, section-relative).
    base: Image<'a>,
    /// The update RomFS (CTR-Ex), read raw (pre-compression, section-relative).
    patch: Image<'a>,
    /// Where image-relative 0 is inside the update section: the tree's virtual offsets include the
    /// IVFC hash layers, so every read is translated through this.
    patch_origin: u64,
    table: IndirectTable,
    /// Optional LZ4 compression (`CompressionInfo`) sitting above the merged virtual section.
    compression: Option<Compression>,
}

impl Merged<'_> {
    /// The logical image's length (decompressed when `CompressionInfo` is present, else the
    /// update's IVFC data size).
    fn len(&self) -> u64 {
        self.compression.as_ref().map_or(self.patch.len, |c| c.len)
    }

    fn compressed(&self) -> bool {
        self.compression.is_some()
    }

    fn compression_read(&self) -> Option<CompressionRead> {
        self.compression.as_ref().map(Compression::read)
    }

    /// Copies `len` bytes of the logical image, starting `rel` bytes into it, splitting at every
    /// indirect range edge (and decompressing LZ4 blocks when `CompressionInfo` is present).
    fn copy_range(&self, rel: u64, len: u64, w: &mut dyn Write) -> Result<u64, Error> {
        match &self.compression {
            None => self.copy_virtual(self.patch_origin + rel, len, w),
            Some(c) => copy_compressed_range(c, self.patch_origin, rel, len, w, |at, n| {
                let mut buf = vec![0u8; n];
                self.read_virtual(at, &mut buf)?;
                Ok(buf)
            }),
        }
    }

    /// Copies `len` bytes of the **virtual section** at `virt` — hash layers included, while
    /// [`Self::copy_range`] starts at the image.  The IVFC verifier needs this: the tables it
    /// checks live before the image, in the same indirect tree.
    fn copy_virtual(&self, virt: u64, len: u64, w: &mut dyn Write) -> Result<u64, Error> {
        let end = virt
            .checked_add(len)
            .ok_or_else(|| Error::Bad("fusion: plage qui déborde".into()))?;
        if end > self.patch_origin + self.patch.len {
            return Err(Error::Bad(format!(
                "lecture virtuelle de 0x{virt:x}+0x{len:x} hors de la section fusionnée (0x{:x})",
                self.patch_origin + self.patch.len
            )));
        }
        let mut done = 0u64;
        while done < len {
            let at = virt + done;
            let (index, start, span_end) = self.table.cover(at).ok_or_else(|| {
                Error::Bad(format!("aucune plage indirecte pour l'offset 0x{at:x}"))
            })?;
            let take = (span_end - at).min(len - done);
            let physical = self.table.entries()[index].physical_offset + (at - start);
            match self.table.entries()[index].source {
                IndirectSource::Update => {
                    // The update's own payload is **packed** from the section's start (its ranges run
                    // `0..table offset`, wherever they sit virtually), so this read is section-level,
                    // not image-level: `physical` is the offset the tree stores, unchanged.
                    let reader = self.patch.reader.as_ref().ok_or_else(|| {
                        Error::Bad("fusion: section de mise à jour sans lecteur".into())
                    })?;
                    reader.copy_range(physical, take, w)?;
                }
                IndirectSource::Base => {
                    // `physical` is a base *section* offset: below `base_origin` it names the
                    // base's own IVFC hash levels (read only by the IVFC check, which hashes the
                    // virtual section whole), at or past it the base's data.  A section-level read
                    // serves both: `Image::copy_range(rel)` is exactly `copy_section(base + rel)`.
                    self.base.copy_section(physical, take, w)?;
                }
            }
            done += take;
        }
        Ok(len)
    }

    /// Fills `buf` with the virtual section at `virt` (hash layers included).
    fn read_virtual(&self, virt: u64, buf: &mut [u8]) -> Result<(), Error> {
        let mut out = Vec::with_capacity(buf.len());
        self.copy_virtual(virt, buf.len() as u64, &mut out)?;
        buf.copy_from_slice(&out);
        Ok(())
    }

    fn read_bytes(&self, rel: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(len);
        self.copy_range(rel, len as u64, &mut out)?;
        Ok(out)
    }
}

/// Opens both RomFS sections and the update's indirect tree, checking every range against the
/// storage it names before a byte is written.
#[allow(clippy::too_many_arguments)]
fn open_merge<'a>(
    base_f: &'a File,
    base: &NcaEntry,
    base_ticket: Option<Ticket>,
    update_f: &'a File,
    update: &NcaEntry,
    update_ticket: Option<Ticket>,
    keys: &Keys,
    opts: &Options<'_>,
) -> Result<Merged<'a>, Error> {
    let update_section = update
        .h
        .romfs_section()
        .ok_or_else(|| Error::NoRomFs(update.r.name.clone()))?;
    let base_section = base
        .h
        .romfs_section()
        .ok_or_else(|| Error::NoRomFs(base.r.name.clone()))?;
    if !is_ctr_ex(update_section.encryption) {
        return Err(Error::Bad(format!(
            "{}: section RomFS chiffrée en {} — pas de PatchInfo à suivre",
            update.r.name, update_section.encryption
        )));
    }
    let fs =
        &update.h.raw[FS_HEADER_AT + update_section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    let patch = PatchInfo::parse(fs)?;
    if patch.indirect.size == 0 || patch.indirect.size > MAX_TABLE {
        return Err(Error::Unsupported(format!(
            "{}: table indirecte de {} octets",
            update.r.name, patch.indirect.size
        )));
    }
    if patch.indirect.offset.saturating_add(patch.indirect.size) > update_section.size() {
        return Err(Error::Bad(format!(
            "{}: table indirecte (0x{:x}+0x{:x}) hors de la section",
            update.r.name, patch.indirect.offset, patch.indirect.size
        )));
    }

    // Both patch and base are opened raw (pre-compression): `IndirectStorage` layers the raw
    // sections (including any sparse base), and `CompressionInfo` (if present on the update) sits
    // above the merged virtual section, exactly as Horizon OS / LibHac stack them.
    let patch_image = Image::open_raw(update_f, update, update_section, keys, update_ticket, opts)?;
    // A base may itself be sparse (`SparseInfo.generation != 0`): measured on Jack Move, the base
    // stores 59 MB in buckets and leaves 1.45 GB as `is_zero`, and the update's indirect tree is
    // exactly what fills those spans.  The merge is the one path that can read such a base, so it
    // opens it with the sparse decode on — the default refusal stays for `extract` alone, where a
    // sparse base would be written with its `is_zero` spans as zeros (measured: the RomFS header
    // itself lies in one, so that image is unusable).
    let base_opts = Options {
        allow_unproven_sparse: true,
        ..*opts
    };
    let base_image = Image::open_raw(base_f, base, base_section, keys, base_ticket, &base_opts)?;

    let mut raw = vec![0u8; patch.indirect.size as usize];
    let table = match &update.body {
        // A `.ncz` update: `nsz` decrypted the payload **and** the `BKTR` tables before
        // compressing it, so past 0x4000 the stream replaces every decryption layer — the section's
        // plain CTR *and* `PatchInfo.aes_ctr_ex`.  The indirect table is therefore plaintext in the
        // stream: read it there (virtual NCA offsets), and do not decrypt it a second time — that
        // would xor plaintext with the keystream and hand `BKTR` noise to the walk.
        Some(ncz) => {
            ncz.read_at(update_section.offset() + patch.indirect.offset, &mut raw)?;
            IndirectTable::parse(&patch.indirect.header, &raw)?
        }
        // A plain update: the table is part of the section, encrypted with plain CTR (the
        // section's upper counter, no per-bucket generation).
        None => {
            let key = section_key(update_f, keys, &update.h, 2, update_ticket)?;
            let upper = update_section.upper_counter(&update.h);
            update_f.read_exact_at(
                &mut raw,
                update.r.offset + update_section.offset() + patch.indirect.offset,
            )?;
            IndirectTable::from_patch_info(&key, upper, update_section.offset(), &patch, &raw)?
        }
    };

    // The tree must cover the logical image, and every range must fit in the storage it names.
    let patch_origin = patch_image.base;
    let patch_end = patch_origin.checked_add(patch_image.len).ok_or_else(|| {
        Error::Bad(format!(
            "{}: image de mise à jour hors bornes (base=0x{:x} len=0x{:x})",
            update.r.name, patch_origin, patch_image.len
        ))
    })?;
    if table.end() < patch_end {
        return Err(Error::Bad(format!(
            "{}: arbre indirect jusqu'à 0x{:x}, image de {} octets depuis 0x{:x}",
            update.r.name,
            table.end(),
            patch_image.len,
            patch_origin
        )));
    }
    let base_origin = base_image.base;
    let base_end = base_image.base.checked_add(base_image.len).ok_or_else(|| {
        Error::Bad(format!(
            "{}: image de base hors bornes (base=0x{:x} len=0x{:x})",
            base.r.name, base_image.base, base_image.len
        ))
    })?;
    for (i, entry) in table.entries().iter().enumerate() {
        let (start, end) = table.span(i);
        // Only bytes inside the logical image are ever read; the tree rounds its last range up to
        // 0x200, so that range may reach past the image — and past the base's own end.
        let end = end.min(patch_end);
        if end <= start {
            continue;
        }
        let n = end - start;
        let fits = match entry.source {
            IndirectSource::Update => {
                entry.physical_offset.saturating_add(n) <= update_section.size()
            }
            // A base range may start in the base's hash levels (`physical < base_origin`):
            // measured on Crash Team Racing (1.0.15) and Red Dead Redemption (1.0.1) SuperXCIs,
            // range 1 maps the update's hash levels onto the base's.  Those bytes are section
            // bytes ([`Image::copy_section`]); only the end has to stay inside the base.
            IndirectSource::Base => entry.physical_offset.saturating_add(n) <= base_end,
        };
        if !fits {
            return Err(Error::Bad(format!(
                "{}: plage indirecte {i} (0x{start:x}..0x{end:x}, {n} octets) hors de {} (offset 0x{:x})",
                update.r.name,
                match entry.source {
                    IndirectSource::Update => "la section de mise à jour",
                    IndirectSource::Base => "l'image de base",
                },
                entry.physical_offset
            )));
        }
        // A sparse base only stores some spans; an indirect range that names the base over an
        // `is_zero` span would serve zeros.  Measured on Jack Move: all 299 base ranges land in
        // stored spans, so this is an invariant of a coherent pair, not a guess.
        if entry.source == IndirectSource::Base {
            // Only the part in the data level is mapped by the sparse table's image offsets.
            let lo = entry.physical_offset.max(base_origin);
            let hi = entry.physical_offset + n;
            if hi > lo && base_image.sparse_stored(lo - base_origin, hi - lo) == Some(false) {
                return Err(Error::Bad(format!(
                    "{}: plage indirecte {i} (0x{start:x}..0x{end:x}, {n} octets) demandée à la \
                     base, qui n'y stocke que des zéros (is_zero)",
                    update.r.name
                )));
            }
        }
    }

    let mut merged = Merged {
        base: base_image,
        patch: patch_image,
        patch_origin,
        table,
        compression: None,
    };
    merged.compression = parse_compression(
        |at, len| {
            let mut buf = vec![0u8; len];
            merged.read_virtual(at, &mut buf)?;
            Ok(buf)
        },
        fs,
        patch_origin,
    )?;
    Ok(merged)
}

/// The update programme: a Program NCA whose RomFS is CTR-Ex (or CTR-Ex SkipLayerHash), highest
/// generation first.  With `title`, only that title's: in a container of several applications an
/// update is paired with its own title, never with the "best" one of another (same ranking among
/// them).
fn update_program(ncas: &[NcaEntry], title: Option<u64>) -> Option<usize> {
    let mut best: Option<(usize, (u8, u64))> = None;
    for (i, n) in ncas.iter().enumerate() {
        if n.h.content != Content::Program {
            continue;
        }
        if title.is_some_and(|t| n.h.title_id != t) {
            continue;
        }
        let Some(section) = n.h.romfs_section() else {
            continue;
        };
        if !is_ctr_ex(section.encryption) {
            continue;
        }
        let score = (n.h.generation, section.size());
        if best.map(|(_, b)| score > b).unwrap_or(true) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i)
}

/// Whether an FS header declares a sparse layer (`SparseInfo.generation != 0`).
fn fs_has_sparse_layer(fs: &[u8]) -> bool {
    let at = ctr_ex::SPARSE_INFO_AT + 0x28;
    fs.len() >= at + 2 && u16::from_le_bytes([fs[at], fs[at + 1]]) != 0
}

/// Whether an FS header declares a compression layer (`CompressionInfo.table_size != 0`).
fn fs_has_compression_layer(fs: &[u8]) -> bool {
    let at = COMPRESSION_INFO_AT + 8;
    fs.len() >= at + 8 && u64::from_le_bytes(fs[at..at + 8].try_into().unwrap()) != 0
}

/// Whether any enabled section of `h` has a sparse layer.
fn has_any_sparse_section(h: &Header) -> bool {
    h.sections().into_iter().any(|s| {
        s.start_block != 0
            && fs_has_sparse_layer(
                &h.raw[FS_HEADER_AT + s.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN],
            )
    })
}

/// Code-only update fallback (`nx_extract/Program.cs::PatchKeepsData`, Pokémon Legends: Z-A 1.0.1):
/// true when both NCAs are NCA2/NCA3 with non-sparse, non-compressed RomFS IVFC data sections, the
/// update's data section is an `AesCtrEx` patch whose `BKTR` AES-CTR-Ex header has zero entries,
/// and both sections share the exact same 0xF8-byte IVFC hash data (`fs_header[0x08..0x100]`).
pub(crate) fn patch_keeps_data(base: &Header, update: &Header) -> bool {
    let (Some(bs), Some(us)) = (base.romfs_section(), update.romfs_section()) else {
        return false;
    };
    let bf = &base.raw[FS_HEADER_AT + bs.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    let uf = &update.raw[FS_HEADER_AT + us.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    // RomFS format (0), IVFC hash type (3), update AesCtrEx (4), non-empty indirect patch table
    if bf[0x2] != 0 || uf[0x2] != 0 || bf[0x3] != 3 || uf[0x3] != 3 || uf[0x4] != 4 {
        return false;
    }
    let ind_size = u64::from_le_bytes(uf[0x108..0x110].try_into().unwrap());
    if ind_size == 0 {
        return false;
    }
    if fs_has_sparse_layer(bf)
        || fs_has_sparse_layer(uf)
        || fs_has_compression_layer(bf)
        || fs_has_compression_layer(uf)
    {
        return false;
    }
    // EncryptionTreeHeader at PatchInfo + 0x30 (FS header + 0x130): "BKTR" and entry_count == 0
    let enc = &uf[0x130..0x140];
    if &enc[..4] != b"BKTR" || i32::from_le_bytes(enc[8..12].try_into().unwrap()) != 0 {
        return false;
    }
    let ok_magic = |h: &Header| matches!(&h.raw[0x200..0x204], b"NCA3" | b"NCA2");
    if !ok_magic(base) || !ok_magic(update) {
        return false;
    }
    &bf[0x08..0x0C] == b"IVFC" && bf[0x08..0x100] == uf[0x08..0x100]
}

/// Whether an update-added program NCA (no matching base program, e.g. XCOM 2: War of the Chosen)
/// is self-contained (`nx_extract/Program.cs::SelfContainedSection`): non-sparse, its code section
/// is not a patch, and every entry of its RomFS indirect relocation table points to the update's
/// own storage (`IndirectSource::Update`).
fn is_self_contained_patch(
    update_f: &File,
    update: &NcaEntry,
    update_ticket: Option<Ticket>,
    keys: &Keys,
) -> Result<bool, Error> {
    if has_any_sparse_section(&update.h) {
        return Ok(false);
    }
    // Code section (ExeFS) must not be a CTR-Ex patch referencing a missing base
    if update
        .h
        .sections()
        .into_iter()
        .any(|s| s.start_block != 0 && s.is_partition_fs() && is_ctr_ex(s.encryption))
    {
        return Ok(false);
    }
    let Some(section) = update.h.romfs_section() else {
        return Ok(true);
    };
    if !is_ctr_ex(section.encryption) {
        return Ok(true);
    }
    let fs = &update.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    let patch = PatchInfo::parse(fs)?;
    if patch.indirect.size == 0
        || patch.indirect.size > MAX_TABLE
        || patch.indirect.offset.saturating_add(patch.indirect.size) > section.size()
    {
        return Ok(false);
    }
    let mut raw = vec![0u8; patch.indirect.size as usize];
    let table = match &update.body {
        Some(ncz) => {
            ncz.read_at(section.offset() + patch.indirect.offset, &mut raw)?;
            IndirectTable::parse(&patch.indirect.header, &raw)?
        }
        None => {
            let key = section_key(update_f, keys, &update.h, 2, update_ticket)?;
            let upper = section.upper_counter(&update.h);
            update_f.read_exact_at(
                &mut raw,
                update.r.offset + section.offset() + patch.indirect.offset,
            )?;
            IndirectTable::from_patch_info(&key, upper, section.offset(), &patch, &raw)?
        }
    };
    Ok(!table.entries().is_empty()
        && table
            .entries()
            .iter()
            .all(|e| e.source == IndirectSource::Update))
}

/// A full (non-CTR-Ex) update programme: a self-contained Program NCA in the update container that
/// replaces the whole RomFS without needing a base merge (or has no RomFS data section, e.g.
/// ANIMAL WELL).
fn full_update_program(
    ncas: &[NcaEntry],
    title: Option<u64>,
    cnmts: &[Cnmt],
    same_container: bool,
) -> Option<usize> {
    let listed_as_patch = |n: &NcaEntry| {
        content_id(&n.r.name).is_some_and(|id| {
            cnmts
                .iter()
                .any(|c| c.kind == 0x81 && c.contents.contains(&id))
        })
    };
    let mut best: Option<(usize, (u8, u8, u8, u64))> = None;
    for (i, n) in ncas.iter().enumerate() {
        if n.h.content != Content::Program {
            continue;
        }
        if title.is_some_and(|t| n.h.title_id != t) {
            continue;
        }
        let section = n.h.romfs_section();
        if section.is_some_and(|s| is_ctr_ex(s.encryption)) {
            continue;
        }
        let patch_flag = listed_as_patch(n);
        if same_container && !patch_flag {
            continue;
        }
        let score = (
            patch_flag as u8,
            section.is_some() as u8,
            n.h.generation,
            section.map(|s| s.size()).unwrap_or(n.r.size),
        );
        if best.map(|(_, b)| score > b).unwrap_or(true) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i)
}

/// The base programme an update patches: a Program of the same title listed by a base CNMT
/// (`kind 0x80`), else the plain (non-CTR-Ex) programme of that title with the lowest generation.
fn base_program(ncas: &[NcaEntry], title: u64, cnmts: &[Cnmt]) -> Option<usize> {
    let listed = |n: &NcaEntry| {
        content_id(&n.r.name).is_some_and(|id| {
            cnmts
                .iter()
                .any(|c| c.kind == 0x80 && c.title == title && c.contents.contains(&id))
        })
    };
    let mut best: Option<(usize, (u8, u64, i16))> = None;
    for (i, n) in ncas.iter().enumerate() {
        if n.h.content != Content::Program || n.h.title_id != title {
            continue;
        }
        if n.h.romfs_section().is_some_and(|s| is_ctr_ex(s.encryption)) {
            continue;
        }
        let score = (listed(n) as u8, n.r.size, -(n.h.generation as i16));
        if best.map(|(_, b)| score > b).unwrap_or(true) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i)
}

// ---- several applications in one container ------------------------------------------------------------------
//
// A collection dumped as one file (a "SuperNSP" such as METAL GEAR SOLID MASTER COLLECTION: 5
// applications, each with its base CNMT `0x80`, its update CNMT `0x81`, and some with a second
// programme `application + 1`) holds several games.  Every chooser above ranks programme NCAs by
// format facts alone (complete RomFS, generation, size), so on such a file it takes the largest
// complete programme of *any* title — measured: `010047F01AA10001` (10.88 GB), a sub-programme
// new in MGS3's update, reported "version unknown" — and `update_program` the largest CTR-Ex
// section of any title: that same sub-programme (its section is CTR-Ex, its indirect tree reads
// only from itself), whose id has no base, so no update was merged at all.  The rule here:
//
// * an application is what a base CNMT (`0x80`) lists: [`applications`] gives each one, its
//   programmes, its update's version and its name;
// * [`Options::title`] picks one: every chooser then only looks at programme NCAs **of that title
//   id**, and the update merged is that title's CTR-Ex programme, never another's;
// * with no title, a container whose CNMTs list **one** application reads that application's
//   programmes only (its sub-programmes `application + n` are never the programme built, nor the
//   update merged: the same measured failure on a single game holding base + update in one file);
//   one listing none reads as before (every programme); one that lists several builds
//   [`default_application_id`]: the application whose own
//   programme (base programme + its update programme, both of the application's id: never a
//   sub-programme) is the largest, ties to the lowest id.  The others are logged.
// * base and update in two files, no title: when the base file lists exactly one application,
//   that is the title (an update file holding several titles is then never paired across); else
//   an update file of one title names it, as before; only an update file of several titles falls
//   back to the default application.

/// The application ids the base CNMTs (`0x80`) list, sorted, each once.
fn application_ids(cnmts: &[Cnmt]) -> Vec<u64> {
    let mut v: Vec<u64> = cnmts
        .iter()
        .filter(|c| c.kind == 0x80)
        .map(|c| c.id)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The bytes of programme the application `app` brings: its base programme plus its own update
/// programme (both of title id `app`), the largest found in `srcs`.
fn application_weight(srcs: &[&Source], app: u64, cnmts: &[Cnmt]) -> u64 {
    let base = srcs
        .iter()
        .filter_map(|s| base_program(&s.ncas, app, cnmts).map(|i| s.ncas[i].r.size))
        .max()
        .unwrap_or(0);
    let update = srcs
        .iter()
        .filter_map(|s| update_program(&s.ncas, Some(app)).map(|i| s.ncas[i].r.size))
        .max()
        .unwrap_or(0);
    base.saturating_add(update)
}

/// The application built when none is named: the largest [`application_weight`], ties to the
/// lowest id.  `None` when no base CNMT lists one.
fn default_of(srcs: &[&Source], cnmts: &[Cnmt]) -> Option<u64> {
    application_ids(cnmts)
        .into_iter()
        .max_by_key(|&a| (application_weight(srcs, a, cnmts), std::cmp::Reverse(a)))
}

/// The title the choosers are restricted to: [`Options::title`] when given (checked against the
/// programme NCAs of `srcs`), else the default application of a container of several, else the one
/// application listed when a programme of its id is there, else `None` (no application: the
/// choosers see every programme, as they always have).
fn resolve_title(
    srcs: &[&Source],
    cnmts: &[Cnmt],
    opts: &Options<'_>,
) -> Result<Option<u64>, Error> {
    let held = |t: u64| {
        srcs.iter().any(|s| {
            s.ncas
                .iter()
                .any(|n| n.h.content == Content::Program && n.h.title_id == t)
        })
    };
    if let Some(t) = opts.title {
        if !held(t) {
            return Err(Error::NoSuchTitle {
                title: t,
                applications: application_ids(cnmts),
            });
        }
        opts.say(format!("extract: titre demandé {t:016X}"));
        return Ok(Some(t));
    }
    let apps = application_ids(cnmts);
    if apps.len() == 1 && held(apps[0]) {
        // one game: its own programmes only, never a sub-programme `application + n` (larger, or with the largest CTR-Ex section)
        return Ok(Some(apps[0]));
    }
    if apps.len() < 2 {
        return Ok(None);
    }
    let chosen = default_of(srcs, cnmts);
    if let Some(d) = chosen {
        opts.say(format!(
            "extract: conteneur de {} applications ({}) — sans titre demandé, {d:016X} est lue \
             (la plus grosse : programme de base + sa propre mise à jour) ; les autres se lisent \
             avec un titre (--title)",
            apps.len(),
            apps.iter()
                .map(|a| format!("{a:016X}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(chosen)
}

/// [`resolve_title`] for a base + update pair.  `same`: both are one file.  Two files and no
/// title: a base file that lists exactly one application names the title, so an update file of
/// several titles is never paired across; else an update file of one title names it (`None`: its
/// update programme is taken, and its base looked for by its title id, as always); only an update
/// file of several titles falls back to the default application.
fn resolve_merge_title(
    base_src: &Source,
    update_src: &Source,
    same: bool,
    base_cnmts: &[Cnmt],
    update_cnmts: &[Cnmt],
    opts: &Options<'_>,
) -> Result<Option<u64>, Error> {
    let cnmts: Vec<Cnmt> = base_cnmts.iter().chain(update_cnmts).cloned().collect();
    let srcs: Vec<&Source> = if same {
        vec![base_src]
    } else {
        vec![base_src, update_src]
    };
    if opts.title.is_none() && !same {
        let in_base = application_ids(base_cnmts);
        if in_base.len() == 1 {
            let t = in_base[0];
            if application_ids(&cnmts).len() >= 2 {
                opts.say(format!(
                    "extract: la base ne liste que l'application {t:016X} : sa mise à jour est \
                     cherchée pour ce titre seul"
                ));
            }
            return Ok(Some(t));
        }
        let mut in_update: Vec<u64> = update_cnmts
            .iter()
            .filter(|c| matches!(c.kind, 0x80 | 0x81))
            .map(|c| c.title)
            .collect();
        in_update.sort_unstable();
        in_update.dedup();
        if in_update.len() <= 1 {
            return Ok(None);
        }
    }
    resolve_title(&srcs, &cnmts, opts)
}

/// One programme NCA of an application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationProgram {
    /// Its header's title id: the application's, or `application + n` for a sub-programme.
    pub title_id: u64,
    pub nca: String,
    pub bytes: u64,
    pub generation: u8,
    /// Listed by the application's update CNMT (`0x81`), not by its base one.
    pub from_update: bool,
    /// Its RomFS section is CTR-Ex (an update's section): merged over the base programme of its
    /// title when the container holds one.  A sub-programme new in the update (no base of its id)
    /// is CTR-Ex too, and then reads alone.
    pub ctr_ex: bool,
}

/// One application of a container: what a base CNMT (`0x80`) lists, and what building it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub title_id: u64,
    /// The base CNMT's version.
    pub version: u32,
    /// The newest update CNMT (`0x81`) of this application in the container (`0x50000` = 5.0.0).
    pub update_version: Option<u32>,
    /// The control NACP's name (American English first), when the control NCA reads.
    pub name: Option<String>,
    /// Every programme NCA its CNMTs list (or carrying its id), in container order.
    pub programs: Vec<ApplicationProgram>,
    /// The base programme building it reads ([`Options::title`] = `title_id`), and the update
    /// programme merged over it, when the container holds them.
    pub base: Option<String>,
    pub update: Option<String>,
    /// The one read when no title is named ([`default_application_id`]).
    pub default: bool,
}

/// Inflate a raw deflate stream (RFC 1951); `Some` only when the stream reaches its final block
/// within `max_out` bytes of output. Mirrors `dm/tools/nacp.py` / `ibuilder-profile/src/nacp.rs`.
fn inflate_raw(input: &[u8], max_out: usize) -> Option<Vec<u8>> {
    struct Bits<'a> {
        d: &'a [u8],
        pos: usize,
        bit: u32,
        cnt: u32,
    }
    impl Bits<'_> {
        fn need(&mut self, n: u32) -> Option<u32> {
            while self.cnt < n {
                let b = *self.d.get(self.pos)? as u32;
                self.pos += 1;
                self.bit |= b << self.cnt;
                self.cnt += 8;
            }
            let v = self.bit & ((1u32 << n) - 1);
            self.bit >>= n;
            self.cnt -= n;
            Some(v)
        }
    }
    struct Huff {
        count: [u16; 16],
        symbol: Vec<u16>,
    }
    fn build(lengths: &[u8]) -> Option<Huff> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        let mut left: i32 = 1;
        for &n in &count[1..16] {
            left <<= 1;
            left -= n as i32;
            if left < 0 {
                return None;
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Some(Huff { count, symbol })
    }
    fn decode(b: &mut Bits, h: &Huff) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.need(1)? as i32;
            let count = h.count[len] as i32;
            if code - count < first {
                return h.symbol.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
    const LBASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEXT: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DBASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DEXT: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    fn codes(b: &mut Bits, out: &mut Vec<u8>, max: usize, lit: &Huff, dist: &Huff) -> Option<()> {
        loop {
            let sym = decode(b, lit)?;
            if sym < 256 {
                if out.len() >= max {
                    return None;
                }
                out.push(sym as u8);
            } else if sym == 256 {
                return Some(());
            } else {
                let s = (sym - 257) as usize;
                if s >= 29 {
                    return None;
                }
                let len = LBASE[s] as usize + b.need(LEXT[s] as u32)? as usize;
                let ds = decode(b, dist)? as usize;
                if ds >= 30 {
                    return None;
                }
                let d = DBASE[ds] as usize + b.need(DEXT[ds] as u32)? as usize;
                if d > out.len() || out.len() + len > max {
                    return None;
                }
                for _ in 0..len {
                    let c = out[out.len() - d];
                    out.push(c);
                }
            }
        }
    }

    let mut b = Bits {
        d: input,
        pos: 0,
        bit: 0,
        cnt: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = b.need(1)?;
        match b.need(2)? {
            0 => {
                b.bit = 0;
                b.cnt = 0;
                let len =
                    u16::from_le_bytes(input.get(b.pos..b.pos + 2)?.try_into().ok()?) as usize;
                let nlen =
                    u16::from_le_bytes(input.get(b.pos + 2..b.pos + 4)?.try_into().ok()?) as usize;
                if len != (!nlen & 0xffff) {
                    return None;
                }
                b.pos += 4;
                if out.len() + len > max_out {
                    return None;
                }
                out.extend_from_slice(input.get(b.pos..b.pos + len)?);
                b.pos += len;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                let lit = build(&l)?;
                let dist = build(&[5u8; 30])?;
                codes(&mut b, &mut out, max_out, &lit, &dist)?;
            }
            2 => {
                let nlen = b.need(5)? as usize + 257;
                let ndist = b.need(5)? as usize + 1;
                let ncode = b.need(4)? as usize + 4;
                if nlen > 286 || ndist > 30 {
                    return None;
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut lengths = [0u8; 320];
                for &o in ORDER.iter().take(ncode) {
                    lengths[o] = b.need(3)? as u8;
                }
                let lencode = build(&lengths[..19])?;
                let mut idx = 0;
                let mut ll = [0u8; 320];
                while idx < nlen + ndist {
                    let sym = decode(&mut b, &lencode)?;
                    if sym < 16 {
                        ll[idx] = sym as u8;
                        idx += 1;
                    } else {
                        let (val, rep) = match sym {
                            16 => {
                                if idx == 0 {
                                    return None;
                                }
                                (ll[idx - 1], 3 + b.need(2)? as usize)
                            }
                            17 => (0, 3 + b.need(3)? as usize),
                            _ => (0, 11 + b.need(7)? as usize),
                        };
                        if idx + rep > nlen + ndist {
                            return None;
                        }
                        ll[idx..idx + rep].fill(val);
                        idx += rep;
                    }
                }
                if ll[256] == 0 {
                    return None;
                }
                let lit = build(&ll[..nlen])?;
                let dist = build(&ll[nlen..nlen + ndist])?;
                codes(&mut b, &mut out, max_out, &lit, &dist)?;
            }
            _ => return None,
        }
        if last == 1 {
            return Some(out);
        }
    }
}

/// The name in a `control.nacp`: 16 entries of 0x300 bytes (name 0x200, publisher 0x100), or 32
/// entries when compressed with a u16 LE length + raw deflate inflating to 0x6000 bytes (newer
/// SDKs such as Super Mario Bros. Wonder 1.2.1), American English first, then the first non-empty.
pub fn nacp_name(nacp: &[u8]) -> Option<String> {
    let mut inflated = None;
    if nacp.len() >= 2 {
        let size = u16::from_le_bytes([nacp[0], nacp[1]]) as usize;
        if size > 0
            && size <= 0x2ffe
            && let Some(z) = inflate_raw(&nacp[2..(2 + size).min(nacp.len())], 0x6000 + 1)
            && z.len() == 0x6000
        {
            inflated = Some(z);
        }
    }
    let (table, count) = match inflated.as_deref() {
        Some(z) => (z, 32usize),
        None => (nacp, 16usize),
    };
    let name = |i: usize| {
        let e = table.get(i * 0x300..i * 0x300 + 0x200)?;
        let end = e.iter().position(|&b| b == 0).unwrap_or(e.len());
        let s = String::from_utf8_lossy(&e[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    (0..count).find_map(name)
}

/// One small file of a control NCA's RomFS (`control.nacp`), `None` when it is not there.
fn control_file(
    f: &File,
    keys: &Keys,
    nca: &NcaEntry,
    ticket: Option<Ticket>,
    opts: &Options<'_>,
    name: &str,
) -> Result<Option<Vec<u8>>, Error> {
    let facts = romfs_facts(f, nca, keys, ticket, opts)?;
    let image = &facts.image;
    let (from, to) = facts.tables;
    let want = to.saturating_sub(from);
    if !facts.complete || want == 0 || want > MAX_TABLE || to > image.len {
        return Ok(None);
    }
    let head = image.read_bytes(0, romfs::HEADER_LEN)?;
    let header = romfs::Header::parse(&head)?;
    let window = image.read_bytes(from, want as usize)?;
    let romfs = romfs::RomFs::from_tables(&header, &window, from)?;
    match romfs.find(name) {
        Some(e) if e.size <= MAX_SNIFF => Ok(Some(image.read_bytes(e.offset, e.size as usize)?)),
        _ => Ok(None),
    }
}

/// Every application a container's base CNMTs list, sorted by title id: its programmes, its
/// update's version, its name, and which one is read when no title is named.  Reads NCA headers,
/// the CNMTs and each application's control RomFS tables and `control.nacp` (a few KiB each), never
/// a programme's RomFS.  Empty when the container holds no base CNMT.
pub fn applications(c: &Opened, keys: &Keys, opts: &Options<'_>) -> Vec<Application> {
    let src = &c.src;
    let cnmts = read_cnmts(src, keys, opts);
    let apps = application_ids(&cnmts);
    let default = default_of(&[src], &cnmts);
    apps.iter()
        .map(|&app| {
            let base_metas: Vec<&Cnmt> = cnmts
                .iter()
                .filter(|m| m.kind == 0x80 && m.id == app)
                .collect();
            let patch_metas: Vec<&Cnmt> = cnmts
                .iter()
                .filter(|m| m.kind == 0x81 && m.title == app)
                .collect();
            let listed = |n: &NcaEntry, metas: &[&Cnmt]| {
                content_id(&n.r.name)
                    .is_some_and(|id| metas.iter().any(|m| m.contents.contains(&id)))
            };
            let programs = src
                .ncas
                .iter()
                .filter(|n| n.h.content == Content::Program)
                .filter_map(|n| {
                    let in_base = listed(n, &base_metas);
                    let in_update = listed(n, &patch_metas);
                    let by_id = content_id(&n.r.name)
                        .is_none_or(|id| !cnmts.iter().any(|m| m.contents.contains(&id)))
                        && n.h.title_id == app;
                    (in_base || in_update || by_id).then(|| ApplicationProgram {
                        title_id: n.h.title_id,
                        nca: n.r.name.clone(),
                        bytes: n.r.size,
                        generation: n.h.generation,
                        from_update: in_update && !in_base,
                        ctr_ex: n.h.romfs_section().is_some_and(|s| is_ctr_ex(s.encryption)),
                    })
                })
                .collect();
            let name = choose_control(&src.ncas, app, &[]).and_then(|i| {
                let n = &src.ncas[i];
                match control_file(&src.f, keys, n, src.ticket_for(n), opts, CONTROL_NACP) {
                    Ok(Some(nacp)) => nacp_name(&nacp),
                    Ok(None) => None,
                    Err(e) => {
                        opts.say(format!("extract: {}: control illisible ({e})", n.r.name));
                        None
                    }
                }
            });
            Application {
                title_id: app,
                version: base_metas.iter().map(|m| m.version).max().unwrap_or(0),
                update_version: patch_metas.iter().map(|m| m.version).max(),
                name,
                programs,
                base: base_program(&src.ncas, app, &cnmts).map(|i| src.ncas[i].r.name.clone()),
                update: update_program(&src.ncas, Some(app)).map(|i| src.ncas[i].r.name.clone()),
                default: default == Some(app),
            }
        })
        .collect()
}

/// The application [`extract_to_with`] and friends read from `c` when [`Options::title`] is
/// `None`: `None` for a container listing one application or none (they then read it as they
/// always have), else the largest one (see the section comment above).
pub fn default_application_id(c: &Opened, keys: &Keys, opts: &Options<'_>) -> Option<u64> {
    let cnmts = read_cnmts(&c.src, keys, opts);
    if application_ids(&cnmts).len() < 2 {
        return None;
    }
    default_of(&[&c.src], &cnmts)
}

/// A sibling program (`index > 0`) of a multi-program application (`tid == base_app + index`,
/// `(tid & !0xFFF) == base_app`), mirroring upstream `nxnative`'s `discover_sibling_programs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingProgram {
    /// Program index (`title_id - base_app`, in `1..=0xFFF`).
    pub index: u16,
    /// Full program title ID (`base_app + index`).
    pub title_id: u64,
    /// Present in the base container (or base CNMT).
    pub in_base: bool,
    /// Present in the update container (or update CNMT).
    pub in_update: bool,
}

/// Discover sibling programs (`index > 0`) of multi-program application `app` across `base` and
/// optional `update` containers (headers/CNMTs only; never extracts any RomFS).
///
/// Collects every `Content::Program` NCA whose `title_id != (app & !0xFFF)` and
/// `(title_id & !0xFFF) == (app & !0xFFF)`, returning entries sorted by `index`.
pub fn discover_sibling_programs(
    base: &Opened,
    update: Option<&Opened>,
    app: u64,
    keys: &Keys,
    opts: &Options<'_>,
) -> Vec<SiblingProgram> {
    let base_app = app & !0xFFF;
    let mut found: std::collections::BTreeMap<u16, SiblingProgram> =
        std::collections::BTreeMap::new();

    let base_cnmts = read_cnmts(&base.src, keys, opts);
    let base_metas: Vec<&Cnmt> = base_cnmts
        .iter()
        .filter(|m| m.kind == 0x80 && m.id == base_app)
        .collect();
    let base_patch_metas: Vec<&Cnmt> = base_cnmts
        .iter()
        .filter(|m| m.kind == 0x81 && m.title == base_app)
        .collect();
    let listed_in = |n: &NcaEntry, metas: &[&Cnmt]| {
        content_id(&n.r.name).is_some_and(|id| metas.iter().any(|m| m.contents.contains(&id)))
    };

    for n in &base.src.ncas {
        if n.h.content != Content::Program {
            continue;
        }
        let tid = n.h.title_id;
        if tid == base_app || (tid & !0xFFF) != base_app {
            continue;
        }
        let idx = (tid - base_app) as u16;
        let entry = found.entry(idx).or_insert(SiblingProgram {
            index: idx,
            title_id: tid,
            in_base: false,
            in_update: false,
        });
        let in_patch_cnmt = listed_in(n, &base_patch_metas);
        let in_base_cnmt = listed_in(n, &base_metas);
        if in_base_cnmt
            || (!in_patch_cnmt && !n.h.romfs_section().is_some_and(|s| is_ctr_ex(s.encryption)))
        {
            entry.in_base = true;
        }
        if in_patch_cnmt
            || (update.is_none() && n.h.romfs_section().is_some_and(|s| is_ctr_ex(s.encryption)))
        {
            entry.in_update = true;
        }
    }

    if let Some(upd) = update {
        for n in &upd.src.ncas {
            if n.h.content != Content::Program {
                continue;
            }
            let tid = n.h.title_id;
            if tid == base_app || (tid & !0xFFF) != base_app {
                continue;
            }
            let idx = (tid - base_app) as u16;
            let entry = found.entry(idx).or_insert(SiblingProgram {
                index: idx,
                title_id: tid,
                in_base: false,
                in_update: false,
            });
            entry.in_update = true;
        }
    }

    found.into_values().collect()
}

/// Parse `nx_extract --list` output lines (`(base|update) Program <16hex>`) into sibling programs
/// for application `app` (matching upstream `parse_program_list`).
pub fn parse_program_list(text: &str, app: u64) -> Vec<SiblingProgram> {
    let base_app = app & !0xFFF;
    let mut found: std::collections::BTreeMap<u16, SiblingProgram> =
        std::collections::BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(where_), Some("Program"), Some(hex_tid), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !matches!(where_, "base" | "update") || hex_tid.len() != 16 {
            continue;
        }
        let Ok(tid) = u64::from_str_radix(hex_tid, 16) else {
            continue;
        };
        if tid == base_app || (tid & !0xFFF) != base_app {
            continue;
        }
        let idx = (tid - base_app) as u16;
        let entry = found.entry(idx).or_insert(SiblingProgram {
            index: idx,
            title_id: tid,
            in_base: false,
            in_update: false,
        });
        if where_ == "base" {
            entry.in_base = true;
        } else {
            entry.in_update = true;
        }
    }
    found.into_values().collect()
}

/// The logical (base + update) RomFS into `<out>/RomFS.img`.
fn write_merged_romfs(
    nca: &NcaEntry,
    merged: &Merged<'_>,
    out: &Path,
    report: &mut Report,
    opts: &Options<'_>,
) -> Result<(), Error> {
    let path = out.join(ROMFS_IMG);
    let bytes = write_streamed(&path, |w| merged.copy_range(0, merged.len(), w))?;
    report.romfs = Some(Written {
        name: ROMFS_IMG.into(),
        bytes,
    });
    report.romfs_compressed = merged.compressed();
    report.compression = merged.compression_read();
    opts.say(format!(
        "extract: {ROMFS_IMG} — {bytes} octets, fusion {} + {} ({} plages : {} depuis la base, {} depuis la mise à jour)",
        report.merge.as_ref().map(|m| m.base.as_str()).unwrap_or("?"),
        nca.r.name,
        merged.table.entries().len(),
        gigabytes(merged.table.bytes(IndirectSource::Base)),
        gigabytes(merged.table.bytes(IndirectSource::Update)),
    ));
    Ok(())
}

/// The icon the chain uses: the American English one, else any `icon_*.dat`, else `/icon.jpg`.
fn pick_icon(entries: &[romfs::Entry]) -> Option<&romfs::Entry> {
    let base = |e: &romfs::Entry| e.path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    entries
        .iter()
        .find(|e| base(e) == "icon_americanenglish.dat")
        .or_else(|| {
            entries
                .iter()
                .find(|e| base(e).starts_with("icon_") && base(e).ends_with(".dat"))
        })
        .or_else(|| entries.iter().find(|e| base(e) == "icon.jpg"))
}

/// The control NCA's RomFS into `<out>/control.nacp` and `<out>/icon.jpg`.
fn write_control(
    f: &File,
    keys: &Keys,
    nca: &NcaEntry,
    ticket: Option<Ticket>,
    out: &Path,
    report: &mut Report,
    opts: &Options<'_>,
) -> Result<(), Error> {
    let facts = romfs_facts(f, nca, keys, ticket, opts)?;
    if !facts.complete {
        return Err(Error::Bad(format!(
            "{}: RomFS du control non contenu dans sa section",
            nca.r.name
        )));
    }
    let image = &facts.image;
    let head = image.read_bytes(0, romfs::HEADER_LEN)?;
    let header = romfs::Header::parse(&head)?;
    let (from, to) = facts.tables;
    let want = to.saturating_sub(from);
    if want == 0 || want > MAX_TABLE || to > image.len {
        return Err(Error::Bad(format!(
            "{}: tables RomFS du control hors limites",
            nca.r.name
        )));
    }
    let window = image.read_bytes(from, want as usize)?;
    let romfs = romfs::RomFs::from_tables(&header, &window, from)?;

    match romfs.find("control.nacp") {
        Some(e) => {
            let bytes = write_streamed(&out.join(CONTROL_NACP), |w| {
                image.copy_range(e.offset, e.size, w)
            })?;
            opts.say(format!("extract: control.nacp — {bytes} octets"));
            report.control_nacp = Some(bytes);
        }
        None => {
            opts.say("extract: control.nacp absent du control NCA");
            remove_if_present(&out.join(CONTROL_NACP));
        }
    }
    match pick_icon(&romfs.entries) {
        Some(e) => {
            let bytes = write_streamed(&out.join(ICON), |w| image.copy_range(e.offset, e.size, w))?;
            opts.say(format!(
                "extract: icon.jpg — {bytes} octets (depuis {})",
                e.path
            ));
            report.icon = Some(bytes);
        }
        None => {
            opts.say("extract: aucune icône dans le control NCA");
            remove_if_present(&out.join(ICON));
        }
    }
    Ok(())
}

/// Recomputes a single RomFS image's IVFC hash chain when `opts.verify_ivfc` is set.
/// If `opts.allow_damaged` is set, hash-check mismatches are logged and recorded in `damaged`
/// instead of aborting extraction (`nx_extract --allow-damaged`).
fn verify_image_ivfc(
    nca: &NcaEntry,
    facts: &RomFacts<'_>,
    opts: &Options<'_>,
    damaged: &mut Vec<String>,
) -> Result<Option<romfs::IvfcReport>, Error> {
    if !opts.verify_ivfc {
        return Ok(None);
    }
    let section = nca
        .h
        .romfs_section()
        .ok_or_else(|| Error::NoRomFs(nca.r.name.clone()))?;
    let fs = &nca.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    let ivfc = romfs::Ivfc::parse(&fs[0x8..0x8 + romfs::IVFC_SUPERBLOCK_LEN])
        .ok_or_else(|| Error::Bad(format!("{}: section sans superbloc IVFC", nca.r.name)))?;
    let mut read = |off: u64, buf: &mut [u8]| {
        facts
            .image
            .copy_section(off, buf.len() as u64, &mut &mut buf[..])
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    match romfs::verify_ivfc(&ivfc, &mut read) {
        Ok(report) if report.master_ok => Ok(Some(report)),
        Ok(_) => {
            let msg = "IVFC: le hash maître recalculé diffère de celui du fs-header".to_string();
            if opts.allow_damaged {
                opts.say(format!(
                    "extract: RomFS endommagé toléré (--allow-damaged) : {msg}"
                ));
                damaged.push(format!("RomFS ({}): {msg}", nca.r.name));
                Ok(None)
            } else {
                Err(Error::Bad(msg))
            }
        }
        Err(msg) => {
            if opts.allow_damaged {
                opts.say(format!(
                    "extract: RomFS endommagé toléré (--allow-damaged) : {msg}"
                ));
                damaged.push(format!("RomFS ({}): {msg}", nca.r.name));
                Ok(None)
            } else {
                Err(Error::Bad(msg))
            }
        }
    }
}

/// Writes every file of a RomFS `Image` into `dst` (for offline HTML manual extraction).
fn extract_romfs_dir_from_image(
    nca: &NcaEntry,
    facts: &RomFacts<'_>,
    dst: &Path,
) -> Result<usize, Error> {
    if !facts.complete {
        return Err(Error::Bad(format!(
            "{}: RomFS non contenu dans sa section",
            nca.r.name
        )));
    }
    let image = &facts.image;
    let head = image.read_bytes(0, romfs::HEADER_LEN)?;
    let header = romfs::Header::parse(&head)?;
    let (from, to) = facts.tables;
    let want = to.saturating_sub(from);
    if want == 0 || want > MAX_TABLE || to > image.len {
        return Err(Error::Bad(format!(
            "{}: tables RomFS hors limites",
            nca.r.name
        )));
    }
    let window = image.read_bytes(from, want as usize)?;
    let romfs = romfs::RomFs::from_tables(&header, &window, from)?;
    fs::create_dir_all(dst)?;
    let mut count = 0usize;
    for entry in &romfs.entries {
        let rel = sanitize_romfs_rel(&entry.path)?;
        let target = dst.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        write_streamed(&target, |w| image.copy_range(entry.offset, entry.size, w))?;
        count += 1;
    }
    Ok(count)
}

/// Writes every file of a `Merged` RomFS into `dst` (for patched offline HTML manual NCAs).
fn extract_romfs_dir_from_merged(
    nca: &NcaEntry,
    merged: &Merged<'_>,
    dst: &Path,
) -> Result<usize, Error> {
    let head = merged.read_bytes(0, romfs::HEADER_LEN)?;
    let header = romfs::Header::parse(&head)?;
    let (from, to) = header.tables();
    let want = to.saturating_sub(from);
    if want == 0 || want > MAX_TABLE || to > merged.len() {
        return Err(Error::Bad(format!(
            "{}: tables RomFS fusionnées hors limites",
            nca.r.name
        )));
    }
    let window = merged.read_bytes(from, want as usize)?;
    let romfs = romfs::RomFs::from_tables(&header, &window, from)?;
    fs::create_dir_all(dst)?;
    let mut count = 0usize;
    for entry in &romfs.entries {
        let rel = sanitize_romfs_rel(&entry.path)?;
        let target = dst.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        write_streamed(&target, |w| merged.copy_range(entry.offset, entry.size, w))?;
        count += 1;
    }
    Ok(count)
}

fn sanitize_romfs_rel(path: &str) -> Result<PathBuf, Error> {
    let trimmed = path.trim_start_matches('/');
    let mut out = PathBuf::new();
    for comp in trimmed.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." || comp.contains('\\') {
            return Err(Error::Bad(format!("chemin RomFS invalide: {path:?}")));
        }
        out.push(comp);
    }
    if out.as_os_str().is_empty() {
        return Err(Error::Bad(format!("chemin RomFS vide: {path:?}")));
    }
    Ok(out)
}

fn cnmt_content_type(cnmts: &[Cnmt], nca_name: &str) -> Option<u8> {
    let cid = content_id(nca_name)?;
    cnmts
        .iter()
        .flat_map(|c| c.content_types.iter())
        .find_map(|(id, t)| (*id == cid).then_some(*t))
}

fn is_manual_patch(nca: &NcaEntry) -> bool {
    nca.h.romfs_section().is_some_and(|s| {
        matches!(
            s.encryption_type(),
            EncryptionType::AesCtrEx | EncryptionType::AesCtrExSkipLayerHash
        )
    })
}

/// Offline HTML manual extraction (`nx_extract/Program.cs::ExtractHtml`): extracts `Content::Manual`
/// (HtmlDocument / LegalInformation) NCAs for `title_id` into `<out_dir>/html/html<n>/`, updates
/// first, matching patch Manual NCAs against base Manual NCAs of the same CNMT content type.
#[allow(clippy::too_many_arguments)]
fn extract_html_ncas(
    base_src: &Source,
    update_src: Option<&Source>,
    same_container: bool,
    title_id: u64,
    cnmts: &[Cnmt],
    keys: &Keys,
    out_dir: &Path,
    report: &mut Report,
    opts: &Options<'_>,
) -> Result<(), Error> {
    let patch_cids: Vec<[u8; 16]> = cnmts
        .iter()
        .filter(|c| c.kind == 0x81)
        .flat_map(|c| c.contents.iter().copied())
        .collect();
    let is_listed_in_patch =
        |n: &NcaEntry| content_id(&n.r.name).is_some_and(|cid| patch_cids.contains(&cid));

    let updates: Vec<&NcaEntry> = match update_src {
        Some(upd) => upd
            .ncas
            .iter()
            .filter(|n| {
                n.h.content == Content::Manual
                    && n.h.title_id == title_id
                    && (!same_container || is_manual_patch(n) || is_listed_in_patch(n))
            })
            .collect(),
        None => Vec::new(),
    };
    let bases: Vec<&NcaEntry> = base_src
        .ncas
        .iter()
        .filter(|n| {
            n.h.content == Content::Manual
                && n.h.title_id == title_id
                && !is_manual_patch(n)
                && !(same_container && update_src.is_some() && is_listed_in_patch(n))
        })
        .collect();

    let html_root = out_dir.join(HTML_DIR);
    let mut k = 0usize;
    let mut patched_bases: Vec<usize> = Vec::new();
    let mut created: Vec<PathBuf> = Vec::new();

    if let Some(upd_src) = update_src {
        for u in &updates {
            let dst = html_root.join(format!("html{k}"));
            if !is_manual_patch(u) {
                let facts = romfs_facts(&upd_src.f, u, keys, upd_src.ticket_for(u), opts)?;
                verify_image_ivfc(u, &facts, opts, &mut report.damaged)?;
                let files = extract_romfs_dir_from_image(u, &facts, &dst)?;
                opts.say(format!(
                    "extract: {} ({} — {files} fichiers)",
                    dst.display(),
                    u.r.name
                ));
                created.push(dst);
                k += 1;
            } else {
                let ut = cnmt_content_type(cnmts, &u.r.name);
                let mut matched = false;
                for (bi, b) in bases.iter().enumerate() {
                    if let (Some(ut), Some(bt)) = (ut, cnmt_content_type(cnmts, &b.r.name))
                        && ut != bt
                    {
                        continue;
                    }
                    let merged = match open_merge(
                        &base_src.f,
                        b,
                        base_src.ticket_for(b),
                        &upd_src.f,
                        u,
                        upd_src.ticket_for(u),
                        keys,
                        opts,
                    ) {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    if opts.verify_ivfc
                        && let Some(sec) = u.h.romfs_section()
                    {
                        let fs = &u.h.raw[FS_HEADER_AT + sec.index * FS_HEADER_STRIDE..]
                            [..FS_HEADER_LEN];
                        if let Some(ivfc) =
                            romfs::Ivfc::parse(&fs[0x8..0x8 + romfs::IVFC_SUPERBLOCK_LEN])
                        {
                            let mut read = |off: u64, buf: &mut [u8]| {
                                merged.read_virtual(off, buf).map_err(|e| e.to_string())
                            };
                            match romfs::verify_ivfc(&ivfc, &mut read) {
                                Ok(r) if r.master_ok => {}
                                Ok(_) | Err(_) if !opts.allow_damaged => continue,
                                Ok(_) | Err(_) => {}
                            }
                        }
                    }
                    match extract_romfs_dir_from_merged(u, &merged, &dst) {
                        Ok(files) => {
                            opts.say(format!(
                                "extract: {}: patch de {} ({files} fichiers)",
                                dst.display(),
                                b.r.name
                            ));
                            patched_bases.push(bi);
                            created.push(dst);
                            k += 1;
                            matched = true;
                            break;
                        }
                        Err(_) => {
                            let _ = fs::remove_dir_all(&dst);
                        }
                    }
                }
                if !matched {
                    opts.say(format!(
                        "extract: la NCA HtmlDocument {} de la mise à jour ne correspond à aucune base",
                        u.r.name
                    ));
                }
            }
        }
    }

    let mut missing_sparse = false;
    for (bi, b) in bases.iter().enumerate() {
        if has_any_sparse_section(&b.h) && !patched_bases.contains(&bi) {
            opts.say(format!(
                "extract: NCA HtmlDocument sparse de la base {} ({} octets) sans patch de mise à jour",
                b.r.name, b.r.size
            ));
            missing_sparse = true;
        }
    }
    if missing_sparse {
        for dst in &created {
            let _ = fs::remove_dir_all(dst);
        }
        return Err(Error::Bad(
            "une NCA HtmlDocument sparse de la base nécessite sa mise à jour".into(),
        ));
    }

    for (bi, b) in bases.iter().enumerate() {
        if patched_bases.contains(&bi) {
            continue;
        }
        if has_any_sparse_section(&b.h) {
            opts.say(format!(
                "extract: NCA HtmlDocument sparse {} ignorée en lecture seule (lue via le patch)",
                b.r.name
            ));
            continue;
        }
        let dst = html_root.join(format!("html{k}"));
        let facts = romfs_facts(&base_src.f, b, keys, base_src.ticket_for(b), opts)?;
        verify_image_ivfc(b, &facts, opts, &mut report.damaged)?;
        let files = extract_romfs_dir_from_image(b, &facts, &dst)?;
        opts.say(format!(
            "extract: {} ({} — {files} fichiers)",
            dst.display(),
            b.r.name
        ));
        k += 1;
    }

    report.html_ncas = k;
    opts.say(format!("extract: {k} NCA(s) HtmlDocument"));
    Ok(())
}

// ---- the entry point -----------------------------------------------------------------------------------------

/// `.nsp`/`.xci` -> `out_dir` in the `extract/` layout, quietly.
pub fn extract_to(container: &Path, keys: &Keys, out_dir: &Path) -> Result<Report, Error> {
    extract_to_with(container, keys, out_dir, &Options::default())
}

/// The same, logging every decision through `opts.say`.
pub fn extract_to_with(
    container: &Path,
    keys: &Keys,
    out_dir: &Path,
    opts: &Options<'_>,
) -> Result<Report, Error> {
    let src = open_source(container, keys, opts)?;
    let cnmts = read_cnmts(&src, keys, opts);
    let title = resolve_title(&[&src], &cnmts, opts)?;

    let (program_index, candidates, facts) = choose_program(&src, keys, opts, title)?;
    let program = &src.ncas[program_index];
    // The version of the programme actually written: the CNMT that lists this NCA.
    let version = program_version(&cnmts, program);
    opts.say(match version {
        Some(v) => format!(
            "extract: version du programme {:016X} : {}.{}.{}",
            program.h.title_id,
            v >> 16,
            (v >> 8) & 0xFF,
            v & 0xFF
        ),
        None => format!(
            "extract: version du programme {:016X} inconnue (aucun CNMT du conteneur ne le liste)",
            program.h.title_id
        ),
    });
    match &facts {
        Some(facts) => opts.say(format!(
            "extract: programme {} retenu — gen {}, ExeFS + RomFS.img de {}{}",
            program.r.name,
            program.h.generation,
            gigabytes(facts.image.len),
            if facts.image.compressed() {
                " (stocké LZ4)"
            } else {
                ""
            }
        )),
        None => opts.say(format!(
            "extract: programme {} retenu — gen {}, ExeFS seul (aucune section RomFS)",
            program.r.name, program.h.generation
        )),
    }

    fs::create_dir_all(out_dir)?;
    let mut report = Report {
        kind: src.kind,
        title_id: program.h.title_id,
        version,
        program: program.r.name.clone(),
        program_generation: program.h.generation,
        candidates,
        ..Report::default()
    };

    write_exefs(
        &src.f,
        keys,
        program,
        src.ticket_for(program),
        out_dir,
        &mut report,
        opts,
    )?;
    if opts.skip_romfs {
        if let Some(facts) = &facts {
            opts.say(format!(
                "extract: {ROMFS_IMG} non écrit (demandé) — {} de RomFS laissés dans {}",
                gigabytes(facts.image.len),
                program.r.name
            ));
        } else {
            report.no_romfs = true;
            opts.say(format!(
                "extract: {ROMFS_IMG} non écrit (demandé) — {} n'a pas de section RomFS",
                program.r.name
            ));
        }
    } else if let Some(facts) = &facts {
        report.ivfc = verify_image_ivfc(program, facts, opts, &mut report.damaged)?;
        write_romfs(program, facts, out_dir, &mut report, opts)?;
    } else {
        report.no_romfs = true;
        write_empty_romfs(program, out_dir, &mut report, opts)?;
    }

    // Clear any previous game's icon / control.nacp before attempting extraction so an unreadable
    // control NCA never leaves stale metadata from another build behind (C2-G-2.11).
    remove_if_present(&out_dir.join(CONTROL_NACP));
    remove_if_present(&out_dir.join(ICON));
    match choose_control(&src.ncas, program.h.title_id, &[]) {
        Some(i) => {
            let control = &src.ncas[i];
            opts.say(format!(
                "extract: control {} — gen {}",
                control.r.name, control.h.generation
            ));
            report.control = Some(control.r.name.clone());
            if let Err(e) = write_control(
                &src.f,
                keys,
                control,
                src.ticket_for(control),
                out_dir,
                &mut report,
                opts,
            ) {
                // Control data is a nicety (a name and a cover): the game's own files are what the
                // chain needs, so a control NCA that will not read is reported, not fatal.
                opts.say(format!("extract: control non extrait ({e})"));
            }
        }
        None => {
            opts.say("extract: aucune NCA control");
            remove_if_present(&out_dir.join(CONTROL_NACP));
            remove_if_present(&out_dir.join(ICON));
        }
    }
    if opts.extract_html {
        extract_html_ncas(
            &src,
            None,
            false,
            program.h.title_id,
            &cnmts,
            keys,
            out_dir,
            &mut report,
            opts,
        )?;
    }
    Ok(report)
}

/// `base_container` + `update_container` -> `out_dir`, with the RomFS **merged**: the update's
/// `PatchInfo.indirect` tree decides, range by range, whether bytes come from the base NCA or from
/// the update section.  Base and update may live in the same file (a SuperXCI), in which case pass
/// the same path twice.
pub fn extract_with_update(
    base_container: &Path,
    update_container: &Path,
    keys: &Keys,
    out_dir: &Path,
) -> Result<Report, Error> {
    extract_with_update_with(
        base_container,
        update_container,
        keys,
        out_dir,
        &Options::default(),
    )
}

/// Returns `true` when `container` holds an embedded update program NCA (e.g. a SuperXCI).
pub fn has_embedded_update(container: &Path, keys: &Keys) -> bool {
    has_embedded_update_for(container, keys, None)
}

/// [`has_embedded_update`] for the title [`Options::title`] would read: `title`, or with `None` the
/// default application of a container of several (a container of one reads as before).  `true`
/// when that title's CTR-Ex update and its base programme are both in `container`.
pub fn has_embedded_update_for(container: &Path, keys: &Keys, title: Option<u64>) -> bool {
    let opts = Options::default().for_title(title);
    let Ok(src) = open_source(container, keys, &opts) else {
        return false;
    };
    let cnmts = read_cnmts(&src, keys, &opts);
    let Ok(title) = resolve_title(&[&src], &cnmts, &opts) else {
        return false;
    };
    let Some(upd_idx) = update_program(&src.ncas, title) else {
        return false;
    };
    base_program(&src.ncas, src.ncas[upd_idx].h.title_id, &cnmts).is_some()
}

/// The same, logging every decision through `opts.say`.
pub fn extract_with_update_with(
    base_container: &Path,
    update_container: &Path,
    keys: &Keys,
    out_dir: &Path,
    opts: &Options<'_>,
) -> Result<Report, Error> {
    let base_src = open_source(base_container, keys, opts)?;
    let update_src = open_source(update_container, keys, opts)?;
    let base_cnmts = read_cnmts(&base_src, keys, opts);
    let update_cnmts = read_cnmts(&update_src, keys, opts);
    let title = resolve_merge_title(
        &base_src,
        &update_src,
        base_container == update_container,
        &base_cnmts,
        &update_cnmts,
        opts,
    )?;
    let cnmts: Vec<Cnmt> = base_cnmts.into_iter().chain(update_cnmts).collect();

    let Some(update_index) = update_program(&update_src.ncas, title) else {
        if let Some(full_idx) = full_update_program(
            &update_src.ncas,
            title,
            &cnmts,
            base_container == update_container,
        ) {
            let update = &update_src.ncas[full_idx];
            let facts = if update.h.romfs_section().is_some() {
                Some(romfs_facts(
                    &update_src.f,
                    update,
                    keys,
                    update_src.ticket_for(update),
                    opts,
                )?)
            } else {
                None
            };
            let version = program_version(&cnmts, update);
            match &facts {
                Some(facts) => opts.say(format!(
                    "extract: mise à jour complète {} (RomFS autonome de {}, sans fusion CTR-Ex)",
                    update.r.name,
                    gigabytes(facts.image.len),
                )),
                None => opts.say(format!(
                    "extract: mise à jour complète {} (programme sans section RomFS)",
                    update.r.name,
                )),
            }
            fs::create_dir_all(out_dir)?;
            let mut report = Report {
                kind: update_src.kind,
                title_id: update.h.title_id,
                version,
                program: update.r.name.clone(),
                program_generation: update.h.generation,
                ..Report::default()
            };
            write_exefs(
                &update_src.f,
                keys,
                update,
                update_src.ticket_for(update),
                out_dir,
                &mut report,
                opts,
            )?;
            if opts.skip_romfs {
                if let Some(facts) = &facts {
                    opts.say(format!(
                        "extract: {ROMFS_IMG} non écrit (demandé) — {} de RomFS laissés dans {}",
                        gigabytes(facts.image.len),
                        update.r.name
                    ));
                } else {
                    report.no_romfs = true;
                }
            } else if let Some(facts) = &facts {
                report.ivfc = verify_image_ivfc(update, facts, opts, &mut report.damaged)?;
                write_romfs(update, facts, out_dir, &mut report, opts)?;
            } else {
                report.no_romfs = true;
                write_empty_romfs(update, out_dir, &mut report, opts)?;
            }
            let update_id = content_id(&update.r.name);
            let listed: Vec<[u8; 16]> = cnmts
                .iter()
                .filter(|c| c.kind == 0x81 && update_id.is_some_and(|id| c.contents.contains(&id)))
                .flat_map(|c| c.contents.iter().copied())
                .collect();
            remove_if_present(&out_dir.join(CONTROL_NACP));
            remove_if_present(&out_dir.join(ICON));
            match choose_control(&update_src.ncas, update.h.title_id, &listed) {
                Some(i) => {
                    let control = &update_src.ncas[i];
                    report.control = Some(control.r.name.clone());
                    if let Err(e) = write_control(
                        &update_src.f,
                        keys,
                        control,
                        update_src.ticket_for(control),
                        out_dir,
                        &mut report,
                        opts,
                    ) {
                        opts.say(format!("extract: control non extrait ({e})"));
                    }
                }
                None => {
                    remove_if_present(&out_dir.join(CONTROL_NACP));
                    remove_if_present(&out_dir.join(ICON));
                }
            }
            if opts.extract_html {
                extract_html_ncas(
                    &base_src,
                    Some(&update_src),
                    base_container == update_container,
                    update.h.title_id,
                    &cnmts,
                    keys,
                    out_dir,
                    &mut report,
                    opts,
                )?;
            }
            return Ok(report);
        }
        return Err(Error::Unsupported(format!(
            "{}: aucune NCA programme à RomFS CTR-Ex (mise à jour) à fusionner{}",
            update_container.display(),
            title
                .map(|t| format!(" pour le titre {t:016X}"))
                .unwrap_or_default()
        )));
    };
    let update = &update_src.ncas[update_index];
    opts.say(format!(
        "extract: mise à jour {} — gen {}, section RomFS CTR-Ex",
        update.r.name, update.h.generation
    ));

    // The base programme may sit in either container: a SuperXCI holds both.
    // An update can also add a standalone program (XCOM 2 Collection: War of the Chosen) whose
    // BKTR indirect table references only the update's own storage (`is_self_contained_patch`).
    let from_base_container = match base_program(&base_src.ncas, update.h.title_id, &cnmts) {
        Some(i) => Some((&base_src, i, base_container, false)),
        None => match base_program(&update_src.ncas, update.h.title_id, &cnmts) {
            Some(i) => Some((&update_src, i, update_container, false)),
            None if is_self_contained_patch(
                &update_src.f,
                update,
                update_src.ticket_for(update),
                keys,
            )? =>
            {
                opts.say(format!(
                    "extract: programme autonome ajouté par la mise à jour {:016X} ({}) — toutes les \
                     plages indirectes pointent vers la mise à jour",
                    update.h.title_id, update.r.name
                ));
                Some((&update_src, update_index, update_container, true))
            }
            None => None,
        },
    };
    let Some((base_src, base_index, base_from, self_contained_update)) = from_base_container else {
        return Err(Error::Bad(format!(
            "aucune NCA programme de base pour le titre {:016X} dans {} ni dans {}",
            update.h.title_id,
            base_container.display(),
            update_container.display()
        )));
    };
    let base = &base_src.ncas[base_index];
    if !self_contained_update {
        opts.say(format!(
            "extract: base {} — gen {}, {} (depuis {})",
            base.r.name,
            base.h.generation,
            gigabytes(base.r.size),
            base_from.display()
        ));
    }

    // Code-only update fallback (Pokémon Legends: Z-A 1.0.1): update's RomFS is an AesCtrEx patch
    // with an empty AES-CTR-Ex table and the exact same IVFC hash data as the base. Read the base
    // RomFS directly while taking ExeFS and control from the update.
    if !self_contained_update && patch_keeps_data(&base.h, &update.h) {
        opts.say(
            "extract: la section RomFS de la mise à jour est un patch sans changement (table \
             AES-CTR-Ex vide, même hash IVFC que la base) : lecture directe du RomFS de base",
        );
        let facts = romfs_facts(&base_src.f, base, keys, base_src.ticket_for(base), opts)?;
        let mut damaged_notes = Vec::new();
        let ivfc_report = verify_image_ivfc(base, &facts, opts, &mut damaged_notes)?;
        let version = program_version(&cnmts, update);
        fs::create_dir_all(out_dir)?;
        let mut report = Report {
            kind: update_src.kind,
            title_id: update.h.title_id,
            version,
            program: update.r.name.clone(),
            program_generation: update.h.generation,
            ivfc: ivfc_report,
            damaged: damaged_notes,
            ..Report::default()
        };
        write_exefs(
            &update_src.f,
            keys,
            update,
            update_src.ticket_for(update),
            out_dir,
            &mut report,
            opts,
        )?;
        if opts.skip_romfs {
            opts.say(format!(
                "extract: {ROMFS_IMG} non écrit (demandé) — {} de RomFS laissés dans {}",
                gigabytes(facts.image.len),
                base.r.name
            ));
        } else {
            write_romfs(base, &facts, out_dir, &mut report, opts)?;
        }
        let update_id = content_id(&update.r.name);
        let listed: Vec<[u8; 16]> = cnmts
            .iter()
            .filter(|c| c.kind == 0x81 && update_id.is_some_and(|id| c.contents.contains(&id)))
            .flat_map(|c| c.contents.iter().copied())
            .collect();
        match choose_control(&update_src.ncas, update.h.title_id, &listed) {
            Some(i) => {
                let control = &update_src.ncas[i];
                report.control = Some(control.r.name.clone());
                if let Err(e) = write_control(
                    &update_src.f,
                    keys,
                    control,
                    update_src.ticket_for(control),
                    out_dir,
                    &mut report,
                    opts,
                ) {
                    opts.say(format!("extract: control non extrait ({e})"));
                }
            }
            None => {
                remove_if_present(&out_dir.join(CONTROL_NACP));
                remove_if_present(&out_dir.join(ICON));
            }
        }
        if opts.extract_html {
            extract_html_ncas(
                base_src,
                Some(&update_src),
                base_container == update_container,
                update.h.title_id,
                &cnmts,
                keys,
                out_dir,
                &mut report,
                opts,
            )?;
        }
        return Ok(report);
    }

    let merged = open_merge(
        &base_src.f,
        base,
        base_src.ticket_for(base),
        &update_src.f,
        update,
        update_src.ticket_for(update),
        keys,
        opts,
    )?;
    let head = merged.read_bytes(0, romfs::HEADER_LEN)?;
    let header = romfs::Header::parse(&head)?;
    opts.say(format!(
        "extract: image fusionnée de {} octets — tables dir-meta 0x{:x}, file-meta 0x{:x}, données 0x{:x}",
        merged.len(),
        header.dir_meta.0,
        header.file_meta.0,
        header.data
    ));

    // Strong check, only when asked: recompute the IVFC chain over the **virtual section** (hash
    // tables included) from the bytes the merge serves — sparse base buckets and CTR-Ex update
    // ranges alike — and compare the result with the master hash the update's FS header stores.
    // This is what proves the sparse `virt`/`phys` offsets and the CTR counters: a wrong one of
    // either turns 52 MB of base bytes into noise and the chain fails at the first base block.
    let mut damaged_notes = Vec::new();
    let ivfc_report = if opts.verify_ivfc {
        let section = update
            .h
            .romfs_section()
            .ok_or_else(|| Error::NoRomFs(update.r.name.clone()))?;
        let fs = &update.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
        let ivfc = romfs::Ivfc::parse(&fs[0x8..0x8 + romfs::IVFC_SUPERBLOCK_LEN])
            .ok_or_else(|| Error::Bad(format!("{}: section sans superbloc IVFC", update.r.name)))?;
        let mut read =
            |off: u64, buf: &mut [u8]| merged.read_virtual(off, buf).map_err(|e| e.to_string());
        match romfs::verify_ivfc(&ivfc, &mut read) {
            Ok(report) => {
                let master: String = report.master.iter().map(|b| format!("{b:02x}")).collect();
                opts.say(format!(
                    "extract: IVFC — {} niveaux, {} blocs hachés, 0x{:x} octets de données, master {}{}",
                    report.levels,
                    report.blocks,
                    report.data_len,
                    master,
                    if report.master_ok {
                        " == celui du fs-header"
                    } else {
                        " != celui du fs-header (IMAGE INCORRECTE)"
                    }
                ));
                if !report.master_ok {
                    let msg =
                        "IVFC: le hash maître recalculé diffère de celui du fs-header".to_string();
                    if opts.allow_damaged {
                        opts.say(format!(
                            "extract: RomFS fusionné endommagé toléré (--allow-damaged) : {msg}"
                        ));
                        damaged_notes.push(format!("RomFS ({}): {msg}", update.r.name));
                        None
                    } else {
                        return Err(Error::Bad(msg));
                    }
                } else {
                    Some(report)
                }
            }
            Err(e) => {
                if opts.allow_damaged {
                    opts.say(format!(
                        "extract: IVFC INVALIDE toléré (--allow-damaged) — {e}"
                    ));
                    damaged_notes.push(format!("RomFS ({}): {e}", update.r.name));
                    None
                } else {
                    opts.say(format!("extract: IVFC INVALIDE — {e}"));
                    return Err(Error::Bad(e));
                }
            }
        }
    } else {
        None
    };

    let version = program_version(&cnmts, update);
    opts.say(match version {
        Some(v) => format!(
            "extract: version de la mise à jour {:016X} : {}.{}.{}",
            update.h.title_id,
            v >> 16,
            (v >> 8) & 0xFF,
            v & 0xFF
        ),
        None => format!(
            "extract: version de la mise à jour {:016X} inconnue (aucun CNMT ne la liste)",
            update.h.title_id
        ),
    });

    fs::create_dir_all(out_dir)?;
    let mut report = Report {
        kind: update_src.kind,
        title_id: update.h.title_id,
        version,
        program: update.r.name.clone(),
        program_generation: update.h.generation,
        merge: Some(Merge {
            base: base.r.name.clone(),
            update: update.r.name.clone(),
            entries: merged.table.entries().len(),
            from_base: merged.table.bytes(IndirectSource::Base),
            from_update: merged.table.bytes(IndirectSource::Update),
            len: merged.len(),
        }),
        ivfc: ivfc_report,
        damaged: damaged_notes,
        ..Report::default()
    };

    write_exefs(
        &update_src.f,
        keys,
        update,
        update_src.ticket_for(update),
        out_dir,
        &mut report,
        opts,
    )?;
    if opts.skip_romfs {
        opts.say(format!(
            "extract: {ROMFS_IMG} non écrit (demandé) — image fusionnée de {} laissée dans {} + {}",
            gigabytes(merged.len()),
            base.r.name,
            update.r.name
        ));
    } else {
        write_merged_romfs(update, &merged, out_dir, &mut report, opts)?;
    }

    // the update's own control (its CNMT `0x81` lists it): base and update in one file hold two
    // controls of the title, often of one key generation, the base's first
    let update_id = content_id(&update.r.name);
    let listed: Vec<[u8; 16]> = cnmts
        .iter()
        .filter(|c| c.kind == 0x81 && update_id.is_some_and(|id| c.contents.contains(&id)))
        .flat_map(|c| c.contents.iter().copied())
        .collect();
    remove_if_present(&out_dir.join(CONTROL_NACP));
    remove_if_present(&out_dir.join(ICON));
    match choose_control(&update_src.ncas, update.h.title_id, &listed) {
        Some(i) => {
            let control = &update_src.ncas[i];
            opts.say(format!(
                "extract: control {} — gen {}",
                control.r.name, control.h.generation
            ));
            report.control = Some(control.r.name.clone());
            if let Err(e) = write_control(
                &update_src.f,
                keys,
                control,
                update_src.ticket_for(control),
                out_dir,
                &mut report,
                opts,
            ) {
                opts.say(format!("extract: control non extrait ({e})"));
            }
        }
        None => {
            opts.say("extract: aucune NCA control dans la mise à jour");
            remove_if_present(&out_dir.join(CONTROL_NACP));
            remove_if_present(&out_dir.join(ICON));
        }
    }
    if opts.extract_html {
        extract_html_ncas(
            base_src,
            Some(&update_src),
            base_container == update_container,
            update.h.title_id,
            &cnmts,
            keys,
            out_dir,
            &mut report,
            opts,
        )?;
    }
    Ok(report)
}

// ---- tests on synthetic containers ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const HKEY: [u8; 32] = [0x42; 32];
    const KAEK: [u8; 16] = [0x11; 16];
    const KEY: [u8; 16] = [0x22; 16];
    const TITLE: u64 = 0x0100_0000_0000_0001;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn keys() -> Keys {
        // generation 1 -> master revision 0 -> key_area_key_application_00
        Keys::parse(&format!(
            "header_key = {}\nkey_area_key_application_00 = {}\n",
            hex(&HKEY),
            hex(&KAEK)
        ))
        .unwrap()
    }

    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put64(b: &mut [u8], at: usize, v: u64) {
        b[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// A PFS0 the way a packer writes it: header, entries, names, data.
    fn pfs0(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let names: Vec<u8> = files
            .iter()
            .flat_map(|(n, _)| n.as_bytes().iter().copied().chain(std::iter::once(0)))
            .collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"PFS0");
        out.extend_from_slice(&(files.len() as u32).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        let mut data_offset = 0u64;
        let mut name_offset = 0u32;
        for (name, body) in files {
            out.extend_from_slice(&data_offset.to_le_bytes());
            out.extend_from_slice(&(body.len() as u64).to_le_bytes());
            out.extend_from_slice(&name_offset.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            data_offset += body.len() as u64;
            name_offset += name.len() as u32 + 1;
        }
        out.extend_from_slice(&names);
        for (_, body) in files {
            out.extend_from_slice(body);
        }
        out
    }

    /// An HFS0 the way a card image writes one: header, 0x40-byte entries, names, data.
    fn hfs0(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let names: Vec<u8> = parts
            .iter()
            .flat_map(|(n, _)| n.as_bytes().iter().copied().chain(std::iter::once(0)))
            .collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"HFS0");
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        let mut data_offset = 0u64;
        let mut name_offset = 0u32;
        for (name, body) in parts {
            out.extend_from_slice(&data_offset.to_le_bytes());
            out.extend_from_slice(&(body.len() as u64).to_le_bytes());
            out.extend_from_slice(&name_offset.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&[0u8; 0x20]);
            out.extend_from_slice(&[0u8; 0x08]);
            data_offset += body.len() as u64;
            name_offset += name.len() as u32 + 1;
        }
        out.extend_from_slice(&names);
        for (_, body) in parts {
            out.extend_from_slice(body);
        }
        out
    }

    /// A flat RomFS image: root directory, files chained by sibling, metadata after the data.
    fn romfs_image(files: &[(&str, &[u8])]) -> Vec<u8> {
        let data_start = 0x200u64;
        let mut data = Vec::new();
        let mut entries: Vec<(&str, u64, u64)> = Vec::new();
        for (n, b) in files {
            entries.push((n, data.len() as u64, b.len() as u64));
            data.extend_from_slice(b);
        }
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let dir_meta = data_start + data.len() as u64;
        let dir_meta_size = 0x18u64;
        let file_meta = dir_meta + dir_meta_size;
        let pad4 = |n: &str| (n.len() as u64 + 3) & !3;
        let file_meta_size: u64 = entries.iter().map(|(n, _, _)| 0x20 + pad4(n)).sum();
        let mut img = vec![0u8; (file_meta + file_meta_size) as usize];
        put64(&mut img, 0x00, 0x50);
        put64(&mut img, 0x08, dir_meta);
        put64(&mut img, 0x10, dir_meta_size);
        put64(&mut img, 0x18, dir_meta);
        put64(&mut img, 0x20, dir_meta_size);
        put64(&mut img, 0x28, file_meta);
        put64(&mut img, 0x30, file_meta_size);
        put64(&mut img, 0x38, file_meta);
        put64(&mut img, 0x40, file_meta_size);
        put64(&mut img, 0x48, data_start);
        let at = data_start as usize;
        img[at..at + data.len()].copy_from_slice(&data);
        // root: parent 0, no sibling, no child, first file 0, hash MAX, empty name
        let d = dir_meta as usize;
        put32(&mut img, d + 0x04, u32::MAX);
        put32(&mut img, d + 0x08, u32::MAX);
        put32(&mut img, d + 0x10, u32::MAX);
        // file-record offsets are relative to the file-meta table
        let mut cursor = 0u32;
        for (i, (n, off, size)) in entries.iter().enumerate() {
            let a = (file_meta + cursor as u64) as usize;
            put32(&mut img, a, 0);
            let next = cursor + 0x20 + pad4(n) as u32;
            put32(
                &mut img,
                a + 0x04,
                if i + 1 < entries.len() {
                    next
                } else {
                    u32::MAX
                },
            );
            put64(&mut img, a + 0x08, *off);
            put64(&mut img, a + 0x10, *size);
            put32(&mut img, a + 0x18, u32::MAX);
            put32(&mut img, a + 0x1C, n.len() as u32);
            img[a + 0x20..a + 0x20 + n.len()].copy_from_slice(n.as_bytes());
            cursor = next;
        }
        img
    }

    /// `IVFC` levels for `[hash pad][image]`: the last level's logical offset is the image start.
    fn ivfc(pad: u64, image_len: u64) -> Vec<u8> {
        let mut b = vec![0u8; romfs::IVFC_SUPERBLOCK_LEN];
        b[0..4].copy_from_slice(b"IVFC");
        put32(&mut b, 0x04, 0x20000);
        put32(&mut b, 0x08, 0x20);
        put32(&mut b, 0x0C, 7);
        for (i, (off, size)) in [(0u64, pad), (pad, image_len)].iter().enumerate() {
            let at = 0x10 + i * 0x18;
            put64(&mut b, at, *off);
            put64(&mut b, at + 8, *size);
            put32(&mut b, at + 0x10, 14);
        }
        b
    }

    struct Sect {
        fs_type: u8,
        plain: Vec<u8>,
        ivfc: Option<Vec<u8>>,
    }

    /// A RomFS section: `[0x1000 hash pad][image]`, AES-CTR with the section's own upper counter.
    fn romfs_section(image: Vec<u8>) -> Sect {
        let pad = 0x1000u64;
        let mut plain = vec![0u8; pad as usize];
        plain.extend_from_slice(&image);
        Sect {
            fs_type: 0,
            plain,
            ivfc: Some(ivfc(pad, image.len() as u64)),
        }
    }

    /// One section of a synthetic NCA, before sealing.
    struct Layout {
        fs_type: u8,
        encryption: u8,
        upper: u64,
        ivfc: Option<Vec<u8>>,
        patch_info: Option<[u8; 0x40]>,
        /// `SparseInfo` bytes 0..0x20 (table offset/size/BKTR header) and 0x28 (generation); the
        /// physical offset at 0x20 is filled by `nca_sealed` with the section's own start.
        sparse: Option<[u8; 0x30]>,
        /// `CompressionInfo` bytes at `FsHeader + 0x178`, when the section is LZ4-compressed.
        compression: Option<[u8; 0x28]>,
        plain: Vec<u8>,
    }

    /// Writes the NCA header around `sections` and seals each one with `seal(index, start, bytes)`.
    /// Shared by the plain-CTR and CTR-Ex builders so the header layout cannot drift between them.
    fn nca_sealed(
        content: u8,
        generation: u8,
        sections: &[Layout],
        seal: &dyn Fn(usize, u64, &mut [u8]),
    ) -> Vec<u8> {
        nca_sealed_at(content, generation, sections, 0xC00, seal)
    }

    /// The same, with the first section at `first` instead of 0xC00.  A `.ncz` stores the NCA from
    /// 0x4000 on (its first 0x4000 bytes are the header area), so a body meant to be wrapped in one
    /// must keep its sections from 0x4000.
    fn nca_sealed_at(
        content: u8,
        generation: u8,
        sections: &[Layout],
        first: u64,
        seal: &dyn Fn(usize, u64, &mut [u8]),
    ) -> Vec<u8> {
        let mut starts = Vec::new();
        let mut cursor = first;
        for s in sections {
            let start = cursor;
            cursor += (s.plain.len() as u64).div_ceil(0x200) * 0x200;
            starts.push((start, (start / 0x200) as u32, (cursor / 0x200) as u32));
        }
        let mut out = vec![0u8; cursor as usize];
        let mut raw = vec![0u8; 0xC00];
        raw[0x200..0x204].copy_from_slice(b"NCA3");
        raw[0x205] = content;
        raw[0x206] = generation;
        put64(&mut raw, 0x208, cursor);
        put64(&mut raw, 0x210, TITLE);
        for (i, s) in sections.iter().enumerate() {
            let (start, start_block, end_block) = starts[i];
            put32(&mut raw, 0x240 + i * 0x10, start_block);
            put32(&mut raw, 0x244 + i * 0x10, end_block);
            let h = 0x400 + i * 0x200;
            raw[h] = 2;
            raw[h + 2] = s.fs_type;
            raw[h + 4] = s.encryption;
            put64(&mut raw, h + 0x140, s.upper);
            if let Some(sb) = &s.ivfc {
                raw[h + 8..h + 8 + sb.len()].copy_from_slice(sb);
            }
            if let Some(p) = &s.patch_info {
                raw[h + 0x100..h + 0x140].copy_from_slice(p);
            }
            if let Some(sp) = &s.sparse {
                // `physical_offset` (FsHeader + 0x148 + 0x20) is the section's own physical base.
                let mut sp = *sp;
                put64(&mut sp, 0x20, start);
                raw[h + 0x148..h + 0x178].copy_from_slice(&sp);
            }
            if let Some(ci) = &s.compression {
                raw[h + 0x178..h + 0x1A0].copy_from_slice(ci);
            }
            let mut block = s.plain.clone();
            block.resize(((s.plain.len() as u64).div_ceil(0x200) * 0x200) as usize, 0);
            seal(i, start, &mut block);
            out[start as usize..start as usize + block.len()].copy_from_slice(&block);
        }
        // key area slot 2: AES-ECB(KAEK, KEY)
        let mut ka = KEY;
        ibuilder_shadersplit::aes::Aes128::new(&KAEK).encrypt_block(&mut ka);
        raw[0x300 + 32..0x300 + 48].copy_from_slice(&ka);
        Xts::new(&HKEY).encrypt(0, &mut raw);
        out[..0xC00].copy_from_slice(&raw);
        out
    }

    /// An NCA with the given sections, its header XTS-encrypted and key area slot 2 set.
    fn nca(content: u8, generation: u8, sections: &[Sect]) -> Vec<u8> {
        let layouts: Vec<Layout> = sections
            .iter()
            .map(|s| Layout {
                fs_type: s.fs_type,
                encryption: 3,
                upper: 0,
                ivfc: s.ivfc.clone(),
                patch_info: None,
                sparse: None,
                compression: None,
                plain: s.plain.clone(),
            })
            .collect();
        nca_sealed(content, generation, &layouts, &|_, start, buf| {
            Ctr::decrypt(&KEY, 0, start, buf)
        })
    }

    fn program(exefs: Vec<u8>, image: Vec<u8>) -> Vec<u8> {
        let sect = Sect {
            fs_type: 1,
            plain: exefs,
            ivfc: None,
        };
        nca(0, 1, &[sect, romfs_section(image)])
    }

    fn control(nacp: &[u8], icon: &[u8]) -> Vec<u8> {
        let image = romfs_image(&[
            ("control.nacp", nacp),
            ("icon_AmericanEnglish.dat", icon),
            ("icon_French.dat", b"FR"),
        ]);
        let sect = Sect {
            fs_type: 1,
            plain: pfs0(&[("control.cnmt", vec![0u8; 4])]),
            ivfc: None,
        };
        nca(2, 1, &[sect, romfs_section(image)])
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut d = std::env::temp_dir();
        d.push(format!("hc-vfs-extract-{}-{tag}-{n}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn card(inner: Vec<u8>) -> Vec<u8> {
        let root = 0x1000usize;
        let mut img = vec![0u8; root];
        img[0x100..0x104].copy_from_slice(b"HEAD");
        put64(&mut img, 0x130, root as u64);
        img.extend_from_slice(&hfs0(&[("secure", inner)]));
        img
    }

    fn the_container_ncas() -> (Vec<u8>, Vec<u8>) {
        let exefs = pfs0(&[
            ("main", b"MAIN".to_vec()),
            ("main.npdm", b"NPDM".to_vec()),
            (".fakesdk", b"skip me".to_vec()),
        ]);
        let image = romfs_image(&[("data.bin", b"hello"), ("sub/x.bin", b"xyz")]);
        (
            program(exefs, image),
            control(b"NACP-CONTROL", b"\xFF\xD8JPEG"),
        )
    }

    #[test]
    fn extracts_a_synthetic_nsp() {
        let (prog, ctrl) = the_container_ncas();
        let dir = tmpdir("nsp");
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            pfs0(&[
                ("prog.nca", prog),
                ("ctrl.nca", ctrl),
                ("x.tik", vec![0u8; 0x200]),
            ]),
        )
        .unwrap();
        let out = dir.join("extract");

        let report = extract_to(&nsp, &keys(), &out).unwrap();
        assert_eq!(report.kind, "NSP");
        assert_eq!(report.title_id, TITLE);
        assert_eq!(report.control.as_deref(), Some("ctrl.nca"));
        assert_eq!(report.exefs.len(), 2, "the dot-named entry is left out");

        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"MAIN");
        assert_eq!(fs::read(out.join("ExeFS/main.npdm")).unwrap(), b"NPDM");
        assert!(!out.join("ExeFS/.fakesdk").exists());
        assert_eq!(fs::read(out.join(CONTROL_NACP)).unwrap(), b"NACP-CONTROL");
        assert_eq!(fs::read(out.join(ICON)).unwrap(), b"\xFF\xD8JPEG");

        // The image is written byte for byte, and it reads back as a RomFS.
        let image = fs::read(out.join(ROMFS_IMG)).unwrap();
        let parsed = romfs::RomFs::parse(&image).unwrap();
        let paths: Vec<&str> = parsed.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/data.bin", "/sub/x.bin"]);
        assert_eq!(report.romfs.unwrap().bytes, image.len() as u64);
        assert!(!report.romfs_compressed);

        fs::remove_dir_all(&dir).ok();
    }

    /// `Options::without_romfs`: the ExeFS and the control data as a full extraction writes them,
    /// no `RomFS.img` (DirectArchive serves it from the container).
    #[test]
    fn without_romfs_writes_everything_but_the_image() {
        let (prog, ctrl) = the_container_ncas();
        let dir = tmpdir("nsp-noromfs");
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            pfs0(&[
                ("prog.nca", prog),
                ("ctrl.nca", ctrl),
                ("x.tik", vec![0u8; 0x200]),
            ]),
        )
        .unwrap();
        let out = dir.join("extract");
        let lines = std::cell::RefCell::new(Vec::<String>::new());
        let say = |l: &str| lines.borrow_mut().push(l.to_string());
        let report = extract_to_with(
            &nsp,
            &keys(),
            &out,
            &Options::with_say(&say).without_romfs(),
        )
        .unwrap();
        assert_eq!(report.title_id, TITLE);
        assert!(report.romfs.is_none());
        assert!(!out.join(ROMFS_IMG).exists());
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"MAIN");
        assert_eq!(fs::read(out.join("ExeFS/main.npdm")).unwrap(), b"NPDM");
        assert_eq!(fs::read(out.join(CONTROL_NACP)).unwrap(), b"NACP-CONTROL");
        assert!(
            lines
                .borrow()
                .iter()
                .any(|l| l.contains("non écrit (demandé)")),
            "{:?}",
            lines.borrow()
        );
        assert!(!Options::default().skip_romfs);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extracts_a_synthetic_xci() {
        let (prog, ctrl) = the_container_ncas();
        let dir = tmpdir("xci");
        let xci = dir.join("game.xci");
        let inner = hfs0(&[
            ("prog.nca", prog),
            ("ctrl.nca", ctrl),
            ("t.tik", vec![0u8; 0x200]),
        ]);
        fs::write(&xci, card(inner)).unwrap();
        let out = dir.join("extract");

        let report = extract_to(&xci, &keys(), &out).unwrap();
        assert_eq!(report.kind, "XCI");
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"MAIN");
        let image = fs::read(out.join(ROMFS_IMG)).unwrap();
        assert_eq!(romfs::RomFs::parse(&image).unwrap().entries.len(), 2);
        assert_eq!(fs::read(out.join(ICON)).unwrap(), b"\xFF\xD8JPEG");
        fs::remove_dir_all(&dir).ok();
    }

    /// A delta program (its RomFS header describes a bigger, virtual image) is never written as
    /// `RomFS.img`: on its own it fails with that reason, next to a complete one it loses.
    #[test]
    fn a_delta_romfs_is_refused_and_never_chosen() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        // tables far past the image's end
        let mut image = romfs_image(&[("data.bin", b"hello")]);
        put64(&mut image, 0x08, 0x10_000_000);
        let delta = nca(
            0,
            1,
            &[
                Sect {
                    fs_type: 1,
                    plain: exefs.clone(),
                    ivfc: None,
                },
                romfs_section(image),
            ],
        );
        let dir = tmpdir("delta");
        let out = dir.join("extract");

        let only = dir.join("delta.nsp");
        fs::write(&only, pfs0(&[("delta.nca", delta.clone())])).unwrap();
        let err = extract_to(&only, &keys(), &out).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");

        // With a complete program too, the complete one wins whatever its generation.
        let good = program(exefs, romfs_image(&[("data.bin", b"hello")]));
        let both = dir.join("both.nsp");
        fs::write(&both, pfs0(&[("delta.nca", delta), ("good.nca", good)])).unwrap();
        let report = extract_to(&both, &keys(), &out).unwrap();
        assert_eq!(report.program, "good.nca");
        assert_eq!(report.candidates.len(), 2);
        assert!(report.chosen().unwrap().complete);
        fs::remove_dir_all(&dir).ok();
    }

    // ---- a sparse RomFS section -----------------------------------------------------------------

    const SPARSE_GEN: u16 = 1;
    const SPARSE_TABLE_AT: u64 = 0x4000;
    const SPARSE_STORED: u64 = 0x2000;
    const SPARSE_IMAGE_LEN: u64 = 0x4000;

    /// A `BKTR` table, one node, of 0x14-byte sparse entries `{ virtual u64, physical u64,
    /// is_zero u32 }`.
    fn sparse_table(end: u64, entries: &[(u64, u64, u32)]) -> Vec<u8> {
        let mut table = vec![0u8; 0x8000];
        put32(&mut table, 0, 0);
        put32(&mut table, 4, 1);
        put64(&mut table, 8, end);
        put64(&mut table, 0x10, entries[0].0);
        put32(&mut table, 0x4000, 0);
        put32(&mut table, 0x4004, entries.len() as u32);
        put64(&mut table, 0x4008, end);
        for (i, (virt, phys, is_zero)) in entries.iter().enumerate() {
            let at = 0x4010 + i * 0x14;
            put64(&mut table, at, *virt);
            put64(&mut table, at + 8, *phys);
            put32(&mut table, at + 0x10, *is_zero);
        }
        table
    }

    /// `SparseInfo` bytes 0..0x30: table offset/size, the `BKTR` header, then the generation.  The
    /// physical offset (0x20) is filled by `nca_sealed` with the section's own start.
    fn sparse_info(
        table_offset: u64,
        table_size: u64,
        entry_count: u32,
        generation: u16,
    ) -> [u8; 0x30] {
        let mut b = [0u8; 0x30];
        b[..8].copy_from_slice(&table_offset.to_le_bytes());
        b[8..16].copy_from_slice(&table_size.to_le_bytes());
        b[0x10..0x14].copy_from_slice(b"BKTR");
        b[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&entry_count.to_le_bytes());
        b[0x28..0x2A].copy_from_slice(&generation.to_le_bytes());
        b
    }

    /// A program whose RomFS section is sparse: `[0x1000 hash pad, 0x2000 image head]` stored, the
    /// last 0x2000 bytes of the image `is_zero`, and the table at 0x4000.  The payload is sealed
    /// with the section CTR at its **virtual** offset, the table with the generation-rewritten
    /// counter (`generation << 16` in the upper counter's low 32 bits).
    fn sparse_program(exefs: Vec<u8>, image: Vec<u8>) -> Vec<u8> {
        assert!(image.len() as u64 >= SPARSE_IMAGE_LEN);
        let pad = 0x1000u64;
        let end = pad + image.len() as u64;
        let entries = [
            (0u64, 0x1000u64, 0u32),     // the hash pad, stored
            (pad, 0x2000, 0),            // image [0, 0x2000), stored
            (pad + SPARSE_STORED, 0, 1), // image [0x2000, 0x4000), is_zero
        ];
        let table = sparse_table(end, &entries);
        let mut section = vec![0u8; SPARSE_TABLE_AT as usize + table.len()];
        section[0x2000..0x2000 + SPARSE_STORED as usize]
            .copy_from_slice(&image[..SPARSE_STORED as usize]);
        section[SPARSE_TABLE_AT as usize..].copy_from_slice(&table);

        let layouts = [
            Layout {
                fs_type: 1,
                encryption: 3,
                upper: 0,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: exefs,
            },
            Layout {
                fs_type: 0,
                encryption: 3,
                upper: 0,
                ivfc: Some(ivfc(pad, image.len() as u64)),
                patch_info: None,
                sparse: Some(sparse_info(
                    SPARSE_TABLE_AT,
                    table.len() as u64,
                    entries.len() as u32,
                    SPARSE_GEN,
                )),
                compression: None,
                plain: section,
            },
        ];
        let header = ctr_ex::BucketTreeHeader {
            magic: ctr_ex::BKTR_MAGIC,
            version: ctr_ex::BKTR_VERSION,
            entry_count: entries.len() as u32,
        };
        nca_sealed(0, 1, &layouts, &|index, start, buf| {
            if index == 0 {
                Ctr::decrypt(&KEY, 0, start, buf);
                return;
            }
            // Each stored bucket is sealed with the counter of its *virtual* position: the format
            // lets a bucket sit anywhere physically without re-encryption.
            Ctr::decrypt(&KEY, 0, start, &mut buf[0x1000..0x2000]);
            Ctr::decrypt(&KEY, 0, start + pad, &mut buf[0x2000..0x4000]);
            // The table is decrypted with generation << 16 over the upper counter.
            let info = ctr_ex::SparseInfo {
                table: ctr_ex::BucketInfo {
                    offset: SPARSE_TABLE_AT,
                    size: table.len() as u64,
                    header,
                },
                physical_offset: start,
                generation: SPARSE_GEN,
            };
            ctr_ex::decrypt_sparse_table(&KEY, 0, &info, &mut buf[SPARSE_TABLE_AT as usize..]);
        })
    }

    /// A sparse RomFS section is **read** when explicitly allowed: the image has the IVFC data
    /// length, the stored buckets come back decrypted from the section, and the `is_zero` bucket is
    /// zeros — the section's own bytes after the table are never served.  The default refuses it;
    /// see `a_sparse_section_is_refused_by_default_naming_title_and_generation`.
    #[test]
    fn a_sparse_section_reads_zeros_where_nothing_is_stored() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        let mut image = romfs_image(&[("data.bin", b"hello")]);
        // Junk beyond the stored head: if the reader served it, the assertion below would see it.
        image.resize(SPARSE_IMAGE_LEN as usize, 0xAB);
        let sparse = sparse_program(exefs, image.clone());

        let dir = tmpdir("sparse-read");
        let out = dir.join("extract");
        let nsp = dir.join("sparse.nsp");
        fs::write(&nsp, pfs0(&[("prog.nca", sparse)])).unwrap();

        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());
        let opts = Options::with_say(&say).allowing_unproven_sparse();
        let report = extract_to_with(&nsp, &keys(), &out, &opts).unwrap();

        let written = fs::read(out.join(ROMFS_IMG)).unwrap();
        assert_eq!(
            written.len() as u64,
            SPARSE_IMAGE_LEN,
            "longueur IVFC, pas la taille physique"
        );
        assert_eq!(
            &written[..SPARSE_STORED as usize],
            &image[..SPARSE_STORED as usize]
        );
        assert!(
            written[SPARSE_STORED as usize..].iter().all(|b| *b == 0),
            "la plage is_zero doit être zéro, pas les octets qui suivent la table"
        );
        assert_eq!(report.romfs.unwrap().bytes, SPARSE_IMAGE_LEN);
        assert!(!report.romfs_compressed);
        let sparse = report.romfs_sparse.expect("section sparse");
        assert_eq!(sparse.generation, SPARSE_GEN);
        assert_eq!(sparse.entries, 3);
        assert_eq!(sparse.stored, 0x1000 + SPARSE_STORED, "hash pad + head");
        assert_eq!(sparse.zeros, SPARSE_STORED);
        assert!(
            said.borrow()
                .iter()
                .any(|line| line.contains("section sparse")),
            "le journal doit dire que la section a été lue comme sparse: {:?}",
            said.borrow()
        );
        // The image is a real RomFS whose tables sit in the stored head.
        assert_eq!(romfs::RomFs::parse(&written).unwrap().entries.len(), 1);
        println!(
            "RomFS.img: {} octets (IVFC), 0x{:x} lus depuis la section, 0x{:x} de zéros ; sparse {} entrées, génération {}",
            written.len(),
            sparse.stored,
            sparse.zeros,
            sparse.entries,
            sparse.generation
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// An all-zero sparse base (`entry_count == 0`: no entries at all) stores nothing, so every
    /// base range is "not stored" (`Some(false)`) and `open_merge` refuses it.  `cover()` finds no
    /// entry there, and that `None` used to leak out as "not sparse", letting the merge pass and
    /// serve silent zeros.
    #[test]
    fn an_all_zero_sparse_base_stores_nothing() {
        let image = SparseImage::open_owned(Box::new(Vec::<u8>::new()), SparseMap::all_zero())
            .unwrap()
            .with_len(0x2000)
            .unwrap();
        let read = SparseRead {
            generation: 1,
            entries: 0,
            stored: 0,
            zeros: 0x2000,
        };
        let base = Image {
            reader: None,
            sparse: Some(Box::new(SparseBody { image, read })),
            base: 0x1000,
            len: 0x1000,
            compression: None,
        };
        assert_eq!(base.sparse_stored(0, 0x200), Some(false));
        assert_eq!(base.sparse_stored(0x800, 0x800), Some(false));
    }

    /// G-1.12: a sparse section with `EncryptionType::AES_CTR_SKIP_LAYER_HASH` (5) leaves virtual
    /// bytes below `ivfc.data_start()` plaintext while decrypting the data layer at and after it.
    #[test]
    fn a_sparse_skip_layer_hash_section_leaves_hash_layer_plaintext() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        let mut image = romfs_image(&[("data.bin", b"hello")]);
        image.resize(SPARSE_IMAGE_LEN as usize, 0xCD);
        let pad = 0x1000u64;
        let end = pad + image.len() as u64;
        let hash_bytes = vec![0x5Au8; pad as usize];
        let entries = [
            (0u64, 0x1000u64, 0u32),     // IVFC hash layers [0, pad), stored plaintext
            (pad, 0x2000, 0),            // data layer [0, 0x2000), stored AES-CTR encrypted
            (pad + SPARSE_STORED, 0, 1), // data layer [0x2000, 0x4000), is_zero
        ];
        let table = sparse_table(end, &entries);
        let mut section = vec![0u8; SPARSE_TABLE_AT as usize + table.len()];
        section[0x1000..0x2000].copy_from_slice(&hash_bytes);
        section[0x2000..0x2000 + SPARSE_STORED as usize]
            .copy_from_slice(&image[..SPARSE_STORED as usize]);
        section[SPARSE_TABLE_AT as usize..].copy_from_slice(&table);

        let layouts = [
            Layout {
                fs_type: 1,
                encryption: 3,
                upper: 0,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: exefs,
            },
            Layout {
                fs_type: 0,
                encryption: EncryptionType::AES_CTR_SKIP_LAYER_HASH,
                upper: 0,
                ivfc: Some(ivfc(pad, image.len() as u64)),
                patch_info: None,
                sparse: Some(sparse_info(
                    SPARSE_TABLE_AT,
                    table.len() as u64,
                    entries.len() as u32,
                    SPARSE_GEN,
                )),
                compression: None,
                plain: section,
            },
        ];
        let bktr_hdr = ctr_ex::BucketTreeHeader {
            magic: ctr_ex::BKTR_MAGIC,
            version: ctr_ex::BKTR_VERSION,
            entry_count: entries.len() as u32,
        };
        let nca = nca_sealed(0, 1, &layouts, &|index, start, buf| {
            if index == 0 {
                Ctr::decrypt(&KEY, 0, start, buf);
                return;
            }
            // Hash layer [0, pad) at physical 0x1000..0x2000 stays plaintext for SkipLayerHash.
            Ctr::decrypt(&KEY, 0, start + pad, &mut buf[0x2000..0x4000]);
            let info = ctr_ex::SparseInfo {
                table: ctr_ex::BucketInfo {
                    offset: SPARSE_TABLE_AT,
                    size: table.len() as u64,
                    header: bktr_hdr,
                },
                physical_offset: start,
                generation: SPARSE_GEN,
            };
            ctr_ex::decrypt_sparse_table(&KEY, 0, &info, &mut buf[SPARSE_TABLE_AT as usize..]);
        });

        let dir = tmpdir("sparse-skip-hash");
        let nsp = dir.join("sparse-skip.nsp");
        fs::write(&nsp, pfs0(&[("prog.nca", nca)])).unwrap();
        let opts = Options::default().allowing_unproven_sparse();
        let src = open_source(&nsp, &keys(), &opts).unwrap();
        let prog = &src.ncas[0];
        let sec = prog.h.romfs_section().unwrap();
        let img = Image::open(&src.f, prog, sec, &keys(), None, &opts).unwrap();

        let mut span = Vec::new();
        img.copy_section(0, pad + 0x200, &mut span).unwrap();
        assert_eq!(
            &span[..pad as usize],
            &hash_bytes[..],
            "hash layer below ivfc.data_start() must remain plaintext"
        );
        assert_eq!(
            &span[pad as usize..],
            &image[..0x200],
            "data layer at/after ivfc.data_start() must decrypt with AES-CTR"
        );
        assert_eq!(
            img.read_bytes(0, SPARSE_STORED as usize).unwrap(),
            image[..SPARSE_STORED as usize]
        );
        fs::remove_dir_all(&dir).ok();
    }

    // ---- a sparse section whose physical base is not its section start --------------------------

    /// Last Stop's measured shape, reproduced: a sparse section's `start_block`/`end_block` carry its
    /// **virtual** extent (`S = start_block * 0x200`, past EOF on that file), while the table and the
    /// payload live at `SparseInfo.physical_offset` (`P`).  Here `P = 0x1800 < S = 0xE000`, the NCA
    /// is `0x10000` bytes, and every byte outside `[P, P + storage)` is the poison `0xAA`: a reader
    /// that took `S` for the physical origin would get poison back — from the table as well as from
    /// the payload.
    const PS_PHYS: u64 = 0x1800;
    const PS_TABLE: u64 = 0x4000;
    const PS_START: u64 = 0xE000;
    const PS_FILE_LEN: u64 = 0x10000;

    fn sparse_program_p_ne_s(exefs: Vec<u8>, image: Vec<u8>) -> Vec<u8> {
        let mut exefs = exefs;
        exefs.resize(exefs.len().div_ceil(0x10) * 0x10, 0);
        let pad = 0x1000u64;
        let end = pad + image.len() as u64;
        assert_eq!(end, 0x5000, "ce montage suppose une image de 0x4000 octets");
        let entries = [
            (0u64, 0u64, 0u32),          // the IVFC hash pad, stored at P + 0
            (pad, pad, 0),               // image [0, 0x2000), stored at P + 0x1000
            (pad + SPARSE_STORED, 0, 1), // image [0x2000, 0x4000), is_zero
        ];
        let table = sparse_table(end, &entries);
        assert_eq!(PS_TABLE + table.len() as u64, 0xC000);

        let mut out = vec![0xAAu8; PS_FILE_LEN as usize];
        out[0xC00..0xC00 + exefs.len()].copy_from_slice(&exefs);
        out[PS_PHYS as usize..(PS_PHYS + pad) as usize].fill(0);
        out[(PS_PHYS + pad) as usize..(PS_PHYS + pad) as usize + SPARSE_STORED as usize]
            .copy_from_slice(&image[..SPARSE_STORED as usize]);
        let table_at = (PS_PHYS + PS_TABLE) as usize;
        out[table_at..table_at + table.len()].copy_from_slice(&table);

        // Each stored bucket is sealed at its VIRTUAL offset (`S + virt`), exactly as the format
        // says: moving it to P costs no re-encryption.  The table uses the generation counter.
        Ctr::decrypt(&KEY, 0, 0xC00, &mut out[0xC00..0xC00 + exefs.len()]);
        Ctr::decrypt(
            &KEY,
            0,
            PS_START,
            &mut out[PS_PHYS as usize..(PS_PHYS + pad) as usize],
        );
        Ctr::decrypt(
            &KEY,
            0,
            PS_START + pad,
            &mut out[(PS_PHYS + pad) as usize..(PS_PHYS + pad + SPARSE_STORED) as usize],
        );
        let header = ctr_ex::BucketTreeHeader {
            magic: ctr_ex::BKTR_MAGIC,
            version: ctr_ex::BKTR_VERSION,
            entry_count: entries.len() as u32,
        };
        let info = ctr_ex::SparseInfo {
            table: ctr_ex::BucketInfo {
                offset: PS_TABLE,
                size: table.len() as u64,
                header,
            },
            physical_offset: PS_PHYS,
            generation: SPARSE_GEN,
        };
        ctr_ex::decrypt_sparse_table(&KEY, 0, &info, &mut out[table_at..table_at + table.len()]);

        let mut raw = vec![0u8; 0xC00];
        raw[0x200..0x204].copy_from_slice(b"NCA3");
        raw[0x205] = 0;
        raw[0x206] = 1;
        put64(&mut raw, 0x208, PS_FILE_LEN);
        put64(&mut raw, 0x210, TITLE);
        // Section 0: ExeFS, where the builder really puts it.
        let exefs_end = 0xC00 + (exefs.len() as u64).div_ceil(0x200) * 0x200;
        put32(&mut raw, 0x240, (0xC00 / 0x200) as u32);
        put32(&mut raw, 0x244, (exefs_end / 0x200) as u32);
        let h = 0x400;
        raw[h] = 2;
        raw[h + 2] = 1;
        raw[h + 4] = 3;
        // Section 1: RomFS, sparse.  Its blocks are the VIRTUAL extent, which is not where P is.
        put32(&mut raw, 0x250, (PS_START / 0x200) as u32);
        put32(&mut raw, 0x254, ((PS_START + end) / 0x200) as u32);
        let h = 0x600;
        raw[h] = 2;
        raw[h + 2] = 0;
        raw[h + 4] = 3;
        let sb = ivfc(pad, image.len() as u64);
        raw[h + 8..h + 8 + sb.len()].copy_from_slice(&sb);
        let mut sp = sparse_info(
            PS_TABLE,
            table.len() as u64,
            entries.len() as u32,
            SPARSE_GEN,
        );
        put64(&mut sp, 0x20, PS_PHYS);
        raw[h + 0x148..h + 0x178].copy_from_slice(&sp);
        let mut ka = KEY;
        ibuilder_shadersplit::aes::Aes128::new(&KAEK).encrypt_block(&mut ka);
        raw[0x300 + 32..0x300 + 48].copy_from_slice(&ka);
        Xts::new(&HKEY).encrypt(0, &mut raw);
        out[..0xC00].copy_from_slice(&raw);
        out
    }

    /// The rule, on a fixture that can tell the two origins apart: every physical read of the sparse
    /// section — the `BKTR` table at `P + table_offset` and the stored buckets at
    /// `P + entry.phys + (rel - entry.virt)` — uses `SparseInfo.physical_offset` (P), and **never**
    /// `section.offset()` (S), which is only the virtual base of the CTR counter.  Reading at S (or
    /// sealing at S) here returns `0xAA`, or a table that does not parse.
    #[test]
    fn a_sparse_section_is_read_at_its_physical_offset_not_at_its_section_start() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        let mut image = romfs_image(&[("data.bin", b"hello")]);
        image.resize(SPARSE_IMAGE_LEN as usize, 0xAB);
        let nca = sparse_program_p_ne_s(exefs, image.clone());

        let dir = tmpdir("sparse-p-ne-s");
        let nsp = dir.join("p_ne_s.nsp");
        fs::write(&nsp, pfs0(&[("prog.nca", nca)])).unwrap();

        // The fixture really has P != S, and it says so with the crate's own parser.
        let bytes = fs::read(&nsp).unwrap();
        let pfs = Pfs0::parse(&bytes[..0x4000], bytes.len() as u64).unwrap();
        let h =
            nca::Header::read_at(&File::open(&nsp).unwrap(), pfs.entries[0].offset, &HKEY).unwrap();
        let sections = h.sections();
        let section = sections.iter().find(|s| s.is_romfs()).unwrap();
        let fs = &h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
        let info = ctr_ex::SparseInfo::parse_sparse_layer(fs).unwrap().unwrap();
        assert_eq!(info.physical_offset, PS_PHYS, "P");
        assert_eq!(section.offset(), PS_START, "S");
        assert_ne!(
            info.physical_offset,
            section.offset(),
            "le montage doit avoir P != S"
        );
        assert_eq!(
            info.table_offset(),
            PS_PHYS + PS_TABLE,
            "table à P + table_offset"
        );

        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());
        let opts = Options::with_say(&say).allowing_unproven_sparse();
        let out = dir.join("extract");
        let report = extract_to_with(&nsp, &keys(), &out, &opts).unwrap();

        let written = fs::read(out.join(ROMFS_IMG)).unwrap();
        assert_eq!(written.len() as u64, SPARSE_IMAGE_LEN);
        assert_eq!(
            &written[..SPARSE_STORED as usize],
            &image[..SPARSE_STORED as usize],
            "les octets stockés doivent venir de P, pas de S (où il n'y a que 0xAA)"
        );
        assert!(written[SPARSE_STORED as usize..].iter().all(|b| *b == 0));
        assert_eq!(romfs::RomFs::parse(&written).unwrap().entries.len(), 1);
        let sparse = report.romfs_sparse.expect("section sparse");
        assert_eq!(
            (sparse.entries, sparse.stored, sparse.zeros),
            (3, 0x3000, 0x2000)
        );
        println!(
            "P = 0x{:x}, S = 0x{:x} : RomFS.img {} octets lus depuis P, table à 0x{:x}",
            info.physical_offset,
            section.offset(),
            written.len(),
            info.table_offset()
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// The default, on the same fixture: a `generation != 0` section is **refused** — the error
    /// names the NCA and its title id, and the generation; nothing is written.  With the option on,
    /// the same file reads.  These are the two outputs the rule asks for.
    #[test]
    fn a_sparse_section_is_refused_by_default_naming_title_and_generation() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        let mut image = romfs_image(&[("data.bin", b"hello")]);
        image.resize(SPARSE_IMAGE_LEN as usize, 0xAB);
        let sparse = sparse_program(exefs, image.clone());

        let dir = tmpdir("sparse-default");
        let nsp = dir.join("sparse.nsp");
        fs::write(&nsp, pfs0(&[("prog.nca", sparse)])).unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());

        // 1) No opt-in: the dedicated refusal, by name and generation, before a table is touched.
        let out = dir.join("refused");
        let err = extract_to_with(&nsp, &keys(), &out, &Options::with_say(&say)).unwrap_err();
        let message = err.to_string();
        println!("refus par défaut : {err}");
        assert!(
            matches!(
                &err,
                Error::Sparse(crate::sparse::Error::UnsupportedSparseNca {
                    generation: SPARSE_GEN,
                    ..
                })
            ),
            "{err}"
        );
        assert!(
            message.contains("prog.nca"),
            "le NCA doit être nommée: {message}"
        );
        assert!(
            message.contains(&format!("{TITLE:016X}")),
            "le titre doit être nommé: {message}"
        );
        assert!(
            message.contains(&format!("génération {SPARSE_GEN}")),
            "la génération doit être nommée: {message}"
        );
        assert!(
            message.contains("HC_VFS_ALLOW_UNPROVEN_SPARSE=1"),
            "l'échappatoire doit être citée: {message}"
        );
        assert!(
            !out.join(ROMFS_IMG).exists(),
            "aucune image ne doit être écrite"
        );
        assert!(
            said.borrow().iter().any(|line| line.contains("prog.nca")),
            "le journal doit nommer la NCA: {:?}",
            said.borrow()
        );

        // 2) The explicit opt-in: the very same file reads, and says it was forced.
        let out = dir.join("allowed");
        let opts = Options::with_say(&say).allowing_unproven_sparse();
        let report = extract_to_with(&nsp, &keys(), &out, &opts).unwrap();
        let written = fs::read(out.join(ROMFS_IMG)).unwrap();
        assert_eq!(written.len() as u64, SPARSE_IMAGE_LEN);
        assert_eq!(
            &written[..SPARSE_STORED as usize],
            &image[..SPARSE_STORED as usize]
        );
        assert_eq!(report.romfs_sparse.unwrap().generation, SPARSE_GEN);
        println!(
            "option activée : RomFS.img de {} octets, génération {}, {} entrées, {} stockés, {} de zéros",
            written.len(),
            report.romfs_sparse.unwrap().generation,
            report.romfs_sparse.unwrap().entries,
            report.romfs_sparse.unwrap().stored,
            report.romfs_sparse.unwrap().zeros
        );
        assert!(
            said.borrow()
                .iter()
                .any(|line| line.contains("décodage forcé")),
            "le journal doit dire que le décodage a été forcé: {:?}",
            said.borrow()
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// A sparse section whose table cannot be read is refused by its dedicated error, named in the
    /// log, and no `RomFS.img` is written — never a silent contiguous read.  The opt-in is on, so
    /// this is the *table's* refusal, not the default gate's.
    #[test]
    fn a_broken_sparse_table_is_refused_by_name() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        let mut prog = program(exefs, romfs_image(&[("data.bin", b"hello")]));
        // `generation != 0` with a table that announces one entry and has size 0: refused before
        // any decryption, deterministically.
        let mut header = prog[..0xC00].to_vec();
        Xts::new(&HKEY).decrypt(0, &mut header);
        let at = FS_HEADER_AT + FS_HEADER_STRIDE + ctr_ex::SPARSE_INFO_AT;
        header[at..at + 0x30].copy_from_slice(&sparse_info(0, 0, 1, 1));
        Xts::new(&HKEY).encrypt(0, &mut header);
        prog[..0xC00].copy_from_slice(&header);

        let dir = tmpdir("sparse-broken");
        let out = dir.join("extract");
        let nsp = dir.join("sparse.nsp");
        fs::write(&nsp, pfs0(&[("prog.nca", prog)])).unwrap();

        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());
        let opts = Options::with_say(&say).allowing_unproven_sparse();
        let err = extract_to_with(&nsp, &keys(), &out, &opts).unwrap_err();
        assert!(matches!(err, Error::Sparse(_)), "{err}");
        assert!(
            matches!(
                &err,
                Error::Sparse(crate::sparse::Error::UnsupportedSparseNca { .. })
            ),
            "erreur dédiée attendue: {err}"
        );
        assert!(
            said.borrow().iter().any(|line| line.contains("sparse")),
            "le journal doit nommer la section sparse: {:?}",
            said.borrow()
        );
        assert!(!out.join(ROMFS_IMG).exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn refuses_a_container_without_a_program() {
        let dir = tmpdir("noprog");
        let nsp = dir.join("meta.nsp");
        fs::write(
            &nsp,
            pfs0(&[("meta.nca", nca(1, 1, &[romfs_section(romfs_image(&[]))]))]),
        )
        .unwrap();
        let err = extract_to(&nsp, &keys(), &dir.join("out")).unwrap_err();
        assert!(matches!(err, Error::NoProgram), "{err}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lz4_blocks_decode_literals_and_overlapping_matches() {
        // token 0x44: 4 literals, then a match of 4+4 = 8 at distance 4 -> "abcd" + "abcdabcd"
        let block = [0x44, b'a', b'b', b'c', b'd', 0x04, 0x00];
        assert_eq!(lz4_block(&block, 12).unwrap(), b"abcdabcdabcd");

        // Literals only: 0xF0 + extension 6 = 21 literals, and the block ends there.
        let mut block = vec![0xF0u8, 6];
        block.extend_from_slice(&[0xAB; 21]);
        assert_eq!(lz4_block(&block, 21).unwrap(), vec![0xABu8; 21]);

        // A block that claims more than it holds is refused, not silently short.
        assert!(lz4_block(&[0x44, b'a', b'b'], 12).is_err());
        assert!(lz4_block(&[0x44, b'a', b'b', b'c', b'd', 0x04, 0x00], 13).is_err());
    }

    // ---- a compressed RomFS section (CompressionInfo) -------------------------------------------------

    /// `CompressionInfo` bytes at `FsHeader + 0x178`: table offset/size, `BKTR` header, reserved.
    fn compression_info(table_offset: u64, table_size: u64, entry_count: u32) -> [u8; 0x28] {
        let mut b = [0u8; 0x28];
        b[..8].copy_from_slice(&table_offset.to_le_bytes());
        b[8..16].copy_from_slice(&table_size.to_le_bytes());
        b[0x10..0x14].copy_from_slice(b"BKTR");
        b[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&entry_count.to_le_bytes());
        b
    }

    /// A literal-only LZ4 block: one sequence, no match.  Valid input for `LZ4_decompress_safe`,
    /// which is what `lz4_block` implements.
    fn lz4_literals(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if data.len() < 15 {
            out.push((data.len() as u8) << 4);
        } else {
            out.push(0xF0);
            let mut rest = data.len() - 15;
            while rest >= 255 {
                out.push(255);
                rest -= 255;
            }
            out.push(rest as u8);
        }
        out.extend_from_slice(data);
        out
    }

    const COMP_IMAGE_LEN: u64 = 0x1A34; // deliberately not a 64 KiB multiple
    const COMP_TABLE_AT: u64 = 0x4000; // relative to the image start (the IVFC data level)
    /// One L2 entry is 0x18 bytes: `{ virt u64, phys u64, kind u8, level i8, reserved[2], phys_size u32 }`.
    const COMP_ENTRY: usize = 0x18;

    /// A program whose RomFS is LZ4-stored through a `CompressionInfo` tree, plus the image the
    /// extraction must produce byte for byte.
    ///
    /// The four blocks are fixed: `[0, 0x1000)` stored as is, `[0x1000, 0x1800)` LZ4, `[0x1800,
    /// 0x1a00)` zeros (`type 1`, no bytes), `[0x1a00, 0x1a34)` LZ4 — the last one 0x34 bytes, so a
    /// reader that rounds the virtual size to 64 KiB is caught.  A 0xEE decoy fills the physical gap
    /// between the second block's **`phys_size`** bytes and the next block, so a reader that sizes a
    /// block by `next.physical - physical` reads the decoy and fails.
    ///
    /// `table_size` is what `CompressionInfo` reserves, `sets` what the L1 offset node says, and
    /// `entry_count` what the `BKTR` header announces: the valid fixture uses `0xC000`/`1`/`4`
    /// (0x8000 of tree, 0x4000 of unused tail); a mismatched pair is a refusal test.
    fn compression_program(table_size: u64, sets: u32, entry_count: u32) -> (Vec<u8>, Vec<u8>) {
        compression_program_to(table_size, sets, entry_count, COMP_IMAGE_LEN)
    }

    /// [`compression_program`] with the tree's end offset (`tree_len`, both nodes) chosen: past
    /// `COMP_IMAGE_LEN`, the last LZ4 block claims everything up to it.
    fn compression_program_to(
        table_size: u64,
        sets: u32,
        entry_count: u32,
        tree_len: u64,
    ) -> (Vec<u8>, Vec<u8>) {
        let pad = 0x1000u64;
        let mut image = romfs_image(&[("data.bin", b"hello")]);
        image.resize(COMP_IMAGE_LEN as usize, 0);
        for (i, b) in image.iter_mut().enumerate().skip(0x1000) {
            *b = (i % 251) as u8;
        }
        let mut expected = image;
        expected[0x1800..0x1A00].fill(0); // `type 1` reads as zeros, whatever the section holds
        let c1 = lz4_literals(&expected[0x1000..0x1800]);
        let c2 = lz4_literals(&expected[0x1A00..]);

        let mut plain = vec![0xCCu8; (pad + COMP_TABLE_AT + table_size) as usize];
        let img = &mut plain[pad as usize..];
        img[..0x1000].copy_from_slice(&expected[..0x1000]);
        img[0x1000..0x1000 + c1.len()].copy_from_slice(&c1);
        img[0x1000 + c1.len()..0x3000].fill(0xEE);
        img[0x3000..0x3000 + c2.len()].copy_from_slice(&c2);

        let table = &mut plain[(pad + COMP_TABLE_AT) as usize..];
        put32(table, 0, 0);
        put32(table, 4, sets);
        put64(table, 8, tree_len);
        put64(table, 0x10, 0);
        let entries = [
            (0u64, 0u64, 0u8, 0x1000u32),
            (0x1000, 0x1000, 3, c1.len() as u32),
            (0x1800, 0, 1, 0),
            (0x1A00, 0x3000, 3, c2.len() as u32),
        ];
        if table_size >= 0xC000 {
            put32(table, 0x4000, 0);
            put32(table, 0x4004, entries.len() as u32);
            put64(table, 0x4008, tree_len);
            for (i, (virt, phys, kind, phys_size)) in entries.iter().enumerate() {
                let at = 0x4000 + 0x10 + i * COMP_ENTRY;
                put64(table, at, *virt);
                put64(table, at + 8, *phys);
                table[at + 0x10] = *kind;
                put32(table, at + 0x14, *phys_size);
            }
        }

        let layouts = [
            Layout {
                fs_type: 1,
                encryption: 3,
                upper: 0,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: pfs0(&[("main", b"MAIN-LZ4".to_vec())]),
            },
            Layout {
                fs_type: 0,
                encryption: 3,
                upper: 0,
                ivfc: Some(ivfc(pad, COMP_IMAGE_LEN)),
                patch_info: None,
                sparse: None,
                compression: Some(compression_info(COMP_TABLE_AT, table_size, entry_count)),
                plain,
            },
        ];
        let nca = nca_sealed(0, 1, &layouts, &|_, start, buf| {
            Ctr::decrypt(&KEY, 0, start, buf)
        });
        (nca, expected)
    }

    /// Rule 2 (§10.1): `CompressionInfo.table_size` is bigger than the tree (0x4000 of unused tail
    /// here), the entries are 0x18 bytes with a `phys_size` that is *not* the gap to the next
    /// physical offset (a 0xEE decoy sits in that gap), and the last block is 0x34 bytes — not a
    /// 64 KiB multiple.  The image must come out exactly, with the tree's real size reported.
    #[test]
    fn a_compression_table_uses_entry_set_count_and_phys_size() {
        let (nca, expected) = compression_program(0xC000, 1, 4);
        let dir = tmpdir("compression");
        let nsp = dir.join("lz4.nsp");
        fs::write(&nsp, pfs0(&[("lz4.nca", nca)])).unwrap();
        let out = dir.join("extract");

        let report = extract_to(&nsp, &keys(), &out).unwrap();
        let written = fs::read(out.join(ROMFS_IMG)).unwrap();
        assert_eq!(
            written.len(),
            COMP_IMAGE_LEN as usize,
            "taille exacte, sans arrondi 64 Kio"
        );
        assert_eq!(written, expected, "l'image décompressée, octet pour octet");
        assert!(report.romfs_compressed);

        let c = report.compression.expect("CompressionInfo");
        assert_eq!(c.entries, 4);
        assert_eq!(c.table_size, 0xC000);
        assert_eq!(c.tree_bytes, 0x8000, "0x4000 * (1 + entry_set_count)");
        // 0x1000 stored + two LZ4 blocks; the `type 1` block stores nothing.
        assert_eq!(
            c.stored,
            0x1000
                + lz4_literals(&expected[0x1000..0x1800]).len() as u64
                + lz4_literals(&expected[0x1A00..]).len() as u64
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// Rule 2, the refusal side: a tree whose L1 says two entry sets needs 0xC000 bytes, but
    /// `table_size` reserves 0x8000 — refused, naming the mismatch, not read past the section.
    #[test]
    fn a_compression_tree_larger_than_table_size_is_refused() {
        let (nca, _) = compression_program(0x8000, 2, 300);
        let dir = tmpdir("compression-sets");
        let nsp = dir.join("lz4.nsp");
        fs::write(&nsp, pfs0(&[("lz4.nca", nca)])).unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());
        let opts = Options::with_say(&say);
        let err = extract_to_with(&nsp, &keys(), &dir.join("extract"), &opts).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
        let said = said.borrow().join("\n");
        assert!(
            said.contains("table_size") && said.contains("jeux d'entrées"),
            "le refus doit nommer entry_set_count et table_size: {said}"
        );
        assert!(!dir.join("extract").join(ROMFS_IMG).exists());
        fs::remove_dir_all(&dir).ok();
    }

    /// The `BKTR` header's `entry_count` is a `u32` of the file: one that the single entry node
    /// cannot hold is refused before it sizes the entry list (`u32::MAX` would reserve ~100 GB and
    /// abort the app), not after the walk.
    #[test]
    fn a_compression_entry_count_the_nodes_cannot_hold_is_refused() {
        let (nca, _) = compression_program(0xC000, 1, u32::MAX);
        let dir = tmpdir("compression-count");
        let nsp = dir.join("lz4.nsp");
        fs::write(&nsp, pfs0(&[("lz4.nca", nca)])).unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());
        let opts = Options::with_say(&say);
        let err = extract_to_with(&nsp, &keys(), &dir.join("extract"), &opts).unwrap_err();
        let said = said.borrow().join("\n");
        assert!(
            said.contains("entrées annoncées") && said.contains("au plus 682"),
            "le refus doit nommer entry_count et ce que les nœuds tiennent: {err} / {said}"
        );
        assert!(!dir.join("extract").join(ROMFS_IMG).exists());
        fs::remove_dir_all(&dir).ok();
    }

    /// The tree's end offset is a `u64` of the file and sizes the last block: an LZ4 block that
    /// would decode to 1 TiB is refused by name, never allocated (the shipped app aborts on it).
    #[test]
    fn an_lz4_block_larger_than_the_format_allows_is_refused() {
        let (nca, _) = compression_program_to(0xC000, 1, 4, 1 << 40);
        let dir = tmpdir("compression-huge");
        let nsp = dir.join("lz4.nsp");
        fs::write(&nsp, pfs0(&[("lz4.nca", nca)])).unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_string());
        let opts = Options::with_say(&say);
        let err = extract_to_with(&nsp, &keys(), &dir.join("extract"), &opts).unwrap_err();
        let said = said.borrow().join("\n");
        assert!(
            format!("{err}\n{said}").contains("bloc LZ4 3"),
            "le refus doit nommer le bloc LZ4 démesuré: {err} / {said}"
        );
        fs::remove_dir_all(&dir).ok();
    }

    // ---- a base programme and its update, merged -------------------------------------------------

    /// The update section's own payload: 8 changed bytes at 0, then the 0x1000-byte virtual pad.
    const PATCH_INDIRECT_AT: u64 = 0x1010;
    const PATCH_CTR_EX_AT: u64 = 0x9010;
    const PATCH_END: u64 = 0x11010;
    const PATCH_GEN: u32 = 5;
    const PATCH_UPPER: u64 = 0x0000_0002_0000_0015;

    /// A `BKTR` table, one node, of `0x10`-byte AES-CTR-Ex entries `{ start u64, encryption u8,
    /// reserved[3], generation u32 }`.
    fn bucket_table(end: u64, entries: &[(u64, u32)]) -> Vec<u8> {
        let mut table = vec![0u8; 0x8000];
        put32(&mut table, 0, 0);
        put32(&mut table, 4, 1);
        put64(&mut table, 8, end);
        put64(&mut table, 0x10, entries[0].0);
        put32(&mut table, 0x4000, 0);
        put32(&mut table, 0x4004, entries.len() as u32);
        put64(&mut table, 0x4008, end);
        for (i, (start, generation)) in entries.iter().enumerate() {
            let at = 0x4000 + 0x10 + i * 0x10;
            put64(&mut table, at, *start);
            put32(&mut table, at + 0xC, *generation);
        }
        table
    }

    /// A `BKTR` table, one node, of `0x14`-byte indirect entries `{ virtual u64, physical u64,
    /// source u32 }`.
    fn indirect_table(end: u64, entries: &[(u64, u64, u32)]) -> Vec<u8> {
        let mut table = vec![0u8; 0x8000];
        put32(&mut table, 0, 0);
        put32(&mut table, 4, 1);
        put64(&mut table, 8, end);
        put64(&mut table, 0x10, entries[0].0);
        put32(&mut table, 0x4000, 0);
        put32(&mut table, 0x4004, entries.len() as u32);
        put64(&mut table, 0x4008, end);
        for (i, (virtual_offset, physical_offset, source)) in entries.iter().enumerate() {
            let at = 0x4000 + 0x10 + i * 0x14;
            put64(&mut table, at, *virtual_offset);
            put64(&mut table, at + 8, *physical_offset);
            put32(&mut table, at + 0x10, *source);
        }
        table
    }

    /// `PatchInfo` (fs header + 0x100): two `BKTR` bucket infos, indirect then AES-CTR-Ex.
    fn patch_info(indirect: (u64, u64, u32), ctr: (u64, u64, u32)) -> [u8; 0x40] {
        let mut b = [0u8; 0x40];
        for (i, (offset, size, count)) in [indirect, ctr].into_iter().enumerate() {
            let at = i * 0x20;
            b[at..at + 8].copy_from_slice(&offset.to_le_bytes());
            b[at + 8..at + 16].copy_from_slice(&size.to_le_bytes());
            b[at + 0x10..at + 0x14].copy_from_slice(b"BKTR");
            b[at + 0x14..at + 0x18].copy_from_slice(&1u32.to_le_bytes());
            b[at + 0x18..at + 0x1C].copy_from_slice(&count.to_le_bytes());
        }
        b
    }

    /// The two images of the pair fixture: the v22 image, and the same layout with `data.bin`
    /// still holding the v0 bytes.
    fn pair_images() -> (Vec<u8>, Vec<u8>) {
        let image = romfs_image(&[
            ("data.bin", b"V22-DATA"),
            ("same.bin", b"SAME"),
            ("new.bin", b"NEW!"),
        ]);
        let mut base_image = image.clone();
        base_image[0x200..0x208].copy_from_slice(b"OLD-DATA");
        (image, base_image)
    }

    /// The indirect ranges of the pair fixture: everything from the base except the update's own
    /// 0x1000-byte hash pad and one 8-byte range (`data.bin`), which it reads from its packed
    /// payload.  Base offsets are **section-relative**, so the image starts at the base's IVFC data
    /// offset (0x1000).
    fn pair_indirect() -> Vec<(u64, u64, u32)> {
        let base_origin = 0x1000u64;
        vec![
            (0u64, 0x1008u64, 1u32), // virtual hash pad <- update, after its changed bytes
            (0x1000, base_origin, 0), // image start <- base
            (0x1200, 0, 1),          // data.bin's 8 bytes <- update's payload at 0
            (0x1208, base_origin + 0x208, 0), // the rest <- base
        ]
    }

    /// The update's `.ncz` body: the same section, its `BKTR` tables and payload **plaintext**,
    /// with every section from 0x4000 (where a `.ncz` stream starts).
    fn pair_section(indirect: &[u8], ctr_table: &[u8]) -> Vec<u8> {
        let mut section = vec![0u8; PATCH_END as usize];
        section[..8].copy_from_slice(b"V22-DATA");
        section[0x8..0x1008].fill(0); // the virtual hash pad, stored by the update
        section[PATCH_INDIRECT_AT as usize..PATCH_INDIRECT_AT as usize + 0x8000]
            .copy_from_slice(indirect);
        section[PATCH_CTR_EX_AT as usize..PATCH_CTR_EX_AT as usize + 0x8000]
            .copy_from_slice(ctr_table);
        section
    }

    /// The two `Layout`s of the update programme: the ExeFS, then the CTR-Ex RomFS section.
    fn pair_layouts(exefs: Vec<u8>, image: &[u8], section: Vec<u8>, entries: usize) -> [Layout; 2] {
        [
            Layout {
                fs_type: 1,
                encryption: 3,
                upper: 0,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: exefs,
            },
            Layout {
                fs_type: 0,
                encryption: 4,
                upper: PATCH_UPPER,
                ivfc: Some(ivfc(0x1000, image.len() as u64)),
                patch_info: Some(patch_info(
                    (PATCH_INDIRECT_AT, 0x8000, entries as u32),
                    (PATCH_CTR_EX_AT, 0x8000, 1),
                )),
                sparse: None,
                compression: None,
                plain: section,
            },
        ]
    }

    /// A base programme and its update in one `.nsp`.  The update's RomFS is a CTR-Ex delta whose
    /// indirect tree takes everything from the base except its own 0x1000-byte hash pad and one
    /// 8-byte range (`data.bin`'s contents), which it reads from its own packed section.
    fn pair() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let exefs = pfs0(&[("main", b"MAIN-V22".to_vec())]);
        pair_with(exefs.clone(), exefs)
    }

    /// The same pair, with each programme's ExeFS chosen by the caller — the update's and the
    /// base's.  A `[v0]` base may carry a zeroed ExeFS and boot only through the update's.
    fn pair_with(exefs: Vec<u8>, base_exefs: Vec<u8>) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        pair_with_entries(exefs, base_exefs, pair_indirect())
    }

    /// The same pair, with the update's indirect ranges chosen by the caller.
    fn pair_with_entries(
        exefs: Vec<u8>,
        base_exefs: Vec<u8>,
        entries: Vec<(u64, u64, u32)>,
    ) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let (image, base_image) = pair_images();
        let base = program(base_exefs, base_image);

        let vlen = (0x1000 + image.len() as u64).div_ceil(0x200) * 0x200;

        let ctr_table = bucket_table(PATCH_INDIRECT_AT, &[(0, PATCH_GEN)]);
        let indirect = indirect_table(vlen, &entries);
        let section = pair_section(&indirect, &ctr_table);
        let layouts = pair_layouts(exefs, &image, section, entries.len());
        let header = ctr_ex::BucketTreeHeader {
            magic: ctr_ex::BKTR_MAGIC,
            version: ctr_ex::BKTR_VERSION,
            entry_count: 1,
        };
        let update = nca_sealed(0, 1, &layouts, &|index, start, buf| {
            if index == 0 {
                Ctr::decrypt(&KEY, 0, start, buf);
                return;
            }
            // The payload is CTR-Ex; the two `BKTR` tables at its tail are plain CTR.
            let ctr = CtrEx::new(&KEY, PATCH_UPPER, start, &header, &ctr_table).unwrap();
            ctr.decrypt_range(0, &mut buf[..PATCH_INDIRECT_AT as usize])
                .unwrap();
            Ctr::decrypt(
                &KEY,
                PATCH_UPPER,
                start + PATCH_INDIRECT_AT,
                &mut buf[PATCH_INDIRECT_AT as usize..PATCH_CTR_EX_AT as usize],
            );
            Ctr::decrypt(
                &KEY,
                PATCH_UPPER,
                start + PATCH_CTR_EX_AT,
                &mut buf[PATCH_CTR_EX_AT as usize..PATCH_END as usize],
            );
        });
        (base, update, image)
    }

    /// The merged image is the update's logical RomFS: `data.bin` comes from the update section and
    /// everything else from the base NCA, and the base-only path still writes the v0 image.
    #[test]
    fn merges_a_base_and_its_update_into_the_logical_romfs() {
        let (base, update, image) = pair();
        let dir = tmpdir("merge");
        let nsp = dir.join("pair.nsp");
        fs::write(
            &nsp,
            pfs0(&[("base.nca", base.clone()), ("update.nca", update.clone())]),
        )
        .unwrap();
        let out = dir.join("merged");

        let report = extract_with_update(&nsp, &nsp, &keys(), &out).unwrap();
        let merge = report.merge.as_ref().expect("fusion");
        assert_eq!(report.program, "update.nca");
        assert_eq!(merge.base, "base.nca");
        assert_eq!(merge.entries, 4);
        assert_eq!(merge.len, image.len() as u64);
        assert_eq!(merge.from_update, 0x1008, "hash pad + the changed 8 bytes");
        // Every byte of the virtual section comes from one of the two, and the tree covers it all.
        assert_eq!(
            merge.from_base + merge.from_update,
            (0x1000 + image.len() as u64).div_ceil(0x200) * 0x200
        );

        let written = fs::read(out.join(ROMFS_IMG)).unwrap();
        assert_eq!(
            written, image,
            "the merged image is the v22 image byte for byte"
        );
        let romfs = romfs::RomFs::parse(&written).unwrap();
        let paths: Vec<&str> = romfs.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/data.bin", "/new.bin", "/same.bin"]);
        let data = romfs.find("data.bin").unwrap();
        assert_eq!(
            &written[data.offset as usize..][..data.size as usize],
            b"V22-DATA"
        );
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"MAIN-V22");

        // The same container, base only: the complete programme still wins and writes the v0 image.
        let plain = dir.join("base-only");
        let base_report = extract_to(&nsp, &keys(), &plain).unwrap();
        assert_eq!(base_report.program, "base.nca");
        assert!(base_report.merge.is_none());
        let v0 = fs::read(plain.join(ROMFS_IMG)).unwrap();
        let v0_romfs = romfs::RomFs::parse(&v0).unwrap();
        let old = v0_romfs.find("data.bin").unwrap();
        assert_eq!(&v0[old.offset as usize..][..old.size as usize], b"OLD-DATA");
        fs::remove_dir_all(&dir).ok();
    }

    /// The update's hash levels may come from the **base's** hash levels: a base range whose
    /// physical offset lies before the base's IVFC data offset (measured on the Crash Team Racing
    /// 1.0.15 and Red Dead Redemption 1.0.1 SuperXCIs: range 1 at base 0x14020, refused before as
    /// "hors de l'image de base").  The merge accepts it and the logical image is still exact.
    #[test]
    fn a_base_range_in_the_base_hash_levels_is_accepted() {
        let exefs = pfs0(&[("main", b"MAIN-V22".to_vec())]);
        let entries = vec![
            (0u64, 0u64, 0u32),  // virtual hash pad <- the base's own hash levels
            (0x1000, 0x1000, 0), // image start <- base data
            (0x1200, 0, 1),      // data.bin's 8 bytes <- update's payload at 0
            (0x1208, 0x1208, 0), // the rest <- base
        ];
        let (base, update, image) = pair_with_entries(exefs.clone(), exefs, entries);
        let dir = tmpdir("merge-hash-base");
        let nsp = dir.join("pair.nsp");
        fs::write(&nsp, pfs0(&[("base.nca", base), ("update.nca", update)])).unwrap();
        let out = dir.join("merged");
        let report = extract_with_update(&nsp, &nsp, &keys(), &out).unwrap();
        let merge = report.merge.as_ref().expect("fusion");
        assert_eq!(
            merge.from_update, 8,
            "only data.bin's bytes from the update"
        );
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);
        fs::remove_dir_all(&dir).ok();
    }

    /// A pair that cannot be completed is refused with its reason: an update with no base anywhere,
    /// and a container with no CTR-Ex programme at all.
    #[test]
    fn a_pair_that_cannot_be_completed_is_refused() {
        let dir = tmpdir("merge-hole");
        // A container holding only the update: no base programme to read from.
        let only = dir.join("update.nsp");
        let (_, update, _) = pair();
        fs::write(&only, pfs0(&[("update.nca", update)])).unwrap();
        let err = extract_with_update(&only, &only, &keys(), &dir.join("out")).unwrap_err();
        assert!(matches!(err, Error::Bad(_)), "{err}");
        // And a container with no CTR-Ex programme at all is named as such.
        let (prog, ctrl) = the_container_ncas();
        let plain = dir.join("plain.nsp");
        fs::write(&plain, pfs0(&[("prog.nca", prog), ("ctrl.nca", ctrl)])).unwrap();
        let err = extract_with_update(&plain, &plain, &keys(), &dir.join("out2")).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
        fs::remove_dir_all(&dir).ok();
    }

    /// The base and the update may live in two containers: the base is looked for in the base
    /// container first, then next to the update.
    #[test]
    fn merges_a_base_and_an_update_from_two_containers() {
        let (base, update, image) = pair();
        let dir = tmpdir("merge-two");
        let base_nsp = dir.join("base.nsp");
        let update_nsp = dir.join("update.nsp");
        fs::write(&base_nsp, pfs0(&[("base.nca", base)])).unwrap();
        fs::write(&update_nsp, pfs0(&[("update.nca", update)])).unwrap();
        let out = dir.join("merged");

        let report = extract_with_update(&base_nsp, &update_nsp, &keys(), &out).unwrap();
        assert_eq!(report.program, "update.nca");
        let merge = report.merge.as_ref().expect("fusion");
        assert_eq!(merge.base, "base.nca");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);
        fs::remove_dir_all(&dir).ok();
    }

    /// The merged path honours `without_romfs` too: the update's ExeFS, the merge report, no image.
    #[test]
    fn a_merge_without_romfs_writes_no_image() {
        let (base, update, _image) = pair();
        let dir = tmpdir("merge-noromfs");
        let base_nsp = dir.join("base.nsp");
        let update_nsp = dir.join("update.nsp");
        fs::write(&base_nsp, pfs0(&[("base.nca", base)])).unwrap();
        fs::write(&update_nsp, pfs0(&[("update.nca", update)])).unwrap();
        let out = dir.join("merged");
        let report = extract_with_update_with(
            &base_nsp,
            &update_nsp,
            &keys(),
            &out,
            &Options::default().without_romfs(),
        )
        .unwrap();
        assert_eq!(report.program, "update.nca");
        assert_eq!(
            report.merge.as_ref().map(|m| m.base.as_str()),
            Some("base.nca")
        );
        assert!(report.romfs.is_none() && !out.join(ROMFS_IMG).exists());
        fs::remove_dir_all(&dir).ok();
    }

    /// Rule 1 (§9.2): a `[v0]` base whose ExeFS section is **entirely zeros** (no `PFS0` at all,
    /// `entry_count == 0`) still extracts when the update is passed — and what is written is the
    /// *update's* ExeFS, with its sizes and magics, never an empty or truncated file.  The base
    /// alone is refused with the cause named: this title's ExeFS lives in its update.
    #[test]
    fn the_exefs_of_a_pair_comes_from_the_update_when_the_base_is_zeroed() {
        let mut main = b"NSO0".to_vec();
        main.resize(0x100, 0xA5);
        let mut npdm = b"META".to_vec();
        npdm.resize(0x80, 0x5A);
        let update_exefs = pfs0(&[("main", main.clone()), ("main.npdm", npdm.clone())]);
        // The whole base ExeFS section is zeros: PFS0.entry_count == 0, the format's short form.
        let base_exefs = vec![0u8; 0x2000];
        let (base, update, image) = pair_with(update_exefs, base_exefs);

        let dir = tmpdir("pair-zero-base-exefs");
        let base_nsp = dir.join("base.nsp");
        let update_nsp = dir.join("update.nsp");
        fs::write(&base_nsp, pfs0(&[("base.nca", base)])).unwrap();
        fs::write(&update_nsp, pfs0(&[("update.nca", update)])).unwrap();

        let out = dir.join("merged");
        let report = extract_with_update(&base_nsp, &update_nsp, &keys(), &out).unwrap();
        assert_eq!(
            report.program, "update.nca",
            "le programme est la mise à jour"
        );
        assert_eq!(report.exefs.len(), 2);
        let written = fs::read(out.join("ExeFS/main")).unwrap();
        assert_eq!(
            written.len(),
            0x100,
            "la taille de l'ExeFS de la mise à jour"
        );
        assert_eq!(
            &written[..4],
            b"NSO0",
            "la magie du module de la mise à jour"
        );
        let written_npdm = fs::read(out.join("ExeFS/main.npdm")).unwrap();
        assert_eq!(written_npdm.len(), 0x80);
        assert_eq!(&written_npdm[..4], b"META");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);

        // Base alone: an explicit refusal naming the cause, not a directory of empty files.
        let alone = dir.join("base-only");
        let err = extract_to(&base_nsp, &keys(), &alone).unwrap_err();
        assert!(
            matches!(err, Error::ExeFsEmpty(_)),
            "erreur dédiée attendue: {err}"
        );
        let text = err.to_string();
        assert!(
            text.contains("mise à jour") && text.contains("extract_with_update"),
            "le refus doit dire qu'il faut l'update: {text}"
        );
        assert!(!alone.join("ExeFS").exists());
        fs::remove_dir_all(&dir).ok();
    }

    /// Wraps an NCA whose sections start at 0x4000 in a `.ncz` as `nsz` writes one: the first
    /// 0x4000 bytes as stored, the `NCZSECTN` table with one span, then one zstd (SOLID) frame with
    /// the rest — which holds the NCA **already decrypted**.
    fn ncz_entry(nca: &[u8]) -> Vec<u8> {
        assert!(
            nca.len() > 0x4000,
            "une NCA .ncz a des sections après 0x4000"
        );
        let body = &nca[0x4000..];
        let frame = zstd::bulk::compress(body, 3).unwrap();
        let mut out = nca[..0x4000].to_vec();
        out.extend_from_slice(b"NCZSECTN");
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&0x4000u64.to_le_bytes()); // span offset
        out.extend_from_slice(&(body.len() as u64).to_le_bytes()); // span size
        out.extend_from_slice(&3u64.to_le_bytes()); // crypto type of the original span: AES-CTR
        out.extend_from_slice(&0u64.to_le_bytes()); // padding
        out.extend_from_slice(&KEY); // the key the original span was encrypted with
        out.extend_from_slice(&[0u8; 16]); // its counter
        out.extend_from_slice(&frame);
        out
    }

    /// The `.ncz` form of the pair's update: same NCA (sections from 0x4000), payload **and** both
    /// `BKTR` tables plaintext, header still XTS-encrypted — exactly what `nsz` produces, since
    /// ciphertext does not compress.
    fn ncz_pair() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let exefs = pfs0(&[("main", b"MAIN-V22".to_vec())]);
        let (image, base_image) = pair_images();
        let base = program(exefs.clone(), base_image);

        let vlen = (0x1000 + image.len() as u64).div_ceil(0x200) * 0x200;
        let entries = pair_indirect();
        let indirect = indirect_table(vlen, &entries);
        let ctr_table = bucket_table(PATCH_INDIRECT_AT, &[(0, PATCH_GEN)]);
        let section = pair_section(&indirect, &ctr_table);
        let layouts = pair_layouts(exefs, &image, section, entries.len());
        // No sealing at all: the `.ncz` stream holds the section as it was before encryption.
        let nca = nca_sealed_at(0, 1, &layouts, 0x4000, &|_, _, _| {});
        (base, ncz_entry(&nca), image)
    }

    #[test]
    fn a_sparse_ncz_base_merges_with_update() {
        let exefs = pfs0(&[("main", b"MAIN".to_vec())]);
        let (image, mut base_image) = pair_images();
        base_image.resize(base_image.len().max(0x4000), 0);
        // Build a sparse base NCA with plaintext (unencrypted) section & table — what `.ncz` holds.
        let mut section = vec![0u8; 0x1000];
        section.extend_from_slice(&base_image);
        let stored_len = section.len() as u64;
        let sparse_table = bucket_table_sparse(stored_len, &[(0, 0, false)]);
        let table_off = stored_len;
        section.extend_from_slice(&sparse_table);
        let exefs_len = (exefs.len() as u64).div_ceil(0x200) * 0x200;
        let phys_off = 0x4000 + exefs_len;
        let mut sp = sparse_info(table_off, sparse_table.len() as u64, 1, 1);
        sp[0x20..0x28].copy_from_slice(&phys_off.to_le_bytes());
        let layouts = [
            Layout {
                fs_type: 1,
                encryption: 3,
                upper: 0,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: exefs,
            },
            Layout {
                fs_type: 0,
                encryption: 3,
                upper: 0,
                ivfc: Some(ivfc(0x1000, base_image.len() as u64)),
                patch_info: None,
                sparse: Some(sp),
                compression: None,
                plain: section,
            },
        ];
        let base_nca = nca_sealed_at(0, 0, &layouts, 0x4000, &|_, _, _| {});
        let base_ncz = ncz_entry(&base_nca);
        let (_, update_ncz, _) = ncz_pair();

        let dir = tmpdir("sparse-ncz-merge");
        let base_nsz = dir.join("base.nsz");
        let upd_nsz = dir.join("upd.nsz");
        fs::write(&base_nsz, pfs0(&[("base.ncz", base_ncz)])).unwrap();
        fs::write(&upd_nsz, pfs0(&[("update.ncz", update_ncz)])).unwrap();
        let out = dir.join("extract");
        let report = extract_with_update(&base_nsz, &upd_nsz, &keys(), &out).unwrap();
        assert_eq!(report.merge.as_ref().unwrap().len, image.len() as u64);
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);
        fs::remove_dir_all(&dir).ok();
    }

    fn bucket_table_sparse(end: u64, entries: &[(u64, u64, bool)]) -> Vec<u8> {
        let mut buf = vec![0u8; 0x8000];
        // L1 offset node
        buf[4..8].copy_from_slice(&1u32.to_le_bytes());
        buf[8..16].copy_from_slice(&end.to_le_bytes());
        buf[0x10..0x18].copy_from_slice(&0u64.to_le_bytes());
        // L2 entry node
        let node = &mut buf[0x4000..0x8000];
        node[0..4].copy_from_slice(&0u32.to_le_bytes());
        node[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        node[8..16].copy_from_slice(&end.to_le_bytes());
        for (i, &(virt, phys, is_zero)) in entries.iter().enumerate() {
            let e = 0x10 + i * 0x14;
            node[e..e + 8].copy_from_slice(&virt.to_le_bytes());
            node[e + 8..e + 16].copy_from_slice(&phys.to_le_bytes());
            node[e + 16..e + 20].copy_from_slice(&(u32::from(is_zero)).to_le_bytes());
        }
        buf
    }

    #[test]
    fn ctr_ex_update_with_lz4_compression_merges_and_decompresses() {
        let exefs = pfs0(&[("main", b"MAIN-LZ4-UPD".to_vec())]);
        let logical = romfs_image(&[("hello.txt", b"Asterix & Obelix Mission Babylon!")]);
        // Base holds the stored payload at `0x1000..0x1000 + 0x2000`.
        let mut base_romfs = logical.clone();
        base_romfs.resize(0x2000, 0);
        let base = program(exefs.clone(), base_romfs);

        // Build compression BKTR table (at virtual offset `0x1000 + 0x2000` in the merged section).
        let mut comp_table = vec![0u8; 0x8000];
        comp_table[4..8].copy_from_slice(&1u32.to_le_bytes());
        comp_table[8..16].copy_from_slice(&(logical.len() as u64).to_le_bytes());
        let l2 = &mut comp_table[0x4000..0x8000];
        l2[0..4].copy_from_slice(&0u32.to_le_bytes());
        l2[4..8].copy_from_slice(&1u32.to_le_bytes());
        l2[8..16].copy_from_slice(&(logical.len() as u64).to_le_bytes());
        // Entry 0: virt=0, phys=0, kind=0 (stored)
        l2[0x10..0x18].copy_from_slice(&0u64.to_le_bytes());
        l2[0x18..0x20].copy_from_slice(&0u64.to_le_bytes());
        l2[0x20] = 0;

        // Update section stores ONLY the compression table at physical 0..0x8000, then indirect + ctr_ex tables!
        let indirect_at: u64 = 0x8000;
        let ctr_ex_at: u64 = 0x10000;
        let merged_ivfc_len: u64 = 0x2000 + comp_table.len() as u64;
        let vlen = 0x1000 + merged_ivfc_len;
        // 0 = Base, 1 = Update
        let ind_entries = [(0u64, 0u64, 0u32), (0x1000 + 0x2000, 0u64, 1u32)];
        let indirect = indirect_table(vlen, &ind_entries);
        let ctr_table = bucket_table(indirect_at, &[(0, PATCH_GEN)]);
        let mut upd_section = Vec::new();
        upd_section.extend_from_slice(&comp_table);
        upd_section.extend_from_slice(&indirect);
        upd_section.extend_from_slice(&ctr_table);

        let layouts = [
            Layout {
                fs_type: 1,
                encryption: 3,
                upper: 0,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: exefs,
            },
            Layout {
                fs_type: 0,
                encryption: 4,
                upper: PATCH_UPPER,
                ivfc: Some(ivfc(0x1000, merged_ivfc_len)),
                patch_info: Some(patch_info(
                    (indirect_at, indirect.len() as u64, ind_entries.len() as u32),
                    (ctr_ex_at, ctr_table.len() as u64, 1),
                )),
                sparse: None,
                compression: Some(compression_info(0x2000, comp_table.len() as u64, 1)),
                plain: upd_section,
            },
        ];
        let upd_nca = nca_sealed_at(0, 1, &layouts, 0x4000, &|_, _, _| {});
        let upd_ncz = ncz_entry(&upd_nca);

        let dir = tmpdir("ctrex-lz4");
        let nsp = dir.join("combo.nsz");
        fs::write(&nsp, pfs0(&[("base.nca", base), ("upd.ncz", upd_ncz)])).unwrap();
        let out = dir.join("out");
        let report = extract_with_update(&nsp, &nsp, &keys(), &out).unwrap();
        assert!(report.romfs_compressed);
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), logical);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn full_non_ctr_ex_update_extracts_without_merge() {
        let base_exefs = pfs0(&[("main", b"BASE".to_vec())]);
        let upd_exefs = pfs0(&[("main", b"FULL-UPDATE".to_vec())]);
        let base_img = romfs_image(&[("v.txt", b"v1")]);
        let upd_img = romfs_image(&[("v.txt", b"v2-full")]);
        let base = program(base_exefs, base_img);
        let upd = program(upd_exefs, upd_img.clone());

        let dir = tmpdir("full-update");
        let base_nsp = dir.join("base.nsp");
        let upd_nsp = dir.join("upd.nsp");
        fs::write(&base_nsp, pfs0(&[("base.nca", base)])).unwrap();
        fs::write(&upd_nsp, pfs0(&[("upd.nca", upd)])).unwrap();
        let out = dir.join("out");
        let report = extract_with_update(&base_nsp, &upd_nsp, &keys(), &out).unwrap();
        assert!(report.merge.is_none());
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"FULL-UPDATE");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), upd_img);
        fs::remove_dir_all(&dir).ok();
    }

    /// A delta whose RomFS section is `AesCtrExSkipLayerHash` (6): which ranges are plaintext comes
    /// from the AES-CTR-Ex table, never from the IVFC data offset.  The changed bytes sit at
    /// physical 0, below that offset (0x1000), and they **are** encrypted.
    #[test]
    fn a_ctr_ex_skip_layer_hash_update_follows_the_table_not_the_ivfc_boundary() {
        let exefs = pfs0(&[("main", b"MAIN-V22".to_vec())]);
        let (image, base_image) = pair_images();
        let base = program(exefs.clone(), base_image);
        let vlen = (0x1000 + image.len() as u64).div_ceil(0x200) * 0x200;
        let entries = pair_indirect();
        // [0, 0x10) encrypted, [0x10, tables) stored in plaintext.
        let mut ctr_table = bucket_table(PATCH_INDIRECT_AT, &[(0, PATCH_GEN), (0x10, PATCH_GEN)]);
        ctr_table[0x4000 + 0x10 + 0x10 + 8] = 1;
        let section = pair_section(&indirect_table(vlen, &entries), &ctr_table);
        let mut layouts = pair_layouts(exefs, &image, section, entries.len());
        layouts[1].encryption = EncryptionType::AES_CTR_EX_SKIP_LAYER_HASH;
        layouts[1].patch_info = Some(patch_info(
            (PATCH_INDIRECT_AT, 0x8000, entries.len() as u32),
            (PATCH_CTR_EX_AT, 0x8000, 2),
        ));
        let update = nca_sealed(0, 1, &layouts, &|index, start, buf| {
            if index == 0 {
                Ctr::decrypt(&KEY, 0, start, buf);
                return;
            }
            let header = ctr_ex::BucketTreeHeader {
                magic: ctr_ex::BKTR_MAGIC,
                version: ctr_ex::BKTR_VERSION,
                entry_count: 2,
            };
            let (tables, end) = (PATCH_INDIRECT_AT as usize, PATCH_END as usize);
            let ctr = CtrEx::new(&KEY, PATCH_UPPER, start, &header, &ctr_table).unwrap();
            ctr.decrypt_range(0, &mut buf[..tables]).unwrap();
            assert_ne!(&buf[..8], b"V22-DATA", "la plage 0 doit être chiffrée");
            Ctr::decrypt(
                &KEY,
                PATCH_UPPER,
                start + PATCH_INDIRECT_AT,
                &mut buf[tables..end],
            );
        });

        let dir = tmpdir("ctrex-skip");
        let nsp = dir.join("pair.nsp");
        fs::write(&nsp, pfs0(&[("base.nca", base), ("update.nca", update)])).unwrap();
        let out = dir.join("merged");
        extract_with_update(&nsp, &nsp, &keys(), &out).unwrap();
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);
        fs::remove_dir_all(&dir).ok();
    }

    /// A full update whose RomFS cannot be read says why, instead of "no CTR-Ex programme".
    #[test]
    fn a_broken_full_update_reports_its_own_error() {
        let base = program(
            pfs0(&[("main", b"BASE".to_vec())]),
            romfs_image(&[("v", b"1")]),
        );
        let mut upd = program(
            pfs0(&[("main", b"FULL".to_vec())]),
            romfs_image(&[("v", b"2")]),
        );
        upd.truncate(upd.len() - 0x200);
        let dir = tmpdir("full-update-bad");
        let (b, u) = (dir.join("base.nsp"), dir.join("upd.nsp"));
        fs::write(&b, pfs0(&[("base.nca", base)])).unwrap();
        fs::write(&u, pfs0(&[("upd.nca", upd)])).unwrap();
        let err = extract_with_update(&b, &u, &keys(), &dir.join("out")).unwrap_err();
        assert!(!err.to_string().contains("aucune NCA programme"), "{err}");
        fs::remove_dir_all(&dir).ok();
    }

    /// Rule 2: an update stored as a `.ncz` carries its `PatchInfo.indirect` table **in the clear**
    /// in the decompressed stream.  The merge must read it there and not apply CTR a second time —
    /// this test fails if it does, first on the pinned fact below (a plaintext table run through
    /// `from_patch_info` is noise, not a `BKTR` walk) and then on the merged bytes.
    #[test]
    fn an_ncz_update_has_its_indirect_table_in_the_clear() {
        let (base, update_ncz, image) = ncz_pair();
        let dir = tmpdir("ncz-merge");
        let nsz = dir.join("pair.nsz");
        fs::write(
            &nsz,
            pfs0(&[("base.nca", base), ("update.ncz", update_ncz)]),
        )
        .unwrap();
        let out = dir.join("merged");

        // The stored table parses as a tree, and the same bytes decrypted as if they were CTR-Ex
        // do not: that is the difference the merge must respect.
        let entries = pair_indirect();
        let vlen = (0x1000 + image.len() as u64).div_ceil(0x200) * 0x200;
        let plain = indirect_table(vlen, &entries);
        let header = ctr_ex::BucketTreeHeader {
            magic: ctr_ex::BKTR_MAGIC,
            version: ctr_ex::BKTR_VERSION,
            entry_count: entries.len() as u32,
        };
        let patch = ctr_ex::PatchInfo {
            indirect: ctr_ex::BucketInfo {
                offset: PATCH_INDIRECT_AT,
                size: plain.len() as u64,
                header,
            },
            aes_ctr_ex: ctr_ex::BucketInfo {
                offset: PATCH_CTR_EX_AT,
                size: 0,
                header,
            },
        };
        assert_eq!(
            IndirectTable::parse(&header, &plain)
                .unwrap()
                .entries()
                .len(),
            4,
            "la table en clair est un arbre lisible"
        );
        assert!(
            IndirectTable::from_patch_info(&KEY, PATCH_UPPER, 0, &patch, &plain).is_err(),
            "un second déchiffrement de la table en clair doit être refusé, pas accepté"
        );

        let report = extract_with_update(&nsz, &nsz, &keys(), &out).unwrap();
        assert_eq!(report.kind, "NSZ");
        assert_eq!(report.program, "update.ncz", "la mise à jour est le .ncz");
        let merge = report.merge.as_ref().expect("fusion");
        assert_eq!(merge.base, "base.nca");
        assert_eq!(merge.entries, 4);
        assert_eq!(merge.from_update, 0x1008, "hash pad + the changed 8 bytes");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);
        println!(
            "fusion .ncz : {} plages, {} depuis la mise à jour, image de {} octets",
            merge.entries, merge.from_update, merge.len
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// The MK8D v4.0.0 SuperXCI, measured: the merged tree against the base's own, and bytes that
    /// only the update holds.  Needs the 12 GB image:
    ///
    /// ```text
    /// HC_CTR_EX_XCI=…xci HC_CTR_EX_KEYS=…/prod.keys \
    ///   cargo test -p hc-vfs --release measured_base_plus_update -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "lit un XCI réel (HC_CTR_EX_XCI, HC_CTR_EX_KEYS)"]
    fn measured_base_plus_update() {
        let (Ok(xci), Ok(keys_path)) = (
            std::env::var("HC_CTR_EX_XCI"),
            std::env::var("HC_CTR_EX_KEYS"),
        ) else {
            eprintln!("HC_CTR_EX_XCI / HC_CTR_EX_KEYS absents, test sauté");
            return;
        };
        let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path).unwrap()).unwrap();
        let path = Path::new(&xci);
        let quiet = Options::default();

        let base_src = open_source(path, &keys, &quiet).unwrap();
        let update_src = open_source(path, &keys, &quiet).unwrap();
        let mut cnmts = read_cnmts(&base_src, &keys, &quiet);
        cnmts.extend(read_cnmts(&update_src, &keys, &quiet));

        let ui = update_program(&update_src.ncas, None).expect("mise à jour CTR-Ex");
        let update = &update_src.ncas[ui];
        let bi = base_program(&base_src.ncas, update.h.title_id, &cnmts).expect("base");
        let base = &base_src.ncas[bi];
        println!(
            "update {} gen {} ; base {} gen {}",
            update.r.name, update.h.generation, base.r.name, base.h.generation
        );
        println!(
            "version CNMT de la mise à jour : {:?}",
            program_version(&cnmts, update)
        );

        let merged = open_merge(
            &base_src.f,
            base,
            base_src.ticket_for(base),
            &update_src.f,
            update,
            update_src.ticket_for(update),
            &keys,
            &quiet,
        )
        .unwrap();
        println!(
            "image fusionnée {} octets — {} plages, {} depuis la base, {} depuis la mise à jour",
            merged.len(),
            merged.table.entries().len(),
            merged.table.bytes(IndirectSource::Base),
            merged.table.bytes(IndirectSource::Update)
        );

        // The merged tree, read through the merge itself.
        let header =
            romfs::Header::parse(&merged.read_bytes(0, romfs::HEADER_LEN).unwrap()).unwrap();
        let (from, to) = header.tables();
        let window = merged.read_bytes(from, (to - from) as usize).unwrap();
        let logical = romfs::RomFs::from_tables(&header, &window, from).unwrap();
        println!(
            "arbre fusionné : {} entrées, {} octets de fichiers (tables 0x{from:x}..0x{to:x})",
            logical.entries.len(),
            logical.total_size()
        );
        assert!(logical.entries.len() > 4000, "{}", logical.entries.len());

        // The base's own tree, from its NCA.
        let base_section = base.h.romfs_section().unwrap();
        let base_image = Image::open(
            &base_src.f,
            base,
            base_section,
            &keys,
            base_src.ticket_for(base),
            &quiet,
        )
        .unwrap();
        let bh =
            romfs::Header::parse(&base_image.read_bytes(0, romfs::HEADER_LEN).unwrap()).unwrap();
        let (bf, bt) = bh.tables();
        let bw = base_image.read_bytes(bf, (bt - bf) as usize).unwrap();
        let base_tree = romfs::RomFs::from_tables(&bh, &bw, bf).unwrap();
        println!(
            "arbre de base : {} entrées, {} octets de fichiers",
            base_tree.entries.len(),
            base_tree.total_size()
        );

        // Paths the update adds, and paths whose size it changes.
        let known: std::collections::BTreeMap<&str, &romfs::Entry> = base_tree
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();
        let added: Vec<&romfs::Entry> = logical
            .entries
            .iter()
            .filter(|e| !known.contains_key(e.path.as_str()))
            .collect();
        let resized: Vec<(&romfs::Entry, u64)> = logical
            .entries
            .iter()
            .filter_map(|e| {
                let b = known.get(e.path.as_str())?;
                (b.size != e.size).then_some((e, b.size))
            })
            .collect();
        println!(
            "{} chemins nouveaux, {} chemins de taille changée ; ex. {:?} (base {} octets → v22 {} octets)",
            added.len(),
            resized.len(),
            resized.first().map(|(e, _)| e.path.as_str()),
            resized.first().map(|(_, b)| *b).unwrap_or(0),
            resized.first().map(|(e, _)| e.size).unwrap_or(0)
        );
        assert!(
            !added.is_empty(),
            "aucun chemin nouveau : pas une mise à jour"
        );
        assert!(!resized.is_empty(), "aucune taille changée");

        // Bytes: the same path must differ (from the update), and a path the tree leaves to the
        // base must be byte-identical to the base's own copy.
        let mut shown = 0;
        for (entry, _) in &resized {
            let n = (entry.size as usize).min(0x1000);
            let now = merged.read_bytes(entry.offset, n).unwrap();
            let before = base_image
                .read_bytes(
                    known[entry.path.as_str()].offset,
                    n.min(known[entry.path.as_str()].size as usize),
                )
                .unwrap();
            if now == before {
                continue;
            }
            let (index, start, _) = merged
                .table
                .cover(merged.patch_origin + entry.offset)
                .unwrap();
            assert_eq!(merged.table.entries()[index].source, IndirectSource::Update);
            println!(
                "  {} : {} octets, sert de la mise à jour (plage {index} 0x{start:x}) ; v22 {:02x?} ≠ base {:02x?}",
                entry.path,
                entry.size,
                &now[..16],
                &before[..16]
            );
            shown += 1;
            if shown == 3 {
                break;
            }
        }
        assert_eq!(shown, 3, "trois fichiers changés attendus");

        let mut checked = 0;
        for entry in logical.entries.iter().filter(|e| e.size > 0x100) {
            let last = merged.patch_origin + entry.offset + entry.size - 1;
            let (i0, _, _) = merged
                .table
                .cover(merged.patch_origin + entry.offset)
                .unwrap();
            let (i1, _, _) = merged.table.cover(last).unwrap();
            if merged.table.entries()[i0].source != IndirectSource::Base
                || merged.table.entries()[i1].source != IndirectSource::Base
            {
                continue;
            }
            let Some(b) = known.get(entry.path.as_str()) else {
                continue;
            };
            if b.size != entry.size {
                continue;
            }
            let n = entry.size.min(0x4000) as usize;
            let now = merged.read_bytes(entry.offset, n).unwrap();
            let before = base_image.read_bytes(b.offset, n).unwrap();
            assert_eq!(
                now, before,
                "{}: plage servie par la base mais octets différents",
                entry.path
            );
            if checked == 0 {
                println!(
                    "  {} : {} octets identiques à la base (plage {i0}, servie par la base)",
                    entry.path, entry.size
                );
            }
            checked += 1;
            if checked == 3 {
                break;
            }
        }
        assert!(checked > 0, "aucun fichier servi par la base");
    }

    /// Raw-deflate compressed NACP title area (Super Mario Bros. Wonder 1.2.1): u16 LE length +
    /// raw deflate stream inflating to 0x6000 bytes (32 languages × 0x300).
    #[test]
    fn nacp_name_supports_raw_deflate_compressed_title_area() {
        // 1. Plain uncompressed NACP: slot 0 and fallback to slot 2
        let mut plain = vec![0u8; 0x4000];
        plain[0..11].copy_from_slice(b"Plain Title");
        assert_eq!(nacp_name(&plain).as_deref(), Some("Plain Title"));

        let mut plain_jp = vec![0u8; 0x4000];
        plain_jp[2 * 0x300..2 * 0x300 + 8].copy_from_slice(b"JP Title");
        assert_eq!(nacp_name(&plain_jp).as_deref(), Some("JP Title"));

        // Helper: encode any byte slice as RFC 1951 raw-deflate stored blocks (final block flag on last).
        let deflate_stored = |data: &[u8]| -> Vec<u8> {
            let mut out = Vec::new();
            let chunks: Vec<&[u8]> = data.chunks(0x4000).collect();
            for (i, ch) in chunks.iter().enumerate() {
                let last = if i + 1 == chunks.len() { 1u8 } else { 0u8 };
                out.push(last); // BFINAL=last, BTYPE=00 (stored)
                let len = ch.len() as u16;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&(!len).to_le_bytes());
                out.extend_from_slice(ch);
            }
            out
        };

        // 2. Compressed NACP with 0x6000-byte title table (language slot 18, past the old 16-slot cap)
        let mut table = vec![0u8; 0x6000];
        let title = b"Super Mario Bros. Wonder";
        table[18 * 0x300..18 * 0x300 + title.len()].copy_from_slice(title);
        // Stored deflate of 0x6000 bytes is > 0x2ffe, so test fixed-Huffman deflate via a tiny helper
        // that encodes a real compressed stream (using back-references for the zero runs).
        // First verify inflate_raw on a stored stream directly:
        let stored_z = deflate_stored(b"hello world");
        assert_eq!(
            inflate_raw(&stored_z, 64).as_deref(),
            Some(&b"hello world"[..])
        );

        // Build a valid fixed-Huffman raw deflate stream for a 0x6000-byte table whose slot 0 is
        // "Wonder" and the rest is zeros:
        // Use a real zlib/raw-deflate payload generated for ("Wonder" + 0x5ffa * b'\0')? Better:
        // construct a valid fixed-Huffman stream programmatically with a 1-byte zero + repeated
        // len=258 dist=1 back-references!
        struct BitWriter {
            out: Vec<u8>,
            bit: u32,
            cnt: u32,
        }
        impl BitWriter {
            fn put(&mut self, val: u32, n: u32) {
                self.bit |= val << self.cnt;
                self.cnt += n;
                while self.cnt >= 8 {
                    self.out.push((self.bit & 0xff) as u8);
                    self.bit >>= 8;
                    self.cnt -= 8;
                }
            }
            fn put_rev(&mut self, val: u32, n: u32) {
                let mut r = 0u32;
                for i in 0..n {
                    if (val >> i) & 1 != 0 {
                        r |= 1 << (n - 1 - i);
                    }
                }
                self.put(r, n);
            }
            fn lit_fixed(&mut self, sym: u16) {
                if sym <= 143 {
                    self.put_rev(0x30 + sym as u32, 8);
                } else if sym <= 255 {
                    self.put_rev(0x190 + (sym as u32 - 144), 9);
                } else if sym <= 279 {
                    self.put_rev(sym as u32 - 256, 7);
                } else {
                    self.put_rev(0xC0 + (sym as u32 - 280), 8);
                }
            }
            fn finish(mut self) -> Vec<u8> {
                if self.cnt > 0 {
                    self.out.push((self.bit & 0xff) as u8);
                }
                self.out
            }
        }
        let compress_zero_padded = |prefix: &[u8], total: usize| -> Vec<u8> {
            let mut bw = BitWriter {
                out: Vec::new(),
                bit: 0,
                cnt: 0,
            };
            bw.put(1, 1); // BFINAL = 1
            bw.put(1, 2); // BTYPE = 01 (fixed Huffman)
            for &b in prefix {
                bw.lit_fixed(b as u16);
            }
            let mut rem = total - prefix.len();
            if rem > 0 {
                bw.lit_fixed(0);
                rem -= 1;
            }
            while rem >= 258 {
                bw.lit_fixed(285); // length 258
                bw.put_rev(0, 5); // distance 1
                rem -= 258;
            }
            for _ in 0..rem {
                bw.lit_fixed(0);
            }
            bw.lit_fixed(256); // end of block
            bw.finish()
        };

        let z = compress_zero_padded(b"Super Mario Bros. Wonder", 0x6000);
        assert!(z.len() <= 0x2ffe);
        assert_eq!(inflate_raw(&z, 0x6001).unwrap().len(), 0x6000);
        let mut comp_nacp = vec![0u8; 0x4000];
        comp_nacp[0..2].copy_from_slice(&(z.len() as u16).to_le_bytes());
        comp_nacp[2..2 + z.len()].copy_from_slice(&z);
        assert_eq!(
            nacp_name(&comp_nacp).as_deref(),
            Some("Super Mario Bros. Wonder")
        );

        // 3. Compressed NACP with wrong inflated length (not 0x6000) does not misread as compressed
        let z_short = compress_zero_padded(b"Short", 0x100);
        let mut short_nacp = vec![0u8; 0x4000];
        short_nacp[0..2].copy_from_slice(&(z_short.len() as u16).to_le_bytes());
        short_nacp[2..2 + z_short.len()].copy_from_slice(&z_short);
        assert_ne!(nacp_name(&short_nacp).as_deref(), Some("Short"));
    }

    /// `patch_keeps_data` (Pokémon Legends: Z-A 1.0.1): code-only update with empty AES-CTR-Ex
    /// table and matching IVFC hash data reads ExeFS from the update and RomFS from the base.
    #[test]
    fn patch_keeps_data_detects_code_only_update_and_extracts_base_romfs() {
        // Helper to build a minimal Header with explicit RomFS FS header bytes
        let make_header = |magic: &[u8; 4],
                           fs_type: u8,
                           hash_type: u8,
                           enc: u8,
                           ivfc_bytes: &[u8],
                           patch: Option<[u8; 0x40]>,
                           sparse_gen: u16,
                           comp_size: u64|
         -> Header {
            let mut raw = vec![0u8; 0xC00];
            raw[0x200..0x204].copy_from_slice(magic);
            put32(&mut raw, 0x240 + 0x10, 0x10); // section 1 start_block
            put32(&mut raw, 0x244 + 0x10, 0x20); // section 1 end_block
            let h = 0x400 + 0x200; // section 1 FS header
            raw[h + 2] = fs_type;
            raw[h + 3] = hash_type;
            raw[h + 4] = enc;
            raw[h + 8..h + 8 + ivfc_bytes.len()].copy_from_slice(ivfc_bytes);
            if let Some(p) = patch {
                raw[h + 0x100..h + 0x140].copy_from_slice(&p);
            }
            raw[h + 0x148 + 0x28..h + 0x148 + 0x2A].copy_from_slice(&sparse_gen.to_le_bytes());
            raw[h + COMPRESSION_INFO_AT + 8..h + COMPRESSION_INFO_AT + 16]
                .copy_from_slice(&comp_size.to_le_bytes());
            Header {
                content: Content::Program,
                generation: 1,
                kaek_index: 0,
                size: 0x4000,
                title_id: TITLE,
                context_id: 0,
                raw,
            }
        };

        let ivfc_sb = ivfc(0x1000, 0x400);
        let empty_enc_patch = patch_info((0x1000, 0x8000, 1), (0x9000, 0x4000, 0));
        let base_h = make_header(b"NCA3", 0, 3, 3, &ivfc_sb[..0xF8], None, 0, 0);
        let upd_h = make_header(
            b"NCA3",
            0,
            3,
            4,
            &ivfc_sb[..0xF8],
            Some(empty_enc_patch),
            0,
            0,
        );
        assert!(patch_keeps_data(&base_h, &upd_h));

        // Negative cases
        let non_empty_patch = patch_info((0x1000, 0x8000, 1), (0x9000, 0x4000, 1));
        assert!(!patch_keeps_data(
            &base_h,
            &make_header(
                b"NCA3",
                0,
                3,
                4,
                &ivfc_sb[..0xF8],
                Some(non_empty_patch),
                0,
                0
            )
        ));
        let mut diff_ivfc = ivfc_sb[..0xF8].to_vec();
        diff_ivfc[0x40] ^= 0xFF;
        assert!(!patch_keeps_data(
            &base_h,
            &make_header(b"NCA3", 0, 3, 4, &diff_ivfc, Some(empty_enc_patch), 0, 0)
        ));
        assert!(!patch_keeps_data(
            &make_header(b"NCA3", 0, 3, 3, &ivfc_sb[..0xF8], None, 1, 0),
            &upd_h
        ));
        assert!(!patch_keeps_data(
            &base_h,
            &make_header(
                b"NCA3",
                0,
                3,
                4,
                &ivfc_sb[..0xF8],
                Some(empty_enc_patch),
                0,
                0x8000
            )
        ));
        assert!(!patch_keeps_data(
            &base_h,
            &make_header(
                b"NCA3",
                0,
                3,
                3,
                &ivfc_sb[..0xF8],
                Some(empty_enc_patch),
                0,
                0
            )
        ));

        // End-to-end extraction with base + code-only update
        let img = romfs_image(&[("hello.txt", b"base-romfs-content")]);
        let sb = ivfc(0x1000, img.len() as u64);
        let mut base_plain = vec![0u8; 0x1000];
        base_plain.extend_from_slice(&img);
        let base_exefs = pfs0(&[("main", b"BASE-MAIN".to_vec())]);
        let upd_exefs = pfs0(&[("main", b"UPD-MAIN-101".to_vec())]);

        // Helper to seal an NCA with HashType=3 on section 1 (RomFS)
        let seal_with_hash_type = |generation: u8, sections: &[Layout]| -> Vec<u8> {
            let mut nca = nca_sealed(0, generation, sections, &|i, start, buf| {
                Ctr::decrypt(&KEY, sections[i].upper, start, buf);
            });
            // Patch HashType = 3 on section 1 inside the decrypted header and re-encrypt
            let mut hdr = nca[..0xC00].to_vec();
            Xts::new(&HKEY).decrypt(0, &mut hdr);
            hdr[0x400 + 0x200 + 3] = 3; // section 1 HashType = Ivfc
            Xts::new(&HKEY).encrypt(0, &mut hdr);
            nca[..0xC00].copy_from_slice(&hdr);
            nca
        };

        let base_nca = seal_with_hash_type(
            1,
            &[
                Layout {
                    fs_type: 1,
                    encryption: 3,
                    upper: 1,
                    ivfc: None,
                    patch_info: None,
                    sparse: None,
                    compression: None,
                    plain: base_exefs,
                },
                Layout {
                    fs_type: 0,
                    encryption: 3,
                    upper: 2,
                    ivfc: Some(sb.clone()),
                    patch_info: None,
                    sparse: None,
                    compression: None,
                    plain: base_plain,
                },
            ],
        );
        let upd_nca = seal_with_hash_type(
            1,
            &[
                Layout {
                    fs_type: 1,
                    encryption: 3,
                    upper: 1,
                    ivfc: None,
                    patch_info: None,
                    sparse: None,
                    compression: None,
                    plain: upd_exefs,
                },
                Layout {
                    fs_type: 0,
                    encryption: 4,
                    upper: PATCH_UPPER,
                    ivfc: Some(sb),
                    patch_info: Some(empty_enc_patch),
                    sparse: None,
                    compression: None,
                    plain: vec![0u8; 0x1000],
                },
            ],
        );

        let dir = tmpdir("patch-keeps-data");
        let base_nsp = dir.join("base.nsp");
        let upd_nsp = dir.join("upd.nsp");
        fs::write(&base_nsp, pfs0(&[("base.nca", base_nca)])).unwrap();
        fs::write(&upd_nsp, pfs0(&[("upd.nca", upd_nca)])).unwrap();
        let out = dir.join("extract");
        let report = extract_with_update(&base_nsp, &upd_nsp, &keys(), &out).unwrap();
        assert_eq!(report.program, "upd.nca");
        assert!(report.merge.is_none());
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"UPD-MAIN-101");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), img);
        fs::remove_dir_all(&dir).ok();
    }

    /// Update-added standalone program (`SelfContainedSection`, XCOM 2): a CTR-Ex update program
    /// with no matching base program extracts cleanly when every indirect entry has `source == 1`
    /// (`IndirectSource::Update`), and is refused when any entry needs `source == 0` (`Base`).
    #[test]
    fn self_contained_update_added_program_extracts_without_base() {
        let img = romfs_image(&[("wotc.bin", b"STANDALONE-UPDATE-PROGRAM")]);
        let pad = 0x1000u64;
        let sb = ivfc(pad, img.len() as u64);
        let payload_len = pad + img.len() as u64;
        let indirect_at = payload_len.div_ceil(0x10) * 0x10;
        let ctr_at = indirect_at + 0x8000;
        let total_len = ctr_at + 0x8000;

        let build_standalone_upd = |entries: &[(u64, u64, u32)]| -> Vec<u8> {
            let ind = indirect_table(indirect_at, entries);
            let ctr = bucket_table(indirect_at, &[(0, PATCH_GEN)]);
            let mut sec = vec![0u8; total_len as usize];
            sec[pad as usize..pad as usize + img.len()].copy_from_slice(&img);
            sec[indirect_at as usize..indirect_at as usize + 0x8000].copy_from_slice(&ind);
            sec[ctr_at as usize..ctr_at as usize + 0x8000].copy_from_slice(&ctr);
            let pinfo = patch_info(
                (indirect_at, 0x8000, entries.len() as u32),
                (ctr_at, 0x8000, 1),
            );
            let exefs = pfs0(&[("main", b"WOTC-MAIN".to_vec())]);
            let sections = [
                Layout {
                    fs_type: 1,
                    encryption: 3,
                    upper: 1,
                    ivfc: None,
                    patch_info: None,
                    sparse: None,
                    compression: None,
                    plain: exefs,
                },
                Layout {
                    fs_type: 0,
                    encryption: 4,
                    upper: PATCH_UPPER,
                    ivfc: Some(sb.clone()),
                    patch_info: Some(pinfo),
                    sparse: None,
                    compression: None,
                    plain: sec,
                },
            ];
            let ctr_plain = ctr.clone();
            nca_sealed(0, 1, &sections, &|i, start, buf| {
                if i == 0 {
                    Ctr::decrypt(&KEY, sections[0].upper, start, buf);
                } else {
                    let parsed = PatchInfo::parse(&{
                        let mut fs = vec![0u8; 0x200];
                        fs[0x100..0x140].copy_from_slice(&pinfo);
                        fs
                    })
                    .unwrap();
                    let ce = CtrEx::new(
                        &KEY,
                        PATCH_UPPER,
                        start,
                        &parsed.aes_ctr_ex.header,
                        &ctr_plain,
                    )
                    .unwrap();
                    ce.decrypt_range(0, &mut buf[..indirect_at as usize])
                        .unwrap();
                    Ctr::decrypt(
                        &KEY,
                        PATCH_UPPER,
                        start + indirect_at,
                        &mut buf[indirect_at as usize..],
                    );
                }
            })
        };

        // Base NSP carries a different title ID (no base program for TITLE)
        let mut other_base = nca_sealed(
            0,
            1,
            &[
                Layout {
                    fs_type: 1,
                    encryption: 3,
                    upper: 1,
                    ivfc: None,
                    patch_info: None,
                    sparse: None,
                    compression: None,
                    plain: pfs0(&[("main", b"OTHER".to_vec())]),
                },
                Layout {
                    fs_type: 0,
                    encryption: 3,
                    upper: 2,
                    ivfc: Some(sb.clone()),
                    patch_info: None,
                    sparse: None,
                    compression: None,
                    plain: vec![0u8; payload_len as usize],
                },
            ],
            &|i, start, buf| Ctr::decrypt(&KEY, if i == 0 { 1 } else { 2 }, start, buf),
        );
        let mut hdr = other_base[..0xC00].to_vec();
        Xts::new(&HKEY).decrypt(0, &mut hdr);
        put64(&mut hdr, 0x210, TITLE + 0x1000);
        Xts::new(&HKEY).encrypt(0, &mut hdr);
        other_base[..0xC00].copy_from_slice(&hdr);

        let dir = tmpdir("self-contained-upd");
        let base_nsp = dir.join("base.nsp");
        fs::write(&base_nsp, pfs0(&[("other.nca", other_base)])).unwrap();

        // 1. All indirect entries have source = 1 (Update) -> extracts cleanly
        let ok_upd = build_standalone_upd(&[(0, 0, 1)]);
        let upd_nsp = dir.join("upd_ok.nsp");
        fs::write(&upd_nsp, pfs0(&[("wotc.nca", ok_upd)])).unwrap();
        let out = dir.join("extract");
        let report = extract_with_update(&base_nsp, &upd_nsp, &keys(), &out).unwrap();
        assert_eq!(report.program, "wotc.nca");
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"WOTC-MAIN");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), img);

        // 2. An indirect entry with source = 0 (Base) -> refused because no base NCA exists
        let bad_upd = build_standalone_upd(&[(0, 0, 0)]);
        let bad_nsp = dir.join("upd_bad.nsp");
        fs::write(&bad_nsp, pfs0(&[("wotc_bad.nca", bad_upd)])).unwrap();
        let err =
            extract_with_update(&base_nsp, &bad_nsp, &keys(), &dir.join("out_bad")).unwrap_err();
        assert!(matches!(err, Error::Bad(_)), "{err}");

        fs::remove_dir_all(&dir).ok();
    }

    /// Program with no RomFS data section (`!SectionExists(1)`, ANIMAL WELL 1.0.10): extracts
    /// ExeFS and writes a valid empty `RomFS.img` in both `extract_to` and `extract_with_update`.
    #[test]
    fn program_without_romfs_section_extracts_exefs_and_empty_romfs() {
        let make_exefs_only = |generation: u8, main_bytes: &[u8]| -> Vec<u8> {
            let exefs = pfs0(&[("main", main_bytes.to_vec())]);
            let sections = [Layout {
                fs_type: 1,
                encryption: 3,
                upper: 1,
                ivfc: None,
                patch_info: None,
                sparse: None,
                compression: None,
                plain: exefs,
            }];
            nca_sealed(0, generation, &sections, &|_, start, buf| {
                Ctr::decrypt(&KEY, 1, start, buf);
            })
        };

        let dir = tmpdir("no-romfs-section");
        let base_nsp = dir.join("animal_well_base.nsp");
        let upd_nsp = dir.join("animal_well_upd.nsp");
        fs::write(
            &base_nsp,
            pfs0(&[("base.nca", make_exefs_only(1, b"AW-100"))]),
        )
        .unwrap();
        fs::write(
            &upd_nsp,
            pfs0(&[("upd.nca", make_exefs_only(1, b"AW-1010"))]),
        )
        .unwrap();

        // 1. Standalone extract_to
        let out1 = dir.join("out1");
        let r1 = extract_to(&base_nsp, &keys(), &out1).unwrap();
        assert_eq!(r1.program, "base.nca");
        assert_eq!(fs::read(out1.join("ExeFS/main")).unwrap(), b"AW-100");
        let romfs_bytes = fs::read(out1.join(ROMFS_IMG)).unwrap();
        let header = romfs::Header::parse(&romfs_bytes).unwrap();
        let (from, to) = header.tables();
        let tree =
            romfs::RomFs::from_tables(&header, &romfs_bytes[from as usize..to as usize], from)
                .unwrap();
        assert!(tree.entries.is_empty());

        // 2. Base + update extract_with_update
        let out2 = dir.join("out2");
        let r2 = extract_with_update(&base_nsp, &upd_nsp, &keys(), &out2).unwrap();
        assert_eq!(r2.program, "upd.nca");
        assert_eq!(fs::read(out2.join("ExeFS/main")).unwrap(), b"AW-1010");
        let romfs_bytes2 = fs::read(out2.join(ROMFS_IMG)).unwrap();
        assert_eq!(romfs_bytes2, romfs_bytes);

        fs::remove_dir_all(&dir).ok();
    }
}

// ---- integrity and refusals by name: HierarchicalSha256, SkipLayerHash, NCZBLOCK ----------------------------

#[cfg(test)]
mod integrity_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    // The same synthetic world as `tests`, kept separate so these additions touch none of it.
    const HKEY: [u8; 32] = [0x42; 32];
    const KAEK: [u8; 16] = [0x11; 16];
    const KEY: [u8; 16] = [0x22; 16];
    const TITLE: u64 = 0x0100_0000_0000_0002;
    const BLOCK: u32 = 0x200;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn keys() -> Keys {
        Keys::parse(&format!(
            "header_key = {}\nkey_area_key_application_00 = {}\n",
            hex(&HKEY),
            hex(&KAEK)
        ))
        .unwrap()
    }

    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put64(b: &mut [u8], at: usize, v: u64) {
        b[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    fn sha(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }

    fn pfs0(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let names: Vec<u8> = files
            .iter()
            .flat_map(|(n, _)| n.as_bytes().iter().copied().chain(std::iter::once(0)))
            .collect();
        let mut out = b"PFS0".to_vec();
        out.extend_from_slice(&(files.len() as u32).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        let (mut data, mut name) = (0u64, 0u32);
        for (n, body) in files {
            out.extend_from_slice(&data.to_le_bytes());
            out.extend_from_slice(&(body.len() as u64).to_le_bytes());
            out.extend_from_slice(&name.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            data += body.len() as u64;
            name += n.len() as u32 + 1;
        }
        out.extend_from_slice(&names);
        for (_, body) in files {
            out.extend_from_slice(body);
        }
        out
    }

    /// The smallest RomFS image `extract` accepts: one file, metadata after the data.
    fn romfs_image() -> Vec<u8> {
        let (data_start, body) = (0x200u64, b"romfs-data".to_vec());
        let dir_meta = data_start + 0x10;
        let file_meta = dir_meta + 0x18;
        let name = b"a.bin";
        let mut img = vec![0u8; (file_meta + 0x20 + 8) as usize];
        for (at, v) in [
            (0x00, 0x50),
            (0x08, dir_meta),
            (0x10, 0x18),
            (0x18, dir_meta),
            (0x20, 0x18),
            (0x28, file_meta),
            (0x30, 0x28),
            (0x38, file_meta),
            (0x40, 0x28),
            (0x48, data_start),
        ] {
            put64(&mut img, at, v);
        }
        img[0x200..0x200 + body.len()].copy_from_slice(&body);
        let d = dir_meta as usize;
        put32(&mut img, d + 0x04, u32::MAX);
        put32(&mut img, d + 0x08, u32::MAX);
        put32(&mut img, d + 0x10, u32::MAX);
        let a = file_meta as usize;
        put32(&mut img, a + 0x04, u32::MAX);
        put64(&mut img, a + 0x10, body.len() as u64);
        put32(&mut img, a + 0x18, u32::MAX);
        put32(&mut img, a + 0x1C, name.len() as u32);
        img[a + 0x20..a + 0x20 + name.len()].copy_from_slice(name);
        img
    }

    /// `[0x1000 pad][image]` with the two IVFC levels `extract` reads its image start from.
    fn romfs_plain_and_superblock() -> (Vec<u8>, Vec<u8>) {
        let image = romfs_image();
        let pad = 0x1000u64;
        let mut plain = vec![0u8; pad as usize];
        plain.extend_from_slice(&image);
        let mut sb = vec![0u8; romfs::IVFC_SUPERBLOCK_LEN];
        sb[0..4].copy_from_slice(b"IVFC");
        put32(&mut sb, 0x08, 0x20);
        for (i, (off, size)) in [(0u64, pad), (pad, image.len() as u64)].iter().enumerate() {
            put64(&mut sb, 0x10 + i * 0x18, *off);
            put64(&mut sb, 0x18 + i * 0x18, *size);
            put32(&mut sb, 0x20 + i * 0x18, 14);
        }
        (plain, sb)
    }

    /// An ExeFS section as Nintendo lays one out: `[hash table][pad to 0x200][PFS0]`, and the
    /// fs-header's `HierarchicalSha256` data (hash data at `FsHeader + 0x8`) describing it.  The
    /// PFS0 spans several 0x200 blocks and its last one is short.
    fn hashed_exefs() -> (Vec<u8>, Vec<u8>, [u8; 32], u64) {
        let main: Vec<u8> = (0..0x5a3).map(|i| (i * 13 % 251) as u8).collect();
        let pfs = pfs0(&[("main", main), ("main.npdm", b"META-NPDM".to_vec())]);
        let mut table = Vec::new();
        for chunk in pfs.chunks(BLOCK as usize) {
            table.extend_from_slice(&sha(chunk));
        }
        let data_at = (table.len() as u64).div_ceil(0x200) * 0x200;
        let mut plain = vec![0u8; data_at as usize];
        plain[..table.len()].copy_from_slice(&table);
        plain.extend_from_slice(&pfs);
        let master = sha(&table);
        let mut hd = vec![0u8; 0xF8];
        hd[..32].copy_from_slice(&master);
        put32(&mut hd, 0x20, BLOCK);
        put32(&mut hd, 0x24, 2);
        put64(&mut hd, 0x28, 0);
        put64(&mut hd, 0x30, table.len() as u64);
        put64(&mut hd, 0x38, data_at);
        put64(&mut hd, 0x40, pfs.len() as u64);
        (plain, hd, master, data_at)
    }

    struct Sec {
        fs_type: u8,
        hash_type: u8,
        encryption: u8,
        hash_data: Vec<u8>,
        plain: Vec<u8>,
    }

    /// A program NCA: section 0 the hashed ExeFS, section 1 the RomFS, AES-CTR (upper counter 0)
    /// unless `seal` is false (a `.ncz` body holds the NCA decrypted).  `first` is where section 0
    /// starts: 0xC00 for a plain NCA, 0x4000 for one meant to be wrapped in a `.ncz`.
    fn program(
        exefs_encryption: u8,
        romfs_encryption: u8,
        first: u64,
        seal: bool,
    ) -> (Vec<u8>, [u8; 32], u64) {
        let (exefs, hd, master, data_at) = hashed_exefs();
        let (romfs, sb) = romfs_plain_and_superblock();
        let sections = [
            Sec {
                fs_type: 1,
                hash_type: 2,
                encryption: exefs_encryption,
                hash_data: hd,
                plain: exefs,
            },
            Sec {
                fs_type: 0,
                hash_type: 3,
                encryption: romfs_encryption,
                hash_data: sb,
                plain: romfs,
            },
        ];
        let mut cursor = first;
        let mut out_sections = Vec::new();
        for s in &sections {
            let start = cursor;
            cursor += (s.plain.len() as u64).div_ceil(0x200) * 0x200;
            out_sections.push((start, cursor));
        }
        let mut out = vec![0u8; cursor as usize];
        let mut raw = vec![0u8; 0xC00];
        raw[0x200..0x204].copy_from_slice(b"NCA3");
        raw[0x205] = 0;
        raw[0x206] = 1;
        put64(&mut raw, 0x208, cursor);
        put64(&mut raw, 0x210, TITLE);
        for (i, s) in sections.iter().enumerate() {
            let (start, end) = out_sections[i];
            put32(&mut raw, 0x240 + i * 0x10, (start / 0x200) as u32);
            put32(&mut raw, 0x244 + i * 0x10, (end / 0x200) as u32);
            let h = 0x400 + i * 0x200;
            raw[h] = 2;
            raw[h + 2] = s.fs_type;
            raw[h + 3] = s.hash_type;
            raw[h + 4] = s.encryption;
            raw[h + 8..h + 8 + s.hash_data.len()].copy_from_slice(&s.hash_data);
            let mut block = s.plain.clone();
            block.resize((end - start) as usize, 0);
            if seal {
                let enc_from = if s.encryption == EncryptionType::AES_CTR_SKIP_LAYER_HASH {
                    if s.fs_type == 1 {
                        data_at as usize
                    } else {
                        0x1000
                    }
                } else {
                    0
                };
                if enc_from < block.len() {
                    Ctr::decrypt(&KEY, 0, start + enc_from as u64, &mut block[enc_from..]);
                }
            }
            out[start as usize..end as usize].copy_from_slice(&block);
        }
        let mut ka = KEY;
        ibuilder_shadersplit::aes::Aes128::new(&KAEK).encrypt_block(&mut ka);
        raw[0x300 + 32..0x300 + 48].copy_from_slice(&ka);
        Xts::new(&HKEY).encrypt(0, &mut raw);
        out[..0xC00].copy_from_slice(&raw);
        (out, master, out_sections[0].0 + data_at)
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d =
            std::env::temp_dir().join(format!("hc-vfs-integrity-{}-{tag}-{n}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn nsp_of(dir: &Path, name: &str, files: &[(&str, Vec<u8>)]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, pfs0(files)).unwrap();
        p
    }

    /// Blueprint §5.1.1 on a synthetic NCA: the master hash is recomputed, the PFS0 is at the data
    /// layer, the report carries the proof; without the option nothing is checked.
    #[test]
    fn the_exefs_hierarchical_sha256_is_verified_against_the_master_hash() {
        let (prog, master, _) = program(3, 3, 0xC00, true);
        let dir = tmpdir("sha-ok");
        let nsp = nsp_of(&dir, "game.nsp", &[("prog.nca", prog)]);
        let say = |_: &str| {};

        let report = extract_to_with(
            &nsp,
            &keys(),
            &dir.join("v"),
            &Options::with_say(&say).with_exefs_verification(),
        )
        .unwrap();
        let proof = report.exefs_hash.expect("preuve ExeFS");
        assert_eq!(proof.master, master);
        assert!(proof.master_ok);
        assert_eq!(proof.block_size, BLOCK);
        assert_eq!(proof.blocks, 3, "0x5fb octets de PFS0 en blocs de 0x200");
        assert_eq!(
            fs::read(dir.join("v/ExeFS/main.npdm")).unwrap(),
            b"META-NPDM"
        );

        let quiet = extract_to(&nsp, &keys(), &dir.join("q")).unwrap();
        assert!(
            quiet.exefs_hash.is_none(),
            "vérification demandée seulement par l'option"
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// One flipped ciphertext byte in the ExeFS data (CTR: one flipped plaintext byte) is refused
    /// as `ExeFsHash`, naming the NCA, the layer, the block and its offset — and nothing is written.
    /// The same byte in the hash table fails the master hash instead.
    #[test]
    fn a_one_byte_corruption_of_the_exefs_is_named() {
        let (prog, _, data_abs) = program(3, 3, 0xC00, true);
        let dir = tmpdir("sha-bad");
        let opts = Options::default().with_exefs_verification();

        let mut bad = prog.clone();
        let flip = data_abs + 2 * BLOCK as u64 + 0x11;
        bad[flip as usize] ^= 0x01;
        let nsp = nsp_of(&dir, "data.nsp", &[("prog.nca", bad)]);
        let err = extract_to_with(&nsp, &keys(), &dir.join("d"), &opts).unwrap_err();
        match &err {
            Error::ExeFsHash {
                nca,
                section,
                error,
            } => {
                assert!(nca.starts_with("prog.nca"), "{nca}");
                assert_eq!(*section, 0);
                assert!(
                    matches!(
                        error.as_ref(),
                        hierarchical_sha256::Error::BlockMismatch {
                            layer: 1,
                            block: 2,
                            ..
                        }
                    ),
                    "{error}"
                );
            }
            other => panic!("{other}"),
        }
        assert!(err.to_string().contains("couche 1 bloc 2"), "{err}");
        assert!(
            !dir.join("d/ExeFS/main").exists(),
            "aucun module écrit d'une ExeFS invalide"
        );

        // Without the check the same corruption goes through: the option is what proves.
        assert!(extract_to(&nsp, &keys(), &dir.join("u")).is_ok());

        let mut bad = prog;
        bad[0xC00 + 5] ^= 0x80; // section 0 starts at 0xC00: the hash table
        let nsp = nsp_of(&dir, "table.nsp", &[("prog.nca", bad)]);
        let err = extract_to_with(&nsp, &keys(), &dir.join("t"), &opts).unwrap_err();
        assert!(
            matches!(&err, Error::ExeFsHash { error, .. } if matches!(error.as_ref(), hierarchical_sha256::Error::MasterMismatch { .. })),
            "{err}"
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// `AesCtrSkipLayerHash` (5, FW 14.0.0+) leaves hash layers plaintext and encrypts only the
    /// data layer with normal AES-CTR counters (on ExeFS, RomFS, and `.ncz`).
    #[test]
    fn skip_layer_hash_sections_are_decoded_and_verified() {
        let dir = tmpdir("skip");
        let say = |_: &str| {};
        for (exefs, romfs) in [(5u8, 3u8), (3, 5), (5, 5)] {
            let (prog, master, _) = program(exefs, romfs, 0xC00, true);
            let nsp = nsp_of(
                &dir,
                &format!("skip-{exefs}-{romfs}.nsp"),
                &[("prog.nca", prog)],
            );
            let out = dir.join(format!("o-{exefs}-{romfs}"));
            let report = extract_to_with(
                &nsp,
                &keys(),
                &out,
                &Options::with_say(&say).with_exefs_verification(),
            )
            .unwrap();
            let proof = report.exefs_hash.expect("preuve ExeFS");
            assert_eq!(proof.master, master);
            assert!(proof.master_ok);
            assert_eq!(fs::read(out.join("ExeFS/main.npdm")).unwrap(), b"META-NPDM");
        }

        // A `.ncz` body is already plaintext and extracts cleanly even when its fs-header names
        // `AesCtrSkipLayerHash`.
        let (nca, _, _) = program(5, 3, 0x4000, false);
        let nsz = nsp_of(&dir, "skip.nsz", &[("prog.ncz", solid_ncz(&nca))]);
        let report = extract_to(&nsz, &keys(), &dir.join("z")).unwrap();
        assert_eq!(report.program, "prog.ncz");
        fs::remove_dir_all(&dir).ok();
    }

    /// `[0x4000 header][NCZSECTN: one span]` — the part every `.ncz` shares.
    fn ncz_head(nca: &[u8]) -> Vec<u8> {
        let mut out = nca[..0x4000].to_vec();
        out.extend_from_slice(b"NCZSECTN");
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&0x4000u64.to_le_bytes());
        out.extend_from_slice(&((nca.len() - 0x4000) as u64).to_le_bytes());
        out.extend_from_slice(&3u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&KEY);
        out.extend_from_slice(&[0u8; 16]);
        out
    }

    fn solid_ncz(nca: &[u8]) -> Vec<u8> {
        let mut out = ncz_head(nca);
        out.extend_from_slice(&zstd::bulk::compress(&nca[0x4000..], 3).unwrap());
        out
    }

    /// The `.xcz` default: `NCZBLOCK`, 2^12-byte blocks, odd blocks as zstd frames.
    fn block_ncz(nca: &[u8]) -> Vec<u8> {
        let body = &nca[0x4000..];
        let exp = 12u8;
        let bsize = 1usize << exp;
        let (mut sizes, mut blocks) = (Vec::new(), Vec::new());
        for (i, raw) in body.chunks(bsize).enumerate() {
            let frame = zstd::bulk::compress(raw, 3).unwrap();
            if i % 2 == 0 || frame.len() >= raw.len() {
                sizes.push(raw.len() as u32);
                blocks.extend_from_slice(raw);
            } else {
                sizes.push(frame.len() as u32);
                blocks.extend_from_slice(&frame);
            }
        }
        let mut out = ncz_head(nca);
        out.extend_from_slice(b"NCZBLOCK");
        out.extend_from_slice(&[2, 1, 0, exp]);
        out.extend_from_slice(&(sizes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(body.len() as u64).to_le_bytes());
        for s in &sizes {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out.extend_from_slice(&blocks);
        out
    }

    /// `NCZBLOCK` is proven on a real `nsz -C -B` file: an entry of a PFS0 (`.nsz`) extracts, ExeFS
    /// proven, with no opt-in.  The `.xcz` envelope has its own tests (`xcz_tests`).
    #[test]
    fn an_nczblock_entry_of_an_nsz_extracts_without_an_opt_in() {
        let (nca, master, _) = program(3, 3, 0x4000, false);
        let dir = tmpdir("nczblock");
        let nsz = nsp_of(&dir, "game.nsz", &[("prog.ncz", block_ncz(&nca))]);

        let opts = Options::default().with_exefs_verification();
        let report = extract_to_with(&nsz, &keys(), &dir.join("plain"), &opts).unwrap();
        assert_eq!(report.kind, "NSZ");
        assert_eq!(report.exefs_hash.as_ref().map(|h| h.master), Some(master));
        assert_eq!(
            fs::read(dir.join("plain/ExeFS/main.npdm")).unwrap(),
            b"META-NPDM"
        );

        // The solid form of the same NCA proves the same master hash through the decompressed stream.
        let nsz = nsp_of(&dir, "solid.nsz", &[("prog.ncz", solid_ncz(&nca))]);
        let report = extract_to_with(
            &nsz,
            &keys(),
            &dir.join("solid"),
            &Options::default().with_exefs_verification(),
        )
        .unwrap();
        assert_eq!(report.exefs_hash.map(|h| h.master), Some(master));
        fs::remove_dir_all(&dir).ok();
    }
}

/// The `.xcz` envelope, on synthetic images (no real `.xcz` is in the corpus): the three checks an
/// external review asked for before `NCZBLOCK` in an XCI/HFS0 is lifted.
///
/// * (a) the XCI reader routes `*.ncz` entries of the `secure` partition to the NCZ decoder exactly
///   like a PFS0 does, whatever the file's extension;
/// * (b) the decoder gets exactly the HFS0 entry's `(offset, size)`: the entries and the `NSZKEEP1`
///   trailer that follow it are never read;
/// * (c) no factory GameCard signature, and no match of the header's size/hash fields
///   (`0x138`/`0x140`) is required: integrity is the HierarchicalSha256/IVFC inside each NCA.
#[cfg(test)]
mod xcz_tests {
    use super::*;
    use crate::testgen as g;
    use std::fs;
    use std::path::PathBuf;

    fn tmpdir(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("hc-vfs-xcz-{}-{tag}-{n}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Every file under `dir`, relative path and bytes, sorted: two extractions are identical when
    /// these are.
    fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            for e in fs::read_dir(at).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else {
                    out.push((
                        p.strip_prefix(root).unwrap().to_string_lossy().into_owned(),
                        fs::read(&p).unwrap(),
                    ));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// An `.xcz`: the `secure` partition holds `prog.ncz`, then entries that must never be read as
    /// part of it, and the card header carries values that cannot match any recompressed content.
    fn xcz(ncz: Vec<u8>, junk_header: bool) -> Vec<u8> {
        let mut after = b"NSZKEEP1".to_vec();
        after.extend_from_slice(&[0x5A; 3000]);
        let mut img = g::xci(&[
            ("prog.ncz", ncz),
            ("late.nca", vec![0xC3; 0x6000]), // an NCA slot nobody can decrypt: skipped, not fatal
            ("trailer.bin", after),
        ]);
        if junk_header {
            img[..0x100].fill(0xAA); // no factory RSA signature
            img[0x138..0x140].copy_from_slice(&0xDEAD_BEEF_0BAD_F00Du64.to_le_bytes()); // root header size
            img[0x140..0x160].fill(0x77); // root header hash: matches nothing
        }
        img.extend_from_slice(b"NSZKEEP1-and-more-after-the-card");
        img
    }

    fn source() -> (Vec<u8>, Vec<u8>) {
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        (g::program_nca_for_ncz(g::exefs(b"MAIN"), &image), image)
    }

    /// (a) the routing, and the refusal that keeps the envelope behind its opt-in.
    #[test]
    fn an_xcz_nczblock_entry_is_refused_by_default_naming_the_container() {
        let (nca, _) = source();
        let dir = tmpdir("refused");
        let path = dir.join("game.xcz");
        fs::write(&path, xcz(g::ncz(&nca, Some(14)), false)).unwrap();

        let err = extract_to(&path, &g::keys(), &dir.join("out")).unwrap_err();
        match &err {
            Error::Ncz(ncz::Error::UntestedNczBlockEnvelope {
                entry,
                envelope,
                block_size,
                ..
            }) => {
                assert_eq!(entry, "prog.ncz");
                assert_eq!(*envelope, ncz::Envelope::Hfs0.label());
                assert_eq!(*block_size, 1 << 14);
            }
            other => panic!("{other}"),
        }
        let text = err.to_string();
        assert!(
            text.contains("XCI/HFS0") && text.contains("enveloppe"),
            "{text}"
        );
        assert!(text.contains(ncz::ALLOW_UNTESTED_NCZBLOCK_ENV), "{text}");
        fs::remove_dir_all(&dir).ok();
    }

    /// (a)(b)(c) with the opt-in: the `.xcz` decodes identically to the same `.ncz` in a `.nsz`,
    /// to the source RomFS, and whatever follows the entry or sits in the card header.
    #[test]
    fn an_xcz_decodes_with_the_opt_in_identically_to_the_nsz_and_the_source() {
        let (nca, image) = source();
        let dir = tmpdir("decode");
        let say = |_: &str| {};
        let opts = Options::with_say(&say).allowing_untested_ncz_envelope();

        let nsz = dir.join("game.nsz");
        fs::write(&nsz, g::pfs0(&[("prog.ncz", g::ncz(&nca, Some(14)))])).unwrap();
        extract_to_with(&nsz, &g::keys(), &dir.join("nsz"), &Options::default()).unwrap();
        let want = tree(&dir.join("nsz"));
        assert_eq!(
            fs::read(dir.join("nsz").join(ROMFS_IMG)).unwrap(),
            image,
            "the source RomFS"
        );

        for (tag, junk) in [("pristine", false), ("junk-header", true)] {
            let path = dir.join(format!("{tag}.xcz"));
            fs::write(&path, xcz(g::ncz(&nca, Some(14)), junk)).unwrap();
            let report = extract_to_with(&path, &g::keys(), &dir.join(tag), &opts).unwrap();
            assert_eq!(report.kind, "XCZ", "{tag}");
            assert_eq!(
                tree(&dir.join(tag)),
                want,
                "{tag}: identical to the .nsz extraction"
            );

            // The same file, named like anything: detection is by magic, the entry's name routes it.
            let renamed = dir.join(format!("{tag}.bin"));
            fs::copy(&path, &renamed).unwrap();
            let out = dir.join(format!("{tag}-renamed"));
            extract_to_with(&renamed, &g::keys(), &out, &opts).unwrap();
            assert_eq!(tree(&out), want, "{tag}: extension-independent");
        }
        fs::remove_dir_all(&dir).ok();
    }

    /// A solid `.ncz` inside an `.xcz` needs no opt-in: only the block mode is gated.
    #[test]
    fn a_solid_xcz_entry_decodes_by_default() {
        let (nca, image) = source();
        let dir = tmpdir("solid");
        let path = dir.join("solid.xcz");
        fs::write(&path, xcz(g::ncz(&nca, None), true)).unwrap();
        let report = extract_to(&path, &g::keys(), &dir.join("out")).unwrap();
        assert_eq!(report.kind, "XCZ");
        assert_eq!(fs::read(dir.join("out").join(ROMFS_IMG)).unwrap(), image);
        fs::remove_dir_all(&dir).ok();
    }

    /// (b) at the HFS0 level: the entry the reader hands the decoder is exactly its table slot, so
    /// what follows it in the partition is out of reach even when it looks like more NCZ.
    #[test]
    fn the_decoder_gets_the_hfs0_entry_slice_only() {
        let (nca, image) = source();
        let ncz = g::ncz(&nca, Some(14));
        // A second, complete `.ncz` right after the first: reading "to the end" would not fail,
        // it would silently read the wrong bytes if the slice were not exact.
        let mut other = g::ncz(&nca, Some(12));
        other.extend_from_slice(b"NSZKEEP1");
        let img = g::xci(&[("a.ncz", ncz.clone()), ("b.ncz", other)]);
        let dir = tmpdir("slice");
        let path = dir.join("two.xcz");
        fs::write(&path, &img).unwrap();
        let f = File::open(&path).unwrap();
        let len = f.metadata().unwrap().len();
        let root = crate::hfs0::xci_root_offset(&img).unwrap();
        let pack = read_xci(&f, len, root, &Options::default()).unwrap();
        assert_eq!(pack.kind, "XCZ");
        let a = pack.ncas.iter().find(|n| n.name == "a.ncz").unwrap();
        assert!(a.ncz && a.envelope == ncz::Envelope::Hfs0);
        assert_eq!(
            a.size,
            ncz.len() as u64,
            "exactly the entry, not to the end of the file"
        );
        let bytes = &img[a.offset as usize..(a.offset + a.size) as usize];
        assert_eq!(bytes, &ncz[..]);
        let n = Ncz::open_with(&f, a.offset, a.size, &a.name, a.envelope, true).unwrap();
        assert_eq!(n.stored_len(), ncz.len() as u64);
        assert_eq!(n.len(), nca.len() as u64);
        // ...and the programme it decodes is the source one.
        let out = dir.join("out");
        let opts = Options::default().allowing_untested_ncz_envelope();
        extract_to_with(&path, &g::keys(), &out, &opts).unwrap();
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), image);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn multi_ticket_extract_and_logical_romfs_match_each_nca_rights_id() {
        let mk0 = [0x33u8; 16];
        let tsrc = [0x44u8; 16];
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let ktext = format!(
            "{}{} = {}\n{} = {}\n",
            g::keys_text(),
            "master_key_00",
            hex(&mk0),
            "titlekek_source",
            hex(&tsrc)
        );
        let keys = Keys::parse(&ktext).unwrap();
        let tkek = keys.titlekek(0).unwrap();

        let enc_decoy = [0x11u8; 16];
        let enc_prog = [0x77u8; 16];
        let enc_ctrl = [0x88u8; 16];
        let prog_key = hc_keys::aes_kek(&tkek, &enc_prog);
        let ctrl_key = hc_keys::aes_kek(&tkek, &enc_ctrl);

        let rights_prog: [u8; 16] = [0x01, 0x00, 0x11, 0x11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let rights_ctrl: [u8; 16] = [0x01, 0x00, 0x22, 0x22, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
        let make_tik = |enc: [u8; 16], rid: [u8; 16]| -> Vec<u8> {
            let mut t = vec![0u8; 0x2C0];
            t[0x141] = 0; // common ticket
            t[0x180..0x190].copy_from_slice(&enc);
            t[0x2A0..0x2B0].copy_from_slice(&rid);
            t
        };
        let patch_rights = |nca: &mut [u8], rid: [u8; 16]| {
            let xts = crate::xts::Xts::new(&g::HEADER_KEY);
            let hdr = &mut nca[..crate::nca::HEADER_LEN];
            xts.decrypt(0, hdr);
            hdr[0x230..0x240].copy_from_slice(&rid);
            xts.encrypt(0, hdr);
        };

        let rom = g::romfs(&[("hello.txt", b"MULTI_TIK_OK".to_vec())], &[]);
        let pad = 0x1000u64;
        let mut prog_plain = vec![0u8; pad as usize];
        prog_plain.extend_from_slice(&rom);
        let mut prog_nca = g::nca(
            0,
            &[
                g::Section {
                    fs_type: 1,
                    encryption: 3,
                    upper: 0,
                    ivfc: None,
                    patch_info: None,
                    compression: None,
                    plain: g::exefs(b"NSO0_PROG_TIK"),
                },
                g::Section {
                    fs_type: 0,
                    encryption: 3,
                    upper: 0,
                    ivfc: Some(g::ivfc(pad, rom.len() as u64)),
                    patch_info: None,
                    compression: None,
                    plain: prog_plain,
                },
            ],
            &|_, start, buf| Ctr::decrypt(&prog_key, 0, start, buf),
        );
        patch_rights(&mut prog_nca, rights_prog);

        let nacp = vec![0x5Au8; 0x4000];
        let ctrl_rom = g::romfs(&[("control.nacp", nacp.clone())], &[]);
        let mut ctrl_plain = vec![0u8; pad as usize];
        ctrl_plain.extend_from_slice(&ctrl_rom);
        let mut ctrl_nca = g::nca(
            2,
            &[
                g::Section {
                    fs_type: 1,
                    encryption: 3,
                    upper: 0,
                    ivfc: None,
                    patch_info: None,
                    compression: None,
                    plain: g::pfs0(&[("control.cnmt", vec![0u8; 4])]),
                },
                g::Section {
                    fs_type: 0,
                    encryption: 3,
                    upper: 0,
                    ivfc: Some(g::ivfc(pad, ctrl_rom.len() as u64)),
                    patch_info: None,
                    compression: None,
                    plain: ctrl_plain,
                },
            ],
            &|_, start, buf| Ctr::decrypt(&ctrl_key, 0, start, buf),
        );
        patch_rights(&mut ctrl_nca, rights_ctrl);

        // Decoy ticket FIRST, then distinct Program and Control tickets.
        let nsp = g::pfs0(&[
            (
                "0100dead000000000000000000000000.tik",
                make_tik(enc_decoy, [0xDE; 16]),
            ),
            (
                "01001111000000000000000000000001.tik",
                make_tik(enc_prog, rights_prog),
            ),
            (
                "01002222000000000000000000000002.tik",
                make_tik(enc_ctrl, rights_ctrl),
            ),
            ("prog.nca", prog_nca),
            ("ctrl.nca", ctrl_nca),
        ]);
        let dir = tmpdir("multi-tik");
        let nsp_path = dir.join("multi.nsp");
        fs::write(&nsp_path, &nsp).unwrap();

        let out = dir.join("out");
        let rep = extract_to(&nsp_path, &keys, &out)
            .expect("extract_to must pick each NCA's ticket by rights id");
        assert_eq!(rep.title_id, g::TITLE);
        assert_eq!(fs::read(out.join("ExeFS/main")).unwrap(), b"NSO0_PROG_TIK");
        assert_eq!(fs::read(out.join(ROMFS_IMG)).unwrap(), rom);
        assert_eq!(fs::read(out.join(CONTROL_NACP)).unwrap(), nacp);

        let opened = Opened::open(&nsp_path, &keys, &Options::default()).unwrap();
        let logical = logical_romfs(&opened, &keys, &Options::default()).unwrap();
        assert_eq!(logical.len(), rom.len() as u64);
        let mut buf = vec![0u8; rom.len()];
        logical.read_at(0, &mut buf).unwrap();
        assert_eq!(buf, rom);
        fs::remove_dir_all(&dir).ok();
    }
}

// ---- DirectArchive: the programme's logical RomFS as a positioned stream ----------------------------------
//
// `crate::direct` mounts a `.nsp`/`.xci` instead of extracting it: it needs the very byte stream
// `RomFS.img` would hold (decrypted, LZ4-decoded, sparse-remapped, base + update merged), but read
// at any offset and never written out.  These entry points hand out that stream, built by the same
// readers `extract_to` / `extract_with_update` use (`Image`, `Merged`, `choose_program`,
// `open_merge`), so the two paths cannot disagree on a byte.  They only add; nothing above changes.

/// A container opened once, with every NCA header decrypted: what [`logical_romfs`] and
/// [`logical_merged_romfs`] borrow.
pub struct Opened {
    src: Source,
}

impl Opened {
    pub fn open(container: &Path, keys: &Keys, opts: &Options<'_>) -> Result<Opened, Error> {
        Ok(Opened {
            src: open_source(container, keys, opts)?,
        })
    }

    /// `"NSP"`, `"XCI"`, `"NSZ"`, `"XCZ"`, `"NCZ"`.
    pub fn kind(&self) -> &'static str {
        self.src.kind
    }
}

/// Where a logical RomFS comes from: the identity a descriptor records and a mount checks again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalSource {
    pub title_id: u64,
    /// The programme NCA (the base one when merged).
    pub program: String,
    /// The update NCA whose indirect tree superposes the image, when merged.
    pub update: Option<String>,
    /// The image is LZ4-stored (`CompressionInfo`) in the NCA that serves it.
    pub compressed: bool,
    /// An NCA comes from a `.ncz` whose body is one solid zstd stream: a backward seek restarts
    /// the decompression from the stream's start (see `crate::ncz`), so random reads are slow.
    pub solid_ncz: bool,
}

enum LogicalBody<'a> {
    One(Image<'a>),
    Merged(Box<Merged<'a>>),
}

/// The RomFS image a container's programme presents, as a positioned stream.
pub struct LogicalRomFs<'a> {
    body: LogicalBody<'a>,
    source: LogicalSource,
}

impl LogicalRomFs<'_> {
    /// The image's length: what `RomFS.img` would hold.
    pub fn len(&self) -> u64 {
        match &self.body {
            LogicalBody::One(i) => i.len,
            LogicalBody::Merged(m) => m.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn source(&self) -> &LogicalSource {
        &self.source
    }

    /// `buf` filled with the image's bytes at `rel`; a read past the end is an error.
    pub fn read_at(&self, rel: u64, buf: &mut [u8]) -> Result<(), Error> {
        if rel
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.len())
        {
            return Err(Error::Bad(format!(
                "lecture de 0x{rel:x}+0x{:x} hors de l'image ({} octets)",
                buf.len(),
                self.len()
            )));
        }
        let bytes = match &self.body {
            LogicalBody::One(i) => i.read_bytes(rel, buf.len())?,
            LogicalBody::Merged(m) => m.read_bytes(rel, buf.len())?,
        };
        if bytes.len() != buf.len() {
            return Err(Error::Bad(format!(
                "lecture de 0x{rel:x}: {} octets servis pour {}",
                bytes.len(),
                buf.len()
            )));
        }
        buf.copy_from_slice(&bytes);
        Ok(())
    }
}

fn solid_ncz(n: &NcaEntry) -> bool {
    n.body
        .as_ref()
        .is_some_and(|b| matches!(b.layout(), ncz::Layout::Solid { .. }))
}

/// The programme [`extract_to`] would write as `RomFS.img`, as a stream (the same chooser).
pub fn logical_romfs<'a>(
    c: &'a Opened,
    keys: &Keys,
    opts: &Options<'_>,
) -> Result<LogicalRomFs<'a>, Error> {
    let cnmts = read_cnmts(&c.src, keys, opts);
    let title = resolve_title(&[&c.src], &cnmts, opts)?;
    let (index, _candidates, facts) = choose_program(&c.src, keys, opts, title)?;
    let program = &c.src.ncas[index];
    let facts = facts.ok_or_else(|| Error::NoRomFs(program.r.name.clone()))?;
    let source = LogicalSource {
        title_id: program.h.title_id,
        program: program.r.name.clone(),
        update: None,
        compressed: facts.image.compressed(),
        solid_ncz: solid_ncz(program),
    };
    Ok(LogicalRomFs {
        body: LogicalBody::One(facts.image),
        source,
    })
}

/// The merged image [`extract_with_update`] would write, as a stream (the same pairing: the
/// update's CTR-Ex programme, its base in either container).  Pass the same [`Opened`] twice for a
/// container that holds both (a SuperXCI).
pub fn logical_merged_romfs<'a>(
    base_c: &'a Opened,
    update_c: &'a Opened,
    keys: &Keys,
    opts: &Options<'_>,
) -> Result<LogicalRomFs<'a>, Error> {
    let base_cnmts = read_cnmts(&base_c.src, keys, opts);
    let update_cnmts = read_cnmts(&update_c.src, keys, opts);
    let cnmts: Vec<Cnmt> = base_cnmts.iter().chain(&update_cnmts).cloned().collect();
    let title = resolve_merge_title(
        &base_c.src,
        &update_c.src,
        std::ptr::eq(base_c, update_c),
        &base_cnmts,
        &update_cnmts,
        opts,
    )?;
    let Some(update_index) = update_program(&update_c.src.ncas, title) else {
        if let Some(full_idx) = full_update_program(
            &update_c.src.ncas,
            title,
            &cnmts,
            std::ptr::eq(base_c, update_c),
        ) {
            let update = &update_c.src.ncas[full_idx];
            let facts = romfs_facts(
                &update_c.src.f,
                update,
                keys,
                update_c.src.ticket_for(update),
                opts,
            )?;
            let source = LogicalSource {
                title_id: update.h.title_id,
                program: update.r.name.clone(),
                update: Some(update.r.name.clone()),
                compressed: facts.image.compressed(),
                solid_ncz: solid_ncz(update),
            };
            return Ok(LogicalRomFs {
                body: LogicalBody::One(facts.image),
                source,
            });
        }
        return Err(Error::Unsupported(format!(
            "aucune NCA programme à RomFS CTR-Ex (mise à jour) à fusionner{}",
            title
                .map(|t| format!(" pour le titre {t:016X}"))
                .unwrap_or_default()
        )));
    };
    let update = &update_c.src.ncas[update_index];
    let (base_src, base_index, self_contained_update) =
        match base_program(&base_c.src.ncas, update.h.title_id, &cnmts) {
            Some(i) => (&base_c.src, i, false),
            None => match base_program(&update_c.src.ncas, update.h.title_id, &cnmts) {
                Some(i) => (&update_c.src, i, false),
                None if is_self_contained_patch(
                    &update_c.src.f,
                    update,
                    update_c.src.ticket_for(update),
                    keys,
                )? =>
                {
                    (&update_c.src, update_index, true)
                }
                None => {
                    return Err(Error::Bad(format!(
                        "aucune NCA programme de base pour le titre {:016X}",
                        update.h.title_id
                    )));
                }
            },
        };
    let base = &base_src.ncas[base_index];
    if !self_contained_update && patch_keeps_data(&base.h, &update.h) {
        let facts = romfs_facts(&base_src.f, base, keys, base_src.ticket_for(base), opts)?;
        let source = LogicalSource {
            title_id: update.h.title_id,
            program: base.r.name.clone(),
            update: Some(update.r.name.clone()),
            compressed: facts.image.compressed(),
            solid_ncz: solid_ncz(base),
        };
        return Ok(LogicalRomFs {
            body: LogicalBody::One(facts.image),
            source,
        });
    }
    let merged = open_merge(
        &base_src.f,
        base,
        base_src.ticket_for(base),
        &update_c.src.f,
        update,
        update_c.src.ticket_for(update),
        keys,
        opts,
    )?;
    let source = LogicalSource {
        title_id: update.h.title_id,
        program: base.r.name.clone(),
        update: Some(update.r.name.clone()),
        compressed: merged.compressed(),
        solid_ncz: solid_ncz(base) || solid_ncz(update),
    };
    Ok(LogicalRomFs {
        body: LogicalBody::Merged(Box::new(merged)),
        source,
    })
}

// ---- add-on content (DLC) ---------------------------------------------------------------------------------------
//
// An add-on content is its own title (`application + 0x1000 + n`, or the NACP's `AddOnContentBaseId + n`) with an AddOnContent meta (`0x82`, whose extended header names the application
// it belongs to) and one Data NCA (ContentType 4) holding a RomFS.  It is almost always title-key encrypted (a rights id): the ticket of that rights id, one per DLC in a SuperXCI, opens it.
// These entry points read it by the same section readers as a programme's RomFS (`Image`), and hand it out as the same positioned stream, so DirectArchive treats it like any RomFS.

/// One add-on content a container holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOn {
    /// The DLC's own title id.
    pub title_id: u64,
    /// The application it belongs to: its meta's extended header, else (`application_from_meta == false`) the title id with its low 12 bits cleared, minus 0x1000.
    pub application: u64,
    pub application_from_meta: bool,
    /// The meta's version (`0x10000` = 1.0.0), when the container has the meta.
    pub version: Option<u32>,
    /// The Data NCA the RomFS is read from.
    pub nca: String,
    pub nca_bytes: u64,
    /// The NCA is title-key encrypted, and whether the container holds the ticket of its rights id.
    pub rights_id: bool,
    pub ticket: bool,
    /// The RomFS image's length, when its section could be read.
    pub romfs: Option<u64>,
    /// Why it could not (no ticket, a key the file lacks, a section this crate refuses...).
    pub romfs_error: Option<String>,
    pub compressed: bool,
    pub solid_ncz: bool,
}

/// The default application of an add-on content title id, when no meta says: `(id & !0xFFF) - 0x1000`.
pub fn default_application(dlc_title: u64) -> u64 {
    (dlc_title & !0xFFF).wrapping_sub(0x1000)
}

fn aoc_ncas(src: &Source, title: u64) -> Vec<usize> {
    let mut v: Vec<usize> = src
        .ncas
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            matches!(n.h.content, Content::Data | Content::PublicData)
                && n.h.title_id == title
                && n.h.romfs_section().is_some()
        })
        .map(|(i, _)| i)
        .collect();
    // the highest key generation, then the biggest: the one a newer dump of the same title would carry
    v.sort_by_key(|&i| std::cmp::Reverse((src.ncas[i].h.generation, src.ncas[i].r.size)));
    v
}

/// Every add-on content the container holds: its Data NCAs by title id, with the meta's application and version and what the RomFS looks like.  Nothing but headers and the RomFS's
/// first block is read (a RomFS that cannot be opened is reported in `romfs_error`, not refused: the caller decides).
pub fn add_on_content(c: &Opened, keys: &Keys, opts: &Options<'_>) -> Result<Vec<AddOn>, Error> {
    let src = &c.src;
    let cnmts = read_cnmts(src, keys, opts);
    let mut titles: Vec<u64> = src
        .ncas
        .iter()
        .filter(|n| {
            matches!(n.h.content, Content::Data | Content::PublicData)
                && n.h.romfs_section().is_some()
        })
        .map(|n| n.h.title_id)
        .collect();
    titles.sort_unstable();
    titles.dedup();
    let mut out = Vec::new();
    for t in titles {
        let Some(&i) = aoc_ncas(src, t).first() else {
            continue;
        };
        let n = &src.ncas[i];
        let meta = cnmts.iter().find(|m| m.kind == 0x82 && m.title == t);
        let ticket = src.ticket_for(n);
        let rights = n.h.has_rights_id();
        let have_ticket = rights && src.tickets.iter().any(|(r, _)| *r == n.h.rights_id());
        let (romfs, romfs_error, compressed) = match romfs_facts(&src.f, n, keys, ticket, opts) {
            Ok(f) => (Some(f.image.len), None, f.image.compressed()),
            Err(e) => (None, Some(e.to_string()), false),
        };
        out.push(AddOn {
            title_id: t,
            application: meta
                .and_then(|m| m.application)
                .unwrap_or_else(|| default_application(t)),
            application_from_meta: meta.is_some_and(|m| m.application.is_some()),
            version: meta.map(|m| m.version),
            nca: n.r.name.clone(),
            nca_bytes: n.r.size,
            rights_id: rights,
            ticket: have_ticket,
            romfs,
            romfs_error,
            compressed,
            solid_ncz: solid_ncz(n),
        });
    }
    Ok(out)
}

/// What a content meta (CNMT) says a package is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaKind {
    /// `0x80`: a base game.
    Application,
    /// `0x81`: an update.
    Patch,
    /// `0x82`: a DLC.
    AddOnContent,
    /// Any other `ContentMetaType` (delta, system titles...), as read.
    Other(u8),
}

impl MetaKind {
    pub fn from_byte(b: u8) -> MetaKind {
        match b {
            0x80 => MetaKind::Application,
            0x81 => MetaKind::Patch,
            0x82 => MetaKind::AddOnContent,
            other => MetaKind::Other(other),
        }
    }
}

/// One content meta a container holds: the package's own title id, its kind and version, and the application it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentMeta {
    /// The meta's own title id (a Patch's is `application | 0x800`, an add-on content's `base + n`).
    pub title_id: u64,
    pub kind: MetaKind,
    /// `0x10000` = 1.0.0 for an add-on content; an update's release is `version >> 16`.
    pub version: u32,
    /// The application: its own id for an Application, the extended header's for a Patch or an AddOnContent, else (`application_from_meta == false`) the Switch convention
    /// ([`conventional_application`]).
    pub application: u64,
    pub application_from_meta: bool,
}

/// The application a title id belongs to by the Switch convention alone, for a meta of kind `kind`: `id & !0xFFF` for a patch, [`default_application`] for an add-on
/// content, the id itself otherwise.
pub fn conventional_application(kind: MetaKind, title_id: u64) -> u64 {
    match kind {
        MetaKind::Patch => title_id & !0xFFF,
        MetaKind::AddOnContent => default_application(title_id),
        MetaKind::Application | MetaKind::Other(_) => title_id,
    }
}

/// Every content meta of the container, in the order of its meta NCAs.  Only the NCA headers (decrypted by [`Opened::open`]) and each meta NCA's small PFS0 section are
/// read, never a programme or a RomFS.  A meta NCA that cannot be read (a key the file lacks, a damaged header) is left out, not an error: the caller gets what could be read.
pub fn content_metas(c: &Opened, keys: &Keys, opts: &Options<'_>) -> Vec<ContentMeta> {
    read_cnmts(&c.src, keys, opts)
        .into_iter()
        .map(|m| {
            let kind = MetaKind::from_byte(m.kind);
            let from_meta = match kind {
                MetaKind::Patch | MetaKind::AddOnContent => m.application.filter(|a| *a != 0),
                MetaKind::Application | MetaKind::Other(_) => None,
            };
            ContentMeta {
                title_id: m.id,
                kind,
                version: m.version,
                application: from_meta.unwrap_or_else(|| conventional_application(kind, m.id)),
                application_from_meta: from_meta.is_some(),
            }
        })
        .collect()
}

/// The RomFS of the add-on content `title_id`, as a positioned stream (what DirectArchive mounts).  `Error::Bad` when the container holds no Data NCA of that title,
/// `Error::NoKey` when its ticket is missing.
pub fn logical_aoc_romfs<'a>(
    c: &'a Opened,
    keys: &Keys,
    opts: &Options<'_>,
    title_id: u64,
) -> Result<LogicalRomFs<'a>, Error> {
    let src = &c.src;
    let Some(&i) = aoc_ncas(src, title_id).first() else {
        return Err(Error::Bad(format!(
            "aucune NCA de contenu additionnel (Data) pour le titre {title_id:016X}"
        )));
    };
    let n = &src.ncas[i];
    let f = romfs_facts(&src.f, n, keys, src.ticket_for(n), opts)?;
    if !f.complete {
        return Err(Error::Unsupported(format!(
            "{}: le RomFS du contenu additionnel {title_id:016X} n'est pas auto-contenu (delta, sparse ou tables hors de l'image)",
            n.r.name
        )));
    }
    let source = LogicalSource {
        title_id,
        program: n.r.name.clone(),
        update: None,
        compressed: f.image.compressed(),
        solid_ncz: solid_ncz(n),
    };
    Ok(LogicalRomFs {
        body: LogicalBody::One(f.image),
        source,
    })
}

/// The IVFC chain of the add-on content's RomFS section, recomputed over the whole section and compared with the master hash its fs-header stores: the strong proof that the ticket's
/// title key, the counters and the section layout are right.  Reads the whole section.  A sparse section is refused (it has no contiguous bytes to hash).
pub fn verify_aoc_ivfc(
    c: &Opened,
    keys: &Keys,
    opts: &Options<'_>,
    title_id: u64,
) -> Result<romfs::IvfcReport, Error> {
    let src = &c.src;
    let Some(&i) = aoc_ncas(src, title_id).first() else {
        return Err(Error::Bad(format!(
            "aucune NCA de contenu additionnel (Data) pour le titre {title_id:016X}"
        )));
    };
    let n = &src.ncas[i];
    let section =
        n.h.romfs_section()
            .ok_or_else(|| Error::NoRomFs(n.r.name.clone()))?;
    let fs = &n.h.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..FS_HEADER_LEN];
    if ctr_ex::sparse_generation(fs)? != 0 {
        return Err(Error::Unsupported(format!(
            "{}: section sparse, pas de chaîne IVFC contiguë à recalculer",
            n.r.name
        )));
    }
    let ivfc = romfs::Ivfc::parse(&fs[8..8 + romfs::IVFC_SUPERBLOCK_LEN]).ok_or_else(|| {
        Error::Bad(format!(
            "{}: section {} sans superbloc IVFC",
            n.r.name, section.index
        ))
    })?;
    let reader = SectionReader::open(&src.f, n, section, keys, src.ticket_for(n))?;
    let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        let got = reader
            .read_bytes(off, buf.len())
            .map_err(|e| e.to_string())?;
        buf.copy_from_slice(&got);
        Ok(())
    };
    match romfs::verify_ivfc(&ivfc, &mut read) {
        Ok(r) => {
            opts.say(format!(
                "extract: {} IVFC — {} niveaux, {} blocs hachés, 0x{:x} octets de données, master {} == celui du fs-header",
                n.r.name,
                r.levels,
                r.blocks,
                r.data_len,
                r.master.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ));
            Ok(r)
        }
        Err(e) => Err(Error::Bad(e)),
    }
}

#[cfg(test)]
mod xts_tail_tests {
    use super::*;

    #[test]
    fn xts_read_bytes_and_copy_range_decrypt_non_16_aligned_tails() {
        let key = [0x42u8; 32];
        let xts = Xts::new(&key);
        let plain: Vec<u8> = (0..0x400usize)
            .map(|i| (i.wrapping_mul(37) ^ 0xA5) as u8)
            .collect();
        let mut cipher = plain.clone();
        xts.encrypt(0, &mut cipher);

        let path = std::env::temp_dir().join(format!("hc-vfs-g2-1-{}.bin", std::process::id()));
        std::fs::write(&path, &cipher).unwrap();
        let f = File::open(&path).unwrap();
        let section = Section {
            index: 0,
            start_block: 0,
            end_block: 2, // 0x400 bytes
            fs_type: 1,
            encryption: 2,
        };
        let reader = SectionReader {
            reads: Reads::File(&f),
            nca: 0,
            section,
            cipher: Cipher::Xts(Box::new(Xts::new(&key))),
            skip_hash_end: 0,
        };

        for &(rel, len) in &[(0u64, 5usize), (3, 17), (15, 29), (0x1F5, 33), (0x200, 1)] {
            let got = reader.read_bytes(rel, len).unwrap();
            assert_eq!(
                got,
                &plain[rel as usize..rel as usize + len],
                "read_bytes({rel}, {len})"
            );
            let mut streamed = Vec::new();
            reader.copy_range(rel, len as u64, &mut streamed).unwrap();
            assert_eq!(
                streamed,
                &plain[rel as usize..rel as usize + len],
                "copy_range({rel}, {len})"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_bytes_and_copy_range_refuse_offsets_that_wrap() {
        let path = std::env::temp_dir().join(format!("hc-vfs-g2-wrap-{}.bin", std::process::id()));
        std::fs::write(&path, vec![0u8; 0x400]).unwrap();
        let f = File::open(&path).unwrap();
        let section = Section {
            index: 0,
            start_block: 0,
            end_block: 2,
            fs_type: 1,
            encryption: 1,
        };
        let reader = SectionReader {
            reads: Reads::File(&f),
            nca: 0,
            section,
            cipher: Cipher::None,
            skip_hash_end: 0,
        };
        assert!(reader.read_bytes(u64::MAX - 3, 8).is_err());
        let mut sink = Vec::new();
        assert!(reader.copy_range(u64::MAX - 3, 8, &mut sink).is_err());
        assert!(reader.copy_range(u64::MAX - 3, 0x2000, &mut sink).is_err());
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod ticket_and_bounds_tests {
    use super::*;
    use crate::testgen as g;

    fn header(rights_id: [u8; 16]) -> Header {
        let mut raw = vec![0u8; nca::HEADER_LEN];
        raw[0x200..0x204].copy_from_slice(b"NCA3");
        raw[0x230..0x240].copy_from_slice(&rights_id);
        Header {
            content: Content::Program,
            generation: 0,
            kaek_index: 0,
            size: 0,
            title_id: 0,
            context_id: 0,
            raw,
        }
    }

    fn entry(size: u64, rights_id: [u8; 16]) -> NcaEntry {
        NcaEntry {
            r: NcaRef {
                name: "x.nca".into(),
                offset: 0,
                size,
                ncz: false,
                envelope: ncz::Envelope::Pfs0,
            },
            h: header(rights_id),
            body: None,
        }
    }

    fn tik(kind: u8, rid: [u8; 16]) -> Vec<u8> {
        let mut t = vec![0u8; 0x2C0];
        t[0x281] = kind;
        t[0x2A0..0x2B0].copy_from_slice(&rid);
        t
    }

    fn file(tag: &str, bytes: &[u8]) -> (PathBuf, File) {
        let path = std::env::temp_dir().join(format!("hc-vfs-c2-{tag}-{}.bin", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let f = File::open(&path).unwrap();
        (path, f)
    }

    /// C-2.8: a personalized ticket is refused by name, a ticket naming another rights id is refused, a common one of
    /// this rights id is read.
    #[test]
    fn only_a_common_ticket_of_the_ncas_rights_id_gives_a_title_key() {
        let keys = Keys::parse(&g::keys_text_with_titlekek()).unwrap();
        let rid = [0x01; 16];
        let mut bytes = tik(1, rid);
        bytes.extend(tik(0, [0x02; 16]));
        bytes.extend(tik(0, rid));
        let (path, f) = file("tik", &bytes);
        let at = |i: u64| Ticket {
            offset: i * 0x2C0,
            size: 0x2C0,
        };
        assert!(matches!(
            at(0).read_title_key(&f, &keys, 0, rid),
            Err(Error::Unsupported(m)) if m.contains("personnalisé")
        ));
        assert!(matches!(
            at(1).read_title_key(&f, &keys, 0, rid),
            Err(Error::Bad(_))
        ));
        assert!(at(2).read_title_key(&f, &keys, 0, rid).is_ok());

        // ticket_for: no blind fallback to the container's first .tik
        let src = |ticket| Source {
            f: f.try_clone().unwrap(),
            kind: "NSP",
            ncas: Vec::new(),
            ticket: Some(ticket),
            tickets: Vec::new(),
        };
        assert!(src(at(1)).ticket_for(&entry(0x4000, rid)).is_none());
        assert_eq!(
            src(at(2)).ticket_for(&entry(0x4000, rid)).map(|t| t.offset),
            Some(0x580)
        );
        assert!(src(at(2)).ticket_for(&entry(0x4000, [0; 16])).is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// C-2.7: a section that runs past the NCA's entry in the container is refused.
    #[test]
    fn a_section_past_the_ncas_entry_is_refused() {
        let (path, f) = file("bounds", &[0u8; 0x1000]);
        let keys = Keys::parse(&g::keys_text()).unwrap();
        let section = Section {
            index: 0,
            start_block: 6,
            end_block: 8, // 0xC00..0x1000
            fs_type: 1,
            encryption: 1,
        };
        assert!(matches!(
            SectionReader::open(&f, &entry(0xE00, [0; 16]), section, &keys, None),
            Err(Error::Bad(m)) if m.contains("hors de l'entrée")
        ));
        assert!(SectionReader::open(&f, &entry(0x1000, [0; 16]), section, &keys, None).is_ok());
        let _ = std::fs::remove_file(&path);
    }

    fn program_entry(name: &str, title_id: u64, content: Content) -> NcaEntry {
        let mut h = header([0; 16]);
        h.content = content;
        h.title_id = title_id;
        NcaEntry {
            r: NcaRef {
                name: name.into(),
                offset: 0,
                size: 0x4000,
                ncz: false,
                envelope: ncz::Envelope::Pfs0,
            },
            h,
            body: None,
        }
    }

    #[test]
    fn discover_sibling_programs_finds_base_and_update_siblings() {
        let (path, f) = file("siblings", &[0u8; 0x100]);
        let keys = Keys::parse(&g::keys_text()).unwrap();
        let app = 0x0100_4990_0F54_6000u64;
        let other = 0x0100_9999_0000_0000u64;

        let base = Opened {
            src: Source {
                f: f.try_clone().unwrap(),
                kind: "NSP",
                ncas: vec![
                    program_entry("p0.nca", app, Content::Program),
                    program_entry("p2.nca", app + 2, Content::Program),
                    program_entry("p1.nca", app + 1, Content::Program),
                    program_entry("ctrl.nca", app + 1, Content::Control),
                    program_entry("other.nca", other + 1, Content::Program),
                ],
                ticket: None,
                tickets: Vec::new(),
            },
        };
        let upd = Opened {
            src: Source {
                f: f.try_clone().unwrap(),
                kind: "NSP",
                ncas: vec![
                    program_entry("u0.nca", app, Content::Program),
                    program_entry("u1.nca", app + 1, Content::Program),
                    program_entry("u3.nca", app + 3, Content::Program),
                ],
                ticket: None,
                tickets: Vec::new(),
            },
        };

        let opts = Options::default();
        // Base only: finds p1 and p2 sorted by index, ignoring p0, Control NCAs, and other apps
        let base_only = discover_sibling_programs(&base, None, app, &keys, &opts);
        assert_eq!(
            base_only,
            vec![
                SiblingProgram {
                    index: 1,
                    title_id: app + 1,
                    in_base: true,
                    in_update: false,
                },
                SiblingProgram {
                    index: 2,
                    title_id: app + 2,
                    in_base: true,
                    in_update: false,
                },
            ]
        );

        // Base + update: p1 in both, p2 base-only, p3 update-only
        let both = discover_sibling_programs(&base, Some(&upd), app, &keys, &opts);
        assert_eq!(
            both,
            vec![
                SiblingProgram {
                    index: 1,
                    title_id: app + 1,
                    in_base: true,
                    in_update: true,
                },
                SiblingProgram {
                    index: 2,
                    title_id: app + 2,
                    in_base: true,
                    in_update: false,
                },
                SiblingProgram {
                    index: 3,
                    title_id: app + 3,
                    in_base: false,
                    in_update: true,
                },
            ]
        );

        // Single-program app returns empty
        assert!(discover_sibling_programs(&base, None, other + 0x1000, &keys, &opts).is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parse_program_list_matches_upstream_rules() {
        let app = 0x0100_4990_0F54_6000u64;
        let text = "\
base Program 010049900f546000
base Program 010049900f546002
base Program 010049900f546001
update Program 010049900f546001
update Program 010049900f546003
base Control 010049900f546001
base Program 0100999900000001
";
        assert_eq!(
            parse_program_list(text, app),
            vec![
                SiblingProgram {
                    index: 1,
                    title_id: app + 1,
                    in_base: true,
                    in_update: true,
                },
                SiblingProgram {
                    index: 2,
                    title_id: app + 2,
                    in_base: true,
                    in_update: false,
                },
                SiblingProgram {
                    index: 3,
                    title_id: app + 3,
                    in_base: false,
                    in_update: true,
                },
            ]
        );
    }

    #[test]
    fn allow_damaged_tolerates_damaged_ivfc_and_exefs_hashes() {
        let keys = g::keys();
        let (exefs_bytes, exefs_hash) = g::hashed_exefs(b"damaged-test");
        let mut romfs_img = g::romfs(&[("/movie/prologue.webm", vec![0xAB; 0x2000])], &[]);
        let (mut romfs_sec, ivfc_hdr) = g::ivfc_section(&romfs_img);
        // Zero out part of the media payload in the RomFS section (past the RomFS header/tables,
        // simulating Super Mario Galaxy's zeroed WebM blocks) so IVFC fails while RomFS tables stay valid.
        let zero_at = romfs_sec.len() - 0x200;
        for b in &mut romfs_sec[zero_at..zero_at + 0x100] {
            *b = 0;
        }
        // Also corrupt a byte inside the ExeFS module payload (keeping PFS0 table valid) so ExeFS hash fails.
        let mut damaged_exefs = exefs_bytes.clone();
        let last = damaged_exefs.len() - 1;
        damaged_exefs[last] ^= 0xFF;

        let nca = g::nca(
            0,
            &[
                g::Section {
                    fs_type: 1,
                    encryption: 3,
                    upper: 0,
                    ivfc: Some(exefs_hash),
                    patch_info: None,
                    compression: None,
                    plain: damaged_exefs,
                },
                g::Section {
                    fs_type: 0,
                    encryption: 3,
                    upper: 0,
                    ivfc: Some(ivfc_hdr),
                    patch_info: None,
                    compression: None,
                    plain: romfs_sec,
                },
            ],
            &|_, off, buf| Ctr::new(&g::CONTENT_KEY, 0, off).apply(buf),
        );
        let nsp = g::pfs0(&[("prog.nca", nca)]);
        let (nsp_path, _f) = file("damaged_nsp", &nsp);
        let out_strict =
            std::env::temp_dir().join(format!("hc_vfs_damaged_strict_{}", std::process::id()));
        let out_allow =
            std::env::temp_dir().join(format!("hc_vfs_damaged_allow_{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_strict);
        let _ = fs::remove_dir_all(&out_allow);

        // Without allow_damaged: ExeFS hash failure aborts extraction.
        let strict = Options::default()
            .with_exefs_verification()
            .with_ivfc_verification();
        assert!(matches!(
            extract_to_with(&nsp_path, &keys, &out_strict, &strict),
            Err(Error::ExeFsHash { .. })
        ));

        // With allow_damaged: both ExeFS and IVFC mismatches are recorded and output is written as read.
        let allow = Options::default()
            .with_exefs_verification()
            .with_ivfc_verification()
            .allowing_damaged();
        let report = extract_to_with(&nsp_path, &keys, &out_allow, &allow).unwrap();
        assert_eq!(report.damaged.len(), 2, "damaged: {:?}", report.damaged);
        assert!(report.damaged.iter().any(|d| d.starts_with("ExeFS:")));
        assert!(report.damaged.iter().any(|d| d.starts_with("RomFS (")));
        assert!(report.exefs_hash.is_none());
        assert!(report.ivfc.is_none());
        assert!(out_allow.join(EXEFS).join("main").is_file());
        assert!(out_allow.join(ROMFS_IMG).is_file());
        let written_romfs = fs::read(out_allow.join(ROMFS_IMG)).unwrap();
        assert_eq!(written_romfs.len(), romfs_img.len());
        // Make sure `romfs_img` was used for length comparison only.
        romfs_img.clear();

        let _ = fs::remove_file(&nsp_path);
        let _ = fs::remove_dir_all(&out_strict);
        let _ = fs::remove_dir_all(&out_allow);
    }

    #[test]
    fn extract_html_writes_manual_nca_romfs_into_html_dir() {
        let keys = g::keys();
        let romfs_img = g::romfs(&[("/game.dat", b"game".to_vec())], &[]);
        let prog = g::program_nca(g::exefs(b"html-test"), &romfs_img);
        let manual = g::data_nca(
            3, // Content::Manual (HtmlDocument)
            g::TITLE,
            &[
                ("/html-document/index.html", b"<html>manual</html>".to_vec()),
                ("/html-document/style.css", b"body{}".to_vec()),
            ],
        );
        let nsp = g::pfs0(&[("prog.nca", prog), ("manual.nca", manual)]);
        let (nsp_path, _f) = file("html_nsp", &nsp);
        let out_no_html =
            std::env::temp_dir().join(format!("hc_vfs_no_html_{}", std::process::id()));
        let out_with_html =
            std::env::temp_dir().join(format!("hc_vfs_with_html_{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_no_html);
        let _ = fs::remove_dir_all(&out_with_html);

        // Default (extract_html == false): no html/ directory created.
        let r0 = extract_to_with(&nsp_path, &keys, &out_no_html, &Options::default()).unwrap();
        assert_eq!(r0.html_ncas, 0);
        assert!(!out_no_html.join(HTML_DIR).exists());

        // With extract_html == true: extracted into <out>/html/html0/...
        let opts = Options::default().with_html();
        let r1 = extract_to_with(&nsp_path, &keys, &out_with_html, &opts).unwrap();
        assert_eq!(r1.html_ncas, 1);
        assert_eq!(
            fs::read(
                out_with_html
                    .join(HTML_DIR)
                    .join("html0/html-document/index.html")
            )
            .unwrap(),
            b"<html>manual</html>"
        );
        assert_eq!(
            fs::read(
                out_with_html
                    .join(HTML_DIR)
                    .join("html0/html-document/style.css")
            )
            .unwrap(),
            b"body{}"
        );

        let _ = fs::remove_file(&nsp_path);
        let _ = fs::remove_dir_all(&out_no_html);
        let _ = fs::remove_dir_all(&out_with_html);
    }
}
