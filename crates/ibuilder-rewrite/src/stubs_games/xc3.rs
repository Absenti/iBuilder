//! Xenoblade Chronicles 3 (010074F013262000): `MATCH_STUBS` of `dm/games/010074F013262000/patches.py`.

use crate::Res;
use crate::fde::{Rel, try_got_values};
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{self, b, beq, ldrx};
use ibuilder_a64::bits::{adrp_page, rd32, sx};
use ibuilder_a64::cs;
use std::collections::{BTreeMap, BTreeSet, HashMap};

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

const RET: u32 = 0xd65f03c0;

fn adrp(w: u32, pc: i64) -> Option<(u32, i64)> {
    if (w & 0x9f00_0000) != 0x9000_0000 {
        None
    } else {
        Some((w & 31, adrp_page(w, pc)))
    }
}

fn ldr64(w: u32) -> Option<(u32, u32, i64)> {
    if (w & 0xffc0_0000) == 0xf940_0000 {
        Some((w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) * 8) as i64))
    } else {
        None
    }
}

#[derive(Clone, PartialEq)]
enum Val {
    Page(i64),
    Address(i64),
    Read(i64),
    Input,
}

fn setter_fields(module: &Image, start: i64, relocations: &Rel) -> Result<(i64, i64), MatchError> {
    let mut values: HashMap<u32, Val> = HashMap::new();
    let mut writes: Vec<(i64, Option<Val>)> = Vec::new();
    let end = module.functions[&start];
    let mut at = start;
    while at < end {
        let word = rd32(module.image, at as usize);
        let here = at;
        at += 4;
        if let Some((d, p)) = adrp(word, here) {
            values.insert(d, Val::Page(p));
            continue;
        }
        if let Some((d, n, imm)) = ldr64(word) {
            match values.get(&n) {
                Some(Val::Page(p)) => {
                    let Some(t) = relocations.get(p + imm) else {
                        return Err(MatchError(
                            "setter GOT slot has no relative relocation".into(),
                        ));
                    };
                    values.insert(d, Val::Address(t));
                }
                _ => return Err(MatchError("setter has no GOT address".into())),
            }
            continue;
        }
        if (word & 0xffc0_0000) == 0xb940_0000 {
            match values.get(&((word >> 5) & 31)) {
                Some(Val::Address(a)) if ((word >> 10) & 0xfff) == 0 => {
                    let a = *a;
                    values.insert(word & 31, Val::Read(a));
                }
                _ => {
                    return Err(MatchError(
                        "setter does not read the interval directly".into(),
                    ));
                }
            }
            continue;
        }
        if (word & 0xffc0_0000) == 0xb900_0000 {
            let base = match values.get(&((word >> 5) & 31)) {
                Some(Val::Address(a)) if ((word >> 10) & 0xfff) == 0 => *a,
                _ => {
                    return Err(MatchError(
                        "setter does not write the interval directly".into(),
                    ));
                }
            };
            let source = if (word & 31) == 0 {
                Some(Val::Input)
            } else {
                values.get(&(word & 31)).cloned()
            };
            writes.push((base, source));
            continue;
        }
        if word == RET && here == end - 4 {
            continue;
        }
        return Err(MatchError("setter contains an unreviewed operation".into()));
    }
    if writes.len() != 2
        || writes[0].1 != Some(Val::Input)
        || writes[1].1 != Some(Val::Read(writes[0].0))
    {
        return Err(MatchError("setter does not save the old interval".into()));
    }
    let (current, previous) = (writes[0].0, writes[1].0);
    if previous != current + 4 {
        return Err(MatchError(
            "previous interval is not beside the current one".into(),
        ));
    }
    Ok((current, previous))
}

fn locate_interval_setter(module: &Image) -> Result<i64, MatchError> {
    let img = module.image;
    let mut fns: Vec<(i64, i64)> = module.function_list.clone();
    fns.sort_unstable_by_key(|&(s, _)| s);
    let mut cands = Vec::new();
    for (s, e) in fns {
        if e - s != 32 {
            continue;
        }
        let base = s as usize;
        if rd32(img, base + 28) == RET
            && (rd32(img, base + 16) & 0xffc0_0000) == 0xb940_0000
            && (rd32(img, base + 20) & 0xffc0_001f) == 0xb900_0000
            && (rd32(img, base + 24) & 0xffc0_0000) == 0xb900_0000
        {
            let mut adrps = 0;
            let mut ldrs = 0;
            for k in 0..4 {
                let w = rd32(img, base + k * 4);
                if adrp(w, s + (k * 4) as i64).is_some() {
                    adrps += 1;
                }
                if ldr64(w).is_some() {
                    ldrs += 1;
                }
            }
            if adrps == 2 && ldrs == 2 {
                cands.push(s);
            }
        }
    }
    let relocs = if cands.is_empty() {
        Rel::default()
    } else {
        try_got_values(img).map_err(MatchError)?
    };
    let mut hits = Vec::new();
    for s in cands {
        if setter_fields(module, s, &relocs).is_ok() {
            hits.push(s);
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Monolith interval setter, found {}",
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn setter_current_got_offsets(module: &Image, setter: i64) -> Result<(i64, i64), MatchError> {
    let img = module.image;
    let mut pages: HashMap<u32, i64> = HashMap::new();
    let end = module.functions[&setter];
    let mut at = setter;
    while at < end {
        let w = rd32(img, at as usize);
        if let Some((rd, _)) = adrp(w, at) {
            pages.insert(rd, at - setter);
            at += 4;
            continue;
        }
        if let Some((rt, rn, _)) = ldr64(w)
            && let Some(&adrp_off) = pages.get(&rn)
        {
            let mut at2 = at + 4;
            while at2 < end {
                let w2 = rd32(img, at2 as usize);
                if (w2 & 0xffc0_001f) == 0xb900_0000 && ((w2 >> 5) & 31) == rt {
                    return Ok((adrp_off, at - setter));
                }
                at2 += 4;
            }
        }
        at += 4;
    }
    Err(MatchError(format!(
        "Monolith setter {setter:#x}: cannot resolve current GOT adrp/ldr offsets"
    )))
}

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
    let setter = locate_interval_setter(module)?;
    let (adrp_off, ldr_off) = setter_current_got_offsets(module, setter)?;
    let img = module.image;
    let mut fns: Vec<(i64, i64)> = module.function_list.clone();
    fns.sort_unstable_by_key(|&(s, _)| s);

    let mut by_callee: BTreeMap<i64, Vec<(u32, i64, i64, u32)>> = BTreeMap::new();
    for (s, e) in fns {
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
