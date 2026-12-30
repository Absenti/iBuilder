//! Xenoblade Chronicles 3 (010074F013262000): `MATCH_STUBS` of `dm/games/010074F013262000/patches.py`.

use crate::Res;
use crate::detect::monolith::{locate_interval_setter, setter_current_got_offsets};
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{self, b, beq, ldrx};
use ibuilder_a64::bits::{rd32, sx};
use ibuilder_a64::cs;
use std::collections::{BTreeMap, BTreeSet};

pub static PORT: GamePort = GamePort {
    profile: "010074F013262000",
    digest: "beeea70a15cb4f5f",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: event_completion_step,
            find: None,
            locate: Some(locate_event_completion),
        }],
    )],
};

/// Confirm x8/w8 is overwritten or dropped before any read in the straight-line block after `site_addr`.
fn x8_dead_after(module: &Image, site_addr: i64, end_addr: i64) -> bool {
    let start = (site_addr + 4) as usize;
    let end = end_addr.min(site_addr + 64) as usize;
    if start >= end || end > module.image.len() {
        return true;
    }
    for ins in cs::disasm(&module.image[start..end], site_addr + 4) {
        if let Some((reads, writes)) = &ins.regs {
            if reads
                .iter()
                .any(|&r| matches!(cs::reg_name(r), "x8" | "w8"))
            {
                return false;
            }
            if writes
                .iter()
                .any(|&r| matches!(cs::reg_name(r), "x8" | "w8"))
            {
                return true;
            }
        }
        let mn = ins.mn();
        if matches!(mn, "bl" | "blr" | "ret") {
            return true;
        }
        if mn.starts_with('b') || matches!(mn, "cbz" | "cbnz" | "tbz" | "tbnz") {
            continue;
        }
    }
    true
}

/// Locate XC3's two 1/30 s event-completion checks and Monolith's interval setter structurally.
fn locate_event_completion(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let setter = locate_interval_setter(module, None)?;
    let (adrp_off, ldr_off) = setter_current_got_offsets(module, setter)?;
    let img = module.image;

    let mut by_callee: BTreeMap<i64, Vec<(u32, i64, i64, u32)>> = BTreeMap::new();
    for &(s, e) in &module.function_list {
        let lo = (s / 4) as usize;
        let hi = (e / 4) as usize;
        if hi <= lo + 1 {
            continue;
        }
        let mut reg30: u32 = 0;
        let mut reg001: u32 = 0;
        for i in lo..hi - 1 {
            let w0 = rd32(img, i * 4);
            let w1 = rd32(img, (i + 1) * 4);
            if (w0 & 0xffff_ffe0) == 0x5291_1120
                && (w1 & 0xffff_ffe0) == 0x72a7_a100
                && (w0 & 31) == (w1 & 31)
            {
                reg30 |= 1 << (w0 & 31);
            } else if (w0 & 0xffff_ffe0) == 0x5282_4de0
                && (w1 & 0xffff_ffe0) == 0x72a7_5060
                && (w0 & 31) == (w1 & 31)
            {
                reg001 |= 1 << (w0 & 31);
            }
        }
        if reg30 == 0 || reg001 == 0 || hi <= lo + 4 {
            continue;
        }
        let mut targets: Option<BTreeSet<i64>> = None;
        for i in lo..hi - 4 {
            let w = rd32(img, i * 4);
            if (w & 0xffff_fc1f) != 0x1e27_0001 {
                continue;
            }
            let r30 = (w >> 5) & 31;
            if (reg30 & (1 << r30)) == 0 {
                continue;
            }
            // Must follow `bl get_end_time` within 4 straight-line instructions.
            let mut end_callee = None;
            let k_min = lo.max(i.saturating_sub(4));
            for k in (k_min..i).rev() {
                let wk = rd32(img, k * 4);
                if (wk & 0xfc00_0000) == 0x9400_0000 {
                    end_callee = Some((k as i64) * 4 + sx(wk & 0x03ff_ffff, 26) * 4);
                    break;
                }
                if (wk & 0x7c00_0000) == 0x1400_0000
                    || (wk & 0xfe00_0000) == 0x5400_0000
                    || (wk & 0x7e00_0000) == 0x3400_0000
                {
                    break;
                }
            }
            let Some(end_callee) = end_callee else {
                continue;
            };
            // Verify straight-line `fadd s0, s0, s1; ldr s1, [xObj, #off]; fmov s2, w001; fadd s1, s1, s2; fcmp s1, s0; b.mi/b.ge`.
            let mut fadd0_at = None;
            let mut ldr1_at = None;
            let mut fmov2_at = None;
            let mut fadd1_at = None;
            let mut fcmp_at = None;
            let mut cond = None;
            for j in (i + 1)..hi.min(i + 10) {
                let wj = rd32(img, j * 4);
                if fadd0_at.is_none() && wj == 0x1e21_2800 {
                    fadd0_at = Some(j);
                } else if ldr1_at.is_none()
                    && fadd0_at.is_some()
                    && (wj & 0xffc0_001f) == 0xbd40_0001
                {
                    ldr1_at = Some(j);
                }
                if fmov2_at.is_none()
                    && (wj & 0xffff_fc1f) == 0x1e27_0002
                    && (reg001 & (1 << ((wj >> 5) & 31))) != 0
                {
                    fmov2_at = Some(j);
                } else if fadd1_at.is_none()
                    && ldr1_at.is_some()
                    && fmov2_at.is_some()
                    && wj == 0x1e22_2821
                {
                    fadd1_at = Some(j);
                } else if fcmp_at.is_none() && fadd1_at.is_some() && wj == 0x1e20_2020 {
                    fcmp_at = Some(j);
                } else if fcmp_at.is_some() && (wj & 0xff00_0010) == 0x5400_0000 {
                    let c = wj & 0xf;
                    if c == 0x4 || c == 0xa {
                        cond = Some(c);
                    }
                    break;
                } else if (wj & 0x7c00_0000) == 0x1400_0000
                    || (wj & 0xfe00_0000) == 0x5400_0000
                    || (wj & 0x7e00_0000) == 0x3400_0000
                {
                    break;
                }
            }
            let Some(cond) = cond else {
                continue;
            };
            let t = targets.get_or_insert_with(|| module.function(s, Vec::new()).branch_targets());
            let site_addr = (i as i64) * 4;
            if t.contains(&site_addr) || !x8_dead_after(module, site_addr, e) {
                continue;
            }
            by_callee
                .entry(end_callee)
                .or_default()
                .push((cond, s, site_addr - s, w));
        }
    }

    let mut pairs = Vec::new();
    for items in by_callee.values() {
        let mi: Vec<_> = items.iter().copied().filter(|it| it.0 == 0x4).collect();
        let ge: Vec<_> = items.iter().copied().filter(|it| it.0 == 0xa).collect();
        if mi.len() == 1 && ge.len() == 1 && mi[0].1 != ge[0].1 {
            pairs.push((mi[0], ge[0]));
        }
    }
    if pairs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 XC3 event-completion (b.mi/b.ge) pair, found {}",
            pairs.len()
        )));
    }
    let ((_, base_fn, base_delta, base_word), (_, track_fn, track_delta, track_word)) = pairs[0];
    Ok((
        base_fn,
        Found {
            values: vec![
                ("base_delta", vec![base_delta]),
                ("base_orig", vec![base_word as i64]),
                ("track_delta", vec![track_delta]),
                ("track_orig", vec![track_word as i64]),
                ("setter_adrp", vec![adrp_off]),
                ("setter_ldr", vec![ldr_off]),
            ],
            others: vec![
                ("blocking event tracks", track_fn),
                ("Monolith interval setter", setter),
            ],
        },
    ))
}

