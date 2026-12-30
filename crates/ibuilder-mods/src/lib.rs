//! # ibuilder-mods
//!
//! Atmosphere-style mods and cheats for the build chain: a port of `gameapp/mods.py`. What belongs to a game is in ONE canonical store,
//! `Documents/games/<id>/mods/<mod name>/`:
//!
//! ```text
//! romfs/...               files that replace or add RomFS files          -> DM_ROMFS_OVERLAY at the boot
//! aoc/<index>/...         the same for one DLC's RomFS                    -> DM_AOC_OVERLAY_<index> at the boot
//! exefs/<name>.ips        IPS / IPS32 patch, named by the NSO's build id  -> the NSO, before stage 2
//! exefs/<name>.pchtxt     IPSwitch text patch (60 fps mods), keyed inside by @nsobid-<build id>
//! cheats/<build id>.txt   Atmosphere cheat file (dmnt opcodes)            -> DM_CHEATS at the boot (the engine's VM)
//! ```
//!
//! and the player's choices are in `Documents/games/<id>/mods.tsv` (`mod`, `patch`, `cheat` rows):
//!
//! * [`store`]: the state, the enabled mods, `exefs_signature` (the "Rebuild to apply" text the app computes alike);
//! * [`patch`]: `parse_ips`, `parse_pchtxt`, `bid_matches`, `exefs_patches` (a module offset is the IPS offset minus the 0x100 header);
//! * [`nso`]: the NSO image (LZ4 segments), `apply_writes`, `build_nso` (stored plain, flags cleared), `patch_nso`;
//! * [`chain`]: the hooks stage 2 calls;
//! * [`manage`] (+ [`zip`]): the app's side: list, switch, delete and import;
//! * [`boot`]: what each boot hands to the engine (`apply_boot`).
//!
//! What the Python raises is a [`ModsError`]: its own `ModError` (a message the log shows), or an exception the Python does *not* catch and that therefore
//! propagates to the chain ([`ModsError::Unhandled`]; `docs/crates/MODS-RUST.md` has the list).

#![forbid(unsafe_code)]

pub mod boot;
pub mod chain;
pub mod cheat_anchor;
pub mod conflicts;
pub mod error;
pub mod lz4;
pub mod manage;
pub mod nso;
pub mod patch;
pub mod pyfmt;
// generated file, kept exactly as its CPython generator writes it (rustfmt would reflow it, so a regeneration would not reproduce the committed text)
#[rustfmt::skip]
mod pytables;
pub mod store;
pub mod zip;

pub use boot::{
    Environ, apply_boot, cheat_file_bid, cheat_sections, romfs_overlays, write_cheats_folder,
};
pub use chain::{
    ModPlan, apply_module, is_module_name, mark_applied, mark_applied_as, plan, record_build_ids,
    remove_patched,
};
pub use conflicts::{FileConflict, file_conflicts};
pub use error::{ModsError, Result};
pub use nso::{Patched, apply_writes, build_nso, nso_build_id, nso_image, patch_nso};
pub use patch::{Patch, bid_matches, exefs_patches, parse_ips, parse_pchtxt, stem_bid};
pub use store::{ModState, enabled_mods, exefs_signature, list_mods, read_state};

/// `NSO_HEADER`: Atmosphere's IPS offsets count the 0x100-byte NSO header, so the module image's offset is `ips_offset - 0x100`.
pub const NSO_HEADER: usize = 0x100;
/// NSO flag bit 7: the compressed segments are ZBIC (zstd), not LZ4.
pub const NSO_ZSTD: u32 = 1 << 7;
pub const STATE_NAME: &str = "mods.tsv";
pub const APPLIED_NAME: &str = "mods.applied";
pub const BUILD_IDS_NAME: &str = "build_ids.txt";
/// The exefs patches of different mods that write the same bytes differently (`conflicts::overlaps`), written by `chain::plan`, read by the mods sheet.
pub const CONFLICTS_NAME: &str = "mods-conflicts.tsv";
/// The enabled mods whose code patches do not reach the game (`<mod>\t<other-build|other-program>`), written by `chain::plan`, read by the mods sheet.
pub const UNAPPLIED_NAME: &str = "mods-unapplied.tsv";
/// What became of each cheat file at the last boot (`boot`: exact build, relocated, set aside), read by the mods sheet.
pub const CHEATS_REPORT_NAME: &str = "cheats-report.tsv";
/// The patched copies of the modules, only while stage 2 reads them.
pub const PATCHED_DIR: &str = "mods-exefs";
/// Saved copies of `main` NSOs keyed by 16-hex build id (`<bid16>.bin`), kept across updates so cheats can be relocated even after `extract/ExeFS` is removed.
pub const MODS_REF_DIR: &str = "mods-ref";
/// What `DM_CHEATS` names: regenerated at each boot from the store and `mods.tsv`.
pub const CHEATS_DIR: &str = "cheats-run";
