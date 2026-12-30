//! The built-in Oodle / LZ5 decoder: no game binary, no signing certificate.
//!
//! Stage 3 tries this decoder first. Oodle streams (Kraken, Mermaid, Selkie, Leviathan, LZNA, BitKnit, LZB16) go to the
//! pure-Rust `oozextract` crate (vendored and made panic-free as `crates/ibuilder-ooz`); LZ5 2.0 streams (Unreal paks with compression method 3, DRAGON QUEST XI S) go to
//! `ibuilder-lz5` (the BSD-2 reference decoder). When a block fails here, the pipeline falls back to the game's own
//! decoder (`OodleProvider`: in-process on iOS, `dmhost` on macOS), so a stream this decoder cannot read is never worse
//! off than before. Visual Concepts' legacy LZNA entries (`legacy_lzna = true`) with standard Oodle framing (`0x?C 0x05`)
//! are decoded here; non-standard pre-2.5 framing falls back to the game's decoder.
//!
//! Third-party code: `oozextract` is a port of `powzix/ooz` (GPL-3.0-or-later, the reason why iBuilderNX is too); LZ5 is
//! BSD-2-Clause (`crates/ibuilder-lz5/vendor/LICENSE`).

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::oodle::OodleDecoder;

/// What the split logs for the blocks an add-on's shader archives hold that [`crate::OodleDecoder`] failed on, followed by their number: the backend reads it back
/// ([`addon_misses_in`]) to tell them from the game's own, which alone end a build when the game's decoder cannot be had.
const ADDON_MISSES: &str = "Oodle block(s) of its shader archives not read: ";

/// The split's line for `n` such blocks of the add-on `tag`.
pub fn addon_misses_line(tag: &str, n: usize) -> String {
    format!("{tag}: {ADDON_MISSES}{n}")
}

/// The number of blocks a line of the split gives to an add-on: 0 for any other line.
pub fn addon_misses_in(line: &str) -> usize {
    line.split_once(ADDON_MISSES)
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(0)
}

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

