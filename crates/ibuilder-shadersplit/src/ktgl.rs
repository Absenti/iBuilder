//! Team Ninja `databin` / `patchbin` indexed streams (`ktgl_databin_shaders`, nxnative 100a5f2).

use crate::bytes::{contains, field_ok, u32le, u64le};
use crate::ctl::GLSLC_MAGIC;
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;
use std::collections::HashSet;

pub const KTGL_DATABIN: &[u8; 16] = b"\x01\0\0\0\x18\0\0\0\x01\0\0\0\0\0\0\0";
pub const KTGL_TDPACK: &[u8; 8] = b"tdpack\0\0";
pub const KTGL_G2S: &[u8; 8] = b"_S2G3000";

fn is_ktgl_lnk_magic(head: &[u8]) -> bool {
    head.len() >= 8 && (&head[..8] == KTGL_TDPACK || &head[..8] == KTGL_G2S)
}

/// `is_ktgl_lnk(head, ext)`: Team Ninja `.lnk` archive header (`b` + 3 ASCII digits + 4 zero bytes).
pub fn is_ktgl_lnk(head: &[u8], rel: &str) -> bool {
    rel.to_ascii_lowercase().ends_with(".lnk")
        && head.len() >= 16
        && head[0] == b'b'
        && head[1..4].iter().all(|b| b.is_ascii_digit())
        && head[4..8] == [0; 4]
}

/// `ktgl_lnk_inflate`: inflate Team Ninja's 16-byte-aligned chunked zlib stream inside a `.lnk` archive.
fn ktgl_lnk_inflate(
    src: &dyn Source,
    offset: u64,
    stored_size: u64,
    raw_size: u64,
    where_str: &str,
    limit: Option<usize>,
) -> Res<Vec<u8>> {
    ktgl_lnk_inflate_capped(
        src,
        offset,
        stored_size,
        raw_size,
        where_str,
        limit,
        crate::inflate::MAX_DECODED,
    )
}

fn ktgl_lnk_inflate_capped(
    src: &dyn Source,
    offset: u64,
    stored_size: u64,
    raw_size: u64,
    where_str: &str,
    limit: Option<usize>,
    cap: usize,
) -> Res<Vec<u8>> {
    let raw_usize = usize::try_from(raw_size).unwrap_or(usize::MAX);
    let stored_usize = usize::try_from(stored_size).unwrap_or(usize::MAX);
    let want = limit.map_or(raw_usize, |l| raw_usize.min(l));
    let mut out = Vec::with_capacity(want.min(1024 * 1024));
    let mut rel = 0usize;
    while stored_usize.saturating_sub(rel) >= 4 && out.len() < want {
        let hdr_bytes = src.read(offset + rel as u64, 4).map_err(ioerr)?;
        let hdr = u32le(&hdr_bytes, 0)?;
        rel += 4;
        if hdr == 0 || (hdr & 0xffff_0000) != 0 {
            red!("{where_str}: invalid lnk chunk header {hdr:#x}");
        }
        if (hdr & 0x8000) != 0 {
            let csize = (hdr & 0x7fff) as usize;
            if csize == 0 || csize > stored_usize - rel {
                red!("{where_str}: invalid lnk compressed chunk size {csize:#x}");
            }
            let chunk_in = src.read(offset + rel as u64, csize).map_err(ioerr)?;
            let max_out = if limit.is_none() {
                raw_usize
                    .saturating_sub(out.len())
                    .saturating_add(1)
                    .min(cap.saturating_sub(out.len()).saturating_add(1))
            } else {
                want.saturating_sub(out.len())
            };
            let (chunk_out, eof, used) = match crate::inflate::run_capped(
                &chunk_in,
                crate::inflate::Wrap::Zlib,
                Some(max_out),
                cap,
            ) {
                Ok(z) if limit.is_some() || (z.eof && z.used == csize) => (z.out, z.eof, z.used),
                _ => {
                    let z = crate::zlibx::decompress(&chunk_in, Some(max_out)).map_err(|e| {
                        Failure::Red(format!("{where_str}: invalid lnk zlib chunk: {e}"))
                    })?;
                    (z.out, z.eof, z.used)
                }
            };
            if out.len().saturating_add(chunk_out.len()) > cap {
                red!("{where_str}: {}", crate::inflate::cap_error(cap));
            }
            if limit.is_none() && (!eof || used != csize) {
                red!("{where_str}: incomplete or trailing data in lnk zlib chunk");
            }
            out.extend_from_slice(&chunk_out);
            rel += csize;
        } else {
            let rsize = hdr as usize;
            if rsize > stored_usize - rel {
                red!("{where_str}: invalid lnk raw chunk size {hdr:#x}");
            }
            let raw_chunk = src.read(offset + rel as u64, rsize).map_err(ioerr)?;
            if out.len().saturating_add(raw_chunk.len()) > cap {
                red!("{where_str}: {}", crate::inflate::cap_error(cap));
            }
            out.extend_from_slice(&raw_chunk);
            rel += rsize;
        }
        rel = (rel + 15) & !15;
    }
    if limit.is_none() && out.len() != raw_usize {
        red!(
            "{where_str}: invalid lnk inflated size ({:#x} != {raw_size:#x})",
            out.len()
        );
    }
    if limit.is_some() && out.len() > want {
        out.truncate(want);
    }
    Ok(out)
}

