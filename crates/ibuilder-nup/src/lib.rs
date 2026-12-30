//! The NUP container (one `.nup` file, https://github.com/a55uka/nup SPEC v1): a Switch 2 game as the base game, its updates by version and its DLC by title
//! ID, each an `exefs/` and `romfs/` tree, every file stored raw or as ONE zstd frame, with a SHA-256 per file. Port of the engine's `scripts/pack_nup.py`:
//! `nup.rs` ([`Nup`], [`Package`]), `scan.rs` ([`scan`]), `extract.rs` ([`extract_application`]), `romfs.rs` (the RomFS image), `icon.rs`
//! ([`application_icon`]), `zstd.rs` ([`ZstdBackend`]).
//!
//! What differs from the Python, on purpose: positioned reads (no memory map of 25 GB), the RomFS image written by several threads (output identical for any
//! thread count), progress callbacks and a cancellation flag, and a reuse stamp of its own (an unknown stamp makes it check the image once,
//! [`romfs::verify_image`]).
//!
//! A NUP is not encrypted. A file's zstd frame has no dictionary: the `.zs` files inside the RomFS (the game's own compression) are copied as the bytes they
//! are. `unsafe` only in `sys.rs` (`statvfs`).

#![deny(unsafe_code)]

pub mod dlc;
mod error;
pub mod extract;
mod icon;
pub mod image_data;
mod io;
mod nup;
pub mod romfs;
pub mod romfs_nca;
pub mod romfs_nup;
pub mod romfs_src;
mod scan;
mod sys;
mod zstd;

pub use error::{Error, Result};
pub use extract::{
    Extracted, How, Options, ProgramKeys, ProgramKeysFn, Progress, ProgressFn, check_space,
    extract_application, game_bytes, pack_dlc, pack_exefs_only, pack_version, romfs_bytes,
    verify_container, verify_image,
};
pub use icon::{AppIcon, META_MAX, application_icon, application_icon_from, icon_of};
pub use io::{FileSource, MemSource, ReadAt};
pub use nup::{
    ADDON, BASE, Child, KINDS, NO_DIR, Nup, Package, STANDALONE, SYSTEM, UPDATE, is_nup,
};
pub use scan::{
    NO_BASE, NupProgramInfo, Scan, Sibling, list_programs, list_programs_tsv, nacp_ids, program_id,
    scan,
};
pub use sys::{file_identity, free_bytes};
#[cfg(feature = "native-zstd")]
pub use zstd::NativeZstd;
pub use zstd::{CallbackZstd, Ruzstd, ZstdBackend, default_backend};
