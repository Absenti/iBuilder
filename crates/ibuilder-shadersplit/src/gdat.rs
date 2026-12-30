//! Koei Tecmo's GxArchivedFile (`GDAT`: WORLD OF FINAL FANTASY MAXIMA's `masterNX64/GxArchivedFile*.dat`): `gdat_shaders` of `shader_split.py`. Little-endian offset / size pairs; shader
//! packages (spk) and single vertex / pixel binaries (vsb / psb) wrap NVN records in a zlib stream behind a big-endian `BILZ` header, and the same archive also stores whole GLSLC outputs.
//! Read by ranges, one member at a time: the Python maps the file.

use crate::bytes::{u32be, u32le};
use crate::ctl::GLSLC_MAGIC;
use crate::error::{Failure, Res};
use crate::glslc::{contiguous_shaders, glslc_shaders};
use crate::inflate::{Wrap, run_as_zlib};
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;

/// Is this the start of a GDAT archive: the magic, the member count, and the first member right behind the index
pub fn is_gdat(head: &[u8]) -> bool {
    head.starts_with(b"GDAT")
        && matches!((u32le(head, 4), u32le(head, 8)), (Ok(n), Ok(at)) if at as u64 == 8 + 8 * n as u64)
}

/// `gdat_shaders(d, label)`
pub fn gdat_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let len = src.len();
    let read = |at: u64, n: u64| -> Res<Vec<u8>> {
        src.read(at, n as usize)
            .map_err(|e| Failure::Red(format!("{label}: {e}")))
    };
    let count = u32le(&read(0, 8)?, 4)? as u64;
    let mut end = 8 + count * 8;
    if end > len {
        red!("{label}: truncated GDAT index");
    }
    let index = read(8, count * 8)?;
    let mut found = Vec::new();
    for i in 0..count as usize {
        let (off, size) = (
            u32le(&index, 8 * i)? as u64,
            u32le(&index, 8 * i + 4)? as u64,
        );
        let wh = format!("{label}#GDAT@{off:#x}");
        if off < end || off + size > len {
            red!("{wh}: invalid GDAT entry range");
        }
        end = off + size;
        if size < 4 {
            continue;
        }
        let magic = read(off, 4)?;
        if magic == GLSLC_MAGIC {
            found.extend(glslc_shaders(&read(off, size)?, &wh, true, &[])?);
        } else if [b"\0kps", b"\0bsv", b"\0bsp"].iter().any(|m| magic == *m) {
            let head = if size < 144 {
                Vec::new()
            } else {
                read(off + 128, 16)?
            };
            if !head.starts_with(b"BILZ") {
                red!("{wh}: missing shader compression header");
            }
            let (decoded, stored) = (u32be(&head, 4)? as u64, u32be(&head, 8)? as u64);
            if stored > size - 144 || decoded > 128 << 20 {
                red!("{wh}: invalid shader package size");
            }
            let z = read(off + 144, stored)?;
            let body = run_as_zlib(&z, Wrap::Zlib, Some(decoded as usize + 1))
                .map_err(|e| Failure::Red(format!("{wh}: invalid zlib stream ({e})")))?;
            if body.out.len() as u64 != decoded || !body.eof || body.used != z.len() {
                red!("{wh}: zlib stream does not match its stored and decoded lengths");
            }
            found.extend(contiguous_shaders(&body.out, &wh, "RAW")?);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    #[test]
    fn invalid_lengths_are_red() {
        // one package: 4-byte tag, 'BILZ' at +128, then decoded and stored lengths, then the stream of "shader"
        let z = [
            0x78u8, 0x9c, 0x2b, 0xce, 0x48, 0x4c, 0x49, 0x2d, 0x02, 0x00, 0x08, 0xac, 0x02, 0x78,
        ];
        let mut m = b"\0bsp".to_vec();
        m.resize(128, 0);
        m.extend_from_slice(b"BILZ");
        for v in [6u32, z.len() as u32, 7] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        m.extend_from_slice(&z);
        let archive = |m: &[u8]| {
            let mut d = b"GDAT".to_vec();
            for v in [1u32, 16, m.len() as u32] {
                d.extend_from_slice(&v.to_le_bytes());
            }
            d.extend_from_slice(m);
            d
        };
        let read = |d: &[u8]| gdat_shaders(&MemSource(d), "/d").map_err(|e| e.to_string());
        let whole = archive(&m);
        assert!(is_gdat(&whole));
        assert_eq!(read(&whole).unwrap().len(), 0);
        let red = |d: &[u8], why: &str| {
            let e = read(d).unwrap_err();
            assert!(e.contains(why), "{e}");
        };
        red(&whole[..whole.len() - 1], "invalid GDAT entry range");
        red(&whole[..12], "truncated GDAT index");
        red(&archive(&m[..m.len() - 1]), "invalid shader package size");
        red(&archive(&m[..100]), "missing shader compression header");
        let mut bad = m.clone();
        bad[132..136].copy_from_slice(&7u32.to_be_bytes());
        red(
            &archive(&bad),
            "does not match its stored and decoded lengths",
        );
    }
}
