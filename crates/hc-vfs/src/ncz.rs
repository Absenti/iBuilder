//! A compressed NCA (`.ncz`) read as the NCA it was made from: a virtual `read_at(offset, buf)`.
//!
//! ```text
//! 0x0000  the NCA's first 0x4000 bytes, exactly as stored (encrypted header + key area)
//! 0x4000  "NCZSECTN", u64 section count
//! 0x4010  count * { u64 offset, u64 size, u64 crypto type, u64 padding, key[16], counter[16] }
//! then    either one zstd stream ("solid"), or
//!         "NCZBLOCK" { u8 version, u8 type, u8 unused, u8 block size exponent, u32 blocks,
//!                      u64 decompressed size }, u32 compressed size[blocks], then the blocks
//! ```
//!
//! What the stream holds is the NCA from 0x4000 on, **already decrypted**: that is the point of the
//! format (ciphertext does not compress), and it was checked on South Park's `.nsz` — the section it
//! calls crypto type 3 (AES-CTR) decrypts to a `RomFS` hash layer, and rebuilding the ciphertext
//! with the section's key and counter gives back the NCA whose SHA-256 is its file name.  So this
//! module never applies AES: the section table is *described*, not used to decrypt.  A reader above
//! it must therefore not decrypt either — [`crate::extract`] asks for `Cipher::None` on these NCAs.
//!
//! The sections are the spans that tile the NCA from 0x4000 to its end, which is also how the
//! stream's expected length is known: `sum(size)`, and it must equal the body's own
//! `decompressed_size`.  A gap or an overlap would break the linear projection, so both are refused
//! rather than guessed at.
//!
//! # `NCZBLOCK`: proven in a PFS0, refused by default in an HFS0
//!
//! The solid mode is proven on a real file (South Park, see `crate::extract`'s docs).  The block
//! mode is proven on a real file too since 2026-11-28: Grizzy and the Lemmings re-packed by
//! `nsz -C -B` (1 347 blocks of 1 MiB) gives the same ExeFS master hash and the same `RomFS.img`
//! SHA-256 as the original `.nsp`, and a DirectArchive mount serves its 227 files identically.  An
//! external review confirmed that the inner `.ncz` stream of a `.nsz -B` and of a `.xcz` is
//! byte-identical: only the **envelope** differs — a PFS0 for `.nsz`, an XCI whose `secure` HFS0
//! partition holds the entries for `.xcz`.
//!
//! So what the gate ([`gate_block`]) asks is where the entry sits ([`Envelope`]):
//!
//! * [`Envelope::Pfs0`] (`.nsz`) and [`Envelope::Standalone`] (a bare `.ncz`, no envelope at all):
//!   an `NCZBLOCK` body is decoded, no opt-in.
//! * [`Envelope::Hfs0`] (`.xcz`): the envelope walk is only proven on synthetic images (see
//!   `crate::extract`'s `xcz` tests: routing of `*.ncz` entries of the `secure` partition, the
//!   decoder bounded to the entry's `(offset, size)`, no GameCard signature nor header size/hash
//!   required), so an `NCZBLOCK` body is refused as [`Error::UntestedNczBlockEnvelope`], naming the
//!   entry, the container kind and the block geometry, exactly as a `SparseInfo.generation != 0`
//!   section is refused by [`crate::sparse::gate`].  The decode stays reachable behind an explicit
//!   opt-in:
//!   * [`Ncz::open_with`]`(.., Envelope::Hfs0, true)`, which
//!     [`crate::extract::Options::allow_untested_ncz_envelope`] passes, or
//!   * the environment variable `HC_VFS_ALLOW_UNTESTED_NCZBLOCK=1` ([`env_allows_untested_ncz_envelope`]),
//!     read by the caller (`extract`'s options), never by [`gate_block`] itself — so a refusal test
//!     cannot be flipped by the shell it runs in.
//!
//! A solid body needs no opt-in in any envelope.  The decoder is always given exactly the entry's
//! slice `(offset, size)` of its container ([`Ncz::open_with`] refuses a slice that runs past the
//! file, and every table and block offset is checked against `size`): a following entry or a
//! trailer after the entry is never read.
//!
//! The section-table magics `NCZSECT2` and `NCZSECT3` are named as known variants this reader does
//! not decode ([`Error::UnsupportedSectionTable`]), rather than reported as a generic bad magic.
//!
//! Reads are positioned: a 4.5 GB `.ncz` is never expanded to disk nor held in RAM.  A
//! [`CACHED_BLOCKS`]-entry LRU holds decompressed chunks — the format's own blocks in `NCZBLOCK`
//! mode, fixed [`SOLID_CHUNK`] slices of the stream in solid mode — and a solid stream is decoded
//! forward from wherever the last read left it, restarting only on a backward seek.
//!
//! A base + update merge reads the base wherever the update's indirect tree points, often
//! backwards: each of those restarts decoded the stream from its first byte again (measured on a
//! 7 GB base merged with a 20 GB update: 1 to 4 MB/s, hours for one image).  So the **first**
//! backward seek turns on a spill ([`Spill`]): the stream restarts once more, and every slice it
//! decodes from then on is also written to an unlinked temporary file; a later backward seek reads
//! that file instead of restarting.  The spill is only taken when the volume has twice the stream
//! plus [`SPILL_MARGIN`] free (the image being written needs room too); without that room, or after
//! a failed spill write, the old restart is kept: slower, never wrong.
//! `HC_VFS_NCZ_SPILL=0` turns it off, `HC_VFS_NCZ_SPILL_DIR` names its directory (default: the
//! system's temporary directory).

use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read};
use std::os::unix::fs::FileExt;
use std::sync::Mutex;

