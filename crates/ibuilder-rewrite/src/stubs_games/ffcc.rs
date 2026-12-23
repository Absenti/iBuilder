//! Final Fantasy Crystal Chronicles Remastered Edition (0100CE4010AAC000): `MATCH_STUBS` of `dm/games/0100CE4010AAC000/patches.py`.

use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, addi, b, beq, bl, cbnzw, ldp, ldp_post, stp, stp_pre};
use ibuilder_a64::bits::{rd32, sx};
use std::collections::HashSet;

pub static PORT: GamePort = GamePort {
    profile: "0100CE4010AAC000",
    digest: "5376691f4e512eb6",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: correct_timing,
            find: None,
            locate: Some(locate_cflat_timing),
        }],
    )],
};

const RET: u32 = 0xd65f03c0;

fn b_or_bl(w: u32, pc: i64) -> Option<(i64, bool)> {
    let op = w & 0xfc00_0000;
    if op != 0x1400_0000 && op != 0x9400_0000 {
        return None;
    }
    Some((pc + (sx(w & 0x03ff_ffff, 26) << 2), op == 0x9400_0000))
}

fn scan_words(img: &[u8], text_end: i64, pat: &[u32]) -> Vec<i64> {
    let mut needle = Vec::with_capacity(pat.len() * 4);
    for &w in pat {
        needle.extend_from_slice(&w.to_le_bytes());
    }
    let hi = (text_end as usize).min(img.len());
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + needle.len() <= hi {
        if let Some(rel) = img[pos..hi].windows(needle.len()).position(|w| w == needle) {
            let at = pos + rel;
            if at.is_multiple_of(4) {
                out.push(at as i64);
                pos = at + 4;
            } else {
                pos = at + (4 - (at % 4));
            }
        } else {
            break;
        }
    }
    out
}

