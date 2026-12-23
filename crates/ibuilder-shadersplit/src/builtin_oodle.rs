//! The built-in Oodle / LZ5 decoder: no game binary, no signing certificate.
//!
//! Stage 3 tries this decoder first. Oodle streams (Kraken, Mermaid, Selkie, Leviathan, LZNA, BitKnit, LZB16) go to the
//! pure-Rust `oozextract` crate (vendored and made panic-free as `crates/ibuilder-ooz`); LZ5 2.0 streams (Unreal paks with compression method 3, DRAGON QUEST XI S) go to
//! `ibuilder-lz5` (the BSD-2 reference decoder). When a block fails here, the pipeline falls back to the game's own
//! decoder (`OodleProvider`: in-process on iOS, `dmhost` on macOS), so a stream this decoder cannot read is never worse
//! off than before. Visual Concepts' legacy LZNA entries (`legacy_lzna = true`) with standard Oodle framing (`0x?C 0x05`)
//! are decoded here; non-standard pre-2.5 framing falls back to the game's decoder.
//!
//! Third-party code: `oozextract` is published under MIT but is a port of `powzix/ooz` (GPL-3.0-or-later); LZ5 is
//! BSD-2-Clause (`crates/ibuilder-lz5/vendor/LICENSE`).

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::oodle::OodleDecoder;

/// Maximum uncompressed block size accepted before allocating the output buffer (1 GiB).
pub const MAX_RAW_LEN: usize = 1 << 30;

/// What the first byte of a compressed block says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Oodle,
    Lz5,
    Unknown,
}

/// An Oodle block header starts with `0x?C` where bits 4-5 are clear (`0x0C`, `0x4C`, `0x8C`, `0xCC`); an LZ5 2.0 stream
/// starts with its compression level (10..=49). The two only meet at `0x0C` (level 12), where both are tried.
fn sniff(first: u8) -> Kind {
    if first & 0x0F == 0x0C && (first >> 4) & 3 == 0 {
        Kind::Oodle
    } else if ibuilder_lz5::LEVELS.contains(&first) {
        Kind::Lz5
    } else {
        Kind::Unknown
    }
}

/// True when `comp` starts with a recognized Oodle or LZ5 block header (used by [`BuiltinOodle::try_decode`]
/// so speculative probes on non-Oodle data stay uncounted, while real Oodle/LZ5 blocks the built-in decoder
/// cannot read still count as misses and trigger the game-decoder fallback).
fn is_recognized_header(comp: &[u8]) -> bool {
    let Some(&first) = comp.first() else {
        return false;
    };
    match sniff(first) {
        Kind::Oodle => match comp.get(1) {
            Some(&b2) => {
                matches!(b2 & 0x7F, 0x02 | 0x05 | 0x06 | 0x0A | 0x0B | 0x0C)
                    || ibuilder_lz5::LEVELS.contains(&first)
            }
            None => false,
        },
        Kind::Lz5 => comp.len() >= 2,
        Kind::Unknown => false,
    }
}

fn oodle(comp: &[u8], raw_len: usize) -> Result<Vec<u8>, String> {
    if raw_len == 0 {
        return Err("built-in Oodle decoder: zero raw_len".into());
    }
    if raw_len > MAX_RAW_LEN {
        return Err(format!(
            "built-in Oodle decoder: raw_len {raw_len} exceeds 1 GiB limit"
        ));
    }
    let mut out = vec![0u8; raw_len];
    let n = oozextract::Extractor::new()
        .read_from_slice(comp, &mut out)
        .map_err(|e| format!("built-in Oodle decoder: {e:?}"))?;
    if n != raw_len {
        return Err(format!(
            "built-in Oodle decoder: {n} bytes out, {raw_len} expected"
        ));
    }
    Ok(out)
}

/// Decodes one block with the built-in decoders, the sniffed one first. Errors mention "Oodle" so the readers' existing
/// classification ([`crate::is_oodle_error`]) still applies.
pub fn decode(comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Result<Vec<u8>, String> {
    if raw_len == 0 {
        return Err("built-in Oodle decoder: zero raw_len".into());
    }
    if raw_len > MAX_RAW_LEN {
        return Err(format!(
            "built-in Oodle decoder: raw_len {raw_len} exceeds 1 GiB limit"
        ));
    }
    let Some(&first) = comp.first() else {
        return Err("built-in Oodle decoder: empty block".into());
    };
    if legacy_lzna {
        return match sniff(first) {
            Kind::Oodle => oodle(comp, raw_len),
            _ => Err("built-in Oodle decoder: legacy LZNA framing is not supported".into()),
        };
    }
    match sniff(first) {
        Kind::Oodle => oodle(comp, raw_len).or_else(|e| {
            if ibuilder_lz5::LEVELS.contains(&first) {
                ibuilder_lz5::decompress(comp, raw_len).map_err(|_| e)
            } else {
                Err(e)
            }
        }),
        Kind::Lz5 => ibuilder_lz5::decompress(comp, raw_len)
            .map_err(|e| format!("built-in Oodle decoder (LZ5): {e}")),
        Kind::Unknown => Err(format!(
            "built-in Oodle decoder: unknown block header 0x{first:02x}"
        )),
    }
}

/// The built-in decoder as an [`OodleDecoder`], counting the blocks it could not decode through [`decode`] (the
/// pipeline reads [`BuiltinOodle::misses`] to decide whether a pass with the game's decoder could recover more).
/// Speculative [`OodleDecoder::try_decode`] probes are not counted: a miss there only means "not an Oodle stream".
#[derive(Default)]
pub struct BuiltinOodle {
    hits: AtomicUsize,
    misses: AtomicUsize,
}

impl BuiltinOodle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Blocks decoded (through [`OodleDecoder::decode`] or [`OodleDecoder::try_decode`]) since creation.
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::Relaxed)
    }

    /// Blocks [`OodleDecoder::decode`] failed on since creation.
    pub fn misses(&self) -> usize {
        self.misses.load(Ordering::Relaxed)
    }
}

