//! Fire Emblem Fortune's Weave (04007EF01F8AE000): `MATCH_STUBS` of `dm/games/04007EF01F8AE000/patches.py` (image-anchored `locate` rule).

use crate::Res;
use crate::fde::got_values;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::b;
use std::collections::BTreeSet;

pub static PORT: GamePort = GamePort {
    profile: "04007EF01F8AE000",
    digest: "372b65ccd048d176",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: patch_cloth_solver,
            find: None,
            locate: Some(locate_cloth_solver),
        }],
    )],
};

const CLOTH_LAMBDA_RTTI: &[u8] =
    b"\0NSt3__110__function6__funcIZN3wld11ClothModuleC1ERNS2_6ObjectERNS2_19ClothColliderModuleERNS2_15ClothWindModuleEE3$_0FvvEEE\0";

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

fn adrp(w: u32, pc: i64) -> Option<(u32, i64)> {
    if (w & 0x9f000000) != 0x90000000 {
        return None;
    }
    let imm = ((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) as i64;
    Some((w & 31, (pc & !0xfff) + (signed(imm, 21) << 12)))
}

fn branch_target(w: u32, pc: i64, link: bool) -> Option<i64> {
    let op = if link { 0x94000000 } else { 0x14000000 };
    if (w & 0xfc000000) != op {
        return None;
    }
    Some(pc + signed((w & 0x3ffffff) as i64, 26) * 4)
}

fn resolve_adrp_ldr_x(img: &[u8], end_pc: i64, start_pc: i64, reg: u32) -> Option<i64> {
    let lo_pc = start_pc.max(end_pc - 36);
    let mut pc = end_pc - 4;
    while pc >= lo_pc {
        let w = u32_at(img, pc)?;
        if (w & 0xffc0001f) == (0xf9400000 | reg) {
            let base = (w >> 5) & 31;
            let lo = (((w >> 10) & 0xfff) as i64) * 8;
            let lo_p = start_pc.max(pc - 36);
            let mut p = pc - 4;
            while p >= lo_p {
                if let Some((rd, page)) = adrp(u32_at(img, p)?, p)
                    && rd == base
                {
                    return Some(page + lo);
                }
                p -= 4;
            }
            return None;
        }
        pc -= 4;
    }
    None
}

fn locate_cloth_lambda(module: &Image) -> Result<(i64, i64, u32, u32, i64, i64), MatchError> {
    let img = module.image;
    let te = (module.text_end.max(0) as usize).min(img.len());
    let Some(rel_pos) = img[te..]
        .windows(CLOTH_LAMBDA_RTTI.len())
        .position(|w| w == CLOTH_LAMBDA_RTTI)
    else {
        return Err(MatchError(
            "expected unique wld::ClothModule update lambda RTTI string".into(),
        ));
    };
    let pos = te + rel_pos;
    if img[pos + 1..]
        .windows(CLOTH_LAMBDA_RTTI.len())
        .any(|w| w == CLOTH_LAMBDA_RTTI)
    {
        return Err(MatchError(
            "expected unique wld::ClothModule update lambda RTTI string".into(),
        ));
    }
    let name_off = pos as i64 + 1;

    let rel = got_values(img);
    let ti_hits: Vec<i64> = rel
        .iter()
        .filter_map(|(slot, target)| (target == name_off && slot >= 8).then_some(slot - 8))
        .collect();
    if ti_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ClothModule lambda typeinfo, found {}",
            ti_hits.len()
        )));
    }
    let ti_off = ti_hits[0];

    let vt_hits: Vec<i64> = rel
        .iter()
        .filter_map(|(slot, target)| (target == ti_off && slot >= 8).then_some(slot - 8))
        .collect();
    if vt_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ClothModule lambda vtable, found {}",
            vt_hits.len()
        )));
    }
    let vt_off = vt_hits[0];

    let Some(lambda_start) = rel.get(vt_off + 0x40) else {
        return Err(MatchError(
            "ClothModule lambda operator() is not a verified unwind function".into(),
        ));
    };
    let Some(&lambda_end) = module.functions.get(&lambda_start) else {
        return Err(MatchError(
            "ClothModule lambda operator() is not a verified unwind function".into(),
        ));
    };

    let mut hits = Vec::new();
    let mut pc = lambda_start;
    while pc < lambda_end - 4 {
        if let (Some(w), Some(nxt)) = (u32_at(img, pc), u32_at(img, pc + 4))
            && (w & 0xfffffc1f) == 0xbd409c00
            && let Some(upd) = branch_target(nxt, pc + 4, false)
            && module.functions.contains_key(&upd)
        {
            let reg = (w >> 5) & 31;
            if let Some(mgr) = resolve_adrp_ldr_x(img, pc, lambda_start, reg) {
                hits.push((pc, reg, w, upd, mgr));
            }
        }
        pc += 4;
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Clock3.speed_scale tail-call in ClothModule lambda, found {}",
            hits.len()
        )));
    }
    let (ldr_pc, reg, ldr_word, update_start, time_mgr) = hits[0];
    if module
        .function(lambda_start, Vec::new())
        .branch_targets()
        .contains(&ldr_pc)
    {
        return Err(MatchError(
            "branch targets ClothModule lambda speed_scale load".into(),
        ));
    }
    Ok((lambda_start, ldr_pc, reg, ldr_word, update_start, time_mgr))
}