/// Walks an Oodle stream's outer block and quantum framing without decompressing payloads, returning
/// `true` only when every 256 KiB block header and quantum size fits cleanly and ends at `comp.len()`.
///
/// Speculative `0x8C` scanners in `uepak.rs` hit ordinary Unreal data (DataTables, `.umap` headers,
/// mesh/voice blobs) that happen to start with `0x8C 0x06/0x0A/0x0B/0x0C`; checking the stream's
/// framing keeps those false positives uncounted while still counting genuine Oodle streams that the
/// built-in decoder cannot read (checksummed blocks, unsupported quantum modes, corrupt payloads).
fn has_valid_oodle_framing(comp: &[u8], raw_len: usize) -> bool {
    const SMALL_BLOCK: usize = 0x4000;
    const LARGE_BLOCK: usize = 0x40000;

    fn parse_whole_match_dist(comp: &[u8], pos: &mut usize) -> Option<usize> {
        let hdr = comp.get(*pos..pos.checked_add(2)?)?;
        let v = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
        *pos += 2;
        if v >= 0x8000 {
            return Some(v - 0x8000 + 1);
        }
        let mut x: usize = 0;
        let mut shift = 0u32;
        loop {
            if shift >= usize::BITS - 16 {
                return None;
            }
            let &b = comp.get(*pos)?;
            *pos += 1;
            if b & 0x80 == 0 {
                x = x.checked_add((b as usize + 0x80).checked_shl(shift)?)?;
                shift += 7;
            } else {
                x = x.checked_add((b as usize - 0x80).checked_shl(shift)?)?;
                return v
                    .checked_add(0x8000)?
                    .checked_add(x.checked_shl(15)?)?
                    .checked_add(1);
            }
        }
    }

    if raw_len == 0 || raw_len > MAX_RAW_LEN {
        return false;
    }
    let mut pos = 0usize;
    let mut written = 0usize;
    let mut small = false;
    let mut uncompressed = false;
    let mut use_checksums = false;

    while written < raw_len {
        if (written & (LARGE_BLOCK - 1)) == 0 {
            let Some(hdr) = comp.get(pos..pos.saturating_add(2)) else {
                return false;
            };
            let (b1, b2) = (hdr[0], hdr[1]);
            if sniff(b1) != Kind::Oodle {
                return false;
            }
            uncompressed = (b1 >> 6) & 1 == 1;
            use_checksums = (b2 >> 7) != 0;
            small = match b2 & 0x7F {
                0x02 | 0x05 | 0x0B => true,
                0x06 | 0x0A | 0x0C => false,
                _ => return false,
            };
            pos += 2;
        }
        let dst = (raw_len - written).min(if small { SMALL_BLOCK } else { LARGE_BLOCK });
        if uncompressed {
            let Some(next) = pos.checked_add(dst) else {
                return false;
            };
            if next > comp.len() {
                return false;
            }
            pos = next;
        } else if !small {
            let Some(qh) = comp.get(pos..pos.saturating_add(3)) else {
                return false;
            };
            let v = ((qh[0] as usize) << 16) | ((qh[1] as usize) << 8) | (qh[2] as usize);
            pos += 3;
            let size = v & 0x3FFFF;
            if size != 0x3FFFF {
                let csz = size + 1;
                if csz > dst {
                    return false;
                }
                if use_checksums {
                    let Some(next) = pos.checked_add(3) else {
                        return false;
                    };
                    pos = next;
                }
                let Some(next) = pos.checked_add(csz) else {
                    return false;
                };
                if next > comp.len() {
                    return false;
                }
                pos = next;
            } else {
                match v >> 18 {
                    0 => {
                        let Some(dist) = parse_whole_match_dist(comp, &mut pos) else {
                            return false;
                        };
                        if dist == 0 || dist > written {
                            return false;
                        }
                    }
                    1 => {
                        if pos >= comp.len() {
                            return false;
                        }
                        pos += 1;
                    }
                    _ => return false,
                }
            }
        } else {
            let Some(qh) = comp.get(pos..pos.saturating_add(2)) else {
                return false;
            };
            let v = u16::from_be_bytes([qh[0], qh[1]]) as usize;
            pos += 2;
            let size = v & 0x3FFF;
            if size != 0x3FFF {
                let csz = size + 1;
                if csz > dst {
                    return false;
                }
                if use_checksums {
                    let Some(next) = pos.checked_add(3) else {
                        return false;
                    };
                    pos = next;
                }
                let Some(next) = pos.checked_add(csz) else {
                    return false;
                };
                if next > comp.len() {
                    return false;
                }
                pos = next;
            } else {
                match v >> 14 {
                    0 => {
                        let Some(dist) = parse_whole_match_dist(comp, &mut pos) else {
                            return false;
                        };
                        if dist == 0 || dist > written {
                            return false;
                        }
                    }
                    1 => {
                        if pos >= comp.len() {
                            return false;
                        }
                        pos += 1;
                    }
                    2 => {
                        let Some(next) = pos.checked_add(dst) else {
                            return false;
                        };
                        if next > comp.len() {
                            return false;
                        }
                        pos = next;
                    }
                    _ => return false,
                }
            }
        }
        written += dst;
    }
    pos == comp.len()
}

