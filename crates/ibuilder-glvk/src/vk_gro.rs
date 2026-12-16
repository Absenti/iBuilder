//! SPIR-V modules from Serious Engine's Vulkan shader cache in a ZIP-backed `.gro` archive
//! (`dm/gfx/tools/vk_gro.py`, nxnative c0c465fa).

use crate::smolv;
use ibuilder_shadersplit::jobs::{ZipEntry, zip_entries, zip_member};
use ibuilder_shadersplit::source::Source;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const MAX_RECORD: usize = 16 * 1024 * 1024;
pub const SMOL_MAGIC: &[u8; 4] = b"LOMS";

fn is_shader_entry(e: &ZipEntry) -> bool {
    match e.name.rsplit_once('/') {
        Some((folder, name)) => folder == "ShaderCache/VLK-SPV" && name.ends_with(".shc"),
        None => false,
    }
}

/// True if `rel` is a `.gro` ZIP archive containing at least one `ShaderCache/VLK-SPV/*.shc`
/// member starting with `LOMS` (SMOL-V).
pub fn is_shader_archive(rel: &str, head: &[u8], src: &dyn Source) -> bool {
    if !head.starts_with(b"PK\x03\x04") || !rel.to_ascii_lowercase().ends_with(".gro") {
        return false;
    }
    let Ok(entries) = zip_entries(src) else {
        return false;
    };
    for e in &entries {
        if !is_shader_entry(e) || e.size < SMOL_MAGIC.len() as u64 || e.size > MAX_RECORD as u64 {
            continue;
        }
        if zip_member_head(src, e).starts_with(SMOL_MAGIC) {
            return true;
        }
    }
    false
}

/// The first bytes of a member (at most 4), without reading or inflating it whole: stored, or deflate stopped after 4
/// bytes of output; any other method, or a read error, gives none (the caller then reads the member the usual way or skips it).
fn zip_member_head(src: &dyn Source, e: &ZipEntry) -> Vec<u8> {
    let head = || -> Option<Vec<u8>> {
        let h = src.read(e.header_offset, 30).ok()?;
        if h.len() < 30 || &h[..4] != b"PK\x03\x04" {
            return None;
        }
        let nl = u16::from_le_bytes([h[26], h[27]]) as u64;
        let xl = u16::from_le_bytes([h[28], h[29]]) as u64;
        let at = e
            .header_offset
            .checked_add(30)?
            .checked_add(nl)?
            .checked_add(xl)?;
        match e.method {
            0 => src.read(at, e.size.min(4) as usize).ok(),
            8 => {
                let raw = src.read(at, e.csize.min(64 << 10) as usize).ok()?;
                ibuilder_shadersplit::inflate::run(
                    &raw,
                    ibuilder_shadersplit::inflate::Wrap::Raw,
                    Some(4),
                )
                .ok()
                .map(|z| z.out)
            }
            _ => None,
        }
    };
    head().unwrap_or_default()
}

