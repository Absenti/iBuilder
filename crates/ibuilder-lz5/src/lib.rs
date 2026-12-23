//! LZ5 2.0 (later renamed Lizard) block decoder: Unreal pak compression method 3, DRAGON QUEST XI S.
//!
//! The game links LZ5 2.0.1 and exports `LZ5_decompress_safe`; this is the same library (BSD-2-Clause, vendored in
//! `vendor/`), so the split decodes those blocks without loading the game's code.

use std::os::raw::{c_char, c_int};

unsafe extern "C" {
    fn LZ5_decompress_safe(
        source: *const c_char,
        dest: *mut c_char,
        compressed_size: c_int,
        max_decompressed_size: c_int,
    ) -> c_int;
    #[cfg(test)]
    fn LZ5_compress(
        src: *const c_char,
        dst: *mut c_char,
        src_size: c_int,
        max_dst_size: c_int,
        level: c_int,
    ) -> c_int;
    #[cfg(test)]
    fn LZ5_compressBound(input_size: c_int) -> c_int;
}

/// The compression levels LZ5 2.0 writes as a block's first byte (`LZ5_MIN_CLEVEL`..=`LZ5_MAX_CLEVEL`).
pub const LEVELS: std::ops::RangeInclusive<u8> = 10..=49;

/// Maximum uncompressed block size accepted before allocating the output buffer (1 GiB).
pub const MAX_RAW_LEN: usize = 1 << 30;

/// Decodes one LZ5 2.0 block into exactly `raw_len` bytes.
pub fn decompress(comp: &[u8], raw_len: usize) -> Result<Vec<u8>, String> {
    if raw_len == 0 {
        return Err("LZ5: zero raw_len".into());
    }
    if raw_len > MAX_RAW_LEN {
        return Err(format!("LZ5: raw_len {raw_len} exceeds 1 GiB limit"));
    }
    let (Ok(cl), Ok(rl)) = (c_int::try_from(comp.len()), c_int::try_from(raw_len)) else {
        return Err(format!(
            "LZ5: block too large ({} -> {raw_len} bytes)",
            comp.len()
        ));
    };
    if comp.is_empty() {
        return Err("LZ5: empty block".into());
    }
    let mut out = vec![0u8; raw_len];
    // SAFETY: the decoder reads at most `cl` bytes of `comp` and writes at most `rl` bytes into `out` (the `_safe`
    // variant checks both bounds on malformed input).
    let n = unsafe { LZ5_decompress_safe(comp.as_ptr().cast(), out.as_mut_ptr().cast(), cl, rl) };
    if n < 0 {
        return Err(format!("LZ5: corrupt block (error {n})"));
    }
    if n as usize != raw_len {
        return Err(format!(
            "LZ5: block decoded to {n} bytes, expected {raw_len}"
        ));
    }
    Ok(out)
}

