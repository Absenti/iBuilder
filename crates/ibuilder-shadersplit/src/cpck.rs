//! CryEngine CPCK v10 shader caches (`.fxcb` / `.cfxb` in Crysis 2 and 3 Remastered, Switch, Saber's port;
//! `dm/gfx/tools/shader_split.py`: `cry_lzss` / `cpck_shaders`, nxnative c0c465fa).

use crate::bytes::{span, u32le};
use crate::ctl::{CTL_MAGIC, check, glslc_stage};
use crate::error::Res;
use crate::red;
use crate::scan_types::Shader;

pub const CPCK: &[u8; 4] = b"CPCK";
/// Hard cap on a single CPCK LZSS entry's decoded size (64 MiB), guarding against malformed headers.
const MAX_DECODED: usize = 64 << 20;

/// CryEngine's LZSS (Okumura's: a flag byte per 8 items, bit set = a literal, else a 12-bit position
/// and a 4-bit length + 3 in a 4 KiB ring starting at 4078, pre-filled with spaces `0x20`).
pub fn cry_lzss(src: &[u8], n: usize, label: &str) -> Res<Vec<u8>> {
    if n > MAX_DECODED {
        red!("{label}: LZSS decoded size {n} exceeds {MAX_DECODED}-byte limit");
    }
    let mut ring = [b' '; 4096];
    let mut r = 4078usize;
    let mut out = Vec::with_capacity(n.min(1 << 20));
    let mut i = 0usize;
    let mut flags: u32 = 0;
    while out.len() < n && i < src.len() {
        flags >>= 1;
        if (flags & 0x100) == 0 {
            flags = (src[i] as u32) | 0xff00;
            i += 1;
        }
        if (flags & 1) != 0 {
            if i >= src.len() {
                break;
            }
            let b = src[i];
            out.push(b);
            ring[r] = b;
            r = (r + 1) & 4095;
            i += 1;
        } else {
            if i + 1 >= src.len() {
                break;
            }
            let pos = (src[i] as usize) | (((src[i + 1] as usize) & 0xf0) << 4);
            let ln = ((src[i + 1] as usize) & 0x0f) + 3;
            i += 2;
            for k in 0..ln {
                let c = ring[(pos + k) & 4095];
                out.push(c);
                ring[r] = c;
                r = (r + 1) & 4095;
            }
        }
    }
    if out.len() != n {
        red!("{label}: LZSS gives {} of {n} bytes", out.len());
    }
    Ok(out)
}

/// `cpck_shaders(d, label)`: CryEngine CPCK v10 shader cache entries.
/// Each entry holds a bare GLSLC record (code area immediately before control section).
pub fn cpck_shaders(d: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut out = Vec::new();
    if d.len() < 16 {
        return Ok(out);
    }
    let ver = u32le(d, 4)?;
    let n = u32le(d, 8)? as usize;
    let diroff = u32le(d, 12)? as usize;
    // Another CPCK file with no such directory at its end (lookupdata.bin): no shaders.
    if ver != 10
        || diroff < 16
        || n.checked_mul(12)
            .and_then(|s| diroff.checked_add(s))
            .is_none_or(|end| end != d.len())
    {
        return Ok(out);
    }
    for k in 0..n {
        let ent = diroff + 12 * k;
        let h = u32le(span(d, ent, 12, label)?, 0)?;
        let raw_size = u32le(d, ent + 4)?;
        let off = u32le(d, ent + 8)? as usize;
        let size = (raw_size & 0x00ff_ffff) as usize;
        let packed = (raw_size >> 31) != 0;
        if off < 16 || off.checked_add(size).is_none_or(|end| end > diroff) {
            red!("{label}: CPCK entry {h:#010x} lies outside the data area");
        }
        if packed && size < 4 {
            red!(
                "{label}: compressed CPCK entry {h:#010x} is shorter than its 4-byte decoded size"
            );
        }
        let owned;
        let e: &[u8] = if packed {
            let dec_len = u32le(span(d, off, 4, label)?, 0)? as usize;
            owned = cry_lzss(
                &d[off + 4..off + size],
                dec_len,
                &format!("{label}#{h:08x}"),
            )?;
            &owned
        } else {
            &d[off..off + size]
        };
        let mut pos = 0usize;
        while let Some(rel) = memchr::memmem::find(&e[pos..], &CTL_MAGIC) {
            let c = pos + rel;
            pos = c + 4;
            if c + 0x708 > e.len() {
                continue;
            }
            let nctl = u32le(e, c + 0x20)? as usize;
            let ncode = u32le(e, c + 0x704)? as usize;
            if ncode == 0 || ncode > c || c.checked_add(nctl).is_none_or(|end| end > e.len()) {
                continue;
            }
            let ctl = &e[c..c + nctl];
            let code = &e[c - ncode..c];
            if let Some(st) = glslc_stage(ctl, code)?
                && check(st, ctl, code)?.is_none()
            {
                out.push(Shader {
                    label: format!("{label}#CPCK{h:08x}"),
                    st,
                    ctl: ctl.to_vec(),
                    code: code.to_vec(),
                });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::shader;
    use crate::ctl::St;

    #[test]
    fn cry_lzss_space_prefill_and_literals() {
        // Flag 0x06 (bits: 0=match from space ring at 0 len 3, 1=lit 'A', 1=lit 'B')
        let src = [0x06u8, 0x00, 0x00, b'A', b'B'];
        let out = cry_lzss(&src, 5, "t").unwrap();
        assert_eq!(out, b"   AB");
    }

    #[test]
    fn cpck_uncompressed_and_compressed_entries() {
        let (ctl, code) = shader(11, St::Ps, 0x100);
        let mut entry = Vec::new();
        entry.extend_from_slice(&code);
        entry.extend_from_slice(&ctl);

        // Build CPCK v10 with 1 uncompressed entry
        let mut blob = Vec::new();
        blob.extend_from_slice(CPCK);
        blob.extend_from_slice(&10u32.to_le_bytes());
        blob.extend_from_slice(&1u32.to_le_bytes());
        let diroff = 16 + entry.len();
        blob.extend_from_slice(&(diroff as u32).to_le_bytes());
        blob.extend_from_slice(&entry);
        blob.extend_from_slice(&0xdead_beefu32.to_le_bytes());
        blob.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        blob.extend_from_slice(&16u32.to_le_bytes());

        let found = cpck_shaders(&blob, "/c.fxcb").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "/c.fxcb#CPCKdeadbeef");
        assert_eq!(found[0].st, St::Ps);
        assert_eq!(found[0].code, code);
        assert_eq!(found[0].ctl, ctl);
    }
}