/// `ktgl_lnk_shaders`: Team Ninja `.lnk` archives (DEAD OR ALIVE Xtreme 3 Scarlet).
/// Only `tdpack` and `G2S` (`_S2G3000`) members hold GLSLC outputs.
pub fn ktgl_lnk_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let total_len = src.len();
    if total_len < 0x20 {
        red!("{label}: truncated lnk header");
    }
    let hdr = src.read(0, 0x20).map_err(ioerr)?;
    let count = u64le(&hdr, 8)?;
    let archive_size = u64le(&hdr, 16)?;
    let align = u64le(&hdr, 24)?;
    let Some(table_bytes) = count.checked_mul(32) else {
        red!("{label}: invalid lnk header");
    };
    if archive_size != total_len || align == 0 || 0x20u64.saturating_add(table_bytes) > total_len {
        red!("{label}: invalid lnk header");
    }
    let table = src.read(0x20, table_bytes as usize).map_err(ioerr)?;
    let mut found = Vec::new();
    let mut seen: HashSet<(u64, u64, u64, u64)> = HashSet::new();
    for i in 0..count as usize {
        let where_str = format!("{label}#{i}");
        let base = i * 32;
        let offset = u64le(&table, base)?;
        let raw_size = u64le(&table, base + 8)?;
        let stored_size = u64le(&table, base + 16)?;
        let flags = u64le(&table, base + 24)?;
        if raw_size == 0 {
            continue;
        }
        if stored_size == 0
            || offset
                .checked_add(stored_size)
                .is_none_or(|e| e > total_len)
            || (flags != 0 && flags != 1)
        {
            red!("{where_str}: invalid lnk member range or flags {flags}");
        }
        if !seen.insert((offset, raw_size, stored_size, flags)) {
            continue;
        }
        // only for a member that is read whole: one that holds no shader (a movie) may be any size
        let fits = |n: u64| -> Res<()> {
            if n > crate::inflate::MAX_DECODED as u64 {
                red!(
                    "{where_str}: {}",
                    crate::inflate::cap_error(crate::inflate::MAX_DECODED)
                );
            }
            Ok(())
        };
        let body = if flags == 0 {
            let head = src
                .read(offset, stored_size.min(8) as usize)
                .map_err(ioerr)?;
            if !is_ktgl_lnk_magic(&head) {
                continue;
            }
            fits(stored_size)?;
            src.read(offset, stored_size as usize).map_err(ioerr)?
        } else {
            let head = ktgl_lnk_inflate(src, offset, stored_size, raw_size, &where_str, Some(8))?;
            if !is_ktgl_lnk_magic(&head) {
                continue;
            }
            fits(raw_size)?;
            ktgl_lnk_inflate(src, offset, stored_size, raw_size, &where_str, None)?
        };
        if contains(&body, &GLSLC_MAGIC) {
            found.extend(glslc_shaders(&body, &where_str, true, &[])?);
        }
    }
    Ok(found)
}

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