#[cfg(test)]
fn compress(src: &[u8], level: i32) -> Vec<u8> {
    let sl = c_int::try_from(src.len()).unwrap();
    // SAFETY: plain size computation
    let bound = unsafe { LZ5_compressBound(sl) };
    let mut out = vec![0u8; bound as usize];
    // SAFETY: `out` holds `bound` bytes, the worst case for `sl` input bytes
    let n = unsafe {
        LZ5_compress(
            src.as_ptr().cast(),
            out.as_mut_ptr().cast(),
            sl,
            bound,
            level,
        )
    };
    assert!(n > 0, "LZ5_compress failed ({n})");
    out.truncate(n as usize);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        // text-like data with repeats (shader source) plus a pseudo-random tail (bytecode)
        let mut v = Vec::new();
        for i in 0..4000u32 {
            v.extend_from_slice(
                format!("float4 v{i} = tex.Sample(s, uv * {}.0);\n", i % 17).as_bytes(),
            );
        }
        let mut x = 0x1234_5678u32;
        for _ in 0..70_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            v.push((x % 7) as u8);
        }
        v
    }

    #[test]
    fn round_trips_every_level_family() {
        let raw = sample();
        // 10-19 LZ4-like, 20-29 LZ5v2, 30-39 LZ4 + Huffman, 40-49 LZ5v2 + Huffman (DQXI writes 45)
        for level in [10, 19, 20, 29, 30, 39, 40, 45, 49] {
            let c = compress(&raw, level);
            assert_eq!(c[0], level as u8, "the first byte is the level");
            assert!(LEVELS.contains(&c[0]));
            assert_eq!(decompress(&c, raw.len()).unwrap(), raw, "level {level}");
        }
    }

    #[test]
    fn rejects_wrong_length_and_garbage() {
        let raw = sample();
        let c = compress(&raw, 45);
        assert!(decompress(&c, raw.len() - 1).is_err());
        assert!(decompress(&c, raw.len() + 1).is_err());
        assert!(decompress(&c[..c.len() / 2], raw.len()).is_err());
        assert!(decompress(&[0x2d, 0xff, 0xff, 0xff, 0xff, 1, 2, 3], 4096).is_err());
        assert!(decompress(&[], 16).is_err());
        assert!(decompress(&[0x2d, 1, 2, 3], 0).is_err());
        assert!(decompress(&[0x2d, 1, 2, 3], MAX_RAW_LEN + 1).is_err());
        let mut x = 7u32;
        for _ in 0..200 {
            let junk: Vec<u8> = (0..300)
                .map(|_| {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (x >> 16) as u8
                })
                .collect();
            let _ = decompress(&junk, 2048);
        }
    }

    #[test]
    fn round_trips_lz5v2_edge_sizes_and_real_like_blocks() {
        // Exercise small blocks (1..=96), boundary sizes near WILDCOPYLENGTH (16), and larger
        // compressible/incompressible/mixed blocks across LZ5v2 levels (20..29 and 40..49).
        let mut sizes: Vec<usize> = (1..=96).collect();
        sizes.extend([127, 128, 129, 255, 256, 511, 512, 1024, 4096, 16384]);

        for &sz in &sizes {
            // Pattern A: highly repetitive with a short unique tail (puts literal pointer close to iend)
            let mut rep = vec![b'A'; sz];
            for (i, b) in rep.iter_mut().enumerate() {
                if i + 12 >= sz {
                    *b = (i as u8).wrapping_mul(37).wrapping_add(11);
                } else if i % 23 == 0 {
                    *b = b'B';
                }
            }
            // Pattern B: structured shader-like text truncated at exact edge size
            let mut text = Vec::with_capacity(sz);
            let mut line = 0u32;
            while text.len() < sz {
                let s = format!(
                    "vec4 c{line} = texture(u_tex, uv + vec2({}.0));\n",
                    line % 7
                );
                let take = (sz - text.len()).min(s.len());
                text.extend_from_slice(&s.as_bytes()[..take]);
                line += 1;
            }
            for level in [20, 25, 29, 40, 45, 49] {
                for (tag, data) in [("rep", &rep), ("text", &text)] {
                    let c = compress(data, level);
                    let got = decompress(&c, data.len())
                        .unwrap_or_else(|e| panic!("lz5v2 {tag} sz={sz} level={level}: {e}"));
                    assert_eq!(got, *data, "lz5v2 {tag} sz={sz} level={level}");
                }
            }
        }
    }

    #[test]
    fn rejects_uncompressed_then_compressed_output_overflow_and_truncated_offset16() {
        // C2-G-2.9: an uncompressed block followed by a compressed block that tries to emit more bytes
        // than the remaining output capacity must be rejected instead of overflowing `dest`.
        let part1 = vec![b'X'; 64];
        let part2 = vec![b'Y'; 64];
        let c2 = compress(&part2, 25); // LZ5v2 compressed block (first byte = level 25)
        let mut combined = Vec::new();
        combined.push(25u8); // level
        combined.push(0x80u8); // LZ5_FLAG_UNCOMPRESSED (128)
        combined.extend_from_slice(&[64, 0, 0]); // LE24 uncompressed length = 64
        combined.extend_from_slice(&part1);
        combined.extend_from_slice(&c2[1..]); // compressed block emitting 64 bytes
        // Exact capacity (128) succeeds, while 96 bytes (64 uncompressed + only 32 left) must error cleanly.
        assert_eq!(decompress(&combined, 128).unwrap().len(), 128);
        assert!(decompress(&combined, 96).is_err());

        // C2-G-2.10: an LZ5v2 block whose flags request a 16-bit offset while offset16 stream has < 2 bytes
        // must fail cleanly instead of reading past `offset16End`.
        let mut trunc = Vec::new();
        trunc.push(20u8); // LZ5v2 level
        trunc.push(0x00u8); // res: no huffman, not uncompressed
        trunc.extend_from_slice(&[0, 0, 0]); // len stream: 0 bytes
        trunc.extend_from_slice(&[1, 0, 0, 0x01]); // offset16 stream: 1 byte (needs 2!)
        trunc.extend_from_slice(&[1, 0, 0, 0x00]); // offset24 stream: 1 byte
        trunc.extend_from_slice(&[1, 0, 0, 0x20]); // flags stream: token=0x20 (>=32, lit=0, bit7=0 -> reads offset16)
        trunc.extend_from_slice(&[1, 0, 0, 0x00]); // literals stream: 1 byte
        assert!(decompress(&trunc, 64).is_err());
    }
}