/// True when `comp` has valid Oodle framing for `raw_len` or starts with an LZ5 level header (used by
/// [`BuiltinOodle::try_decode`] so speculative probes on non-Oodle data stay uncounted, while real
/// Oodle/LZ5 blocks the built-in decoder cannot read still count as misses and trigger the game-decoder fallback).
fn is_recognized_header(comp: &[u8], raw_len: usize) -> bool {
    let Some(&first) = comp.first() else {
        return false;
    };
    match sniff(first) {
        Kind::Oodle => {
            has_valid_oodle_framing(comp, raw_len)
                || (ibuilder_lz5::LEVELS.contains(&first) && comp.len() >= 2)
        }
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
                if legacy_lzna || is_recognized_header(comp, raw_len) {
                    self.misses.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
        }
    }

    fn probe(&self, comp: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        let v = decode(comp, raw_len, false).ok()?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(v)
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
        // Unframed non-Oodle bytes that merely start with 0x8C 0x0B do not count as misses.
        assert!(
            dec.try_decode(&[0x8C, 0x0B, 1, 2, 3, 4], 64, false)
                .is_none()
        );
        assert_eq!(dec.misses(), 4);
        // G-8.4.3: validly framed Oodle (e.g. BitKnit 0x8C 0x0B: 2B hdr + 2B quantum len=2 + 2B payload) and LZ5 headers in try_decode still count as misses.
        assert!(
            dec.try_decode(&[0x8C, 0x0B, 0x00, 0x01, 0xDE, 0xAD], 64, false)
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
    fn try_decode_counts_real_unreadable_oodle_blocks_and_ignores_false_headers() {
        let dec = BuiltinOodle::new();

        // False-positive shapes observed in Unreal assets (ordinary integers/tables starting with 0x8C)
        assert!(
            dec.try_decode(&[0x8C, 0x06, 0, 0, 0, 0, 0, 0], 62_053, false)
                .is_none()
        );
        assert!(dec.try_decode(&[0x8C, 0x0A], 10_289_152, false).is_none());
        let mut fake_b3 = vec![0x8C, 0x0B, 0, 0, 0, 0, 0, 0, 0x3B, 0, 0, 0];
        fake_b3.resize(59, 0);
        assert!(dec.try_decode(&fake_b3, 2_955, false).is_none());
        assert_eq!(dec.misses(), 0);

        // Real checksummed Kraken block (0x8C 0x86 + 3B quantum size=4 + 3B CRC24 + 4B payload = 12B):
        // oozextract rejects checksums, so try_decode must count it as a miss to trigger fallback.
        let checksummed = [0x8C, 0x86, 0x00, 0x00, 0x03, 0, 0, 0, 1, 2, 3, 4];
        assert!(dec.try_decode(&checksummed, 64, false).is_none());
        assert_eq!(dec.misses(), 1);

        // Real multi-block Kraken stream (raw_len = 0x40010 -> two 256 KiB blocks, valid framing, corrupt payload)
        let mut multiblock = vec![0x8C, 0x06, 0x00, 0x00, 0x03, 0xAA, 0xBB, 0xCC, 0xDD];
        multiblock.extend_from_slice(&[0x8C, 0x06, 0x00, 0x00, 0x01, 0x11, 0x22]);
        assert!(dec.try_decode(&multiblock, 0x40010, false).is_none());
        assert_eq!(dec.misses(), 2);

        // Real large-block WholeMatch in block 1 (valid Oodle, rejected by oozextract) -> must count
        let mut whole_match = vec![0x8C, 0x06, 0x00, 0x00, 0x01, 0xAA, 0xBB];
        whole_match.extend_from_slice(&[0x8C, 0x06, 0x03, 0xFF, 0xFF, 0x80, 0x0F]);
        assert!(dec.try_decode(&whole_match, 0x40040, false).is_none());
        assert_eq!(dec.misses(), 3);

        // Direct decode() (known compressed pak/archive slot) STILL counts even truncated/malformed blocks
        assert!(dec.decode(&[0x8C, 0x06, 0, 0], 64, false).is_err());
        assert!(dec.decode(&[0x2D, 0xFF, 0xFF], 64, false).is_err());
        assert_eq!(dec.misses(), 5);
    }

    #[test]
    fn the_blocks_of_an_add_on_are_counted_from_the_splits_line() {
        let line = addon_misses_line("aoc/1", 3);
        assert_eq!(addon_misses_in(&line), 3);
        assert_eq!(addon_misses_in(&format!("split: {line}")), 3);
        assert_eq!(
            addon_misses_in("[RED] aoc/1: its Unreal shader archives are left out"),
            0
        );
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