/// The stored NCA header: everything before the section table.
pub const HEADER_LEN: usize = 0x4000;
/// The section table's magic is at 0x4000, the count right after it.
const SECTIONS_AT: u64 = 0x4000;
const SECTN_MAGIC: [u8; 8] = *b"NCZSECTN";
/// Section-table magics that are recognised by name and refused: variants of `NCZSECTN` this
/// reader does not decode.
pub const KNOWN_UNSUPPORTED_SECTION_MAGICS: [&str; 2] = ["NCZSECT2", "NCZSECT3"];
/// The one environment variable that opts into the `NCZBLOCK` decode inside an untested envelope
/// (an `.xcz`'s HFS0, `=1`).  The name predates the split between the proven stream and the
/// untested envelope and is kept so a shell that sets it keeps working.
pub const ALLOW_UNTESTED_NCZBLOCK_ENV: &str = "HC_VFS_ALLOW_UNTESTED_NCZBLOCK";
const SECTION_LEN: usize = 0x40;
const MAX_SECTIONS: u64 = 65_536;
const BLOCK_MAGIC: [u8; 8] = *b"NCZBLOCK";
const BLOCK_HEADER: usize = 24;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// A block is `2^exponent` bytes.  The format's writers stay in 14..=26; the reader accepts
/// 12..=28 (the C reference next to this crate, `app/c/nsz_decompress.c`, uses 12) and refuses
/// anything that would make one block larger than 256 MiB.
const MIN_EXP: u8 = 12;
const MAX_EXP: u8 = 28;
/// The in-memory block table (16 bytes per block) is refused past this: 16 Mi blocks, 64 GiB of
/// 4 KiB blocks.  A forged count would otherwise allocate gigabytes before any block is checked.
const MAX_BLOCK_TABLE: u64 = 256 << 20;
/// Decompressed chunks held at once, whatever their mode.
pub const CACHED_BLOCKS: usize = 4;
/// Byte budget for the decompressed block LRU (caps memory on crafted huge-block `.ncz` files).
const MAX_CACHE_BYTES: usize = 64 << 20;
/// Blocks larger than this are never retained alongside other cached blocks.
const MAX_CACHED_BLOCK: usize = 16 << 20;
/// The slice size a solid stream is read in; it is what the LRU caches.
const SOLID_CHUNK: usize = 1 << 20;
/// Free space kept beyond twice the stream before a solid stream spills to disk.
pub const SPILL_MARGIN: u64 = 1 << 30;
/// `=0` (or `false`) keeps a solid stream from spilling: every backward seek restarts.
pub const SPILL_ENV: &str = "HC_VFS_NCZ_SPILL";
/// The directory a solid stream spills to (default: [`std::env::temp_dir`]).
pub const SPILL_DIR_ENV: &str = "HC_VFS_NCZ_SPILL_DIR";

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The entry is shorter than what its own header needs.
    TooShort {
        what: &'static str,
        need: u64,
        have: u64,
    },
    /// Not an NCZ at all.
    Magic {
        at: u64,
        got: [u8; 8],
    },
    /// A count or a size a file would not have.
    Implausible(String),
    /// The section spans do not tile the NCA from 0x4000 (gap, overlap, or not starting there).
    Spans(String),
    /// The body's own numbers contradict each other or the section table.
    Inconsistent(String),
    /// A zstd frame refused to decode.
    Zstd(String),
    /// A read past the end of the virtual NCA.
    OutOfBounds {
        offset: u64,
        len: usize,
        nca: u64,
    },
    /// An `NCZBLOCK` body inside an envelope no real file has exercised (an `.xcz`'s HFS0): refused
    /// by default.  The block stream itself is proven; see [`gate_block`].
    UntestedNczBlockEnvelope {
        /// The entry (its name in the container, or its offset when the caller gave none).
        entry: String,
        /// The container kind that holds it ([`Envelope::label`]).
        envelope: &'static str,
        block_size: u64,
        blocks: u32,
    },
    /// A section-table magic known by name (`NCZSECT2`, `NCZSECT3`) that this reader does not
    /// decode — only `NCZSECTN` is read.
    UnsupportedSectionTable {
        at: u64,
        magic: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "lecture: {e}"),
            Error::TooShort { what, need, have } => {
                write!(f, "NCZ: {what} tronqué ({have} octets pour {need})")
            }
            Error::Magic { at, got } => write!(
                f,
                "NCZ: magie attendue à 0x{at:x}, trouvé {:?}",
                String::from_utf8_lossy(got)
            ),
            Error::Implausible(what) => write!(f, "NCZ: {what}"),
            Error::Spans(what) => write!(f, "NCZ: sections {what}"),
            Error::Inconsistent(what) => write!(f, "NCZ: {what}"),
            Error::Zstd(what) => write!(f, "NCZ: zstd: {what}"),
            Error::OutOfBounds { offset, len, nca } => write!(
                f,
                "NCZ: lecture 0x{offset:x}+0x{len:x} hors de la NCA (0x{nca:x} octets)"
            ),
            Error::UntestedNczBlockEnvelope {
                entry,
                envelope,
                block_size,
                blocks,
            } => write!(
                f,
                "NCZ: {entry}: corps NCZBLOCK ({blocks} blocs de {block_size} octets) dans un conteneur \
                 {envelope} refusé — le flux est prouvé (.nsz -B réel) mais l'enveloppe {envelope} \
                 n'est pas testée sur un fichier réel : Options::allow_untested_ncz_envelope, ou \
                 {ALLOW_UNTESTED_NCZBLOCK_ENV}=1, pour forcer"
            ),
            Error::UnsupportedSectionTable { at, magic } => write!(
                f,
                "NCZ: table de sections {magic} à 0x{at:x} : variante connue, non prise en charge \
                 (seul NCZSECTN est lu)"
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

/// Whether a value of [`ALLOW_UNTESTED_NCZBLOCK_ENV`] means "yes": anything but empty, `0` or
/// `false` (the same rule as the sparse opt-in, [`crate::sparse::env_flag`]).
pub fn env_flag(value: &str) -> bool {
    crate::sparse::env_flag(value)
}

/// Whether the environment opts in (`HC_VFS_ALLOW_UNTESTED_NCZBLOCK=1`).  The only place the
/// variable is read; [`crate::extract::Options`] combines it with its own field.
pub fn env_allows_untested_ncz_envelope() -> bool {
    std::env::var(ALLOW_UNTESTED_NCZBLOCK_ENV).is_ok_and(|v| env_flag(&v))
}

/// Where a `.ncz` entry sits: what the container around it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Envelope {
    /// An entry of a PFS0: a `.nsz` (and an `.nsp` that carries a `.ncz`).  Proven on real files.
    Pfs0,
    /// An entry of the `secure` HFS0 partition of an XCI: an `.xcz`.  Synthetic images only.
    Hfs0,
    /// A bare `.ncz`: the stream with no envelope around it.
    Standalone,
}

impl Envelope {
    /// The name the refusal gives.
    pub fn label(self) -> &'static str {
        match self {
            Envelope::Pfs0 => "PFS0 (.nsz)",
            Envelope::Hfs0 => "XCI/HFS0 (.xcz)",
            Envelope::Standalone => "NCZ seul",
        }
    }

    /// An `NCZBLOCK` body inside this envelope is decoded without an opt-in.
    pub fn nczblock_proven(self) -> bool {
        !matches!(self, Envelope::Hfs0)
    }
}

/// The decision every `.ncz` body goes through, once its header is parsed: a solid stream passes;
/// an `NCZBLOCK` body passes when its envelope is proven ([`Envelope::nczblock_proven`]) or with
/// `allow` (the caller's explicit opt-in).
pub fn gate_block(
    entry: &str,
    layout: &Layout,
    envelope: Envelope,
    allow: bool,
) -> Result<(), Error> {
    match layout {
        Layout::Blocks { block_size, blocks } if !allow && !envelope.nczblock_proven() => {
            Err(Error::UntestedNczBlockEnvelope {
                entry: entry.to_string(),
                envelope: envelope.label(),
                block_size: *block_size,
                blocks: *blocks,
            })
        }
        _ => Ok(()),
    }
}

/// How a span of the original NCA was encrypted — **before** it was decrypted into the stream.
/// Kept so a caller can name the sections; nothing here decrypts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crypto {
    None,
    Xts,
    Ctr,
    Bktr,
    Other(u64),
}

impl Crypto {
    fn of(v: u64) -> Crypto {
        match v {
            1 => Crypto::None,
            2 => Crypto::Xts,
            3 => Crypto::Ctr,
            4 => Crypto::Bktr,
            other => Crypto::Other(other),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Crypto::None => "clair",
            Crypto::Xts => "AES-XTS",
            Crypto::Ctr => "AES-CTR",
            Crypto::Bktr => "AES-CTR-Ex (BKTR)",
            Crypto::Other(_) => "inconnu",
        }
    }
}

/// One span of the NCA, as `NCZSECTN` lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    /// Where the span sits in the NCA.
    pub offset: u64,
    pub size: u64,
    pub crypto: Crypto,
    /// The key and counter the original NCA was encrypted with (the stream holds the plaintext).
    pub key: [u8; 16],
    pub counter: [u8; 16],
}

/// How the body is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// `NCZBLOCK`: independent blocks, each stored raw or as a zstd frame.
    Blocks { block_size: u64, blocks: u32 },
    /// One zstd stream from the first byte after the section table to the entry's end.
    Solid { stream: u64 },
}

/// A `.ncz` entry, readable as the NCA it encodes.
pub struct Ncz {
    file: File,
    /// The entry's offset in the container.
    base: u64,
    /// The entry's stored length.
    size: u64,
    /// The container's length: whether the entry is the last thing in it.
    file_len: u64,
    header: Vec<u8>,
    sections: Vec<Section>,
    /// The virtual NCA's length: 0x4000 + the stream.
    len: u64,
    body: Body,
    state: Mutex<State>,
}

#[derive(Debug)]
enum Body {
    Blocks {
        /// Where the first block starts (absolute).
        data_at: u64,
        block_size: u64,
        /// Each block's compressed length, and where it starts relative to `data_at`.
        blocks: Vec<(u32, u64)>,
    },
    Solid {
        /// Where the stream starts (absolute).
        at: u64,
        /// How many bytes it must hold.
        stream: u64,
    },
}

struct Slot {
    /// Chunk index in the stream.
    index: u64,
    data: Vec<u8>,
    used: u64,
}

/// A `Read` view over `[pos, end)` backed by positioned reads (`pread`) instead of the kernel's
/// shared open-file-description seek cursor, so clones of the same container `File` never race on
/// each other's stream offset.
struct PositionedFile {
    file: File,
    pos: u64,
    end: u64,
}