impl OodleDecoder for BuiltinOodle {
    fn decode(&self, comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Result<Vec<u8>, String> {
        let r = decode(comp, raw_len, legacy_lzna);
        let n = if r.is_ok() { &self.hits } else { &self.misses };
        n.fetch_add(1, Ordering::Relaxed);
        r
    }

    fn try_decode(&self, comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Option<Vec<u8>> {
        match decode(comp, raw_len, legacy_lzna) {
            Ok(v) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(v)
            }
            Err(_) => {
                if legacy_lzna || is_recognized_header(comp) {
                    self.misses.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
        }
    }

    fn memo_tag(&self) -> &'static str {
        "builtin"
    }

    fn misses(&self) -> usize {
        self.misses.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_headers() {
        for b in [0x0C, 0x4C, 0x8C, 0xCC] {
            assert_eq!(sniff(b), Kind::Oodle, "{b:#x}");
        }
        for b in [10u8, 20, 0x2d, 49] {
            assert_eq!(sniff(b), Kind::Lz5, "{b:#x}");
        }
        for b in [0x00, 0x09, 0x3C, 0x50, 0xFF] {
            assert_eq!(sniff(b), Kind::Unknown, "{b:#x}");
        }
    }

    #[test]
    fn rejects_without_panicking_and_counts_misses() {
        let dec = BuiltinOodle::new();
        assert!(dec.decode(&[], 4, false).is_err());
        assert!(dec.decode(&[0x8C, 0x0A, 0, 0, 0, 0], 64, false).is_err());
        assert!(dec.decode(&[0x2d, 1, 2, 3], 64, false).is_err());
        assert!(dec.decode(&[0x8C], 16, true).unwrap_err().contains("Oodle"));
        assert_eq!(dec.misses(), 4);
        assert!(dec.try_decode(&[0x55, 1, 2], 8, false).is_none());
        assert_eq!(dec.misses(), 4);
        // G-8.4.3: recognized Oodle/LZ5 headers in try_decode count as misses (e.g. BitKnit 0x8C 0x0B)
        assert!(
            dec.try_decode(&[0x8C, 0x0B, 1, 2, 3, 4], 64, false)
                .is_none()
        );
        assert_eq!(dec.misses(), 5);
        assert!(dec.try_decode(&[0x2d, 1, 2, 3], 64, false).is_none());
        assert_eq!(dec.misses(), 6);
        // G-8.4.5: raw_len == 0 and > 1 GiB are rejected before allocation
        assert!(decode(&[0xCC, 0x06], 0, false).is_err());
        assert!(decode(&[0xCC, 0x06], MAX_RAW_LEN + 1, false).is_err());
    }

    #[test]
    fn decodes_an_oodle_stored_block() {
        // Oodle stored block: header 0xCC (restart + uncompressed), decoder type 0x06 (Kraken), then the raw bytes.
        // Real compressed streams are covered by the Mac game runs (Hogwarts, Arceus).
        let raw: Vec<u8> = (0..200u32).map(|i| (i * 7) as u8).collect();
        let mut comp = vec![0xCC, 0x06];
        comp.extend_from_slice(&raw);
        assert_eq!(decode(&comp, raw.len(), false).unwrap(), raw);
        let dec = BuiltinOodle::new();
        assert_eq!(dec.decode(&comp, raw.len(), false).unwrap(), raw);
        assert_eq!((dec.hits(), dec.misses()), (1, 0));
    }

    #[test]
    fn decodes_lzna_and_bitknit_streams() {
        let raw: Vec<u8> = (0..160u32).map(|i| (i * 11 + 3) as u8).collect();
        let dec = BuiltinOodle::new();

        // LZNA (0x05) stored block works with both legacy_lzna = false and legacy_lzna = true
        let mut lzna_stored = vec![0xCC, 0x05];
        lzna_stored.extend_from_slice(&raw);
        assert_eq!(dec.decode(&lzna_stored, raw.len(), false).unwrap(), raw);
        assert_eq!(dec.decode(&lzna_stored, raw.len(), true).unwrap(), raw);

        // LZNA (0x05) small-block memset quantum
        let lzna_memset = [0x8C, 0x05, 0x7F, 0xFF, 0x42];
        assert_eq!(dec.decode(&lzna_memset, 64, true).unwrap(), vec![0x42; 64]);

        // BitKnit (0x0B) stored block and small-block memset quantum
        let mut bitknit_stored = vec![0xCC, 0x0B];
        bitknit_stored.extend_from_slice(&raw);
        assert_eq!(dec.decode(&bitknit_stored, raw.len(), false).unwrap(), raw);
        let bitknit_memset = [0x8C, 0x0B, 0x7F, 0xFF, 0x99];
        assert_eq!(
            dec.decode(&bitknit_memset, 64, false).unwrap(),
            vec![0x99; 64]
        );

        assert_eq!((dec.hits(), dec.misses()), (5, 0));

        // Non-Oodle legacy_lzna framing (e.g. raw pre-2.5 stream) is not misrouted to LZ5 and falls back cleanly
        let err = dec.decode(&[0x2d, 1, 2, 3], 64, true).unwrap_err();
        assert!(err.contains("Oodle"), "{err}");
        assert_eq!(dec.misses(), 1);
    }
}