/// Extract and SMOL-V-decode all unique `ShaderCache/VLK-SPV/*.shc` SPIR-V modules from a `.gro` archive.
pub fn shader_modules(path: &str, src: &dyn Source) -> Result<Vec<(String, Vec<u8>)>, String> {
    let entries = zip_entries(src).map_err(|e| format!("{path}: {e}"))?;
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut out = Vec::new();
    for e in &entries {
        if !is_shader_entry(e) {
            continue;
        }
        if e.size < SMOL_MAGIC.len() as u64 {
            continue;
        }
        if e.size > MAX_RECORD as u64 {
            // not read whole: only a SMOL-V record (`LOMS`) that big is an error, any other `.shc` is skipped
            if zip_member_head(src, e).starts_with(SMOL_MAGIC) {
                return Err(format!(
                    "{path}!{}: invalid shader record size {}",
                    e.name, e.size
                ));
            }
            continue;
        }
        let raw = zip_member(src, std::slice::from_ref(e), &e.name)
            .map_err(|err| format!("{path}: {err}"))?;
        if !raw.starts_with(SMOL_MAGIC) {
            continue;
        }
        if !(29..=MAX_RECORD).contains(&raw.len()) {
            return Err(format!(
                "{path}!{}: invalid shader record size {}",
                e.name,
                raw.len()
            ));
        }
        // Serious Engine appends a four-byte footer after the SMOL-V stream.
        let encoded = &raw[..raw.len() - 4];
        let digest: [u8; 32] = Sha256::digest(encoded).into();
        if !seen.insert(digest) {
            continue;
        }
        let decoded = smolv::decode(encoded, MAX_RECORD)
            .ok_or_else(|| format!("{path}!{}: SMOL-V decoder rejected the shader", e.name))?;
        out.push((e.name.clone(), decoded));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibuilder_shadersplit::source::MemSource;

    fn make_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data) in entries {
            let off = out.len() as u32;
            let crc = crc32_ieee(data);
            let nlen = name.len() as u16;
            let sz = data.len() as u32;
            // Local header
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes()); // ver
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // method = stored
            out.extend_from_slice(&0u32.to_le_bytes()); // time/date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            // Central directory entry
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&sz.to_le_bytes());
            cd.extend_from_slice(&sz.to_le_bytes());
            cd.extend_from_slice(&nlen.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&off.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        let cd_sz = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_sz.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn decodes_minimal_smolv_from_gro_zip() {
        // Minimal valid SMOL-V v1 stream encoding a 6-word SPIR-V module (5 header words + 1 OpNop).
        // OpNop (0) remaps to 71 (0x47), len 1 -> enc_len 0 -> oplen = ((0>>4)<<20)|((0x47>>4)<<8)|(0<<4)|(0x47&0xf) = 0x407
        // varint(0x407) = [0x87, 0x08]
        let mut smol = Vec::new();
        smol.extend_from_slice(SMOL_MAGIC);
        smol.extend_from_slice(&((1u32 << 24) | 0x0001_0000).to_le_bytes()); // smol v1, spirv 1.0
        smol.extend_from_slice(&0u32.to_le_bytes()); // generator
        smol.extend_from_slice(&1u32.to_le_bytes()); // bound
        smol.extend_from_slice(&0u32.to_le_bytes()); // schema
        smol.extend_from_slice(&24u32.to_le_bytes()); // decoded size = 6 words = 24 bytes
        smol.extend_from_slice(&[0x87, 0x08]); // OpNop len=1
        // Pad with 1 extra OpNop so encoded len >= 25 (with 4-byte footer -> 29 bytes)
        // Wait: adjust decoded size to 28 bytes (7 words: 5 header + 2 OpNop)
        smol[20..24].copy_from_slice(&28u32.to_le_bytes());
        smol.extend_from_slice(&[0x87, 0x08]);
        // Append 4-byte Serious Engine footer
        let mut shc = smol.clone();
        shc.extend_from_slice(b"FOOT");
        assert!(shc.len() >= 29);

        let zip = make_stored_zip(&[
            ("ShaderCache/VLK-SPV/empty.shc", b""),
            ("ShaderCache/VLK-SPV/non_smol.shc", b"NOTSMOL!"),
            ("ShaderCache/VLK-SPV/a.shc", &shc),
            ("ShaderCache/VLK-SPV/dup.shc", &shc),
            ("other/ignored.txt", b"hello"),
        ]);
        let src = MemSource(&zip);
        assert!(is_shader_archive("All.gro", &zip[..8], &src));
        let mods = shader_modules("All.gro", &src).unwrap();
        assert_eq!(mods.len(), 1); // deduplicated, non-SMOL-V .shc ignored
        assert_eq!(mods[0].0, "ShaderCache/VLK-SPV/a.shc");
        let spv = &mods[0].1;
        assert_eq!(spv.len(), 28);
        assert_eq!(&spv[0..4], &0x0723_0203u32.to_le_bytes()); // SPIR-V magic
        assert_eq!(&spv[20..24], &(1u32 << 16).to_le_bytes()); // OpNop
        assert_eq!(&spv[24..28], &(1u32 << 16).to_le_bytes()); // OpNop

        // Truncated LOMS record (< 29 bytes) is still rejected
        let bad_zip = make_stored_zip(&[("ShaderCache/VLK-SPV/short.shc", b"LOMS12345")]);
        let err = shader_modules("Bad.gro", &MemSource(&bad_zip)).unwrap_err();
        assert!(err.contains("invalid shader record size"), "{err}");
    }
}
