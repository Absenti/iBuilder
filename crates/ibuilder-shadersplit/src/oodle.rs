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

    /// [`Self::try_decode`] for a block nothing says is Oodle but a format reader installed over the air: a refusal is
    /// never one of [`Self::misses`].
    fn probe(&self, comp: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        self.try_decode(comp, raw_len, false)
    }

    /// Distinguishes decoder capabilities in `splitjobs/` memo keys (e.g. `"builtin"` vs `"builtin+game"`),
    /// so a fallback pass with the game's decoder never reuses a `.job` produced by the built-in decoder alone.
    fn memo_tag(&self) -> &'static str {
        "game"
    }

    /// Number of blocks this decoder failed on (when > 0 during a job, `split` skips memoising that job).
    fn misses(&self) -> usize {
        0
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