fn locate_cloth_solver(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let (lambda_start, ldr_pc, reg, ldr_word, update_start, _) = locate_cloth_lambda(module)?;
    let update_end = module.functions[&update_start];

    // Cloth update scales [x19, #0x18] by s8 (`fmul s0, s8, s0`) before calling the Verlet solver.
    let mut solver_targets = BTreeSet::new();
    let mut pc = update_start;
    while pc < update_end {
        if let Some(w) = u32_at(img, pc)
            && let Some(tgt) = branch_target(w, pc, true)
            && module.functions.contains_key(&tgt)
        {
            let mut p = update_start.max(pc - 24);
            let mut has_mul = false;
            while p < pc {
                if u32_at(img, p) == Some(0x1e200900) {
                    has_mul = true;
                    break;
                }
                p += 4;
            }
            if has_mul {
                solver_targets.insert(tgt);
            }
        }
        pc += 4;
    }
    if solver_targets.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ClothModule Verlet solver callee, found {}",
            solver_targets.len()
        )));
    }
    let solver_start = solver_targets.into_iter().next().unwrap();
    let solver_end = module.functions[&solver_start];

    // Verify s14 = 1.0f, step clamp s3 = min(s0, 1.0f), and stack spill `str q3, [sp, #r_slot]`.
    let mut clamp_hits = Vec::new();
    let mut has_one = false;
    let mut pc = solver_start;
    while pc < solver_end - 12 {
        if let (Some(w0), Some(w1)) = (u32_at(img, pc), u32_at(img, pc + 4)) {
            if w0 == 0x1e2e100e {
                has_one = true;
            }
            if (w0, w1) == (0x1e2e2000, 0x1e20cdc3) {
                let mut qpc = pc + 8;
                let qlim = solver_end.min(pc + 24);
                while qpc < qlim {
                    if let Some(qw) = u32_at(img, qpc)
                        && (qw & 0xffc003ff) == 0x3d8003e3
                    {
                        clamp_hits.push((((qw >> 10) & 0xfff) as i64) * 16);
                        break;
                    }
                    qpc += 4;
                }
            }
        }
        pc += 4;
    }
    if !has_one || clamp_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Verlet step clamp spill in solver {solver_start:#x}, found {}",
            clamp_hits.len()
        )));
    }
    let r_slot = clamp_hits[0];
    if r_slot % 16 != 0 || r_slot >= 0x4000 {
        return Err(MatchError(format!(
            "unexpected Verlet step stack slot {r_slot:#x}"
        )));
    }

    // Site 1 (damping `1 - d`) & Site 2 (gravity `g * (-1/60)`), anchored by -1/60.0f (0xbc888889).
    let mut dg_hits = Vec::new();
    let mut pc = solver_start;
    while pc < solver_end - 0x28 {
        if let (Some(w0), Some(w1)) = (u32_at(img, pc), u32_at(img, pc + 4))
            && (w0 & 0xffffffe0) == 0x52911120
            && (w1 & 0xffffffe0) == 0x72b79100
            && (w0 & 31) == (w1 & 31)
        {
            let greg = w0 & 31;
            if let (Some(b0), Some(b1), Some(b2), Some(b3), Some(b4), Some(b5)) = (
                u32_at(img, pc + 0x10),
                u32_at(img, pc + 0x14),
                u32_at(img, pc + 0x18),
                u32_at(img, pc + 0x1c),
                u32_at(img, pc + 0x20),
                u32_at(img, pc + 0x24),
            ) && (b0, b1, b2, b3, b4, b5)
                == (
                    0x1e2239c2,
                    0x4e23d403,
                    0x4e24d400,
                    0x1e270004 | (greg << 5),
                    0x1e240821,
                    0x6f00e404,
                )
            {
                dg_hits.push((pc + 0x10, pc + 0x20));
            }
        }
        pc += 4;
    }
    if dg_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Verlet damping/gravity block in solver {solver_start:#x}, found {}",
            dg_hits.len()
        )));
    }
    let (damp_pc, grav_pc) = dg_hits[0];

    // Site 3 (wind add) & Site 4 (inertia `* r`), anchored by `ldr q1, [sp, #r_slot]; fmul v1.4s, v2.4s, v1.s[0]`.
    let ldr_q1_r = 0x3dc003e1 | (((r_slot / 16) as u32) << 10);
    let mut wi_hits = Vec::new();
    let mut pc = solver_start + 8;
    while pc < solver_end - 8 {
        if let (Some(w_wind), Some(w_ldpos), Some(w_ldr), Some(w_fmul), Some(w_fadd)) = (
            u32_at(img, pc - 8),
            u32_at(img, pc - 4),
            u32_at(img, pc),
            u32_at(img, pc + 4),
            u32_at(img, pc + 8),
        ) && w_wind == 0x4e20d442
            && (w_ldpos & 0xffc0001f) == 0x3dc00000
            && w_ldr == ldr_q1_r
            && w_fmul == 0x4f819041
            && w_fadd == 0x4e21d400
        {
            wi_hits.push((pc - 8, pc + 4));
        }
        pc += 4;
    }
    if wi_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Verlet wind/inertia sequence in solver {solver_start:#x}, found {}",
            wi_hits.len()
        )));
    }
    let (wind_pc, inertia_pc) = wi_hits[0];

    // Site 5 (stiffness restoration `lerp(dir, rest_dir, s5)`).
    let mut stiff_hits = Vec::new();
    let mut pc = inertia_pc + 4;
    while pc < solver_end - 8 {
        if let (Some(w0), Some(w1), Some(w2)) =
            (u32_at(img, pc), u32_at(img, pc + 4), u32_at(img, pc + 8))
            && (w0, w1, w2) == (0x1e2539c2, 0x4f859081, 0x4f829000)
        {
            stiff_hits.push(pc);
        }
        pc += 4;
    }
    if stiff_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Verlet stiffness lerp in solver {solver_start:#x}, found {}",
            stiff_hits.len()
        )));
    }
    let stiff_pc = stiff_hits[0];

    let targets = module.function(solver_start, Vec::new()).branch_targets();
    if [damp_pc, grav_pc, wind_pc, inertia_pc, stiff_pc]
        .iter()
        .any(|t| targets.contains(t))
    {
        return Err(MatchError(format!(
            "branch targets a patched Verlet solver instruction in {solver_start:#x}"
        )));
    }

    Ok((
        lambda_start,
        Found {
            values: vec![
                ("lambda_delta", vec![ldr_pc - lambda_start]),
                ("lambda_reg", vec![reg as i64]),
                ("lambda_orig", vec![ldr_word as i64]),
                ("r_slot", vec![r_slot]),
                ("damp_delta", vec![damp_pc - solver_start]),
                ("grav_delta", vec![grav_pc - solver_start]),
                ("wind_delta", vec![wind_pc - solver_start]),
                ("inertia_delta", vec![inertia_pc - solver_start]),
                ("stiff_delta", vec![stiff_pc - solver_start]),
            ],
            others: vec![("cloth solver", solver_start)],
        },
    ))
}

