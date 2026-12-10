//! Oodle / LZ5 decoding trait and error classification.
//!
//! Unreal Engine, Trinity, PKZ, Frostbite, TT Games DAT, Anvil/Scimitar `.forge`, GFPAK, UE3, and Visual Concepts
//! stores may compress shader data with Oodle (or LZ5). When an [`OodleDecoder`] is supplied (backed by the game's
//! own `OodleLZ_Decompress` / `OodleLZDecoder_DecodeSome` in `main`), all 10 container families decode in-process
//! (iOS) or via a `dmhost` worker pool (macOS). When `None`, each reader preserves its explicit `Unsupported` /
//! `OODLE_RED` failure so callers can detect it via [`is_oodle_error`] and assemble/provide a decoder.

use crate::error::SplitError;

pub trait OodleDecoder: Send + Sync {
    fn decode(&self, comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Result<Vec<u8>, String>;

    fn try_decode(&self, comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Option<Vec<u8>> {
        self.decode(comp, raw_len, legacy_lzna).ok()
    }
}

/// True when `err` indicates that the split stopped because Oodle or LZ5 decoding is required.
pub fn is_oodle_error(err: &SplitError) -> bool {
    match err {
        SplitError::Unsupported(s) | SplitError::Red(s) => {
            s.contains("Oodle") || s.contains("DM_OODLE_HOST") || s.contains("LZ5")
        }
        SplitError::Io(_) | SplitError::Input(_) | SplitError::Cancelled => false,
    }
}
