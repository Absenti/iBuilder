//! Kha / Kinc Switch NVN shaders embedded in `main` as Haxe Unserializer `Bytes` strings
//! (`s<len>:<haxe-base64>`, `dm/gfx/tools/shader_split.py`: `kha_shaders`, nxnative c0c465fa).

use crate::bytes::{span, u32le};
use crate::ctl::{CTL_MAGIC, check, glslc_stage};
use crate::error::Res;
use crate::red;
use crate::scan_types::Shader;

/// Bytes 3..7 of `{u32 ctl_len (< 16 MiB), CTL_MAGIC 34 12 76 98}` in Haxe base64.
const KHA_SHADER_MAGIC: &[u8] = b"ADQSdp";

const fn build_haxe_table() -> [u8; 256] {
    let mut t = [0xffu8; 256];
    let alpha = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789%:";
    let mut i = 0;
    while i < 64 {
        t[alpha[i] as usize] = i as u8;
        i += 1;
    }
    t
}

static HAXE_B64_DEC: [u8; 256] = build_haxe_table();

/// Decode Haxe Unserializer's unpadded base64 byte alphabet (`A-Za-z0-9%:`).
pub fn haxe_b64_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let n = data.len();
    let mut out = Vec::with_capacity((n * 3) / 4 + 2);
    let mut i = 0usize;
    while i + 3 < n {
        let a = HAXE_B64_DEC[data[i] as usize];
        let b = HAXE_B64_DEC[data[i + 1] as usize];
        let c = HAXE_B64_DEC[data[i + 2] as usize];
        let d = HAXE_B64_DEC[data[i + 3] as usize];
        if (a | b | c | d) & 0x80 != 0 {
            return Err("invalid Haxe base64 byte".into());
        }
        out.push((a << 2) | (b >> 4));
        out.push(((b & 15) << 4) | (c >> 2));
        out.push(((c & 3) << 6) | d);
        i += 4;
    }
    match n - i {
        0 => {}
        2 => {
            let a = HAXE_B64_DEC[data[i] as usize];
            let b = HAXE_B64_DEC[data[i + 1] as usize];
            if (a | b) & 0x80 != 0 {
                return Err("invalid Haxe base64 byte".into());
            }
            out.push((a << 2) | (b >> 4));
        }
        3 => {
            let a = HAXE_B64_DEC[data[i] as usize];
            let b = HAXE_B64_DEC[data[i + 1] as usize];
            let c = HAXE_B64_DEC[data[i + 2] as usize];
            if (a | b | c) & 0x80 != 0 {
                return Err("invalid Haxe base64 byte".into());
            }
            out.push((a << 2) | (b >> 4));
            out.push(((b & 15) << 4) | (c >> 2));
        }
        _ => return Err("truncated Haxe base64 payload".into()),
    }
    Ok(out)
}

#[inline]
fn is_haxe_b64(b: u8) -> bool {
    HAXE_B64_DEC[b as usize] != 0xff
}

