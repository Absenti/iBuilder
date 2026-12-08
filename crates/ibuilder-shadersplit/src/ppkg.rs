//! Kylotonn's KT Engine packages (WRC Generations, 2b67b381): `pfx_shaders` and `ppkg_shaders` of `shader_split.py`, and its `PPKG` version 2 branch of `scan_file_in`.
//!
//! PPKG version 2: u32 count and u32 index length at +8, the index at +0x30: per member a u32 name length, the name, an 80-byte entry {.., u64 offset at +4, u64 stored at +0x14,
//! u64 raw at +0x1c, u32 codec at +0x24}. A member is `PKGB` then its stored bytes (the stored length excludes the prefix): codec 0 raw, codec 2 one LZ4 frame. Only `.PFX` effects are
//! decoded: each NVN stage is its code area followed by its 0x880-byte control section.

use crate::bethesda::lz4_frame;
use crate::bytes::*;
use crate::ctl::{CS_MAGIC, CTL_MAGIC, GFX_MAGIC, check, glslc_stage};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan_types::Shader;
use crate::source::Source;

/// `PPKG2`: `PPKG` version 2
pub const PPKG2: &[u8; 8] = b"PPKG\x02\0\0\0";

fn io(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

/// `pfx_shaders(data, label)`: every control section in the effect, its code area the control's +0x704 bytes right before it
pub fn pfx_shaders(data: &[u8], label: &str) -> Res<Vec<Shader>> {
    if !starts(data, b"UNDEFINDENDI") {
        red!("{label}: missing PFX header");
    }
    let mut found = Vec::new();
    for end in find_all(data, &CTL_MAGIC) {
        let wh = format!("{label}#PFX@{end:#x}");
        let control = span(data, end, 0x880, &wh)?;
        field_ok(control, 0x704, 4, &wh)?;
        let length = u32le(control, 0x704)? as usize;
        let Some(code_at) = end.checked_sub(length) else {
            red!(
                "{wh}: {length:#x} bytes at -{:#x} lie outside the {:#x} bytes there are",
                length - end,
                data.len()
            );
        };
        let code = &data[code_at..end];
        let stage = glslc_stage(control, code)?;
        let c4 = sl(code, 0, 4);
        let Some(stage) = stage.filter(|_| c4 == GFX_MAGIC || c4 == CS_MAGIC) else {
            red!("{wh}: invalid NVN code area");
        };
        if let Some(why) = check(stage, control, code)? {
            red!("{wh}: {why}");
        }
        found.push(Shader::new(wh, stage, control, code));
    }
    Ok(found)
}

/// `ppkg_shaders(path, label)`: PPKG version 2's variable-length index, only its effect members decoded
pub fn ppkg_shaders(src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let size = src.len();
    let h = src.read(8, 8).map_err(io)?;
    field_ok(&h, 0, 8, label)?;
    let (count, index_size) = (u32le(&h, 0)? as u64, u32le(&h, 4)? as u64);
    let index_end = 0x30 + index_size;
    if index_end > size || count > index_size / 84 {
        red!("{label}: invalid PPKG index bounds");
    }
    let index = src.read(0x30, index_size as usize).map_err(io)?;
    let mut found = Vec::new();
    let mut pos = 0usize;
    for _ in 0..count {
        field_ok(&index, pos, 4, label)?;
        let name_size = u32le(&index, pos)? as usize;
        let name = span(&index, pos + 4, name_size, label)?;
        pos += 4 + name_size;
        let entry = span(&index, pos, 80, label)?;
        pos += entry.len();
        if !name.to_ascii_uppercase().ends_with(b".PFX") {
            continue;
        }
        let member = String::from_utf8_lossy(name).replace('\\', "/");
        let wh = format!("{label}/{member}");
        let (offset, stored, raw, codec) = (
            u64le(entry, 4)?,
            u64le(entry, 0x14)?,
            u64le(entry, 0x1c)?,
            u32le(entry, 0x24)?,
        );
        if offset < index_end || offset as u128 + 4 + stored as u128 > size as u128 {
            red!("{wh}: PPKG member exceeds archive bounds");
        }
        if src.read(offset, 4).map_err(io)? != b"PKGB" {
            red!("{wh}: missing PPKG member marker");
        }
        let mut data = src.read(offset + 4, stored as usize).map_err(io)?;
        if codec == 2 {
            let z = lz4_frame(&data, (raw as usize).saturating_add(1))
                .map_err(|e| Failure::Red(format!("{wh}: invalid PPKG LZ4 frame: {e}")))?;
            if !z.eof || z.used < data.len() {
                red!("{wh}: PPKG member must contain exactly one LZ4 frame");
            }
            data = z.out;
        } else if codec != 0 {
            red!("{wh}: unsupported PPKG codec {codec}");
        }
        if data.len() as u64 != raw {
            red!("{wh}: PPKG member length does not match its index");
        }
        found.extend(pfx_shaders(&data, &wh)?);
    }
    if pos != index.len() {
        red!("{label}: PPKG entry count does not match its index length");
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::*;
    use crate::ctl::St;
    use crate::source::MemSource;

    /// a PFX effect: the header, then per stage its code area right before its control section
    fn pfx(seeds: &[(u64, St)]) -> Vec<u8> {
        let mut d = b"UNDEFINDENDI".to_vec();
        d.extend_from_slice(&[0x7f; 20]);
        for &(seed, st) in seeds {
            let (ctl, code) = shader(seed, st, 0x100 + 0x40 * (seed as usize % 3));
            d.extend(code);
            d.extend(ctl);
            d.extend_from_slice(&[0x5a; 12]);
        }
        d
    }

    fn lz4f(d: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
        e.write_all(d).unwrap();
        e.finish().unwrap()
    }

    /// a PPKG version 2 archive: (name, data, codec)
    fn ppkg(members: &[(&str, Vec<u8>, u32)]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut entries_at = Vec::new();
        for (name, _, _) in members {
            index.extend_from_slice(&(name.len() as u32).to_le_bytes());
            index.extend_from_slice(name.as_bytes());
            entries_at.push(index.len());
            index.extend_from_slice(&[0u8; 80]);
        }
        let mut d = vec![0u8; 0x30];
        d[..8].copy_from_slice(PPKG2);
        put32(&mut d, 8, members.len() as u32);
        put32(&mut d, 12, index.len() as u32);
        let mut data = Vec::new();
        let base = 0x30 + index.len();
        for ((_, raw, codec), &e) in members.iter().zip(&entries_at) {
            let stored = if *codec == 2 { lz4f(raw) } else { raw.clone() };
            index[e + 4..e + 12].copy_from_slice(&((base + data.len()) as u64).to_le_bytes());
            index[e + 0x14..e + 0x1c].copy_from_slice(&(stored.len() as u64).to_le_bytes());
            index[e + 0x1c..e + 0x24].copy_from_slice(&(raw.len() as u64).to_le_bytes());
            index[e + 0x24..e + 0x28].copy_from_slice(&codec.to_le_bytes());
            data.extend_from_slice(b"PKGB");
            data.extend(stored);
        }
        d.extend(index);
        d.extend(data);
        d
    }

    #[test]
    fn pfx_and_ppkg() {
        let mut c = Check::default();
        let fx = pfx(&[(1, St::Vs), (2, St::Ps), (3, St::Cs)]);
        let s = c.run("pfx_ok.bin", &fx, |d| pfx_shaders(d, "/pfx_ok.bin"));
        assert_eq!(s.lines().count(), 3);
        c.run("pfx_nohead.bin", &fx[1..], |d| {
            pfx_shaders(d, "/pfx_nohead.bin")
        });
        let mut bad = fx.clone();
        let c0 = crate::bytes::find(&bad, &CTL_MAGIC, 0).unwrap();
        put32(&mut bad, c0 + 0x704, 0x5000); // a code area longer than what comes before
        c.run("pfx_long.bin", &bad, |d| pfx_shaders(d, "/pfx_long.bin"));
        let run =
            |name: &'static str| move |d: &[u8]| ppkg_shaders(&MemSource(d), &format!("/{name}"));
        let members = [
            ("fx\\a.PFX", fx.clone(), 0),
            ("notes.txt", b"hello".to_vec(), 7),
            ("fx\\b.pfx", pfx(&[(4, St::Vs), (5, St::Ps)]), 2),
        ];
        c.run("ppkg_ok.bin", &ppkg(&members), run("ppkg_ok.bin"));
        let mut d = ppkg(&members);
        put32(&mut d, 8, 2); // fewer entries than the index holds
        c.run("ppkg_count.bin", &d, run("ppkg_count.bin"));
        let d = ppkg(&[("x.pfx", fx.clone(), 5)]);
        c.run("ppkg_codec.bin", &d, run("ppkg_codec.bin"));
        let mut d = ppkg(&[("x.pfx", fx.clone(), 2)]);
        let n = d.len();
        d.truncate(n - 4); // the frame's end mark is cut
        let e = 0x30 + 4 + 5;
        let s = u64::from_le_bytes(d[e + 0x14..e + 0x1c].try_into().unwrap()) - 4;
        d[e + 0x14..e + 0x1c].copy_from_slice(&s.to_le_bytes());
        c.run("ppkg_cut.bin", &d, run("ppkg_cut.bin"));
        let mut d = ppkg(&[("x.pfx", fx.clone(), 2)]);
        let at = 0x30 + 4 + 5 + 80 + 4;
        d[at..at + 4].copy_from_slice(b"XXXX"); // not an LZ4 frame
        c.run("ppkg_magic.bin", &d, run("ppkg_magic.bin"));
    }
}