fn locate_cflat_timing(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();
    let fn_of = |addr: i64| -> Option<(i64, i64)> {
        let i = starts.partition_point(|&s| s <= addr);
        if i == 0 {
            return None;
        }
        let s = starts[i - 1];
        let e = *module.functions.get(&s)?;
        (s <= addr && addr < e).then_some((s, e))
    };

    // 1. PadController.UpdatePad -> unique wrapper `b UpdatePad` -> caller CFlatEngine.Update +0xac (`ldr x0,[x19,#0x50]`).
    let pad_tails = scan_words(
        img,
        text_end,
        &[
            0xb900_017f,
            0x2a08_0148,
            0xb900_0128,
            0x3940_b268,
            0x34ff_fe28,
            0xf900_1274,
        ],
    );
    let Some((pad_s, _)) = (pad_tails.len() == 1)
        .then(|| fn_of(pad_tails[0]))
        .flatten()
    else {
        return Err(MatchError(format!(
            "expected 1 PadController.UpdatePad tail, found {}",
            pad_tails.len()
        )));
    };

    let mut pad_targets = HashSet::new();
    pad_targets.insert(pad_s);
    let mut p = 0i64.max(pad_s - 0x40);
    while p < pad_s {
        if let Some((tgt, false)) = b_or_bl(rd32(img, p as usize), p)
            && tgt == pad_s
        {
            pad_targets.insert(p);
        }
        p += 4;
    }

    let mut upd_cands = Vec::new();
    let n_words = (text_end.min(img.len() as i64) / 4) as usize;
    for i in 0..n_words {
        let pc = (i as i64) * 4;
        let w = rd32(img, i * 4);
        if let Some((tgt, true)) = b_or_bl(w, pc)
            && pad_targets.contains(&tgt)
            && let Some((u_s, _)) = fn_of(pc)
            && pc - 8 >= u_s
            && rd32(img, (pc - 8) as usize) == 0xf940_2a60
            && rd32(img, (pc - 4) as usize) == 0xaa1f_03e1
        {
            upd_cands.push((u_s, pc - 8));
        }
    }
    if upd_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 CFlatEngine.Update caller of UpdatePad, found {}",
            upd_cands.len()
        )));
    }
    let (upd_s, pad_load) = upd_cands[0];
    let upd_pro = rd32(img, upd_s as usize);
    if word_hex(upd_pro) != "f44fbea9" {
        return Err(MatchError(format!(
            "unexpected CFlatEngine.Update prologue {}",
            word_hex(upd_pro)
        )));
    }

    // 2. CFlatEngine.LateUpdate: unique frame-counter subtraction tail.
    let late_hits = scan_words(
        img,
        text_end,
        &[
            0x7100_013f,
            0x1a88_b548,
            0x121f_7908,
            0x4b08_0128,
            0xb900_f268,
            0x3942_2268,
        ],
    );
    let Some((late_s, _)) = (late_hits.len() == 1)
        .then(|| fn_of(late_hits[0]))
        .flatten()
    else {
        return Err(MatchError(format!(
            "expected 1 CFlatEngine.LateUpdate tail, found {}",
            late_hits.len()
        )));
    };
    let late_pro = rd32(img, late_s as usize);
    if word_hex(late_pro) != "f657bda9" {
        return Err(MatchError(format!(
            "unexpected CFlatEngine.LateUpdate prologue {}",
            word_hex(late_pro)
        )));
    }

    // 3. Unity TimeManager frame update: unique frame-count header + Time.captureFramerate load.
    let tmu_hits = scan_words(
        img,
        text_end,
        &[
            0x2958_a408,
            0x1100_0508,
            0xb900_c408,
            0x1100_0528,
            0xb900_c808,
        ],
    );
    let Some((tmu_s, tmu_e)) = (tmu_hits.len() == 1).then(|| fn_of(tmu_hits[0])).flatten() else {
        return Err(MatchError(format!(
            "expected 1 Unity TimeManager frame update, found {}",
            tmu_hits.len()
        )));
    };
    let mut clock_hits = Vec::new();
    let mut q = tmu_s;
    while q < tmu_e - 16 {
        if (
            rd32(img, q as usize),
            rd32(img, (q + 4) as usize),
            rd32(img, (q + 8) as usize),
            rd32(img, (q + 12) as usize),
        ) == (0xb940_d268, 0x7100_051f, 0xfd00_3a61, 0xbd00_7e62)
        {
            clock_hits.push(q);
        }
        q += 4;
    }
    if clock_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Time.captureFramerate check in TimeManager update, found {}",
            clock_hits.len()
        )));
    }
    let clock_at = clock_hits[0];

    // 4. Unity GetTimeManager: unique 24-byte manager getter (`mov w0, #7; bl GetManager`).
    let mut tmg_hits = Vec::new();
    for &(s, e) in &module.function_list {
        if e - s == 24
            && rd32(img, s as usize) == 0xa9bf_7bfd
            && rd32(img, (s + 4) as usize) == 0x9100_03fd
            && rd32(img, (s + 8) as usize) == 0x3200_0be0
            && matches!(
                b_or_bl(rd32(img, (s + 12) as usize), s + 12),
                Some((_, true))
            )
            && rd32(img, (s + 16) as usize) == 0xa8c1_7bfd
            && rd32(img, (s + 20) as usize) == 0xd65f_03c0
        {
            tmg_hits.push(s);
        }
    }
    if tmg_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Unity GetTimeManager getter, found {}",
            tmg_hits.len()
        )));
    }
    let tmg_s = tmg_hits[0];

    Ok((
        upd_s,
        Found {
            values: vec![
                ("clock_off", vec![clock_at - tmu_s]),
                ("pad_off", vec![pad_load - upd_s]),
                ("upd_pro", vec![upd_pro as i64]),
                ("late_pro", vec![late_pro as i64]),
            ],
            others: vec![
                ("PadController.UpdatePad", pad_s),
                ("CFlatEngine.LateUpdate", late_s),
                ("Unity TimeManager frame update", tmu_s),
                ("Unity GetTimeManager", tmg_s),
            ],
        },
    ))
}

fn load_target(ctx: &mut StubCtx, target: i64) -> Res<()> {
    let w = asm::adrp(16, ctx.here(), target)?;
    ctx.emit(w);
    ctx.emit(0xb9400210 | ((((target & 0xfff) / 4) as u32) << 10)); // ldr w16,[x16,#lo]
    ctx.emit(0x7100f21f); // cmp w16,#60
    Ok(())
}

