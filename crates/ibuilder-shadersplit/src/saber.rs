//! Saber Interactive Switch shader caches (`shadercachenx.sdc`, `common_nx64_*.sdc`, nxnative 100a5f2; `nx64_*.sdc` and index entries with hash suffixes, nxnative 4a226034).

use crate::bytes::{field_ok, find_all, span, u32le, u64le};
use crate::ctl::{CTL_MAGIC, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;

/// The cache's blocks, decoded: at most `cap` bytes over all of them (`MAX_DECODED`; the tests use a small one)
fn saber_sdc_blocks(
    d: &[u8],
    label: &str,
    combined: bool,
    cap: usize,
) -> Res<Vec<(usize, Vec<u8>)>> {
    field_ok(d, 0, 12, label)?;
    let first = u32le(d, 0)? as usize;
    let second = u32le(d, 4)? as usize;
    let third = u32le(d, 8)? as usize;
    let streams: Vec<(usize, usize, Option<usize>)> = if combined {
        if first != 20230112 || second != d.len() - 12 || !(0 < third && third <= (1 << 30)) {
            red!("{label}: invalid combined shader cache header");
        }
        vec![(12, second, Some(third))]
    } else {
        let Some(data) = d.len().checked_sub(third) else {
            red!("{label}: invalid indexed shader cache header");
        };
        // nxnative 4a226034: the u32 at +12 is no longer checked (1 in the caches seen first, 28 in those whose index entries carry hash suffixes)
        if !(16 <= data && data <= d.len()) || !(0 < first && first <= (data - 16) / 8) {
            red!("{label}: invalid indexed shader cache header");
        }
        let mut s = Vec::with_capacity(first);
        let mut at = 16usize;
        let mut index_count = 0usize;
        let mut offset = data;
        for i in 0..first {
            field_ok(d, at, 8, label)?;
            let size = u32le(d, at)? as usize;
            let entries = u32le(d, at + 4)? as usize;
            at += 8;
            if entries
                .checked_mul(12)
                .and_then(|n| at.checked_add(n))
                .is_none_or(|e| e > data)
                || size == 0
                || size > d.len() - offset
            {
                red!("{label}: invalid shader cache block {i}");
            }
            // equal hashes can carry different suffixes: each index entry is hash, decoded size, suffix length, then that many bytes (nxnative 4a226034)
            for _ in 0..entries {
                field_ok(d, at + 8, 4, label)?;
                at += 12 + u32le(d, at + 8)? as usize;
                if at > data {
                    red!("{label}: invalid shader cache block {i}");
                }
            }
            s.push((offset, size, None));
            index_count = index_count.saturating_add(entries);
            offset += size;
        }
        if at != data || index_count != second || offset != d.len() {
            red!("{label}: shader cache block sizes do not fill the file");
        }
        s
    };

    let mut out = Vec::with_capacity(streams.len());
    let mut total_out = 0usize;
    for (offset, size, expected) in streams {
        let where_str = format!("{label} block at {offset:#x}");
        let remaining = cap.saturating_sub(total_out);
        // a block that declares no size gets 256 times its stored bytes, less when memory allows less: that estimate passing the cap is no reason to refuse the block, a declared size is
        let budget = match expected {
            Some(declared) if declared > remaining => {
                red!("{where_str}: {}", crate::inflate::cap_error(cap))
            }
            Some(declared) => declared,
            None => (1usize << 20).max(size.saturating_mul(256)).min(remaining),
        };
        let slice = &d[offset..offset + size];
        let body = if let Ok(z) =
            crate::inflate::run(slice, crate::inflate::Wrap::Zlib, Some(budget + 1))
            && z.eof
            && z.used == slice.len()
            && z.out.len() <= budget
            && expected.is_none_or(|e| z.out.len() == e)
        {
            z.out
        } else {
            let z = crate::zlibx::decompress(slice, Some(budget + 1))
                .map_err(|e| Failure::Red(format!("{where_str}: invalid zlib stream ({e})")))?;
            if z.out.len() > remaining {
                red!("{where_str}: {}", crate::inflate::cap_error(cap));
            }
            if !z.eof
                || z.used != slice.len()
                || z.out.len() > budget
                || expected.is_some_and(|e| z.out.len() != e)
            {
                red!("{where_str}: zlib stream does not match its declared or bounded size");
            }
            z.out
        };
        total_out = total_out.saturating_add(body.len());
        out.push((offset, body));
    }
    Ok(out)
}

/// `saber_sdc_shaders(d, label, combined)`: byte-packed NVN stages preceded by 4 u64s `(0x20, nctl, ncode, pcode)`.
pub fn saber_sdc_shaders(d: &[u8], label: &str, combined: bool) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    for (block, body) in saber_sdc_blocks(d, label, combined, crate::inflate::MAX_DECODED)? {
        let mut end = 0usize;
        for c in find_all(&body, &CTL_MAGIC) {
            if c < end + 0x20 {
                continue;
            }
            field_ok(&body, c - 0x20, 8, label)?;
            if u64le(&body, c - 0x20)? != 0x20 {
                continue;
            }
            let where_str = format!("{label}#SDC@{block:#x}:{:#x}", c - 0x20);
            field_ok(&body, c - 0x18, 24, &where_str)?;
            let nctl = u64le(&body, c - 0x18)? as usize;
            let ncode = u64le(&body, c - 0x10)? as usize;
            let pcode = u64le(&body, c - 0x08)? as usize;
            if nctl < 0x754 || (pcode as u64) != 0x20u64 + (nctl as u64) || ncode == 0 {
                red!("{where_str}: invalid shader record lengths");
            }
            let ctl = span(&body, c, nctl, &where_str)?;
            let code = span(&body, c + nctl, ncode, &where_str)?;
            let st = glslc_stage(ctl, code)?;
            let why = match st {
                Some(s) => check(s, ctl, code)?,
                None => Some("unknown stage"),
            };
            if let Some(w) = why {
                red!("{where_str}: {w}");
            }
            out.push(Shader::new(where_str, st.unwrap(), ctl, code));
            end = c + nctl + ncode;
        }
    }
    if out.is_empty() {
        red!("{label}: no NVN shader records in the cache");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// An indexed cache (`common_nx64_*.sdc`) whose blocks are these contents, one zlib stream each
    fn cache(blocks: &[&[u8]]) -> Vec<u8> {
        let z: Vec<Vec<u8>> = blocks
            .iter()
            .map(|b| {
                let mut e =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(1));
                e.write_all(b).unwrap();
                e.finish().unwrap()
            })
            .collect();
        let stored: usize = z.iter().map(Vec::len).sum();
        let mut d = Vec::new();
        for v in [blocks.len(), 0, stored, 1] {
            d.extend_from_slice(&(v as u32).to_le_bytes());
        }
        for s in &z {
            d.extend_from_slice(&(s.len() as u32).to_le_bytes());
            d.extend_from_slice(&0u32.to_le_bytes());
        }
        z.iter().for_each(|s| d.extend_from_slice(s));
        d
    }

    fn red(r: Res<Vec<(usize, Vec<u8>)>>) -> String {
        match r {
            Err(Failure::Red(m)) => m,
            Err(e) => panic!("not a red(): {e:?}"),
            Ok(v) => panic!("{} blocks decoded", v.len()),
        }
    }

    /// Each block's estimate (256 times its stored bytes, 1 MiB at least) passes what is left under the cap after the first; what they decode to does not
    #[test]
    fn blocks_are_judged_on_what_they_decode_to_not_on_their_estimate() {
        let b = vec![7u8; 600 << 10];
        let d = cache(&[&b, &b]);
        let got = saber_sdc_blocks(&d, "/c.sdc", false, 1200 << 10).unwrap();
        assert!(got.len() == 2 && got.iter().all(|(_, x)| *x == b));
        let e = red(saber_sdc_blocks(&d, "/c.sdc", false, (1200 << 10) - 1));
        assert!(e.contains(&format!("{}", (1200 << 10) - 1)), "{e}");
    }

    /// The same with the real cap: two blocks over 4 MiB stored were refused (256 x 4 MiB = the whole cap)
    #[test]
    fn two_blocks_over_4_mib_stored_are_decoded() {
        let mut s = 1u64;
        let b: Vec<u8> = (0..5usize << 20)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (s >> 56) as u8
            })
            .collect();
        let d = cache(&[&b, &b]);
        assert!(d.len() > 8 << 20);
        let got = saber_sdc_blocks(&d, "/c.sdc", false, crate::inflate::MAX_DECODED).unwrap();
        assert!(got.len() == 2 && got.iter().all(|(_, x)| *x == b));
    }

    /// nxnative 4a226034: an indexed cache's index entries are {hash, decoded size, suffix length} and that many suffix bytes (`test_indexed_cache_skips_variable_hash_suffixes`,
    /// `test_indexed_cache_bounds_hash_suffix`)
    #[test]
    fn index_entries_with_hash_suffixes_are_skipped_and_bounded() {
        let body = b"block body".to_vec();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(1));
        z.write_all(&body).unwrap();
        let z = z.finish().unwrap();
        let suffix = [1u8, 2, 5];
        let mut d = Vec::new();
        for v in [1u32, 1, z.len() as u32, 28] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        for v in [z.len() as u32, 1, 0, body.len() as u32, suffix.len() as u32] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&suffix);
        d.extend_from_slice(&z);
        let got = saber_sdc_blocks(&d, "/c.sdc", false, 1 << 20).unwrap();
        assert_eq!(got, vec![(d.len() - z.len(), body)]);
        // a suffix length that runs past the index
        let mut bad = d.clone();
        bad[32..36].copy_from_slice(&100u32.to_le_bytes());
        let e = red(saber_sdc_blocks(&bad, "/c.sdc", false, 1 << 20));
        assert!(e.contains("invalid shader cache block 0"), "{e}");
    }

    /// A combined cache declares its size: over the cap, it is refused before it is decoded
    #[test]
    fn a_declared_size_over_the_cap_is_refused() {
        let mut d = Vec::new();
        for v in [20230112u32, 4, 1 << 20] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&[0u8; 4]);
        let e = red(saber_sdc_blocks(&d, "/c.sdc", true, 1 << 19));
        assert!(e.contains("524288"), "{e}");
    }
}