/// `kha_shaders(img, label)`: find `s(\d{3,7}):([A-Za-z0-9%:]{4}ADQSdp[A-Za-z0-9%:]+)` in `main`.
pub fn kha_shaders(img: &[u8], label: &str) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = memchr::memmem::find(&img[pos..], KHA_SHADER_MAGIC) {
        let magic_at = pos + rel;
        pos = magic_at + KHA_SHADER_MAGIC.len();
        if magic_at < 9 {
            continue;
        }
        let body_start = magic_at - 4;
        if img[body_start - 1] != b':' {
            continue;
        }
        if !img[body_start..magic_at].iter().all(|&b| is_haxe_b64(b)) {
            continue;
        }
        // Walk back 3..=7 ASCII digits to 's'
        let colon = body_start - 1;
        let mut dstart = colon;
        while dstart > 0 && img[dstart - 1].is_ascii_digit() && colon - dstart < 7 {
            dstart -= 1;
        }
        let ndigits = colon - dstart;
        if !(3..=7).contains(&ndigits) || dstart == 0 || img[dstart - 1] != b's' {
            continue;
        }
        let match_start = dstart - 1;
        let slen: usize = match std::str::from_utf8(&img[dstart..colon])
            .ok()
            .and_then(|s| s.parse().ok())
        {
            Some(v) => v,
            None => continue,
        };
        // Validate only the slen base64 bytes belonging to this Haxe Bytes entry
        // (HAXE_B64_DEC includes 's', 'y', digits and ':', so scanning further would swallow adjacent entries).
        let Some(need_end) = body_start.checked_add(slen) else {
            continue;
        };
        let min_after_magic = magic_at + KHA_SHADER_MAGIC.len();
        if need_end <= min_after_magic || need_end > img.len() {
            continue;
        }
        if !img[min_after_magic..need_end]
            .iter()
            .all(|&b| is_haxe_b64(b))
        {
            continue;
        }
        pos = need_end;
        let where_lbl = format!("{label}#KHA@{match_start:#x}");
        let raw = match haxe_b64_decode(&img[body_start..need_end]) {
            Ok(v) => v,
            Err(e) => red!("{where_lbl}: {e}"),
        };
        if raw.len() < 0x768 || raw[4..8] != CTL_MAGIC {
            continue;
        }
        let ctl_size = u32le(span(&raw, 0, 4, &where_lbl)?, 0)? as usize;
        let ctl_full = span(&raw, 4, ctl_size, &where_lbl)?;
        let code_size = u32le(span(&raw, 4 + ctl_size, 4, &where_lbl)?, 0)? as usize;
        let code = span(&raw, 8 + ctl_size, code_size, &where_lbl)?;
        let stored_ctl = u32le(span(ctl_full, 0x20, 4, &where_lbl)?, 0)? as usize;
        if stored_ctl > ctl_size {
            red!("{where_lbl}: control length {stored_ctl:#x} exceeds {ctl_size:#x}");
        }
        let ctl = &ctl_full[..stored_ctl];
        let Some(stage) = glslc_stage(ctl, code)? else {
            red!("{where_lbl}: invalid shader stage");
        };
        if let Some(why) = check(stage, ctl, code)? {
            red!("{where_lbl}: {why}");
        }
        found.push(Shader {
            label: where_lbl,
            st: stage,
            ctl: ctl.to_vec(),
            code: code.to_vec(),
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::shader;
    use crate::ctl::St;

    fn haxe_b64_encode(data: &[u8]) -> Vec<u8> {
        let alpha = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789%:";
        let mut out = Vec::new();
        let mut i = 0;
        while i + 2 < data.len() {
            let (a, b, c) = (data[i], data[i + 1], data[i + 2]);
            out.push(alpha[(a >> 2) as usize]);
            out.push(alpha[(((a & 3) << 4) | (b >> 4)) as usize]);
            out.push(alpha[(((b & 15) << 2) | (c >> 6)) as usize]);
            out.push(alpha[(c & 63) as usize]);
            i += 3;
        }
        match data.len() - i {
            1 => {
                let a = data[i];
                out.push(alpha[(a >> 2) as usize]);
                out.push(alpha[((a & 3) << 4) as usize]);
            }
            2 => {
                let (a, b) = (data[i], data[i + 1]);
                out.push(alpha[(a >> 2) as usize]);
                out.push(alpha[(((a & 3) << 4) | (b >> 4)) as usize]);
                out.push(alpha[((b & 15) << 2) as usize]);
            }
            _ => {}
        }
        out
    }

    #[test]
    fn kha_decodes_embedded_haxe_shader() {
        let (ctl, code) = shader(3, St::Vs, 0x100);
        let mut raw = Vec::new();
        raw.extend_from_slice(&(ctl.len() as u32).to_le_bytes());
        raw.extend_from_slice(&ctl);
        raw.extend_from_slice(&(code.len() as u32).to_le_bytes());
        raw.extend_from_slice(&code);
        let b64 = haxe_b64_encode(&raw);
        let mut img = b"prefix\0\0".to_vec();
        let off = img.len();
        img.extend_from_slice(format!("s{}:", b64.len()).as_bytes());
        img.extend_from_slice(&b64);
        img.extend_from_slice(b"\0suffix");

        let found = kha_shaders(&img, "main").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, format!("main#KHA@{off:#x}"));
        assert_eq!(found[0].st, St::Vs);
        assert_eq!(found[0].ctl, ctl);
        assert_eq!(found[0].code, code);
    }

    #[test]
    fn kha_does_not_swallow_adjacent_haxe_entry_or_fail_on_short_match() {
        let (ctl, code) = shader(3, St::Vs, 0x100);
        let mut raw = Vec::new();
        raw.extend_from_slice(&(ctl.len() as u32).to_le_bytes());
        raw.extend_from_slice(&ctl);
        raw.extend_from_slice(&(code.len() as u32).to_le_bytes());
        raw.extend_from_slice(&code);
        let b64 = haxe_b64_encode(&raw);
        // Two Haxe entries placed back-to-back without a NUL separator: the first must stop at `slen`
        // so the second shader is still found.
        let mut img = b"\0".to_vec();
        img.extend_from_slice(format!("s{}:", b64.len()).as_bytes());
        img.extend_from_slice(&b64);
        img.extend_from_slice(format!("s{}:", b64.len()).as_bytes());
        img.extend_from_slice(&b64);
        img.push(0);

        let found = kha_shaders(&img, "main").unwrap();
        assert_eq!(found.len(), 2);
    }
}
