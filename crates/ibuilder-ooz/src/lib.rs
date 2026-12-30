//!
//! Extracts data compressed in the Kraken, Mermaid, Selkie, Leviathan, LZNA, or Bitknit formats.
//!
//! ## Features:
//! - `async`: Enables the [`Extractor::read_from_stream`] method, for runtime-agnostic extraction from bytes streams such as the one returned by `reqwest::Response::bytes_stream`.
//! - `tokio`: Enables extraction from [`tokio::io::AsyncRead`].
//! - `cli`: Builds the `unoodle` command-line executable.
#![cfg_attr(nightly, feature(doc_auto_cfg))]
#![allow(clippy::too_many_arguments)]
/// `assert!` for conditions that depend on the input: an error instead of a panic (ibuilder: the workspace builds with
/// `panic = "abort"`, so a panic here would end the process)
macro_rules! ensure {
    ($cond:expr $(, $($rest:tt)*)?) => {
        if !($cond) {
            Err($crate::ooz::error::ErrorBuilder::default())?;
        }
    };
}

/// `assert_eq!`, the same way as [`ensure!`]
macro_rules! ensure_eq {
    ($l:expr, $r:expr $(, $($rest:tt)*)?) => {
        ensure!($l == $r)
    };
}

mod algorithm;
mod decoder;
mod ooz;

pub use crate::ooz::error::OozError;
pub use crate::ooz::Extractor;

#[cfg(all(feature = "x86_sse", any(target_arch = "x86", target_arch = "x86_64")))]
pub use crate::decoder::huffman::reverse_x86;
#[cfg(feature = "x86_sse")]
pub use crate::decoder::huffman::{reverse_naive, reverse_portable};

#[cfg(test)]
mod tests {
    use crate::Extractor;