fn patch_cloth_solver(ctx: &mut StubCtx) -> Res<()> {
    let Some(solver) = ctx.other("cloth solver") else {
        return Ok(());
    };
    let lambda_delta = ctx.found_get("lambda_delta")?[0];
    let lambda_reg = ctx.found_get("lambda_reg")?[0] as u32;
    let lambda_orig = word_hex(ctx.found_get("lambda_orig")?[0] as u32);
    let r_slot = ctx.found_get("r_slot")?[0];
    let damp_delta = ctx.found_get("damp_delta")?[0];
    let grav_delta = ctx.found_get("grav_delta")?[0];
    let wind_delta = ctx.found_get("wind_delta")?[0];
    let inertia_delta = ctx.found_get("inertia_delta")?[0];
    let stiff_delta = ctx.found_get("stiff_delta")?[0];

    let slot_imm = ((r_slot / 4) as u32) << 10;
    let ldr_s2_r = 0xbd4003e2 | slot_imm;
    let ldr_s4_r = 0xbd4003e4 | slot_imm;
    let ldr_s6_r = 0xbd4003e6 | slot_imm;
    let ldr_s1_r = 0xbd4003e1 | slot_imm;

    // 1. wld::ClothModule update lambda: pass r = Clock3.step (+0xa0) * 0.5f.
    let s0_site = ctx.base + lambda_delta;
    ctx.site(s0_site, &lambda_orig)?;
    let s0 = ctx.here();
    ctx.emit(0xbd40a000 | (lambda_reg << 5)); // ldr s0, [xR, #0xa0] (Clock3.step)
    ctx.emit(0x1e2c1001); // fmov s1, #0.5
    ctx.emit(0x1e210800); // fmul s0, s0, s1
    let w = b(ctx.here(), s0_site + 4)?;
    ctx.emit(w);
    let w = b(s0_site, s0)?;
    ctx.put(
        s0_site,
        &[w],
        "cloth update: step by Clock3.step * 0.5f instead of Clock3.speed_scale",
    );

    // 2. Verlet damping: keep = 1.0 - d * r (fmsub: s14 - s2 * s6; s6 is dead here while q4 holds live pos).
    let s1_site = solver + damp_delta;
    ctx.site(s1_site, "c239221e")?; // fsub s2, s14, s2
    let s1 = ctx.here();
    ctx.emit(ldr_s6_r); // ldr s6, [sp, #r_slot]
    ctx.emit(0x1f06b842); // fmsub s2, s2, s6, s14 (1.0 - d * r)
    let w = b(ctx.here(), s1_site + 4)?;
    ctx.emit(w);
    let w = b(s1_site, s1)?;
    ctx.put(
        s1_site,
        &[w],
        "cloth Verlet damping: scale linear damping 1.0 - d * r",
    );

    // 3. Verlet gravity: scale per-30Hz-tick gravity by r^2 (s4 is overwritten by movi v4 next).
    let s2_site = solver + grav_delta;
    ctx.site(s2_site, "2108241e")?; // fmul s1, s1, s4
    let s2 = ctx.here();
    ctx.emit(0x1e240821); // fmul s1, s1, s4
    ctx.emit(ldr_s4_r); // ldr s4, [sp, #r_slot]
    ctx.emit(0x1e240884); // fmul s4, s4, s4
    ctx.emit(0x1e240821); // fmul s1, s1, s4
    let w = b(ctx.here(), s2_site + 4)?;
    ctx.emit(w);
    let w = b(s2_site, s2)?;
    ctx.put(
        s2_site,
        &[w],
        "cloth Verlet gravity: scale acceleration term by r^2",
    );

    // 4. Verlet wind: v2 += wind * r^2 (v1 is overwritten by ldr q1, [sp, #r_slot] two instructions later).
    let s3_site = solver + wind_delta;
    ctx.site(s3_site, "42d4204e")?; // fadd v2.4s, v2.4s, v0.4s
    let s3 = ctx.here();
    ctx.emit(ldr_s1_r); // ldr s1, [sp, #r_slot]
    ctx.emit(0x1e210821); // fmul s1, s1, s1
    ctx.emit(0x4f811002); // fmla v2.4s, v0.4s, v1.s[0]
    let w = b(ctx.here(), s3_site + 4)?;
    ctx.emit(w);
    let w = b(s3_site, s3)?;
    ctx.put(
        s3_site,
        &[w],
        "cloth Verlet wind: scale acceleration term by r^2",
    );

    // 5. Verlet inertia: preserve (pos - prev_pos) without multiplying a second time by r.
    let s4_site = solver + inertia_delta;
    ctx.site(s4_site, "4190814f")?; // fmul v1.4s, v2.4s, v1.s[0]
    ctx.put(
        s4_site,
        &[0x4ea21c41],
        "cloth Verlet inertia: mov v1.16b, v2.16b (preserve velocity step)",
    );

    // 6. Stiffness restoration: scale spring factor s5 by r^2 so restoring frequency and static droop stay invariant.
    let s5_site = solver + stiff_delta;
    ctx.site(s5_site, "c239251e")?; // fsub s2, s14, s5
    let s5 = ctx.here();
    ctx.emit(ldr_s2_r); // ldr s2, [sp, #r_slot]
    ctx.emit(0x1e220842); // fmul s2, s2, s2
    ctx.emit(0x1e2208a5); // fmul s5, s5, s2
    ctx.emit(0x1e2539c2); // fsub s2, s14, s5
    let w = b(ctx.here(), s5_site + 4)?;
    ctx.emit(w);
    let w = b(s5_site, s5)?;
    ctx.put(
        s5_site,
        &[w],
        "cloth Verlet stiffness: scale restoration factor by r^2",
    );
    Ok(())
}
