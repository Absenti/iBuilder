//! Super Evil Megacorp's PAK2 v1.1 archives (Splintered Fate, 2b67b381): `pak2_inflate`, `pak2_resource_head` and `pak2_shaders` of `shader_split.py`, and its `PAK2` branch of
//! `scan_file_in`.
//!
//! A tail index of 32-byte rows {u64 hash, u32 offset, u32 stored, u32 aligned (stored rounded up to 16), u32 decoded, u64 mode (0 raw, 1 << 56 zlib)}. Shader entries are RSC0
//! resources: stored and decoded payload sizes at +4 / +8, a zlib flag at +0xc, the payload at +0x20; each decoded shader is one whole GLSLC output. Splintered Fate's overhead.pak2
//! compresses both the entry and its RSC0 payload. Only the resource header of unrelated assets is decoded (zlib's own model up to 0x24 bytes, as the Python's 256-byte probe gives).

use crate::bytes::*;
use crate::ctl::GLSLC_MAGIC;
use crate::error::{Failure, Res};
use crate::glslc::{glslc_layout, glslc_shaders_at};
use crate::inflate::{Wrap, run_as_zlib};
use crate::red;
use crate::scan_types::Shader;

pub const PAK2: &[u8; 8] = b"PAK2\x01\0\x01\0";
const ENTRY: usize = 32;
pub const PAK2_SHADER_MAX: u64 = 16 << 20;

/// `pak2_inflate(d, start, size, decoded, label)`: one whole zlib stream of exactly `decoded` bytes and nothing after it
pub fn pak2_inflate(
    d: &[u8],
    start: usize,
    size: usize,
    decoded: usize,
    label: &str,
) -> Res<Vec<u8>> {
    let src = at(d, start, size);
    let z = run_as_zlib(src, Wrap::Zlib, Some(decoded + 1))
        .map_err(|e| Failure::Red(format!("{label}: invalid zlib stream ({e})")))?;
    if z.out.len() != decoded || !z.eof || z.used < src.len() {
        red!("{label}: zlib stream does not match its stored and decoded lengths");
    }
    Ok(z.out)
}

/// `pak2_resource_head(d, offset, size, compressed, label)`: the first 0x24 bytes of the entry (fewer when it is shorter or its stream ends before)
pub fn pak2_resource_head(
    d: &[u8],
    offset: usize,
    size: usize,
    compressed: bool,
    label: &str,
) -> Res<Vec<u8>> {
    let end = offset + size;
    if !compressed {
        return Ok(sl(d, offset, end.min(offset + 0x24)).to_vec());
    }
    // decompress(chunk, 0x24 - len(head)) per 256-byte chunk, stopping at 0x24 bytes or the stream's end: the bytes and the error are those of one call with max_length 0x24
    let z = crate::zlibx::decompress(sl(d, offset, end), Some(0x24))
        .map_err(|e| Failure::Red(format!("{label}: invalid zlib entry ({e})")))?;
    Ok(z.out)
}