    /// Malformed input must give an error, never a panic (the workspace builds with `panic = "abort"`).
    #[test]
    fn random_streams_never_panic() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        let headers = [0x8C, 0xCC, 0x0C, 0x4C];
        let types = [
            0x02, 0x05, 0x06, 0x0A, 0x0B, 0x0C, 0x82, 0x85, 0x86, 0x8A, 0x8B, 0x8C,
        ];
        for i in 0..20000u32 {
            let len = match i % 4 {
                0 => (next() % 16) as usize,
                1 => (next() % 300) as usize,
                2 => (next() % 5000) as usize,
                _ => (next() % 70000) as usize,
            };
            // mostly random bytes; sometimes long runs of zeros / 0xFF to reach the table decoders
            let mode = next() % 4;
            let body = |n: usize, out: &mut Vec<u8>, next: &mut dyn FnMut() -> u32| {
                for _ in 0..n {
                    let b = match mode {
                        0 => 0,
                        1 => 0xFF,
                        2 if next() % 8 != 0 => 0,
                        _ => next() as u8,
                    };
                    out.push(b);
                }
            };
            let mut payload = Vec::with_capacity(len + 64);
            let shape = i % 3;
            if shape == 0 {
                body(len, &mut payload, &mut next);
            } else {
                // plausible chunk: header with src_used = rest, then sub-blocks with valid-looking
                // decode_bytes headers (entropy type in bits 4..6, short mode 10-bit sizes)
                let mut sub = Vec::new();
                let mut left = len.max(8);
                while left > 4 {
                    let n = ((next() as usize) % 1023).min(left - 4);
                    let kind = next() % 8;
                    let dst = (next() % 1024) as usize;
                    let bits = (dst << 10) | n;
                    sub.push(0x80 | ((kind as u8) << 4) | ((bits >> 16) as u8 & 0x0F));
                    sub.push((bits >> 8) as u8);
                    sub.push(bits as u8);
                    body(n, &mut sub, &mut next);
                    left -= n + 3;
                    if next() % 4 == 0 {
                        break;
                    }
                }
                let used = sub.len();
                let flag = if shape == 1 { 0x80_0000 } else { 0 };
                let hdr = flag | (((next() % 16) as usize) << 19) * (flag >> 23) | used;
                payload.extend_from_slice(&(hdr as u32).to_be_bytes()[1..]);
                payload.extend_from_slice(&sub);
            }
            let mut input = Vec::with_capacity(payload.len() + 5);
            input.push(headers[(next() % 4) as usize]);
            let dt = types[(next() as usize) % types.len()];
            input.push(dt);
            if next() % 4 != 0 && !payload.is_empty() && payload.len() <= 0x3FFFF {
                // quantum header: compressed size - 1, so the whole payload reaches the decoder
                if matches!(dt & 0x7F, 0x02 | 0x05 | 0x0B) && payload.len() <= 0x3FFF {
                    input.extend_from_slice(&((payload.len() - 1) as u16).to_be_bytes());
                } else {
                    input.extend_from_slice(&((payload.len() - 1) as u32).to_be_bytes()[1..]);
                }
            }
            input.extend_from_slice(&payload);
            let out_len = match next() % 4 {
                0 => (next() % 64) as usize + 1,
                1 => (next() % 4096) as usize + 1,
                2 => (next() % 0x40000) as usize + 1,
                _ => (next() % 0x60000) as usize + 1,
            };
            let mut out = vec![0u8; out_len];
            let _ = Extractor::new().read_from_slice(&input, &mut out);
        }
    }

    /// LZB16, a restarted block: a stored first quantum, then a compressed one whose match reaches into it
    #[test]
    fn a_match_reaches_into_a_stored_quantum() {
        let first: Vec<u8> = (0..0x4000u32).map(|i| (i % 251) as u8).collect();
        let mut input = vec![0x8C, 0x02, 0xBF, 0xFF];
        input.extend_from_slice(&first);
        // 3 bytes: no literal, a match of 8 bytes at distance 16
        input.extend_from_slice(&[0x00, 0x02, 0x40, 0x10, 0x00]);
        let mut out = vec![0u8; 0x4008];
        Extractor::new().read_from_slice(&input, &mut out).unwrap();
        assert_eq!(out[..0x4000], first);
        assert_eq!(out[0x4000..], first[0x3FF0..0x3FF8]);
    }

    #[test]
    fn rejects_checksums_empty_output_and_deep_recursion() {
        // G-8.4.5: empty output buffer must fail rather than return Ok(0) without reading input.
        let mut empty = [];
        assert!(Extractor::new()
            .read_from_slice(&[0xCC, 0x06], &mut empty)
            .is_err());

        // G-8.4.5: use_checksums (bit 7 of second header byte) must be rejected.
        let mut out = vec![0u8; 16];
        let mut checksummed = vec![0x8C, 0x86, 0x00, 0x00, 0x03];
        checksummed.extend_from_slice(&[0u8; 16]);
        assert!(Extractor::new()
            .read_from_slice(&checksummed, &mut out)
            .is_err());

        // G-8.4.4: deeply nested chunk_type 5 (decode_recursive) must return Err, not overflow the stack.
        let depth = 32usize;
        let mut body = vec![0x80, 0x01, 0x41]; // chunk_type 0 (memcpy, 1 byte)
        for _ in 0..depth {
            let mut wrapped = Vec::with_capacity(4 + body.len());
            // decode_recursive (chunk_type 5, short mode): src_size = 1 + body.len(), dst_size >= 1
            let src_size = 1 + body.len();
            let bits = (0usize << 10) | (src_size & 0x3FF);
            wrapped.push(0x80 | (5 << 4) | ((bits >> 16) as u8 & 0x0F));
            wrapped.push((bits >> 8) as u8);
            wrapped.push(bits as u8);
            wrapped.push(2); // n = 2 sub-chunks
            wrapped.extend_from_slice(&body);
            body = wrapped;
        }
        let mut stream = vec![0x8C, 0x06];
        let qsize = body.len() - 1;
        stream.extend_from_slice(&(qsize as u32).to_be_bytes()[1..]);
        stream.extend_from_slice(&body);
        let mut rec_out = vec![0u8; 64];
        assert!(Extractor::new()
            .read_from_slice(&stream, &mut rec_out)
            .is_err());
    }

    #[test]
    fn decodes_lzna_and_bitknit_blocks() {
        // Stored blocks (0xCC = restart + uncompressed) for LZB16 (0x02), LZNA (0x05) and BitKnit (0x0B)
        let raw: Vec<u8> = (0..128u8).map(|i| i.wrapping_mul(13) ^ 0x5A).collect();
        for codec in [0x02u8, 0x05, 0x0B] {
            let mut stored = vec![0xCC, codec];
            stored.extend_from_slice(&raw);
            let mut out = vec![0u8; raw.len()];
            let n = Extractor::new()
                .read_from_slice(&stored, &mut out)
                .unwrap_or_else(|e| panic!("codec {codec:#x} stored failed: {e:?}"));
            assert_eq!(n, raw.len());
            assert_eq!(out, raw);

            // Small-block memset quantum: 0x8C <codec>, u16 BE (1 << 14) | 0x3FFF = 0x7FFF, fill byte
            let memset = [0x8C, codec, 0x7F, 0xFF, 0xA5];
            let mut out = vec![0u8; 64];
            let n = Extractor::new()
                .read_from_slice(&memset, &mut out)
                .unwrap_or_else(|e| panic!("codec {codec:#x} memset failed: {e:?}"));
            assert_eq!(n, 64);
            assert!(out.iter().all(|&b| b == 0xA5));

            // Small-block uncompressed quantum: 0x8C <codec>, u16 BE (2 << 14) | 0x3FFF = 0xBFFF, raw bytes
            let mut uncomp = vec![0x8C, codec, 0xBF, 0xFF];
            uncomp.extend_from_slice(&raw);
            let mut out = vec![0u8; raw.len()];
            let n = Extractor::new()
                .read_from_slice(&uncomp, &mut out)
                .unwrap_or_else(|e| panic!("codec {codec:#x} uncomp failed: {e:?}"));
            assert_eq!(n, raw.len());
            assert_eq!(out, raw);
        }

        // Compressed LZB16 (0x02) quantum: 4 literals "ABCD" + match(len=4, dist=4) => "ABCDABCD"
        let lzb16_stream = [
            0x8C, 0x02, 0x00, 0x06, 0x04, b'A', b'B', b'C', b'D', 0x04, 0x00,
        ];
        let mut lzb16_out = [0u8; 8];
        let n = Extractor::new()
            .read_from_slice(&lzb16_stream, &mut lzb16_out)
            .expect("compressed LZB16 quantum failed");
        assert_eq!(n, 8);
        assert_eq!(&lzb16_out, b"ABCDABCD");

        // Malformed whole-match distance varint with many continuation bytes must fail without panicking
        let mut bad_wm = vec![0x8C, 0x05, 0x3F, 0xFF, 0x00, 0x01];
        bad_wm.extend_from_slice(&[0x01; 32]);
        let mut out = vec![0u8; 64];
        assert!(Extractor::new().read_from_slice(&bad_wm, &mut out).is_err());
    }
}
