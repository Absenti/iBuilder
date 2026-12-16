//! W4 Games' Godot 4 Switch PCK v3 shader caches (`GDPC\x03\0\0\0` + `GDSC\x04\0\0\0` `.nvn.cache`
//! Zstandard-wrapped GLSLC outputs; `dm/gfx/tools/shader_split.py`: `godot_cache_shaders` /
//! `godot_pck_shaders`, nxnative c0c465fa).

use crate::bytes::{span, u32le, u64le};
use crate::ctl::GLSLC_MAGIC;
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;
use crate::zstd::Zstd;

pub const GODOT_PCK3: &[u8; 8] = b"GDPC\x03\0\0\0";
const GODOT_NVN_VARIANT: &[u8; 16] = b"GRSC\x02\0\0\0NVNC\x02\0\0\0";
const GDSC_V4: &[u8; 8] = b"GDSC\x04\0\0\0";
const ZSTD_MAGIC: &[u8; 4] = b"\x28\xb5\x2f\xfd";

/// `godot_cache_shaders(data, label)`: read GDSC v4 variants and pair NVN stages by specialization key.
pub fn godot_cache_shaders(zstd: &dyn Zstd, data: &[u8], label: &str) -> Res<Vec<Shader>> {
    if data.len() < 12 || &data[..8] != GDSC_V4 {
        red!("{label}: expected a GDSC v4 shader cache");
    }
    let count = u32le(span(data, 8, 4, label)?, 0)? as usize;
    let mut at = 12usize;
    let mut out = Vec::new();
    for variant in 0..count {
        let size = u32le(span(data, at, 4, label)?, 0)? as usize;
        let body = span(data, at + 4, size, label)?;
        at += 4 + size;
        if body.is_empty() {
            continue;
        }
        if !body.starts_with(GODOT_NVN_VARIANT) {
            red!("{label}: variant {variant} has an unsupported shader binary");
        }
        let mut end = GODOT_NVN_VARIANT.len();
        let mut search_from = 0usize;
        while let Some(rel) = memchr::memmem::find(&body[search_from..], ZSTD_MAGIC) {
            let offset = search_from + rel;
            search_from = offset + 4;
            if (offset & 3) != 0 || offset < end + 16 {
                continue;
            }
            let key = u32le(body, offset - 16)?;
            let stored = u32le(body, offset - 12)? as usize;
            let compression = u32le(body, offset - 8)?;
            let raw = u32le(body, offset - 4)? as usize;
            if compression != 1
                || stored == 0
                || stored > body.len() - offset
                || raw == 0
                || raw > (16 << 20)
            {
                continue;
            }
            end = offset + stored;
            let shader = zstd
                .decompress(&body[offset..end], None, Some(raw))
                .map_err(|e| Failure::Red(format!("{label}: zstd: {e}")))?;
            if shader.len() != raw {
                red!("{label}: zstd decompressed {} of {raw} bytes", shader.len());
            }
            if shader.starts_with(&GLSLC_MAGIC) {
                let where_lbl = format!("{label}#GLSLC@{variant}.{key:08x}#var");
                for s in glslc_shaders(&shader, &where_lbl, true, &[])? {
                    out.push(Shader {
                        label: where_lbl.clone(),
                        st: s.st,
                        ctl: s.ctl,
                        code: s.code,
                    });
                }
            }
        }
    }
    if at != data.len() {
        red!("{label}: unexpected data after the last shader variant");
    }
    Ok(out)
}