/// `pak2_shaders(d, label)`
pub fn pak2_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    if d.len() < 0x28 {
        red!("{label}: truncated PAK2 header");
    }
    let (major, minor, count, index) = (
        u16le(d, 4)?,
        u16le(d, 6)?,
        u64le(d, 8)?,
        u64le(d, 0x10)?,
    );
    if (major, minor) != (1, 1) {
        red!("{label}: unsupported PAK2 version {major}.{minor}");
    }
    let n = d.len() as u64;
    if !(0x28 <= index && index <= n) || n - index != count * ENTRY as u64 {
        red!("{label}: PAK2 index does not fit the archive");
    }
    let index = index as usize;
    let mut found = Vec::new();
    let mut previous_end = 0x28u64;
    for row in 0..count as usize {
        let r = index + row * ENTRY;
        let (off, stored, padded, decoded, mode) = (
            u32le(d, r + 8)? as u64,
            u32le(d, r + 12)? as u64,
            u32le(d, r + 16)? as u64,
            u32le(d, r + 20)? as u64,
            u64le(d, r + 24)?,
        );
        let wh = format!("{label}#RSC0@{off:#x}");
        if off < previous_end || padded != ((stored + 15) & !15) || off + padded > index as u64 {
            red!("{wh}: invalid PAK2 entry range");
        }
        previous_end = off + padded;
        if !(mode == 0 || mode == 1 << 56) || (mode == 0 && stored != decoded) {
            red!("{wh}: invalid PAK2 entry encoding {mode:#x}");
        }
        let (off, stored) = (off as usize, stored as usize);
        let head = pak2_resource_head(d, off, stored, mode != 0, &wh)?;
        if sl(&head, 0, 4) != b"RSC0" {
            continue;
        }
        field_ok(&head, 4, 12, &wh)?;
        let (stored_body, decoded_body, flags) = (
            u32le(&head, 4)? as u64,
            u32le(&head, 8)? as u64,
            u32le(&head, 12)?,
        );
        let compressed_body = flags & 1 != 0;
        if !compressed_body && sl(&head, 0x20, head.len()) != GLSLC_MAGIC {
            continue;
        }
        if decoded != 0x20 + stored_body || (!compressed_body && stored_body != decoded_body) {
            red!("{wh}: RSC0 payload does not fit its entry");
        }
        if (stored as u64).max(decoded).max(decoded_body) > PAK2_SHADER_MAX {
            red!("{wh}: shader resource exceeds {PAK2_SHADER_MAX:#x} bytes");
        }
        let resource: Vec<u8> = if mode != 0 {
            pak2_inflate(d, off, stored, decoded as usize, &wh)?
        } else {
            at(d, off, stored).to_vec()
        };
        let body: Vec<u8> = if compressed_body {
            pak2_inflate(
                &resource,
                0x20,
                stored_body as usize,
                decoded_body as usize,
                &wh,
            )?
        } else {
            sl(&resource, 0x20, resource.len()).to_vec()
        };
        if sl(&body, 0, 4) != GLSLC_MAGIC {
            continue;
        }
        if body.len() < 0x48 || glslc_layout(&body, 0)?.0 != body.len() {
            red!("{wh}: GLSLC output does not fill the RSC0 payload");
        }
        found.extend(glslc_shaders_at(&body, &wh, true, &[0])?);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::*;
    use crate::ctl::St;

    fn zlib(d: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(d).unwrap();
        z.finish().unwrap()
    }

    /// an RSC0 resource: header (stored, decoded, flags), payload at +0x20
    fn rsc0(body: &[u8], compress: bool) -> Vec<u8> {
        let stored = if compress { zlib(body) } else { body.to_vec() };
        let mut r = b"RSC0".to_vec();
        for w in [stored.len() as u32, body.len() as u32, compress as u32] {
            r.extend_from_slice(&w.to_le_bytes());
        }
        r.resize(0x20, 0);
        r.extend(stored);
        r
    }

    /// a PAK2 v1.1 archive: (resource bytes, entry zlib-compressed)
    fn pak2(entries: &[(Vec<u8>, bool)]) -> Vec<u8> {
        let mut d = vec![0u8; 0x28];
        d[..8].copy_from_slice(PAK2);
        d[4..6].copy_from_slice(&1u16.to_le_bytes());
        d[6..8].copy_from_slice(&1u16.to_le_bytes());
        put32(&mut d, 8, entries.len() as u32);
        let mut rows = Vec::new();
        for (i, (res, comp)) in entries.iter().enumerate() {
            let stored = if *comp { zlib(res) } else { res.clone() };
            let off = d.len();
            let padded = (stored.len() + 15) & !15;
            rows.extend_from_slice(&(0x1000 + i as u64).to_le_bytes());
            for w in [off, stored.len(), padded, res.len()] {
                rows.extend_from_slice(&(w as u32).to_le_bytes());
            }
            rows.extend_from_slice(&(if *comp { 1u64 << 56 } else { 0 }).to_le_bytes());
            d.extend(stored);
            d.resize(off + padded, 0);
        }
        let index = d.len() as u64;
        d[0x10..0x18].copy_from_slice(&index.to_le_bytes());
        d.extend(rows);
        d
    }

    #[test]
    fn archives() {
        let mut c = Check::default();
        let entries = vec![
            (rsc0(&glslc(1, St::Vs), false), false),
            (rsc0(&glslc(2, St::Ps), true), true),
            (lcg(3, 0x300), true), // another asset, zlib
            (rsc0(b"not a shader at all, more text", false), false),
            (rsc0(&glslc(4, St::Ps), true), false),
            (vec![], false),
        ];
        let d = pak2(&entries);
        let s = c.run("pak2_ok.bin", &d, |d| pak2_shaders(d, "/pak2_ok.bin"));
        assert_eq!(s.lines().count(), 3);
        let mut bad = d.clone();
        bad[6] = 2;
        c.run("pak2_version.bin", &bad, |d| {
            pak2_shaders(d, "/pak2_version.bin")
        });
        let mut bad = d.clone();
        let index = u64::from_le_bytes(bad[0x10..0x18].try_into().unwrap()) as usize;
        bad[index + 24 + 7] = 2; // the first entry's mode
        c.run("pak2_mode.bin", &bad, |d| pak2_shaders(d, "/pak2_mode.bin"));
        // a zlib entry whose stream is damaged right at its start
        let mut bad = pak2(&[(rsc0(&glslc(2, St::Ps), true), true)]);
        bad[0x28 + 2] ^= 0xff;
        c.run("pak2_zlib.bin", &bad, |d| pak2_shaders(d, "/pak2_zlib.bin"));
        // the RSC0 payload's decoded length disagrees
        let mut r = rsc0(&glslc(5, St::Vs), false);
        put32(&mut r, 8, 0x10);
        c.run("pak2_fit.bin", &pak2(&[(r, false)]), |d| {
            pak2_shaders(d, "/pak2_fit.bin")
        });
        // a GLSLC output shorter than the payload
        let mut g = glslc(6, St::Vs);
        g.extend_from_slice(&[0; 16]);
        c.run("pak2_fill.bin", &pak2(&[(rsc0(&g, false), false)]), |d| {
            pak2_shaders(d, "/pak2_fill.bin")
        });
        c.run("pak2_short.bin", &d[..0x20], |d| {
            pak2_shaders(d, "/pak2_short.bin")
        });
    }
}