impl Read for PositionedFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let rem = self.end.saturating_sub(self.pos);
        if rem == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(rem) as usize;
        let n = self.file.read_at(&mut buf[..want], self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

/// What is kept between reads: the LRU and, in solid mode, the decoder's position in the stream.
struct State {
    slots: Vec<Slot>,
    tick: u64,
    /// Solid: the decoder, and the index of the chunk it will produce next.
    stream: Option<zstd::stream::read::Decoder<'static, BufReader<PositionedFile>>>,
    next: u64,
    inflate: Option<zstd::bulk::Decompressor<'static>>,
    /// Solid: the decoded slices `0..spill.upto` kept on disk, once a backward seek asked for it.
    spill: Option<Spill>,
    /// Solid: a spill was tried (taken, refused for room, or dropped after a write error): never twice.
    spill_tried: bool,
    /// Solid: how many times the stream was decoded from its start (the first time included).
    restarts: u64,
}

/// A solid stream's decoded slices, on disk: slice `i` at `i * SOLID_CHUNK` of an unlinked file
/// (it disappears with the handle, whatever ends the process).  Written in order, as the decoder
/// produces them, so `0..upto` is always whole.
struct Spill {
    file: File,
    upto: u64,
}

impl Spill {
    /// A spill for a `stream`-byte stream, or `None`: turned off, no room, or no file.
    fn open(stream: u64) -> Option<Spill> {
        if std::env::var(SPILL_ENV).is_ok_and(|v| !env_flag(&v)) {
            return None;
        }
        let dir = std::env::var_os(SPILL_DIR_ENV)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let need = stream.saturating_mul(2).saturating_add(SPILL_MARGIN);
        if free_bytes(&dir).is_none_or(|free| free < need) {
            return None;
        }
        let path = dir.join(format!(
            "hc-vfs-ncz-spill-{}-{:x}.tmp",
            std::process::id(),
            SPILL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()?;
        // Unlinked at once: the space comes back when the handle closes, even after a crash.
        if std::fs::remove_file(&path).is_err() {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return None;
        }
        Some(Spill { file, upto: 0 })
    }
}

static SPILL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bytes `statvfs` reports available on the volume holding `dir` (purgeable space not counted:
/// the conservative number), `None` when it cannot be read.
#[allow(unsafe_code)]
fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: `st` is a zeroed plain-old-data struct that statvfs fills; `c` is NUL-terminated.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }
}

impl Ncz {
    /// Reads the entry at `base` (its length is `size`) and checks every number it states against
    /// the file it came from.  Nothing is decompressed yet.
    ///
    /// For a bare `.ncz` ([`Envelope::Standalone`]); [`Ncz::open_with`] names the entry and its
    /// envelope and takes the opt-in for an untested one.
    pub fn open(file: &File, base: u64, size: u64) -> Result<Ncz, Error> {
        Ncz::open_with(
            file,
            base,
            size,
            &format!("entrée à 0x{base:x}"),
            Envelope::Standalone,
            false,
        )
    }

    /// [`Ncz::open`] with the entry's name and envelope (for the gate) and the opt-in for an
    /// untested envelope.  The whole header is validated in both modes; only the decision differs.
    ///
    /// The entry is exactly `(base, size)`: a slice that runs past the file is refused, and nothing
    /// is read outside it.
    pub fn open_with(
        file: &File,
        base: u64,
        size: u64,
        entry: &str,
        envelope: Envelope,
        allow_untested_envelope: bool,
    ) -> Result<Ncz, Error> {
        let ncz = Ncz::open_unchecked(file, base, size)?;
        gate_block(entry, &ncz.layout(), envelope, allow_untested_envelope)?;
        Ok(ncz)
    }

    fn open_unchecked(file: &File, base: u64, size: u64) -> Result<Ncz, Error> {
        let need = HEADER_LEN as u64 + 0x10;
        if size < need {
            return Err(Error::TooShort {
                what: "entrée",
                need,
                have: size,
            });
        }
        // The decoder is given the entry's slice, nothing wider: it must lie inside the file.
        let file_len = file.metadata()?.len();
        if base.checked_add(size).is_none_or(|end| end > file_len) {
            return Err(Error::OutOfBounds {
                offset: base,
                len: size as usize,
                nca: file_len,
            });
        }
        let mut header = vec![0u8; HEADER_LEN];
        file.read_exact_at(&mut header, base)?;

        let mut m = [0u8; 16];
        file.read_exact_at(&mut m, base + SECTIONS_AT)?;
        let got: [u8; 8] = m[..8].try_into().unwrap();
        if got != SECTN_MAGIC {
            if let Some(magic) = KNOWN_UNSUPPORTED_SECTION_MAGICS
                .iter()
                .find(|k| k.as_bytes() == got)
            {
                return Err(Error::UnsupportedSectionTable {
                    at: SECTIONS_AT,
                    magic,
                });
            }
            return Err(Error::Magic {
                at: SECTIONS_AT,
                got,
            });
        }
        let count = u64::from_le_bytes(m[8..16].try_into().unwrap());
        if count == 0 || count > MAX_SECTIONS {
            return Err(Error::Implausible(format!("{count} sections")));
        }
        let table_end = SECTIONS_AT + 0x10 + SECTION_LEN as u64 * count;
        if table_end > size {
            return Err(Error::TooShort {
                what: "table NCZSECTN",
                need: table_end,
                have: size,
            });
        }
        let mut table = vec![0u8; SECTION_LEN * count as usize];
        file.read_exact_at(&mut table, base + SECTIONS_AT + 0x10)?;

        let mut sections = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let e = &table[i * SECTION_LEN..][..SECTION_LEN];
            let u = |a: usize| u64::from_le_bytes(e[a..a + 8].try_into().unwrap());
            let (offset, len, crypto) = (u(0), u(8), u(16));
            if offset.checked_add(len).is_none() {
                return Err(Error::Implausible(format!(
                    "section {i}: offset + size déborde"
                )));
            }
            sections.push(Section {
                offset,
                size: len,
                crypto: Crypto::of(crypto),
                key: e[0x20..0x30].try_into().unwrap(),
                counter: e[0x30..0x40].try_into().unwrap(),
            });
        }

        // The spans must tile the NCA contiguously. Most NCAs start their first section at 0x4000,
        // but small NCAs (especially DLC `.nsz`/`.xcz`, C2-C-2.36) start at 0xC00 (right after the
        // 0xC00-byte NCA header). Bytes 0x0000..0x4000 are stored uncompressed at the front of the
        // `.ncz`, so any section overlap in [0xC00..0x4000) is still encrypted on disk and must be
        // decrypted here so `read_at` always returns plaintext section bytes across the 0x4000 seam.
        let mut spans = sections.clone();
        spans.sort_by_key(|s| s.offset);
        let start = spans[0].offset;
        if !(0xC00..=HEADER_LEN as u64).contains(&start) {
            return Err(Error::Spans(format!(
                "non contiguës: la première section commence à 0x{start:x}, attendu entre 0xc00 et 0x{:x}",
                HEADER_LEN
            )));
        }
        let mut at = start;
        for s in &spans {
            if s.offset != at {
                return Err(Error::Spans(format!(
                    "non contiguës: une section commence à 0x{:x}, 0x{at:x} attendu",
                    s.offset
                )));
            }
            at = at
                .checked_add(s.size)
                .ok_or_else(|| Error::Implausible("taille totale des sections déborde".into()))?;
        }
        let len = at;
        let stream = len.saturating_sub(HEADER_LEN as u64);
        if stream == 0 {
            return Err(Error::Implausible("aucune donnée après l'en-tête".into()));
        }
        for s in &spans {
            if s.offset >= HEADER_LEN as u64 {
                break;
            }
            let slice_start = s.offset as usize;
            let slice_end = s.offset.saturating_add(s.size).min(HEADER_LEN as u64) as usize;
            if slice_start < slice_end && s.crypto == Crypto::Ctr {
                let upper = u64::from_be_bytes(s.counter[..8].try_into().unwrap());
                let aligned = (s.offset / 0x10) * 0x10;
                let skip = (s.offset - aligned) as usize;
                if skip == 0 {
                    crate::ctr::Ctr::decrypt(
                        &s.key,
                        upper,
                        s.offset,
                        &mut header[slice_start..slice_end],
                    );
                } else {
                    let cipher = ibuilder_shadersplit::aes::Aes128::new(&s.key);
                    let mut counter = [0u8; 16];
                    counter[..8].copy_from_slice(&upper.to_be_bytes());
                    counter[8..].copy_from_slice(&(aligned / 0x10).to_be_bytes());
                    crate::ctr::xor_keystream_from(
                        &cipher,
                        &mut counter,
                        skip,
                        &mut header[slice_start..slice_end],
                    );
                }
            }
        }

        let mut b = [0u8; BLOCK_HEADER];
        let body_at = table_end;
        if body_at + 8 > size {
            return Err(Error::TooShort {
                what: "corps",
                need: body_at + 8,
                have: size,
            });
        }
        file.read_exact_at(&mut b[..8], base + body_at)?;
        let body = if b[..4] == ZSTD_MAGIC {
            Body::Solid {
                at: base + body_at,
                stream,
            }
        } else if b[..8] == BLOCK_MAGIC {
            if body_at + BLOCK_HEADER as u64 > size {
                return Err(Error::TooShort {
                    what: "en-tête NCZBLOCK",
                    need: body_at + BLOCK_HEADER as u64,
                    have: size,
                });
            }
            file.read_exact_at(&mut b, base + body_at)?;
            let (version, kind, exp) = (b[8], b[9], b[11]);
            let blocks = u32::from_le_bytes(b[12..16].try_into().unwrap());
            let dsize = u64::from_le_bytes(b[16..24].try_into().unwrap());
            if !(1..=2).contains(&version) {
                return Err(Error::Implausible(format!("NCZBLOCK version {version}")));
            }
            if kind != 1 {
                return Err(Error::Implausible(format!("NCZBLOCK type de bloc {kind}")));
            }
            if !(MIN_EXP..=MAX_EXP).contains(&exp) {
                return Err(Error::Implausible(format!(
                    "NCZBLOCK blocs de 2^{exp} octets"
                )));
            }
            let block_size = 1u64 << exp;
            // `n_blk == 0` is only consistent with an empty stream, which the check above already
            // refused; anything else must fit the blocks it declares.
            if blocks == 0 {
                return Err(Error::Inconsistent("NCZBLOCK sans bloc".into()));
            }
            let full = block_size * (blocks as u64 - 1);
            if dsize <= full || dsize > full + block_size {
                return Err(Error::Inconsistent(format!(
                    "{blocks} blocs de 2^{exp} ne font pas {dsize} octets"
                )));
            }
            if dsize != stream {
                return Err(Error::Inconsistent(format!(
                    "decompressed_size {dsize} ≠ la somme des sections ({stream})"
                )));
            }
            let sizes_at = body_at + BLOCK_HEADER as u64;
            let data_at = sizes_at + 4 * blocks as u64;
            if data_at > size {
                return Err(Error::TooShort {
                    what: "table des tailles NCZBLOCK",
                    need: data_at,
                    have: size,
                });
            }
            // Every block holds at least one stored byte, and the table must stay reasonable.
            if data_at + blocks as u64 > size {
                return Err(Error::TooShort {
                    what: "blocs NCZBLOCK",
                    need: data_at + blocks as u64,
                    have: size,
                });
            }
            let table_bytes = blocks as u64 * std::mem::size_of::<(u32, u64)>() as u64;
            if table_bytes > MAX_BLOCK_TABLE {
                return Err(Error::Implausible(format!(
                    "NCZBLOCK: {blocks} blocs ({table_bytes} octets de table)"
                )));
            }
            let mut raw = vec![0u8; 4 * blocks as usize];
            file.read_exact_at(&mut raw, base + sizes_at)?;
            let mut table = Vec::with_capacity(blocks as usize);
            let mut cursor = 0u64;
            for i in 0..blocks as usize {
                let n = u32::from_le_bytes(raw[4 * i..4 * i + 4].try_into().unwrap());
                let want = if i + 1 < blocks as usize {
                    block_size
                } else {
                    dsize - full
                };
                if n as u64 > want {
                    return Err(Error::Inconsistent(format!(
                        "bloc {i} de {n} octets pour {want} attendus"
                    )));
                }
                table.push((n, cursor));
                cursor += n as u64;
            }
            if data_at + cursor > size {
                return Err(Error::TooShort {
                    what: "blocs NCZBLOCK",
                    need: data_at + cursor,
                    have: size,
                });
            }
            Body::Blocks {
                data_at: base + data_at,
                block_size,
                blocks: table,
            }
        } else {
            return Err(Error::Magic {
                at: body_at,
                got: b[..8].try_into().unwrap(),
            });
        };

        Ok(Ncz {
            file: file.try_clone()?,
            base,
            size,
            file_len,
            header,
            sections,
            len,
            body,
            state: Mutex::new(State {
                slots: Vec::with_capacity(CACHED_BLOCKS),
                tick: 0,
                stream: None,
                next: 0,
                inflate: None,
                spill: None,
                spill_tried: false,
                restarts: 0,
            }),
        })
    }

    /// The virtual NCA's length.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The entry's stored length in the container.
    pub fn stored_len(&self) -> u64 {
        self.size
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    pub fn layout(&self) -> Layout {
        match &self.body {
            Body::Blocks {
                block_size, blocks, ..
            } => Layout::Blocks {
                block_size: *block_size,
                blocks: blocks.len() as u32,
            },
            Body::Solid { stream, .. } => Layout::Solid { stream: *stream },
        }
    }

    /// `buf` filled with the NCA's bytes at `offset`.  Byte 0..0x4000 is the stored header, the rest
    /// comes from the decompressed stream.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::OutOfBounds {
                offset,
                len: buf.len(),
                nca: self.len,
            })?;
        if end > self.len {
            return Err(Error::OutOfBounds {
                offset,
                len: buf.len(),
                nca: self.len,
            });
        }
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            if at < HEADER_LEN as u64 {
                let n = (HEADER_LEN as u64 - at).min((buf.len() - done) as u64) as usize;
                buf[done..done + n].copy_from_slice(&self.header[at as usize..at as usize + n]);
                done += n;
            } else {
                let stream_at = at - HEADER_LEN as u64;
                let (index, within) = self.chunk_of(stream_at);
                let len = self.chunk_len(index);
                let n = ((len - within) as usize).min(buf.len() - done);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let data = self.chunk(&mut state, index)?;
                let from = within as usize;
                buf[done..done + n].copy_from_slice(&data[from..from + n]);
                done += n;
            }
        }
        Ok(())
    }

    /// The chunk holding `stream_at`, and the offset inside it.
    fn chunk_of(&self, stream_at: u64) -> (u64, u64) {
        match &self.body {
            Body::Blocks { block_size, .. } => (stream_at / block_size, stream_at % block_size),
            Body::Solid { .. } => (
                stream_at / SOLID_CHUNK as u64,
                stream_at % SOLID_CHUNK as u64,
            ),
        }
    }

    /// The decompressed length of chunk `index` (the last one is short).
    fn chunk_len(&self, index: u64) -> u64 {
        match &self.body {
            Body::Blocks {
                block_size, blocks, ..
            } => {
                let last = blocks.len() as u64 - 1;
                if index == last {
                    let full = block_size * last;
                    self.stream_len() - full
                } else {
                    *block_size
                }
            }
            Body::Solid { stream, .. } => {
                (SOLID_CHUNK as u64).min(*stream - index * SOLID_CHUNK as u64)
            }
        }
    }

    fn stream_len(&self) -> u64 {
        self.len - HEADER_LEN as u64
    }

    /// Chunk `index`, decompressed: from the LRU when it is there, else decoded and inserted.
    fn chunk<'s>(&self, state: &'s mut State, index: u64) -> Result<&'s [u8], Error> {
        state.tick += 1;
        let tick = state.tick;
        if let Some(i) = state.slots.iter().position(|s| s.index == index) {
            state.slots[i].used = tick;
            return Ok(&state.slots[i].data);
        }
        let data = match &self.body {
            Body::Blocks {
                block_size,
                blocks,
                data_at,
                ..
            } => {
                let (stored, at) = blocks[index as usize];
                let want = if index as usize + 1 == blocks.len() {
                    self.stream_len() - block_size * index
                } else {
                    *block_size
                };
                let mut src = vec![0u8; stored as usize];
                self.file.read_exact_at(&mut src, data_at + at)?;
                if u64::from(stored) == want {
                    // A block that is not smaller than what it must produce was stored as it is.
                    src
                } else {
                    let mut out = vec![0u8; want as usize];
                    let inf = match state.inflate.as_mut() {
                        Some(d) => d,
                        None => state.inflate.insert(zstd::bulk::Decompressor::new()?),
                    };
                    let got = inf
                        .decompress_to_buffer(&src, &mut out)
                        .map_err(|e| Error::Zstd(e.to_string()))?;
                    if got as u64 != want {
                        return Err(Error::Zstd(format!(
                            "bloc {index}: {got} octets décompressés, {want} attendus"
                        )));
                    }
                    out
                }
            }
            Body::Solid { at, stream } => {
                let mut out = vec![0u8; self.chunk_len(index) as usize];
                self.solid_chunk(state, *at, *stream, index, &mut out)?;
                out
            }
        };
        // Insert, evicting LRU chunks to stay within both the slot count and the byte budget
        // (and keeping at most one oversized block > 16 MiB so a crafted 256 MiB-block file
        // cannot pin 4 × 256 MiB = 1 GiB in RAM).
        if data.len() > MAX_CACHED_BLOCK {
            state.slots.clear();
        } else {
            let mut cached_bytes: usize = state.slots.iter().map(|s| s.data.len()).sum();
            while state.slots.len() >= CACHED_BLOCKS
                || (!state.slots.is_empty()
                    && cached_bytes.saturating_add(data.len()) > MAX_CACHE_BYTES)
            {
                let victim = state
                    .slots
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, s)| s.used)
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                cached_bytes = cached_bytes.saturating_sub(state.slots[victim].data.len());
                state.slots.remove(victim);
            }
        }
        state.slots.push(Slot {
            index,
            data,
            used: tick,
        });
        Ok(&state.slots.last().expect("just pushed").data)
    }

    /// One slice of a solid stream: decoded forward from where the decoder stands, restarted only
    /// when the caller asks for a slice the decoder has already gone past.
    fn solid_chunk(
        &self,
        state: &mut State,
        at: u64,
        stream: u64,
        index: u64,
        out: &mut [u8],
    ) -> Result<(), Error> {
        if let Some(sp) = state.spill.as_ref()
            && index < sp.upto
        {
            // Already decoded once: read back, no restart.
            sp.file
                .read_exact_at(out, index * SOLID_CHUNK as u64)
                .map_err(|e| Error::Zstd(format!("relecture du flux déjà décodé: {e}")))?;
            return Ok(());
        }
        if state.stream.is_some() && state.next > index && !state.spill_tried {
            // The first backward seek: from now on what is decoded is kept.
            state.spill_tried = true;
            state.spill = Spill::open(stream);
            state.stream = None;
        }
        if state.stream.is_none() || state.next > index {
            state.restarts += 1;
            let view = PositionedFile {
                file: self.file.try_clone()?,
                pos: at,
                end: self.base + self.size,
            };
            state.stream = Some(zstd::stream::read::Decoder::with_buffer(
                BufReader::with_capacity(1 << 20, view),
            )?);
            state.next = 0;
        }
        let res = self.solid_forward(state, stream, index, out);
        if res.is_err() {
            // The decoder may have stopped in the middle of a slice: `next` no longer says where it
            // stands, so a retry (a transient EIO re-read by DirectArchive) must restart it rather
            // than hand back shifted bytes.  The spill only ever holds whole slices and stays valid.
            state.stream = None;
        }
        res
    }

    /// [`Self::solid_chunk`] past the restart: decode forward from `state.next` up to `index`.
    fn solid_forward(
        &self,
        state: &mut State,
        stream: u64,
        index: u64,
        out: &mut [u8],
    ) -> Result<(), Error> {
        let mut scratch = Vec::new();
        while state.next < index {
            let n = self.chunk_len(state.next) as usize;
            if scratch.len() < n {
                scratch = vec![0u8; n];
            }
            let dec = state.stream.as_mut().expect("decoder");
            dec.read_exact(&mut scratch[..n])
                .map_err(|e| Error::Zstd(format!("flux tronqué: {e}")))?;
            Self::keep(state, &scratch[..n]);
            state.next += 1;
        }
        let dec = state.stream.as_mut().expect("decoder");
        dec.read_exact(out)
            .map_err(|e| Error::Zstd(format!("flux tronqué: {e}")))?;
        Self::keep(state, out);
        state.next = index + 1;
        if index + 1 == self.chunks(stream) && self.base + self.size == self.file_len {
            // The last slice, and the entry ends the file: the stream must end here, not hold more
            // than the sections claim.  When another entry follows, those bytes cannot be read as a
            // frame (they are not one), so the check would be a false accusation — it is skipped.
            let mut extra = [0u8; 1];
            let dec = state.stream.as_mut().expect("decoder");
            if dec.read(&mut extra)? != 0 {
                return Err(Error::Inconsistent(
                    "le flux zstd continue au-delà des sections".into(),
                ));
            }
        }
        Ok(())
    }

    fn chunks(&self, stream: u64) -> u64 {
        stream.div_ceil(SOLID_CHUNK as u64)
    }

    /// Slice `state.next`, just decoded, written to the spill when there is one and it has reached
    /// it.  A failed write (a full disk) drops the spill: its space comes back and later backward
    /// seeks restart as before.
    fn keep(state: &mut State, data: &[u8]) {
        let next = state.next;
        let Some(sp) = state.spill.as_mut() else {
            return;
        };
        if sp.upto != next {
            return;
        }
        if sp
            .file
            .write_all_at(data, next * SOLID_CHUNK as u64)
            .is_ok()
        {
            sp.upto = next + 1;
        } else {
            state.spill = None;
        }
    }

    /// How many times a solid stream was decoded from its first byte (0 before any read, and for a
    /// block body).  A merge that seeks backwards should cost at most 2 with the spill.
    pub fn solid_restarts(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .restarts
    }

    /// Whether a solid stream keeps its decoded slices on disk ([`Spill`]).
    pub fn spilling(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spill
            .is_some()
    }
}