/// `godot_pck_shaders(path, label)`: read only `.nvn.cache` members from a standalone Godot PCK v3.
pub fn godot_pck_shaders(zstd: &dyn Zstd, src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let end = src.len();
    let head = src
        .read(0, 40)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if head.len() < 40 {
        red!("{label}: truncated Godot PCK header");
    }
    let flags = u32le(&head, 20)?;
    let base = u64le(&head, 24)?;
    let index = u64le(&head, 32)?;
    if flags != 2 {
        red!("{label}: unsupported Godot PCK v3 flags {flags:#x}");
    }
    if base < 40 || index < base || end < 4 || index > end - 4 {
        red!("{label}: invalid Godot PCK index or data offset");
    }
    let mut cursor = index;
    let count_b = src
        .read(cursor, 4)
        .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if count_b.len() != 4 {
        red!("{label}: truncated Godot PCK directory count");
    }
    cursor += 4;
    let count = u32le(&count_b, 0)? as u64;
    if count > (end - cursor) / 40 {
        red!("{label}: Godot PCK directory count exceeds file bounds");
    }
    const MAX_PATH: u64 = 65_536;
    const MAX_DIR_BUF: u64 = 64 << 20;
    let mut caches: Vec<(String, u64, u64)> = Vec::new();
    let dir_len = end - cursor;
    let dir_buf = if dir_len <= MAX_DIR_BUF {
        let b = src
            .read(cursor, dir_len as usize)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        if b.len() as u64 != dir_len {
            red!("{label}: truncated Godot PCK directory");
        }
        Some(b)
    } else {
        None
    };
    let dir_base = cursor;
    for _ in 0..count {
        let length = if let Some(ref buf) = dir_buf {
            let rel = (cursor - dir_base) as usize;
            if rel + 4 > buf.len() {
                red!("{label}: truncated Godot PCK path length");
            }
            cursor += 4;
            u32le(&buf[rel..rel + 4], 0)? as u64
        } else {
            let lb = src
                .read(cursor, 4)
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            if lb.len() != 4 {
                red!("{label}: truncated Godot PCK path length");
            }
            cursor += 4;
            u32le(&lb, 0)? as u64
        };
        if length == 0
            || length > MAX_PATH
            || end.saturating_sub(cursor) < 36
            || length > end - cursor - 36
        {
            red!("{label}: invalid Godot PCK path length");
        }
        let (raw_name_owned, meta_owned);
        let (raw_name, meta): (&[u8], &[u8]) = if let Some(ref buf) = dir_buf {
            let rel = (cursor - dir_base) as usize;
            let name_end = rel + length as usize;
            let meta_end = name_end + 36;
            if meta_end > buf.len() {
                red!("{label}: truncated Godot PCK entry metadata");
            }
            cursor += length + 36;
            (&buf[rel..name_end], &buf[name_end..meta_end])
        } else {
            raw_name_owned = src
                .read(cursor, length as usize)
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            cursor += length;
            meta_owned = src
                .read(cursor, 36)
                .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
            if meta_owned.len() != 36 {
                red!("{label}: truncated Godot PCK entry metadata");
            }
            cursor += 36;
            (&raw_name_owned, &meta_owned)
        };
        let trimmed_end = raw_name
            .iter()
            .rposition(|&b| b != 0)
            .map(|i| i + 1)
            .unwrap_or(0);
        let name = &raw_name[..trimmed_end];
        let offset = u64le(meta, 0)?;
        let size = u64le(meta, 8)?;
        let entry_flags = u32le(meta, 32)?;
        if name.ends_with(b".nvn.cache")
            && (name.starts_with(b".godot/shader_cache/")
                || name.starts_with(b"res://.godot/shader_cache/"))
        {
            if entry_flags != 0
                || size == 0
                || offset > index - base
                || size > (index - base) - offset
            {
                red!(
                    "{label}: invalid Godot PCK shader cache member {:?}",
                    String::from_utf8_lossy(name)
                );
            }
            let stripped = name.strip_prefix(b"res://").unwrap_or(name);
            let name_s = String::from_utf8(stripped.to_vec())
                .map_err(|e| Failure::Red(format!("{label}: invalid UTF-8 path: {e}")))?;
            caches.push((name_s, offset, size));
        }
    }
    let mut found = Vec::new();
    for (name, offset, size) in caches {
        let data = src
            .read(base + offset, size as usize)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        found.extend(godot_cache_shaders(
            zstd,
            &data,
            &format!("{label}/{name}"),
        )?);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::shader;
    use crate::ctl::St;
    use crate::source::MemSource;
    use crate::zstd::Zstd;

    struct FakeZstd;
    impl Zstd for FakeZstd {
        fn decompress(
            &self,
            input: &[u8],
            _dict: Option<&[u8]>,
            _max_length: Option<usize>,
        ) -> Result<Vec<u8>, String> {
            // Strip 4-byte ZSTD_MAGIC header in this unit test stub
            Ok(input[4..].to_vec())
        }
    }

    #[test]
    fn godot_pck_reads_nvn_cache_variant() {
        let (ctl, code) = shader(19, St::Ps, 0x100);
        let ssz = ctl.len() + code.len();
        let soff = 0x120usize;
        let total = soff + ssz;
        let mut glslc = vec![0u8; total];
        glslc[..4].copy_from_slice(&GLSLC_MAGIC);
        glslc[0x44..0x48].copy_from_slice(&(total as u32).to_le_bytes());
        glslc[0x4c..0x50].copy_from_slice(&1u32.to_le_bytes());
        // Section 0 at 0x90 (stride 0x90)
        glslc[0x90..0x94].copy_from_slice(&(ssz as u32).to_le_bytes());
        glslc[0x94..0x98].copy_from_slice(&(soff as u32).to_le_bytes());
        glslc[0x98..0x9c].copy_from_slice(&0u32.to_le_bytes()); // GPU code section
        glslc[0xc0..0xc4].copy_from_slice(&0u32.to_le_bytes()); // co = 0
        glslc[0xc4..0xc8].copy_from_slice(&(ctl.len() as u32).to_le_bytes()); // ko
        glslc[0xc8..0xcc].copy_from_slice(&(code.len() as u32).to_le_bytes()); // kn
        glslc[0xcc..0xd0].copy_from_slice(&(ctl.len() as u32).to_le_bytes()); // cn
        glslc[soff..soff + ctl.len()].copy_from_slice(&ctl);
        glslc[soff + ctl.len()..total].copy_from_slice(&code);

        // Build Zstd-prefixed fake stream
        let mut zblob = ZSTD_MAGIC.to_vec();
        zblob.extend_from_slice(&glslc);

        // Build variant body
        let mut vbody = GODOT_NVN_VARIANT.to_vec();
        vbody.extend_from_slice(&0x1234_5678u32.to_le_bytes()); // key
        vbody.extend_from_slice(&(zblob.len() as u32).to_le_bytes()); // stored
        vbody.extend_from_slice(&1u32.to_le_bytes()); // compression = 1
        vbody.extend_from_slice(&(glslc.len() as u32).to_le_bytes()); // raw
        vbody.extend_from_slice(&zblob);

        // Build GDSC v4
        let mut gdsc = GDSC_V4.to_vec();
        gdsc.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        gdsc.extend_from_slice(&(vbody.len() as u32).to_le_bytes());
        gdsc.extend_from_slice(&vbody);

        // Build PCK v3
        let base: u64 = 40;
        let index: u64 = base + gdsc.len() as u64;
        let mut pck = Vec::new();
        pck.extend_from_slice(GODOT_PCK3);
        pck.extend_from_slice(&[0u8; 12]); // version fields
        pck.extend_from_slice(&2u32.to_le_bytes()); // flags = 2
        pck.extend_from_slice(&base.to_le_bytes());
        pck.extend_from_slice(&index.to_le_bytes());
        pck.extend_from_slice(&gdsc);
        // Directory
        pck.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        let path = b"res://.godot/shader_cache/test.nvn.cache\0\0\0\0";
        pck.extend_from_slice(&(path.len() as u32).to_le_bytes());
        pck.extend_from_slice(path);
        pck.extend_from_slice(&0u64.to_le_bytes()); // offset
        pck.extend_from_slice(&(gdsc.len() as u64).to_le_bytes()); // size
        pck.extend_from_slice(&[0u8; 16]); // md5
        pck.extend_from_slice(&0u32.to_le_bytes()); // entry_flags = 0

        let zstd = FakeZstd;
        let src = MemSource(&pck);
        let found = godot_pck_shaders(&zstd, &src, "/game.pck").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].label,
            "/game.pck/.godot/shader_cache/test.nvn.cache#GLSLC@0.12345678#var"
        );
        assert_eq!(found[0].st, St::Ps);
    }
}
