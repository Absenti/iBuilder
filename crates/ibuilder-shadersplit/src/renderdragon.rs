//! Mojang's RenderDragon material files (2b67b381): `renderdragon_nvn_material` of `shader_split.py`, and its branch of `scan_file_in` (a file starting with the u64 `0x0A11DA1A`).
//!
//! Size-prefixed bgfx v5 graphics entries (`VSH\x05` / `FSH\x05`) with NVN payloads: the variable-length reflection data ends in two u32 sizes, then the NVN control and code sections.
//! The stored control size includes padding that its internal size can omit. Each material variation stores its vertex and fragment entries together and shares an I/O hash
//! (the 4 bytes after the tag): they are paired as `#var<n>`.

use crate::bytes::*;
use crate::ctl::{CTL_MAGIC, St, check, sph_stage};
use crate::error::Res;
use crate::red;
use crate::scan_types::Shader;

/// `RENDERDRAGON_MATERIAL`: `struct.pack('<Q', 0x0A11DA1A)`
pub const RENDERDRAGON_MATERIAL: [u8; 8] = 0x0A11_DA1Au64.to_le_bytes();

/// `RENDERDRAGON_GRAPHICS.finditer(d)`: `[VF]SH\x05` (the pattern cannot overlap itself)
fn graphics_tags(d: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memmem::find_iter(d, b"SH\x05")
        .filter(move |&i| i >= 1 && (d[i - 1] == b'V' || d[i - 1] == b'F'))
        .map(|i| i - 1)
}

/// `renderdragon_nvn_material(d, label)`
pub fn renderdragon_nvn_material(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    struct Row<'a> {
        wh: String,
        st: St,
        ctl: &'a [u8],
        code: &'a [u8],
        io: &'a [u8],
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut end = RENDERDRAGON_MATERIAL.len();
    for start in graphics_tags(d) {
        if (start as i64) - 4 < end as i64 {
            continue;
        }
        let stop = start + u32le(d, start - 4)? as usize;
        let Some(section) = find_in(d, &CTL_MAGIC, start + 18, stop) else {
            continue;
        };
        let wh = format!("{label} bgfx entry at {start:#x}");
        if section + 0x708 > stop || stop > d.len() {
            red!("{wh}: NVN sections exceed the bgfx entry");
        }
        let (nctl, ncode) = (
            u32le(d, section - 8)? as usize,
            u32le(d, section - 4)? as usize,
        );
        let gpu = section + nctl;
        if nctl < 0x708 || ncode < 0x80 || gpu + ncode != stop {
            red!("{wh}: bgfx entry size does not match the NVN sections");
        }
        let st = if d[start] == b'V' { St::Vs } else { St::Ps };
        let (ctl, code) = (&d[section..gpu], &d[gpu..stop]);
        let why = check(st, ctl, code)?;
        if why.is_some() || sph_stage(code) != Some(st) {
            red!(
                "{wh}: {}",
                why.unwrap_or("SPH stage does not match the bgfx tag")
            );
        }
        rows.push(Row {
            wh,
            st,
            ctl,
            code,
            io: sl(d, start + 4, start + 8),
        });
        end = stop;
    }
    if !rows.len().is_multiple_of(2) {
        red!("{label}: incomplete RenderDragon shader pair");
    }
    let mut found = Vec::new();
    for (i, pair) in rows.chunks(2).enumerate() {
        let (vs, ps) = (&pair[0], &pair[1]);
        if vs.st != St::Vs || ps.st != St::Ps || vs.io != ps.io {
            red!("{}: inconsistent RenderDragon shader pair", vs.wh);
        }
        let wh = format!("{label}#var{i}");
        for r in pair {
            found.push(Shader::new(wh.clone(), r.st, r.ctl, r.code));
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::*;

    /// one size-prefixed bgfx entry: tag, I/O hash, reflection, the two sizes, control (padded), code
    fn entry(d: &mut Vec<u8>, tag: &[u8; 4], io: u32, seed: u64, st: St, pad: usize) {
        let (mut ctl, code) = shader(seed, st, 0x100);
        ctl.extend(std::iter::repeat_n(0u8, pad));
        let mut e = tag.to_vec();
        e.extend_from_slice(&io.to_le_bytes());
        e.extend_from_slice(&[0x33; 14]);
        e.extend_from_slice(&(ctl.len() as u32).to_le_bytes());
        e.extend_from_slice(&(code.len() as u32).to_le_bytes());
        e.extend(ctl);
        e.extend(code);
        d.extend_from_slice(&(e.len() as u32).to_le_bytes());
        d.extend(e);
        d.extend_from_slice(&[0x44; 7]);
    }

    fn material(pairs: &[(u32, u64)]) -> Vec<u8> {
        let mut d = RENDERDRAGON_MATERIAL.to_vec();
        d.extend_from_slice(b"material.name\0\0\0\0\0VSH\x05 not an entry");
        for &(io, seed) in pairs {
            entry(&mut d, b"VSH\x05", io, seed, St::Vs, 0);
            entry(&mut d, b"FSH\x05", io, seed + 10, St::Ps, 0x10);
        }
        d
    }

    #[test]
    fn materials() {
        let mut c = Check::default();
        let d = material(&[(7, 1), (9, 2)]);
        let s = c.run("rd_ok.bin", &d, |d| {
            renderdragon_nvn_material(d, "/rd_ok.bin")
        });
        assert_eq!(s.lines().count(), 4);
        let mut odd = d.clone();
        entry(&mut odd, b"VSH\x05", 3, 5, St::Vs, 0);
        c.run("rd_odd.bin", &odd, |d| {
            renderdragon_nvn_material(d, "/rd_odd.bin")
        });
        let mut io = material(&[(7, 1)]);
        let mut e = Vec::new();
        entry(&mut e, b"VSH\x05", 1, 3, St::Vs, 0);
        entry(&mut e, b"FSH\x05", 2, 4, St::Ps, 0);
        io.extend(e);
        c.run("rd_io.bin", &io, |d| {
            renderdragon_nvn_material(d, "/rd_io.bin")
        });
        let mut tag = material(&[]);
        entry(&mut tag, b"FSH\x05", 1, 3, St::Vs, 0); // a vertex shader under a fragment tag
        c.run("rd_tag.bin", &tag, |d| {
            renderdragon_nvn_material(d, "/rd_tag.bin")
        });
        let mut size = material(&[(7, 1)]);
        let p = crate::bytes::find(&size, &CTL_MAGIC, 0).unwrap();
        put32(&mut size, p - 4, 0x60); // a code length below 0x80
        c.run("rd_size.bin", &size, |d| {
            renderdragon_nvn_material(d, "/rd_size.bin")
        });
        let cut = &d[..d.len() - 100];
        c.run("rd_cut.bin", cut, |d| {
            renderdragon_nvn_material(d, "/rd_cut.bin")
        });
    }
}