fn correct_timing(ctx: &mut StubCtx) -> Res<()> {
    if ctx.others.iter().any(|(_, o)| o.is_none()) {
        return Ok(());
    }
    let Some(target) = ctx.unity_target else {
        return Ok(());
    };
    let clock_off = ctx.found_get("clock_off")?[0];
    let pad_off = ctx.found_get("pad_off")?[0];
    let upd_pro = ctx.found_get("upd_pro")?[0] as u32;
    let late_pro = ctx.found_get("late_pro")?[0] as u32;
    let clock = ctx
        .other("Unity TimeManager frame update")
        .ok_or_else(|| Fail::new("KeyError: 'Unity TimeManager frame update'"))?
        + clock_off;
    let update = ctx.base;
    let late_update = ctx
        .other("CFlatEngine.LateUpdate")
        .ok_or_else(|| Fail::new("KeyError: 'CFlatEngine.LateUpdate'"))?;
    let get_tm = ctx
        .other("Unity GetTimeManager")
        .ok_or_else(|| Fail::new("KeyError: 'Unity GetTimeManager'"))?;

    ctx.site(clock, "68d240b9")?;
    ctx.site(update, &word_hex(upd_pro))?;
    ctx.site(update + pad_off, "602a40f9")?;
    ctx.site(late_update, &word_hex(late_pro))?;

    let capture = ctx.here();
    ctx.emit(0xb940d268);
    load_target(ctx, target)?;
    ctx.emit(0x1a8803e8);
    let w = b(ctx.here(), clock + 4)?;
    ctx.emit(w);
    let w = b(clock, capture)?;
    ctx.put(clock, &[w], "Use elapsed time in Unity at 60 fps");

    let tick = ctx.here();
    ctx.emit(stp_pre(29, 30, 31, -16));
    ctx.emit(addi(29, 31, 0, 0));
    let w = bl(ctx.here(), get_tm)?;
    ctx.emit(w);
    for word in [
        0xfd403800u32,
        0xbd407c01,
        0x1e22c021,
        0x1e613801,
        0x1e67d002,
        0x1e620800,
        0x1e620821,
        0x9e700008,
        0x9e700029,
        0xeb09011f,
        0x1a9fd7e0,
        ldp_post(29, 30, 31, 16),
        RET,
    ] {
        ctx.emit(word);
    }

    let clear_pad_edges = ctx.here();
    for word in [
        0xf9402810u32,
        0xb40000f0,
        0xf9401210,
        0xb40000b0,
        0xb900161f,
        0xf900121f,
        0xb9002a1f,
        0xf9001a1f,
        RET,
    ] {
        ctx.emit(word);
    }

    for (site, prologue, name) in [
        (update, stp_pre(20, 19, 31, -32), "CFlatEngine.Update"),
        (
            late_update,
            stp_pre(22, 21, 31, -48),
            "CFlatEngine.LateUpdate",
        ),
    ] {
        let start = ctx.here();
        load_target(ctx, target)?;
        let branch = ctx.here();
        let run = branch + 10 * 4;
        let w = beq(branch, run)? ^ 1;
        ctx.emit(w);
        ctx.emit(stp_pre(0, 1, 31, -32));
        ctx.emit(stp(29, 30, 31, 16));
        ctx.emit(addi(29, 31, 16, 0));
        let w = bl(ctx.here(), tick)?;
        ctx.emit(w);
        ctx.emit(0x2a0003f0);
        ctx.emit(ldp(29, 30, 31, 16));
        ctx.emit(ldp_post(0, 1, 31, 32));
        let w = cbnzw(16, ctx.here(), run)?;
        ctx.emit(w);
        if site == update {
            let w = b(ctx.here(), clear_pad_edges)?;
            ctx.emit(w);
        } else {
            ctx.emit(RET);
        }
        if ctx.here() != run {
            return Err(Fail::new("AssertionError"));
        }
        ctx.emit(prologue);
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            &format!("{name}: run at 30 Hz while Unity renders at 60 fps"),
        );
    }
    ctx.fps_ready = true;
    Ok(())
}
