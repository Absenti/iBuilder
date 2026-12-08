//! Sega Fenrir's NSGZ records (Valkyria Chronicles 4: the HSG shader package and `main`): `nsgz_shaders` of `shader_split.py` (nxnative f90ba1de, PR #3236).
//!
//! A record: the eight bytes `NSGZ    `, a u64 compressed length, one gzip stream holding a BNSH. Inside an `HSPK` container every magic is a record and a malformed header fails; in
//! any other blob (`main`) a magic whose length does not fit or whose payload is no gzip header is a literal string and is passed over. Nested in an archive the records spend the
//! file's shared expansion budget (`scan_blob`'s `left[1]`); at the top, `max(16 MiB, 256 * len(d))`.

use crate::bytes::{field_ok, find, u32le, u64le};
use crate::error::{Failure, Res};
use crate::red;
use crate::scan::Left;
use crate::scan_types::Shader;

pub const NSGZ: &[u8] = b"NSGZ    ";
/// the top-level expansion floor
const NSGZ_MAX: i64 = 16 << 20;

/// `nsgz_shaders(d, label, budget)`
pub fn nsgz_shaders(d: &[u8], label: &str, budget: Option<&mut Left>) -> Res<Vec<Shader>> {
    let strict = d.len() >= 4 && &d[..4] == b"HSPK";
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut limit: i64 = match &budget {
        None => NSGZ_MAX.max(256 * d.len() as i64),
        Some(b) => b.expand_left(),
    };
    while let Some(p) = find(d, NSGZ, pos) {
        pos = p;
        let wh = format!("{label}#NSGZ@{pos:#x}");
        if pos + 16 > d.len() {
            if strict {
                field_ok(d, pos + 8, 8, &wh)?;
            }
            break;
        }
        let size = u64le(d, pos + 8)?;
        let start = pos + 16;
        let end = (start as u128) + size as u128;
        if end > d.len() as u128 {
            if strict {
                red!("{wh}: compressed data runs past the package");
            }
            pos += NSGZ.len();
            continue;
        }
        let end = end as usize;
        if !strict && (size < 20 || d.get(start..start + 3) != Some(&[0x1f, 0x8b, 0x08][..])) {
            pos += NSGZ.len();
            continue;
        }
        // `decompress(d[start:end], limit + 1)`: zlib takes max_length 0 as no limit and refuses one below 0
        let want = match limit + 1 {
            n if n > 0 => n as usize,
            0 => crate::inflate::MAX_DECODED + 1,
            _ => {
                return Err(Failure::Red(
                    "ValueError: max_length must be non-negative".into(),
                ));
            }
        };
        let z = crate::inflate::gzip_member(&d[start..end], want)
            .map_err(|e| Failure::Red(format!("{wh}: invalid gzip stream ({e})")))?;
        limit -= z.out.len() as i64;
        if let Some(b) = &budget {
            b.set_expand(limit);
        }
        if limit < 0 {
            red!("{wh}: decoded shaders exceed the expansion budget");
        }
        if !z.eof || z.used != end - start {
            red!("{wh}: gzip stream does not match its record length");
        }
        let member = z.out;
        if member.len() < 8 || &member[..8] != b"BNSH\0\0\0\0" {
            red!("{wh}: decoded record is not BNSH");
        }
        field_ok(&member, 0x1c, 4, &wh)?;
        if u32le(&member, 0x1c)? as usize != member.len() {
            red!("{wh}: BNSH length does not match the decoded record");
        }
        out.extend(crate::nvn::bnsh_shaders(&member, 0, &wh)?);
        pos = end;
    }
    Ok(out)
}
