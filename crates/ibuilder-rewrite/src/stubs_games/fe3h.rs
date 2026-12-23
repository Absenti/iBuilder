//! Fire Emblem: Three Houses (010055D009F78000): `MATCH_STUBS` of `dm/games/010055D009F78000/patches.py` (image-anchored `locate` rule).

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm;

pub static PORT: GamePort = GamePort {
    profile: "010055D009F78000",
    digest: "23f903291a257c1c",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: patch_render_thread_wait,
            find: None,
            locate: Some(locate_render_thread_wait),
        }],
    )],
};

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

fn locate_render_thread_wait(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let limit = (module.text_end.max(0) as usize).min(img.len()) as i64;
    let mut wait_hits = Vec::new();
    let mut off = 0i64;
    while off < limit - 20 {
        if let (Some(w0), Some(w1), Some(w2), Some(w3), Some(w4)) = (
            u32_at(img, off),
            u32_at(img, off + 4),
            u32_at(img, off + 8),
            u32_at(img, off + 12),
            u32_at(img, off + 16),
        ) {
            // fmov s1, #1.0; fdiv s0, s1, s0; adrp xR, page; ldr sK, [xR, #imm]; fmul s0, s0, sK
            if w0 == 0x1e2e1001 && w1 == 0x1e201820 && (w2 & 0x9f000000) == 0x90000000 {
                let rd = w2 & 0x1f;
                if (w3 & 0xffc003e0) == (0xbd400000 | (rd << 5)) {
                    let sreg = w3 & 0x1f;
                    if w4 == (0x1e200800 | (sreg << 16)) {
                        let imm = ((((w2 >> 5) & 0x7ffff) << 2) | ((w2 >> 29) & 3)) as i64;
                        let page = ((off + 8) & !0xfff) + (signed(imm, 21) << 12);
                        let target = page + (((w3 >> 10) & 0xfff) as i64) * 4;
                        if target >= module.text_end
                            && target + 4 <= img.len() as i64
                            && let Some(bits) = u32_at(img, target)
                            && f32::from_bits(bits) == 1000.0
                        {
                            wait_hits.push((off, rd, sreg, target, w3));
                        }
                    }
                }
            }
        }
        off += 4;
    }
    if wait_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 render-thread wait-timeout site, found {}",
            wait_hits.len()
        )));
    }
    let (wait_off, rd, sreg, target, ldr_s) = wait_hits[0];
    let fns: Vec<i64> = module
        .functions
        .iter()
        .filter_map(|(&s, &e)| (s <= wait_off && wait_off < e).then_some(s))
        .collect();
    if fns.len() != 1 {
        return Err(MatchError(format!(
            "render-thread wait-timeout at {wait_off:#x} has no unique FDE"
        )));
    }
    let fn_start = fns[0];
    let fn_end = module.functions[&fn_start];
    if wait_off + 16 > fn_end {
        return Err(MatchError(format!(
            "render-thread wait-timeout leaves FDE at {wait_off:#x}"
        )));
    }
    let targets = module.function(fn_start, Vec::new()).branch_targets();
    if [wait_off + 4, wait_off + 8, wait_off + 12]
        .iter()
        .any(|t| targets.contains(t))
    {
        return Err(MatchError(format!(
            "branch targets interior of wait-timeout reorder at {wait_off:#x}"
        )));
    }

    // Scan the same function for forced interval 2: orr wA, wB, wA; ...; cmp wA, #0; mov wA, #2; csel w3, wC, wA, eq
    let mut forced_hits = Vec::new();
    let mut pos = fn_start;
    while pos < fn_end - 20 {
        if let (Some(wa), Some(wc), Some(wd), Some(we)) = (
            u32_at(img, pos),
            u32_at(img, pos + 8),
            u32_at(img, pos + 12),
            u32_at(img, pos + 16),
        ) && (wa & 0xffe0fc00) == 0x2a000000
        {
            let reg_a = wa & 0x1f;
            if ((wa >> 16) & 0x1f) == reg_a
                && wc == (0x7100001f | (reg_a << 5))
                && wd == (0x321f03e0 | reg_a)
                && (we & 0xffe0fc00) == 0x1a800000
                && (we & 0x1f) == 3
                && ((we >> 16) & 0x1f) == reg_a
            {
                forced_hits.push((pos, wa, reg_a));
            }
        }
        pos += 4;
    }
    if forced_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 forced-interval flag in render thread {fn_start:#x}, found {}",
            forced_hits.len()
        )));
    }
    let (forced_off, forced_old, reg_a) = forced_hits[0];
    let wait_orig: Vec<i64> = (0..4)
        .map(|i| u32_at(img, wait_off + i * 4).unwrap() as i64)
        .collect();

    Ok((
        fn_start,
        Found {
            values: vec![
                ("wait_delta", vec![wait_off - fn_start]),
                ("target_delta", vec![target - fn_start]),
                ("rd", vec![rd as i64]),
                ("sreg", vec![sreg as i64]),
                ("ldr_s", vec![ldr_s as i64]),
                ("wait_orig", wait_orig),
                ("forced_delta", vec![forced_off - fn_start]),
                ("forced_old", vec![forced_old as i64]),
                ("reg_a", vec![reg_a as i64]),
            ],
            others: Vec::new(),
        },
    ))
}

fn patch_render_thread_wait(ctx: &mut StubCtx) -> Res<()> {
    let wait_delta = ctx.found_get("wait_delta")?[0];
    let target_delta = ctx.found_get("target_delta")?[0];
    let rd = ctx.found_get("rd")?[0] as u32;
    let sreg = ctx.found_get("sreg")?[0] as u32;
    let ldr_s = ctx.found_get("ldr_s")?[0] as u32;
    let wait_orig: Vec<u32> = ctx
        .found_get("wait_orig")?
        .iter()
        .map(|&w| w as u32)
        .collect();
    let forced_delta = ctx.found_get("forced_delta")?[0];
    let forced_old = ctx.found_get("forced_old")?[0] as u32;
    let reg_a = ctx.found_get("reg_a")?[0] as u32;

    let wait_off = ctx.base + wait_delta;
    let forced_off = ctx.base + forced_delta;
    for (i, w) in wait_orig.into_iter().enumerate() {
        ctx.site(wait_off + i as i64 * 4, &word_hex(w))?;
    }
    ctx.site(forced_off, &word_hex(forced_old))?;

    let w_adrp = asm::adrp(rd, wait_off, ctx.base + target_delta)?;
    ctx.put(
        wait_off,
        &[w_adrp],
        "render thread wait timeout: fmov s1,#1.0 → adrp page(1000.0)",
    );
    ctx.put(
        wait_off + 4,
        &[ldr_s],
        "render thread wait timeout: fdiv s0,s1,s0 → ldr 1000.0",
    );
    ctx.put(
        wait_off + 8,
        &[0x1e201800 | (sreg << 5)],
        "render thread wait timeout: adrp → fdiv s0,sK,s0 (1000/fps)",
    );
    ctx.put(
        wait_off + 12,
        &[0xd503201f],
        "render thread wait timeout: ldr → nop (moved up)",
    );
    ctx.put(
        forced_off,
        &[0x2a1f03e0 | reg_a],
        "render thread forced interval 2: orr flag → mov wzr",
    );
    Ok(())
}