pub fn ktgl_databin_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let total_len = src.len();
    let hdr = src.read(0, 0x20).map_err(ioerr)?;
    field_ok(&hdr, 0x10, 8, label)?;
    let start = u32le(&hdr, 0x10)? as u64;
    let length = u32le(&hdr, 0x14)? as u64;
    let Some(end) = start.checked_add(length) else {
        red!("{label}: invalid databin index range");
    };
    if start != 0x20 || end > total_len || length < 16 {
        red!("{label}: invalid databin index range");
    }
    // Read the index section (from start..end); offsets inside are file-relative (`start` = 0x20).
    let idx = src.read(start, length as usize).map_err(ioerr)?;
    let idx_at = |file_off: usize, n: usize, wh: &str| -> Res<&[u8]> {
        let rel = file_off
            .checked_sub(start as usize)
            .ok_or_else(|| Failure::Red(format!("{wh}: invalid databin record offset")))?;
        field_ok(&idx, rel, n, wh)?;
        Ok(&idx[rel..rel + n])
    };

    let count = u32le(&idx, 0)? as usize;
    let map_offset = u32le(&idx, 4)? as usize;
    let count_again = u32le(&idx, 8)? as usize;
    if count == 0
        || count != count_again
        || map_offset != 16 + count * 4
        || (map_offset as u64) > length
    {
        red!("{label}: invalid databin record table");
    }
    let table_end = (start as usize) + map_offset;
    let mut field_offset = 0usize;
    if count > 1 {
        let pair = idx_at(start as usize + 16, 8, label)?;
        let first = u32le(pair, 0)?;
        let second = u32le(pair, 4)?;
        if second.wrapping_sub(first) == 24 {
            field_offset = 8;
        }
    }
    let aligned = (end + 0xffff) & !0xffff;
    let payload = if aligned <= total_len {
        let pad_len = (aligned - end) as usize;
        let pad = src.read(end, pad_len).map_err(ioerr)?;
        if pad.iter().all(|&b| b == 0) {
            aligned
        } else {
            end
        }
    } else {
        end
    };

    let mut found = Vec::new();
    let mut seen: HashSet<(u64, u64, u64)> = HashSet::new();
    let end_usize = end as usize;
    for i in 1..count {
        let rec_bytes = idx_at(start as usize + 16 + i * 4, 4, label)?;
        let record = u32le(rec_bytes, 0)? as usize;
        let where_str = format!("{label}#{i}");
        if record < table_end || record + field_offset + 16 > end_usize {
            red!("{where_str}: invalid databin record offset");
        }
        if field_offset == 0 && record >= table_end + 40 {
            let sentinel = idx_at(record - 40, 12, &where_str)?;
            if sentinel == [0xff; 12] {
                continue;
            }
        }
        let rec_fields = idx_at(record + field_offset, 16, &where_str)?;
        let offset = u64le(rec_fields, 0)?;
        let raw_size = u32le(rec_fields, 8)? as u64;
        let stored_size = u32le(rec_fields, 12)? as u64;
        if raw_size == 0 {
            continue;
        }
        let at = payload.checked_add(offset);
        let invalid_range = stored_size == 0
            || at
                .and_then(|a| a.checked_add(stored_size))
                .is_none_or(|e| e > total_len);
        if invalid_range {
            if field_offset != 0 {
                // Compact external record pointing into a `rom:/...` name after an 0xff*8 sentinel.
                let lo = (table_end + 24).saturating_sub(start as usize);
                let hi = (record + 5).min(end_usize).saturating_sub(start as usize);
                if lo <= hi && hi <= idx.len() {
                    let window = &idx[lo..hi];
                    if let Some(rel_pos) = memchr::memmem::rfind(window, b"rom:/") {
                        let name_file = (start as usize) + lo + rel_pos;
                        let name_idx = lo + rel_pos;
                        let record_idx = record - (start as usize);
                        let end_idx = end_usize - (start as usize);
                        if name_file >= (start as usize) + 24
                            && idx[name_idx - 24..name_idx - 16] == [0xff; 8]
                            && !idx[name_idx..record_idx].contains(&0)
                            && idx[record_idx..end_idx].contains(&0)
                        {
                            continue;
                        }
                    }
                }
            }
            red!("{where_str}: invalid databin member range");
        }
        let at = at.unwrap();
        let member = (at, raw_size, stored_size);
        if !seen.insert(member) {
            continue;
        }
        let body = if raw_size == stored_size {
            let head = src.read(at, (stored_size as usize).min(8)).map_err(ioerr)?;
            if head.as_slice() != KTGL_TDPACK {
                continue;
            }
            src.read(at, stored_size as usize).map_err(ioerr)?
        } else {
            let probe = src
                .read(at, (stored_size as usize).min(256))
                .map_err(ioerr)?;
            let head = match crate::inflate::run(&probe, crate::inflate::Wrap::Zlib, Some(8)) {
                Ok(z) => z.out,
                Err(_) => match crate::zlibx::decompress(&probe, Some(8)) {
                    Ok(z) => z.out,
                    Err(e) => red!("error: {e}"),
                },
            };
            if head.as_slice() != KTGL_TDPACK {
                continue;
            }
            let raw_data = src.read(at, stored_size as usize).map_err(ioerr)?;
            let want = raw_size as usize;
            if let Ok(z) =
                crate::inflate::run(&raw_data, crate::inflate::Wrap::Zlib, Some(want + 1))
                && z.eof
                && z.used == raw_data.len()
                && z.out.len() == want
            {
                z.out
            } else {
                let z = crate::zlibx::decompress(&raw_data, Some(want + 1))
                    .map_err(|e| Failure::Red(format!("error: {e}")))?;
                if !z.eof || z.used != raw_data.len() || z.out.len() != want {
                    red!("{where_str}: invalid tdpack inflated size");
                }
                z.out
            }
        };
        if contains(&body, &GLSLC_MAGIC) {
            found.extend(glslc_shaders(&body, &where_str, true, &[])?);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem<'a>(&'a [u8]);
    impl Source for Mem<'_> {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let s = (off as usize).min(self.0.len());
            let n = buf.len().min(self.0.len() - s);
            buf[..n].copy_from_slice(&self.0[s..s + n]);
            Ok(n)
        }
    }

    #[test]
    fn ktgl_lnk_header_and_raw_members() {
        assert!(is_ktgl_lnk(b"b012\0\0\0\0xxxxxxxx", "Data/shader.lnk"));
        assert!(is_ktgl_lnk(b"b999\0\0\0\0xxxxxxxx", "Data/SHADER.LNK"));
        assert!(!is_ktgl_lnk(b"b012\0\0\0\0xxxxxxxx", "Data/shader.bin"));
        assert!(!is_ktgl_lnk(b"x012\0\0\0\0xxxxxxxx", "Data/shader.lnk"));

        // Minimal .lnk with 2 members: 1 non-tdpack ignored, 1 raw tdpack without GLSLC (0 shaders, no error)
        let mut buf = Vec::new();
        buf.extend_from_slice(b"b001\0\0\0\0");
        buf.extend_from_slice(&2u64.to_le_bytes()); // count
        let total = 0x20u64 + 64 + 32;
        buf.extend_from_slice(&total.to_le_bytes()); // archive_size
        buf.extend_from_slice(&16u64.to_le_bytes()); // align
        // Member 0: offset 0x60, raw 16, stored 16, flags 0 (non-tdpack)
        buf.extend_from_slice(&0x60u64.to_le_bytes());
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        // Member 1: offset 0x70, raw 16, stored 16, flags 0 (tdpack, no GLSLC)
        buf.extend_from_slice(&0x70u64.to_le_bytes());
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(b"NOT_TDPACK_DATA!");
        buf.extend_from_slice(b"tdpack\0\0TEXTURE!");
        assert_eq!(buf.len() as u64, total);

        let src = Mem(&buf);
        let got = ktgl_lnk_shaders(&src, "/test.lnk").unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn ktgl_lnk_skips_an_oversized_member_that_holds_no_shader() {
        // a movie or a nested pack past MAX_DECODED is not inflated: only its first bytes are read, so its size must not refuse the archive
        struct Sparse {
            prefix: Vec<u8>,
            total: u64,
        }
        impl Source for Sparse {
            fn len(&self) -> u64 {
                self.total
            }
            fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(buf.len() <= 1024, "the member must not be read whole");
                let s = (off as usize).min(self.prefix.len());
                let n = buf.len().min(self.prefix.len() - s);
                buf[..n].copy_from_slice(&self.prefix[s..s + n]);
                Ok(n)
            }
        }
        let big = crate::inflate::MAX_DECODED as u64 + 1;
        for flags in [0u64, 1] {
            let total = 0x40 + big;
            let mut d = b"b001\0\0\0\0".to_vec();
            for v in [1u64, total, 16, 0x40, big, big, flags] {
                d.extend_from_slice(&v.to_le_bytes());
            }
            d.extend_from_slice(&8u32.to_le_bytes()); // one stored chunk when flags == 1
            d.extend_from_slice(b"MOVIE\0\0\0");
            let got = ktgl_lnk_shaders(&Sparse { prefix: d, total }, "/movie.lnk");
            assert!(got.unwrap().is_empty(), "flags {flags}");
        }
    }

    #[test]
    fn ktgl_lnk_rejects_oversized_members_and_enforces_inflate_cap() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let want_cap = crate::inflate::cap_error(crate::inflate::MAX_DECODED);
        let too_big = crate::inflate::MAX_DECODED as u64 + 1;

        // 1. Compressed shader member with raw_size > MAX_DECODED is rejected before it is inflated whole.
        let mut buf = Vec::new();
        buf.extend_from_slice(b"b001\0\0\0\0");
        buf.extend_from_slice(&1u64.to_le_bytes());
        let total = 0x20u64 + 32 + 16;
        buf.extend_from_slice(&total.to_le_bytes());
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&0x40u64.to_le_bytes());
        buf.extend_from_slice(&too_big.to_le_bytes());
        buf.extend_from_slice(&16u64.to_le_bytes());
        buf.extend_from_slice(&1u64.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(b"tdpack\0\0\0\0\0\0");
        let err = ktgl_lnk_shaders(&Mem(&buf), "/bomb.lnk")
            .unwrap_err()
            .to_string();
        assert!(err.contains(&want_cap), "unexpected error: {err}");

        // 2. Raw member with stored_size > MAX_DECODED is rejected before reading.
        struct VirtualSrc {
            prefix: Vec<u8>,
            total: u64,
        }
        impl Source for VirtualSrc {
            fn len(&self) -> u64 {
                self.total
            }
            fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(buf.len() <= 1024, "should never allocate huge read");
                let s = (off as usize).min(self.prefix.len());
                let n = buf.len().min(self.prefix.len() - s);
                buf[..n].copy_from_slice(&self.prefix[s..s + n]);
                Ok(n)
            }
        }
        let vtotal = 0x40u64 + too_big;
        let mut vhdr = Vec::new();
        vhdr.extend_from_slice(b"b001\0\0\0\0");
        vhdr.extend_from_slice(&1u64.to_le_bytes());
        vhdr.extend_from_slice(&vtotal.to_le_bytes());
        vhdr.extend_from_slice(&16u64.to_le_bytes());
        vhdr.extend_from_slice(&0x40u64.to_le_bytes());
        vhdr.extend_from_slice(&16u64.to_le_bytes()); // raw_size small, stored_size huge
        vhdr.extend_from_slice(&too_big.to_le_bytes());
        vhdr.extend_from_slice(&0u64.to_le_bytes());
        vhdr.extend_from_slice(b"tdpack\0\0");
        let err = ktgl_lnk_shaders(
            &VirtualSrc {
                prefix: vhdr,
                total: vtotal,
            },
            "/rawbomb.lnk",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(&want_cap), "unexpected error: {err}");

        // 3. ktgl_lnk_inflate_capped handles u64::MAX without overflow and enforces cumulative cap.
        let zchunk = |plain: &[u8]| {
            let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
            e.write_all(plain).unwrap();
            let z = e.finish().unwrap();
            let mut c = Vec::new();
            c.extend_from_slice(&((z.len() as u32) | 0x8000).to_le_bytes());
            c.extend_from_slice(&z);
            let pad = (16 - (c.len() % 16)) % 16;
            c.resize(c.len() + pad, 0);
            c
        };
        let stream = [zchunk(&[b'A'; 20]), zchunk(&[b'B'; 20])].concat();
        let ok = ktgl_lnk_inflate_capped(&Mem(&stream), 0, stream.len() as u64, 40, "t", None, 40)
            .unwrap();
        assert_eq!(ok.len(), 40);
        let err = ktgl_lnk_inflate_capped(&Mem(&stream), 0, stream.len() as u64, 40, "t", None, 32)
            .unwrap_err()
            .to_string();
        assert!(err.contains(&crate::inflate::cap_error(32)), "{err}");
        let err_max = ktgl_lnk_inflate_capped(
            &Mem(&stream),
            0,
            stream.len() as u64,
            u64::MAX,
            "t",
            None,
            32,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err_max.contains(&crate::inflate::cap_error(32)),
            "{err_max}"
        );
    }
}