impl fmt::Debug for Ncz {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ncz")
            .field("base", &self.base)
            .field("size", &self.size)
            .field("nca", &self.len)
            .field("sections", &self.sections.len())
            .field("layout", &self.layout())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn le64(v: u64) -> [u8; 8] {
        v.to_le_bytes()
    }

    /// An `.ncz` as the packer writes it: 0x4000 header, the section table, the body.
    fn build(sections: &[(u64, u64)], body: &[u8], solid: bool) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_LEN];
        for (i, b) in out.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        out.extend_from_slice(b"NCZSECTN");
        out.extend_from_slice(&le64(sections.len() as u64));
        for (o, n) in sections {
            out.extend_from_slice(&le64(*o));
            out.extend_from_slice(&le64(*n));
            out.extend_from_slice(&le64(3));
            out.extend_from_slice(&le64(0));
            out.extend_from_slice(&[0xAB; 16]);
            out.extend_from_slice(&[0; 16]);
        }
        if !solid {
            out.extend_from_slice(b"NCZBLOCK");
        }
        out.extend_from_slice(body);
        out
    }

    fn block_body(payload: &[u8], exp: u8) -> Vec<u8> {
        let bsize = 1usize << exp;
        let nblocks = payload.len().div_ceil(bsize);
        let mut sizes = Vec::new();
        let mut blocks = Vec::new();
        for i in 0..nblocks {
            let from = i * bsize;
            let to = (from + bsize).min(payload.len());
            let raw = &payload[from..to];
            // Alternate: even blocks stored raw, odd blocks as a zstd frame (when that is smaller).
            let frame = zstd::bulk::compress(raw, 3).unwrap();
            if i % 2 == 0 || frame.len() >= raw.len() {
                sizes.push(raw.len() as u32);
                blocks.extend_from_slice(raw);
            } else {
                sizes.push(frame.len() as u32);
                blocks.extend_from_slice(&frame);
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&[2, 1, 0, exp]);
        out.extend_from_slice(&(nblocks as u32).to_le_bytes());
        out.extend_from_slice(&le64(payload.len() as u64));
        for s in &sizes {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out.extend_from_slice(&blocks);
        out
    }

    fn payload(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i * 7 + i / 251) % 256) as u8).collect()
    }

    fn open_bytes(bytes: &[u8]) -> (std::path::PathBuf, Ncz) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut p = ibuilder_testkit::temp_dir();
        p.push(format!(
            "hc-vfs-ncz-{}-{}.bin",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut f = File::create(&p).unwrap();
        f.write_all(bytes).unwrap();
        drop(f);
        let f = File::open(&p).unwrap();
        // The decoder's own tests read from a PFS0 envelope, where `NCZBLOCK` needs no opt-in; the
        // HFS0 refusal has its own tests below.
        let n =
            Ncz::open_with(&f, 0, bytes.len() as u64, "test.ncz", Envelope::Pfs0, false).unwrap();
        (p, n)
    }

    #[test]
    fn a_solid_stream_reads_as_the_nca() {
        let body = payload(3 << 20);
        let mut entry = build(&[(0x4000, body.len() as u64)], &[], true);
        let frame = zstd::bulk::compress(&body, 3).unwrap();
        entry.extend_from_slice(&frame);
        let (path, ncz) = open_bytes(&entry);
        assert_eq!(ncz.len(), 0x4000 + body.len() as u64);
        assert!(matches!(ncz.layout(), Layout::Solid { .. }));

        // The stored header, byte for byte.
        let mut head = [0u8; 16];
        ncz.read_at(0, &mut head).unwrap();
        assert_eq!(&head[..], &entry[..16]);

        // A read that starts in the header and runs into the stream.
        let mut straddle = vec![0u8; 0x20];
        ncz.read_at(0x3ff0, &mut straddle).unwrap();
        assert_eq!(&straddle[..0x10], &entry[0x3ff0..0x4000]);
        assert_eq!(&straddle[0x10..], &body[..0x10]);

        // Forward, across chunks; then a backward seek, which restarts the stream.
        for (at, n) in [
            (0usize, 0x1000),
            (1 << 20, 0x2000),
            (2 << 20, 0x100),
            (0, 0x40),
            (2 << 20, 0x40),
        ] {
            let mut buf = vec![0u8; n];
            ncz.read_at(0x4000 + at as u64, &mut buf).unwrap();
            assert_eq!(&buf[..], &body[at..at + n], "at {at:#x}");
        }
        std::fs::remove_file(path).ok();
    }

    /// A merge reads the base out of order: with the spill, only the first backward seek restarts
    /// the stream; every later one reads back what was decoded, and the bytes are the same.
    #[test]
    fn backward_seeks_restart_the_solid_stream_once_then_read_the_spill() {
        let body = payload(6 << 20);
        let mut entry = build(&[(0x4000, body.len() as u64)], &[], true);
        entry.extend_from_slice(&zstd::bulk::compress(&body, 3).unwrap());
        let (path, ncz) = open_bytes(&entry);
        // Far enough apart that the 4-slice LRU never answers: every read reaches the stream.
        let order = [5usize, 1, 4, 0, 3, 5, 2, 0, 5, 1];
        for (k, slice) in order.iter().enumerate() {
            let at = (slice << 20) + 0x123;
            let mut buf = vec![0u8; 0x800];
            ncz.read_at(0x4000 + at as u64, &mut buf).unwrap();
            assert_eq!(&buf[..], &body[at..at + 0x800], "read {k} at slice {slice}");
        }
        assert!(ncz.spilling(), "the temporary directory has room for 6 MiB");
        assert_eq!(ncz.solid_restarts(), 2, "the first decode, and one restart");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_blocks_body_mixes_stored_and_zstd_blocks() {
        let body = payload(5 * 4096 + 1234);
        let entry = build(
            &[(0x4000, body.len() as u64)],
            &block_body(&body, 12),
            false,
        );
        let (path, ncz) = open_bytes(&entry);
        assert!(matches!(
            ncz.layout(),
            Layout::Blocks {
                block_size: 0x1000,
                ..
            }
        ));
        for (at, n) in [(0usize, 4096), (4096, 4096), (5000, 3000), (5 * 4096, 1234)] {
            let mut buf = vec![0u8; n];
            ncz.read_at(0x4000 + at as u64, &mut buf).unwrap();
            assert_eq!(&buf[..], &body[at..at + n], "at {at:#x}");
        }
        // The cache holds four blocks: reading six in a row still answers correctly.
        for b in 0..6u64 {
            let mut buf = [0u8; 0x40];
            ncz.read_at(0x4000 + b * 4096, &mut buf).unwrap();
            assert_eq!(
                &buf[..],
                &body[(b * 4096) as usize..(b * 4096) as usize + 0x40]
            );
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn the_whole_nca_is_reachable_through_several_sections() {
        let body = payload(0x30000);
        let entry = build(&[(0x4000, 0x10000), (0x14000, 0x20000)], &[], true);
        let frame = zstd::bulk::compress(&body, 1).unwrap();
        let mut entry = entry;
        entry.extend_from_slice(&frame);
        let (_p, ncz) = open_bytes(&entry);
        assert_eq!(ncz.sections().len(), 2);
        assert_eq!(ncz.len(), 0x4000 + body.len() as u64);
        let mut all = vec![0u8; body.len()];
        ncz.read_at(0x4000, &mut all).unwrap();
        assert_eq!(all, body);
    }

    #[test]
    fn numbers_that_contradict_the_file_are_refused() {
        let body = payload(0x3000);
        let good = build(&[(0x4000, body.len() as u64)], &[], true);
        let frame = zstd::bulk::compress(&body, 1).unwrap();

        // A span that does not start at 0x4000: the stream's byte 0 would not be the NCA's 0x4000.
        let mut bad = build(&[(0x8000, body.len() as u64)], &[], true);
        bad.extend_from_slice(&frame);
        assert!(matches!(open_bytes_try(&bad), Err(Error::Spans(_))));

        // Overlapping spans.
        let mut bad = build(&[(0x4000, 0x2000), (0x5000, 0x1000)], &[], true);
        bad.extend_from_slice(&frame);
        assert!(matches!(open_bytes_try(&bad), Err(Error::Spans(_))));

        // Not a NCZ at all.
        let mut bad = good.clone();
        bad[0x4000] = b'X';
        assert!(matches!(open_bytes_try(&bad), Err(Error::Magic { .. })));

        // A section count of zero.
        let mut bad = good.clone();
        bad[0x4008..0x4010].copy_from_slice(&le64(0));
        assert!(matches!(open_bytes_try(&bad), Err(Error::Implausible(_))));
    }

    #[test]
    fn accepts_dlc_section_starting_at_0xc00_and_decrypts_header_prefix() {
        // C2-C-2.36: DLC NCAs can start their first section at 0xC00. Bytes [0xC00..0x4000) live
        // encrypted inside the uncompressed 0x4000-byte NCZ header, while [0x4000..len) come from
        // the decrypted zstd stream.
        let key = [0xABu8; 16];
        let upper = 0x0001_0002_0003_0004u64;
        let mut counter = [0u8; 16];
        counter[..8].copy_from_slice(&upper.to_be_bytes());

        let prefix_plain: Vec<u8> = (0..(HEADER_LEN - 0xC00))
            .map(|i| ((i * 13 + 7) & 0xFF) as u8)
            .collect();
        let tail_plain = payload(0x2000);
        let total_section_len = (prefix_plain.len() + tail_plain.len()) as u64;

        let mut raw = vec![0u8; HEADER_LEN];
        raw[0xC00..HEADER_LEN].copy_from_slice(&prefix_plain);
        crate::ctr::Ctr::decrypt(&key, upper, 0xC00, &mut raw[0xC00..HEADER_LEN]);

        raw.extend_from_slice(b"NCZSECTN");
        raw.extend_from_slice(&le64(1));
        raw.extend_from_slice(&le64(0xC00));
        raw.extend_from_slice(&le64(total_section_len));
        raw.extend_from_slice(&le64(3)); // Crypto::Ctr
        raw.extend_from_slice(&le64(0));
        raw.extend_from_slice(&key);
        raw.extend_from_slice(&counter);
        raw.extend_from_slice(&zstd::bulk::compress(&tail_plain, 1).unwrap());

        let (p, ncz) = open_bytes(&raw);
        let _guard = std::fs::remove_file(&p);
        assert_eq!(ncz.len(), 0xC00 + total_section_len);

        let mut got = vec![0u8; total_section_len as usize];
        ncz.read_at(0xC00, &mut got).unwrap();
        assert_eq!(&got[..prefix_plain.len()], &prefix_plain[..]);
        assert_eq!(&got[prefix_plain.len()..], &tail_plain[..]);
    }

    fn open_bytes_try(bytes: &[u8]) -> Result<(), Error> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut p = ibuilder_testkit::temp_dir();
        p.push(format!(
            "hc-vfs-ncz-bad-{}-{}.bin",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&p, bytes).unwrap();
        let r = open_path(&p, bytes.len() as u64, true).map(|_| ());
        std::fs::remove_file(&p).ok();
        r
    }

    fn open_path(p: &std::path::Path, len: u64, allow: bool) -> Result<Ncz, Error> {
        let f = File::open(p).unwrap();
        Ncz::open_with(&f, 0, len, "jeu.xcz/abcd.ncz", Envelope::Hfs0, allow)
    }

    fn write_tmp(tag: &str, bytes: &[u8]) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut p = ibuilder_testkit::temp_dir();
        p.push(format!(
            "hc-vfs-ncz-{tag}-{}-{}.bin",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    /// `NCZBLOCK` is proven on a real `.nsz -B`: a PFS0 entry (and a bare `.ncz`) decodes with no
    /// opt-in.  Inside an HFS0 (`.xcz`) the envelope is untested: the default refuses by name — the
    /// entry, the container kind and the geometry — and the opt-in decodes byte for byte.
    #[test]
    fn an_nczblock_body_decodes_in_a_pfs0_and_is_refused_by_default_in_an_hfs0() {
        let body = payload(3 * 4096 + 17);
        let entry = build(
            &[(0x4000, body.len() as u64)],
            &block_body(&body, 12),
            false,
        );
        let p = write_tmp("gate", &entry);
        let len = entry.len() as u64;
        let read_all = |ncz: &Ncz| {
            let mut all = vec![0u8; body.len()];
            ncz.read_at(0x4000, &mut all).unwrap();
            all
        };

        // PFS0 (.nsz) and a bare .ncz: decoded by default.
        let f = File::open(&p).unwrap();
        let ncz = Ncz::open_with(&f, 0, len, "jeu.nsz/abcd.ncz", Envelope::Pfs0, false).unwrap();
        assert_eq!(read_all(&ncz), body);
        assert_eq!(read_all(&Ncz::open(&f, 0, len).unwrap()), body);

        // HFS0 (.xcz): refused by default, by name.
        let err = open_path(&p, len, false).unwrap_err();
        match &err {
            Error::UntestedNczBlockEnvelope {
                entry,
                envelope,
                block_size,
                blocks,
            } => {
                assert_eq!(entry, "jeu.xcz/abcd.ncz");
                assert_eq!(*envelope, Envelope::Hfs0.label());
                assert_eq!((*block_size, *blocks), (4096, 4));
            }
            other => panic!("{other}"),
        }
        let text = err.to_string();
        assert!(
            text.contains("jeu.xcz/abcd.ncz") && text.contains("NCZBLOCK"),
            "{text}"
        );
        assert!(
            text.contains("XCI/HFS0") && text.contains("enveloppe"),
            "{text}"
        );
        assert!(text.contains(ALLOW_UNTESTED_NCZBLOCK_ENV), "{text}");

        // ...and decoded with the opt-in.
        assert_eq!(read_all(&open_path(&p, len, true).unwrap()), body);
        std::fs::remove_file(&p).ok();
    }

    /// Envelope check (b): the decoder is given exactly the entry's slice.  Bytes after the entry
    /// (a following entry, an `NSZKEEP1` trailer) are never read, and a slice that claims more than
    /// the container holds is refused, not clamped.
    #[test]
    fn the_decoder_is_bounded_to_the_entry_slice() {
        let body = payload(3 * 4096 + 17);
        let entry = build(
            &[(0x4000, body.len() as u64)],
            &block_body(&body, 12),
            false,
        );
        let lead = 0x300usize;
        let mut file = vec![0xEEu8; lead];
        file.extend_from_slice(&entry);
        file.extend_from_slice(&[0x5Au8; 777]); // the next entry
        file.extend_from_slice(b"NSZKEEP1\x01\x00\x00\x00garbage");
        let p = write_tmp("slice", &file);
        let f = File::open(&p).unwrap();
        let ncz = Ncz::open_with(
            &f,
            lead as u64,
            entry.len() as u64,
            "e.ncz",
            Envelope::Hfs0,
            true,
        )
        .unwrap();
        assert_eq!(ncz.stored_len(), entry.len() as u64);
        let mut all = vec![0u8; body.len()];
        ncz.read_at(0x4000, &mut all).unwrap();
        assert_eq!(all, body);

        // An entry whose declared size cuts its own block table short is refused...
        let short = entry.len() as u64 - 5;
        assert!(matches!(
            Ncz::open_with(&f, lead as u64, short, "e.ncz", Envelope::Hfs0, true),
            Err(Error::TooShort {
                what: "blocs NCZBLOCK",
                ..
            })
        ));
        // ...and one that runs past the container is refused, whatever follows.
        let past = (file.len() - lead) as u64 + 1;
        assert!(matches!(
            Ncz::open_with(&f, lead as u64, past, "e.ncz", Envelope::Hfs0, true),
            Err(Error::OutOfBounds { .. })
        ));
        std::fs::remove_file(&p).ok();
    }

    /// A solid stream is not affected by the gate: it is the proven mode.
    #[test]
    fn a_solid_stream_passes_the_gate_without_the_opt_in() {
        let body = payload(0x2000);
        let mut entry = build(&[(0x4000, body.len() as u64)], &[], true);
        entry.extend_from_slice(&zstd::bulk::compress(&body, 1).unwrap());
        let p = write_tmp("solid", &entry);
        let ncz = open_path(&p, entry.len() as u64, false).unwrap();
        assert!(matches!(ncz.layout(), Layout::Solid { .. }));
        std::fs::remove_file(&p).ok();
        let blocks = Layout::Blocks {
            block_size: 1 << 14,
            blocks: 1,
        };
        for env in [Envelope::Pfs0, Envelope::Hfs0, Envelope::Standalone] {
            assert!(gate_block("x", &Layout::Solid { stream: 1 }, env, false).is_ok());
            assert!(gate_block("x", &blocks, env, true).is_ok());
        }
        assert!(gate_block("x", &blocks, Envelope::Pfs0, false).is_ok());
        assert!(gate_block("x", &blocks, Envelope::Standalone, false).is_ok());
        assert!(gate_block("x", &blocks, Envelope::Hfs0, false).is_err());
    }

    #[test]
    fn nczsect2_and_nczsect3_are_named_not_a_generic_bad_magic() {
        let body = payload(0x1000);
        for magic in KNOWN_UNSUPPORTED_SECTION_MAGICS {
            let mut entry = build(&[(0x4000, body.len() as u64)], &[], true);
            entry.extend_from_slice(&zstd::bulk::compress(&body, 1).unwrap());
            entry[0x4000..0x4008].copy_from_slice(magic.as_bytes());
            let p = write_tmp("sect", &entry);
            let err = open_path(&p, entry.len() as u64, true).unwrap_err();
            std::fs::remove_file(&p).ok();
            assert!(
                matches!(err, Error::UnsupportedSectionTable { at: 0x4000, magic: m } if m == magic),
                "{err}"
            );
            assert!(err.to_string().contains(magic), "{err}");
        }
    }

    #[test]
    fn the_env_flag_reads_like_the_sparse_one() {
        assert!(env_flag("1") && env_flag("yes") && env_flag(" true "));
        assert!(!env_flag("") && !env_flag("0") && !env_flag("FALSE"));
    }

    /// A hand-built NCZBLOCK header, so a single wrong number can be isolated.
    fn block_entry(
        exp: u8,
        blocks: u32,
        dsize: u64,
        sizes: &[u32],
        data: &[u8],
        span: u64,
    ) -> Vec<u8> {
        let mut entry = build(&[(0x4000, span)], &[], false);
        entry.extend_from_slice(&[2, 1, 0, exp]);
        entry.extend_from_slice(&blocks.to_le_bytes());
        entry.extend_from_slice(&le64(dsize));
        for s in sizes {
            entry.extend_from_slice(&s.to_le_bytes());
        }
        entry.extend_from_slice(data);
        entry
    }

    #[test]
    fn block_numbers_are_checked_before_anything_is_allocated() {
        // decompressed size that no block count can make.
        let e = block_entry(12, 3, 0x2fff, &[0x1000, 0x1000, 0x1000], &[], 0x3000);
        assert!(matches!(open_bytes_try(&e), Err(Error::Inconsistent(_))));

        // A block bigger than the block size it declares.
        let e = block_entry(12, 1, 0x1000, &[0x2000], &vec![0u8; 0x2000], 0x1000);
        assert!(matches!(open_bytes_try(&e), Err(Error::Inconsistent(_))));

        // A block size exponent outside what any writer produces.
        let e = block_entry(31, 1, 1, &[1], &[0], 1);
        assert!(matches!(open_bytes_try(&e), Err(Error::Implausible(_))));

        // Blocks that run past the end of the entry.
        let e = block_entry(12, 1, 0x1000, &[0x1000], &vec![0u8; 0x100], 0x1000);
        assert!(matches!(open_bytes_try(&e), Err(Error::TooShort { .. })));

        // A declared decompressed size that is not the section table's sum.
        let e = block_entry(12, 1, 0x800, &[0x800], &vec![0u8; 0x800], 0x1000);
        assert!(matches!(open_bytes_try(&e), Err(Error::Inconsistent(_))));

        // More blocks than stored bytes after the table: refused before the table is built.
        let e = block_entry(12, 2, 0x1001, &[0, 0], &[], 0x1001);
        assert!(matches!(open_bytes_try(&e), Err(Error::TooShort { .. })));

        // G-2.10: truncated NCZBLOCK header (has the 8-byte magic, fewer than 24 header bytes)
        // must fail with TooShort both standalone and inside a larger container slice.
        let full = block_entry(12, 1, 0x1000, &[0x1000], &vec![0u8; 0x1000], 0x1000);
        let body_at = (HEADER_LEN + 0x10 + SECTION_LEN) as u64;
        let trunc_len = (body_at + 12) as usize;
        assert!(matches!(
            open_bytes_try(&full[..trunc_len]),
            Err(Error::TooShort {
                what: "en-tête NCZBLOCK",
                need,
                have,
            }) if need == body_at + BLOCK_HEADER as u64 && have == trunc_len as u64
        ));
        let p = write_tmp("nczblock-hdr-slice", &full);
        let f = File::open(&p).unwrap();
        assert!(matches!(
            Ncz::open_with(&f, 0, trunc_len as u64, "e.ncz", Envelope::Pfs0, true),
            Err(Error::TooShort {
                what: "en-tête NCZBLOCK",
                need,
                have,
            }) if need == body_at + BLOCK_HEADER as u64 && have == trunc_len as u64
        ));
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn a_read_past_the_virtual_nca_is_refused() {
        let body = payload(0x1000);
        let mut entry = build(&[(0x4000, body.len() as u64)], &[], true);
        entry.extend_from_slice(&zstd::bulk::compress(&body, 1).unwrap());
        let (_p, ncz) = open_bytes(&entry);
        let mut buf = [0u8; 16];
        assert!(matches!(
            ncz.read_at(ncz.len() - 8, &mut buf),
            Err(Error::OutOfBounds { .. })
        ));
        ncz.read_at(ncz.len() - 16, &mut buf).unwrap();
    }

    /// Two solid `.ncz` streams opened from the same container `File` must not share the kernel
    /// seek cursor: interleaved reads across >1 MiB compressed frames produce the exact same bytes
    /// as separate reads, and the container `File`'s own cursor is untouched.
    #[test]
    fn interleaved_solid_streams_from_same_file_do_not_corrupt_each_other() {
        use std::io::Seek;

        let prng = |mut seed: u64, n: usize| -> Vec<u8> {
            let mut out = vec![0u8; n];
            for chunk in out.chunks_mut(8) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let bytes = seed.to_le_bytes();
                chunk.copy_from_slice(&bytes[..chunk.len()]);
            }
            out
        };

        // Pseudo-random >2 MiB payloads compress to >2 MiB frames (> 1 MiB BufReader window),
        // guaranteeing multiple underlying reads per stream while interleaved.
        let body_a = prng(0x1234_5678_9abc_def1, 2_400_000);
        let body_b = prng(0xfedc_ba98_7654_3219, 2_400_000);
        let frame_a = zstd::bulk::compress(&body_a, 1).unwrap();
        let frame_b = zstd::bulk::compress(&body_b, 1).unwrap();
        assert!(frame_a.len() > (1 << 20) && frame_b.len() > (1 << 20));

        let mut entry_a = build(&[(0x4000, body_a.len() as u64)], &[], true);
        entry_a.extend_from_slice(&frame_a);
        let mut entry_b = build(&[(0x4000, body_b.len() as u64)], &[], true);
        entry_b.extend_from_slice(&frame_b);

        let mut container = Vec::with_capacity(entry_a.len() + entry_b.len());
        container.extend_from_slice(&entry_a);
        let b_off = container.len() as u64;
        container.extend_from_slice(&entry_b);

        let p = write_tmp("solid-interleaved", &container);
        let mut f = File::open(&p).unwrap();
        let ncz_a =
            Ncz::open_with(&f, 0, entry_a.len() as u64, "a.ncz", Envelope::Pfs0, false).unwrap();
        let ncz_b = Ncz::open_with(
            &f,
            b_off,
            entry_b.len() as u64,
            "b.ncz",
            Envelope::Pfs0,
            false,
        )
        .unwrap();

        // Separate reads (baseline).
        let mut sep_a = vec![0u8; body_a.len()];
        let mut sep_b = vec![0u8; body_b.len()];
        ncz_a.read_at(0x4000, &mut sep_a).unwrap();
        ncz_b.read_at(0x4000, &mut sep_b).unwrap();
        assert_eq!(sep_a, body_a);
        assert_eq!(sep_b, body_b);

        // Fresh handles on the SAME container File, read interleaved across the whole streams.
        let ncz_a2 =
            Ncz::open_with(&f, 0, entry_a.len() as u64, "a.ncz", Envelope::Pfs0, false).unwrap();
        let ncz_b2 = Ncz::open_with(
            &f,
            b_off,
            entry_b.len() as u64,
            "b.ncz",
            Envelope::Pfs0,
            false,
        )
        .unwrap();
        let mut got_a = vec![0u8; body_a.len()];
        let mut got_b = vec![0u8; body_b.len()];
        let step = 300_000usize;
        let mut off = 0usize;
        while off < body_a.len() {
            let n = step.min(body_a.len() - off);
            ncz_a2
                .read_at(0x4000 + off as u64, &mut got_a[off..off + n])
                .unwrap();
            ncz_b2
                .read_at(0x4000 + off as u64, &mut got_b[off..off + n])
                .unwrap();
            off += n;
        }
        assert_eq!(got_a, sep_a);
        assert_eq!(got_b, sep_b);
        assert_eq!(
            f.stream_position().unwrap(),
            0,
            "container seek cursor must not move"
        );

        std::fs::remove_file(&p).ok();
    }

    /// `NCZBLOCK` version 1 (older nsz writers) and multi-section `NCZSECTN` inside an `.xcz`
    /// (`Envelope::Hfs0` with explicit opt-in) decode identically across block and section boundaries.
    #[test]
    fn nczblock_v1_and_multisection_hfs0_decode_across_boundaries() {
        let body = payload(3 * (1 << 14) + 513);
        let mut block = block_body(&body, 14);
        block[0] = 1; // NCZBLOCK version 1
        let sections = [
            (0x4000u64, 0x6000u64),
            (0xa000u64, 0x4000u64),
            (0xe000u64, body.len() as u64 - 0xa000),
        ];
        let entry = build(&sections, &block, false);
        let p = write_tmp("v1-hfs0", &entry);
        let ncz = open_path(&p, entry.len() as u64, true).unwrap();
        assert_eq!(ncz.sections().len(), 3);
        assert_eq!(
            ncz.layout(),
            Layout::Blocks {
                block_size: 1 << 14,
                blocks: 4,
            }
        );

        // Read across both section boundaries and 16 KiB block boundaries.
        let mut got = vec![0u8; body.len()];
        let mut at = 0usize;
        for step in [777usize, 0x4001, 0x5555, body.len()] {
            if at >= body.len() {
                break;
            }
            let n = step.min(body.len() - at);
            ncz.read_at(0x4000 + at as u64, &mut got[at..at + n])
                .unwrap();
            at += n;
        }
        assert_eq!(got, body);
        std::fs::remove_file(&p).ok();
    }

    /// Single-block `NCZBLOCK` whose payload is smaller than one block (both raw and zstd-compressed).
    #[test]
    fn nczblock_single_short_block_decodes_raw_and_zstd() {
        let raw_payload = payload(1024);
        let raw_entry = block_entry(
            14,
            1,
            raw_payload.len() as u64,
            &[raw_payload.len() as u32],
            &raw_payload,
            raw_payload.len() as u64,
        );
        let (p1, n1) = open_bytes(&raw_entry);
        let mut buf = vec![0u8; raw_payload.len()];
        n1.read_at(0x4000, &mut buf).unwrap();
        assert_eq!(buf, raw_payload);
        std::fs::remove_file(p1).ok();

        let zstd_payload = vec![0x42u8; 4096];
        let comp = zstd::bulk::compress(&zstd_payload, 3).unwrap();
        assert!(comp.len() < zstd_payload.len());
        let zstd_entry = block_entry(
            14,
            1,
            zstd_payload.len() as u64,
            &[comp.len() as u32],
            &comp,
            zstd_payload.len() as u64,
        );
        let (p2, n2) = open_bytes(&zstd_entry);
        let mut buf2 = vec![0u8; zstd_payload.len()];
        n2.read_at(0x4000, &mut buf2).unwrap();
        assert_eq!(buf2, zstd_payload);
        std::fs::remove_file(p2).ok();
    }
}