fn event_completion_step(ctx: &mut StubCtx) -> Res<()> {
    let (Some(track), Some(setter)) = (
        ctx.other("blocking event tracks"),
        ctx.other("Monolith interval setter"),
    ) else {
        return Ok(());
    };
    let base_delta = ctx.found_get("base_delta")?[0];
    let base_orig = ctx.found_get("base_orig")?[0] as u32;
    let track_delta = ctx.found_get("track_delta")?[0];
    let track_orig = ctx.found_get("track_orig")?[0] as u32;
    let setter_adrp = ctx.found_get("setter_adrp")?[0];
    let setter_ldr = ctx.found_get("setter_ldr")?[0];
    let interval_slot = ctx.address(setter + setter_adrp, Some(setter + setter_ldr))?;
    for (site, orig) in [
        (track + track_delta, track_orig),
        (ctx.base + base_delta, base_orig),
    ] {
        ctx.site(site, &word_hex(orig))?;
        let stub = ctx.here();
        ctx.emit(orig);
        let w = asm::adrp(8, ctx.here(), interval_slot)?;
        ctx.emit(w);
        ctx.emit(ldrx(8, 8, ((interval_slot & 0xfff) / 8) as u32));
        ctx.emit(0xb9400108); // ldr w8, [x8]
        ctx.emit(0x7100051f); // cmp w8, #1
        let w = beq(ctx.here(), ctx.here() + 12)? | 1; // b.ne
        ctx.emit(w);
        ctx.emit(0x1e2c1002); // fmov s2, #0.5
        ctx.emit(0x1e220821); // fmul s1, s1, s2
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, stub)?;
        ctx.put(
            site,
            &[w],
            "event completion margin follows the native frame interval",
        );
    }
    ctx.fps_ready = true;
    Ok(())
}
