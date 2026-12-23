//! Sonic Racing: CrossWorlds (01006E001823C000): `MATCH_STUBS` of `dm/games/01006E001823C000/patches.py` (image-anchored `locate` rule).

use crate::Res;
use crate::matching::{Image, MatchError, unhex};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};

pub static PORT: GamePort = GamePort {
    profile: "01006E001823C000",
    digest: "6fca4085ec00607d",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: apply_single_player_rate,
            find: None,
            locate: Some(locate_single_player_rate),
        }],
    )],
};

const SINGLE_PLAYER_RATE: &str = "Select the native 60 fps timing mode for one-player races";

const TIMING_TABLE_HEX: &str = "\
190000003200000001000000020000000ad7233d0ad7a33c9a99993f01000000\
1e0000003c00000001000000020000008988083d8988883c0000803f01000000\
320000003200000001000000010000000ad7a33c0ad7a33c9a99993f03000000\
3c0000003c00000001000000010000008988883c8988883c0000803f03000000";

fn u32_at(img: &[u8], off: i64) -> Option<u32> {
    let o = usize::try_from(off).ok()?;
    let bytes: [u8; 4] = img.get(o..o.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn signed(n: i64, bits: u32) -> i64 {
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    let w0 = u32_at(img, at)?;
    let w1 = u32_at(img, at + 4)?;
    if (w0 & 0x9f000000) != 0x90000000 || (w1 & 0xff800000) != 0x91000000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0x1f) != rd || ((w1 >> 5) & 0x1f) != rd {
        return None;
    }
    let imm = (((w0 >> 5) & 0x7ffff) << 2) | ((w0 >> 29) & 3);
    let page = (at & !0xfff) + (signed(imm as i64, 21) << 12);
    let mut off = ((w1 >> 10) & 0xfff) as i64;
    if (w1 >> 22) & 1 != 0 {
        off <<= 12;
    }
    Some(page + off)
}

fn locate_single_player_rate(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let mut sig = vec![0u8; 32];
    sig.extend_from_slice(&unhex(TIMING_TABLE_HEX));

    let Some(tbl_at_u) = img.windows(sig.len()).position(|w| w == sig.as_slice()) else {
        return Err(MatchError(
            "unique CrossWorlds native timing table not found".into(),
        ));
    };
    if img[tbl_at_u + 1..]
        .windows(sig.len())
        .any(|w| w == sig.as_slice())
    {
        return Err(MatchError(
            "unique CrossWorlds native timing table not found".into(),
        ));
    }
    let tbl_at = tbl_at_u as i64;

    let mut hits = Vec::new();
    const PAT: [u8; 3] = [0x00, 0x80, 0x52];
    let te = (text_end.max(0) as usize).min(img.len());
    let limit = te.saturating_sub(8);
    let mut pos = 5usize;
    while pos + PAT.len() <= limit {
        let Some(rel) = img[pos..limit].windows(PAT.len()).position(|w| w == PAT) else {
            break;
        };
        let idx = pos + rel;
        let off = (idx - 1) as i64;
        if off % 4 == 0 {
            if let (Some(w_prev), Some(w0), Some(w1), Some(w2)) = (
                u32_at(img, off - 4),
                u32_at(img, off),
                u32_at(img, off + 4),
                u32_at(img, off + 8),
            ) {
                let k = w0 & 0x1f;
                let d = w1 & 0x1f;
                let low = w0 & 0xff;
                if (0x20..=0x3e).contains(&low)
                    && (w1 & 0xffffffe0) == (0x1a80c400 | (k << 16) | (k << 5))
                {
                    if w2 == 0xd65f03c0 && w_prev == 0x7100041f && d == 0 {
                        let lo = (off - 0x200).max(0);
                        let hi = (off + 0x200).min(text_end - 8);
                        let mut q = lo;
                        let mut matched = false;
                        while q < hi {
                            if adrp_add_target(img, q) == Some(tbl_at) {
                                matched = true;
                                break;
                            }
                            q += 4;
                        }
                        if matched {
                            hits.push((off, k, d));
                        }
                    } else if w_prev == (0x7100041f | (k << 5))
                        && off >= 0x20
                        && off + 36 <= text_end
                    {
                        let mode2 = (0..7).find_map(|i| {
                            let w = u32_at(img, off - 0x20 + i * 4)?;
                            ((w & 0xffffffe0) == 0x52800040).then_some(w & 0x1f)
                        });
                        let g_ptr = adrp_add_target(img, off + 8);
                        let g_reg = w2 & 0x1f;
                        if let (Some(mode2), Some(_)) = (mode2, g_ptr) {
                            let tail: Vec<u32> = (0..5)
                                .filter_map(|i| u32_at(img, off + 16 + i * 4))
                                .collect();
                            if tail.len() == 5
                                && tail[0] == (0x39000400 | (g_reg << 5) | d)
                                && tail[1..].contains(&(0x39000000 | (g_reg << 5) | mode2))
                                && tail[1..].contains(&(0x39000800 | (g_reg << 5) | mode2))
                            {
                                hits.push((off, k, d));
                            }
                        }
                    }
                }
            }
            pos = idx + 4;
        } else {
            pos = idx + 1;
        }
    }

    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 CrossWorlds timing-mode selector, found {}",
            hits.len()
        )));
    }
    let (site, k, d) = hits[0];
    let w0 = u32_at(img, site).unwrap();
    let w1 = u32_at(img, site + 4).unwrap();
    Ok((
        site,
        Found {
            values: vec![
                ("orig", vec![w0 as i64, w1 as i64]),
                ("k", vec![k as i64]),
                ("d", vec![d as i64]),
            ],
            others: Vec::new(),
        },
    ))
}

fn apply_single_player_rate(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base;
    let orig = ctx.found_get("orig")?;
    let orig_hex = format!("{}{}", word_hex(orig[0] as u32), word_hex(orig[1] as u32));
    let k = ctx.found_get("k")?[0] as u32;
    let d = ctx.found_get("d")?[0] as u32;
    ctx.site(site, &orig_hex)?;
    ctx.put(
        site,
        &[0x52800080 | k, 0x1a9fd400 | (k << 5) | d],
        SINGLE_PLAYER_RATE,
    );
    Ok(())
}
