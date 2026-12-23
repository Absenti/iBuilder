//! GRIME II (010003402954C000): `MATCH_STUBS` of `dm/games/010003402954C000/patches.py`.
//!
//! The first-run license prefab loads through Unity's async queue. Bootstrap starts an inactive menu scene first, which blocks the queue if it reaches the activation
//! gate before the license request completes.

use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, bl, cbnzw};
use std::collections::BTreeSet;

pub static PORT: GamePort = GamePort {
    profile: "010003402954C000",
    digest: "21596a7d391a5f3b",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: order_first_run_loads,
            find: None,
            locate: Some(locate_order_first_run_loads),
        }],
    )],
};

fn rd_u32(img: &[u8], off: i64) -> u32 {
    let o = off as usize;
    u32::from_le_bytes(img[o..o + 4].try_into().unwrap())
}

fn b_target(img: &[u8], at: i64) -> Option<i64> {
    let w = rd_u32(img, at);
    if (w & 0xfc000000) != 0x14000000 {
        return None;
    }
    let mut imm = (w & 0x3ffffff) as i64;
    if imm & (1 << 25) != 0 {
        imm -= 1 << 26;
    }
    Some(at + (imm << 2))
}

fn bl_target(img: &[u8], at: i64) -> Option<i64> {
    let w = rd_u32(img, at);
    if (w & 0xfc000000) != 0x94000000 {
        return None;
    }
    let mut imm = (w & 0x3ffffff) as i64;
    if imm & (1 << 25) != 0 {
        imm -= 1 << 26;
    }
    Some(at + (imm << 2))
}

fn locate_order_first_run_loads(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let te = (text_end.max(0) as usize).min(img.len());
    let sig: [u8; 16] = [
        0xe1, 0x03, 0x1f, 0x2a, 0xe2, 0x03, 0x1f, 0x2a, 0x83, 0x0c, 0x80, 0x52, 0xe4, 0x03, 0x1f,
        0x2a,
    ];
    let mut anchors = Vec::new();
    let mut pos = 0usize;
    while pos + sig.len() <= te {
        let Some(rel) = img[pos..te].windows(sig.len()).position(|w| w == sig) else {
            break;
        };
        let at = pos + rel;
        if at.is_multiple_of(4)
            && (at as i64) + 24 <= text_end
            && rd_u32(img, (at + 16) as i64) == 0xaa1f03e5
        {
            anchors.push(at as i64);
        }
        pos = at + if at.is_multiple_of(4) { 4 } else { 1 };
    }
    if anchors.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 GRIME II Bootstrap scene load anchor, found {}",
            anchors.len()
        )));
    }
    let anchor = anchors[0];

    let Some(&(fn_start, fn_end)) = module
        .function_list
        .iter()
        .find(|&&(s, e)| s <= anchor && anchor < e)
    else {
        return Err(MatchError(format!(
            "no unwind function encloses GRIME II anchor at {anchor:#x}"
        )));
    };

    // Locate load_site (`adrp xR, slot; ldr x0, [xR, #imm]`) just before the anchor.
    let mut load_site = None;
    let mut load_reg = None;
    let mut p = fn_start.max(anchor - 0x28);
    while p < anchor - 8 {
        let w0 = rd_u32(img, p);
        let w1 = rd_u32(img, p + 4);
        if (w0 & 0x9f000000) == 0x90000000 && (w1 & 0xffc003ff) == (0xf9400000 | ((w0 & 0x1f) << 5))
        {
            load_site = Some(p);
            load_reg = Some(w0 & 0x1f);
            break;
        }
        p += 4;
    }
    let (Some(load_site), Some(load_reg)) = (load_site, load_reg) else {
        return Err(MatchError(
            "cannot locate Addressables type slot load before scene load".into(),
        ));
    };

    // Locate preloadFinished store (`strb w?, [x<obj>, #preload_off]`) immediately before load_site.
    let mut obj_reg = None;
    let mut splash_off = None;
    let mut p = load_site - 4;
    let lo = fn_start.max(load_site - 0x28);
    while p >= lo {
        let w = rd_u32(img, p);
        if (w & 0xffc00000) == 0x39000000 {
            let rn = (w >> 5) & 0x1f;
            let imm = (w >> 10) & 0xfff;
            if (19..=28).contains(&rn) && imm > 0 {
                obj_reg = Some(rn);
                splash_off = Some(imm - 1);
                break;
            }
        }
        p -= 4;
    }
    let (Some(obj_reg), Some(splash_off)) = (obj_reg, splash_off) else {
        return Err(MatchError(
            "cannot locate Bootstrap preloadFinished flag store before scene load".into(),
        ));
    };

    // Locate state_reg, self_reg, boot_reg in the state machine dispatch header.
    let mut state_reg = None;
    let mut self_reg = None;
    let mut boot_reg = None;
    let mut p = fn_start;
    while p < fn_end - 16 {
        let w0 = rd_u32(img, p);
        let w1 = rd_u32(img, p + 4);
        let w2 = rd_u32(img, p + 8);
        let w3 = rd_u32(img, p + 12);
        if (w0 & 0xfffffc00) == 0xb9401000
            && w1 == 0x2a1f03e0
            && w2 == (0x7100081f | ((w0 & 0x1f) << 5))
            && (w3 & 0xfffffc00) == 0xf9401400
        {
            state_reg = Some(w0 & 0x1f);
            self_reg = Some((w0 >> 5) & 0x1f);
            boot_reg = Some(w3 & 0x1f);
            break;
        }
        p += 4;
    }
    let (Some(state_reg), Some(self_reg), Some(boot_reg)) = (state_reg, self_reg, boot_reg) else {
        return Err(MatchError(
            "cannot locate Bootstrap.<Preload>.MoveNext state dispatch registers".into(),
        ));
    };
    if self_reg != 19 {
        return Err(MatchError(
            "cannot locate Bootstrap.<Preload>.MoveNext state dispatch registers".into(),
        ));
    }

    // Verify Bootstrap splashFinished/preloadFinished flag reads inside MoveNext (`ldrb wS, [x<boot>, #off]`).
    let want_ldrb = 0x39400000 | (splash_off << 10) | (boot_reg << 5) | state_reg;
    let mut verified_splash = false;
    let mut p = fn_start;
    while p < fn_end {
        if rd_u32(img, p) == want_ldrb {
            verified_splash = true;
            break;
        }
        p += 4;
    }
    if !verified_splash {
        return Err(MatchError(
            "cannot verify splashFinished offset inside Bootstrap.<Preload>.MoveNext".into(),
        ));
    }

    // Locate state 4 -> state 5 resume dispatch and state store tail.
    let mut resumes = Vec::new();
    let mut p = fn_start;
    while p < fn_end - 16 {
        let w0 = rd_u32(img, p);
        let w2 = rd_u32(img, p + 8);
        let w3 = rd_u32(img, p + 12);
        if w0 == (0x52800080 | state_reg)
            && let Some(tgt) = b_target(img, p + 4)
            && fn_start <= tgt
            && tgt < fn_end
            && w2 == (0x7100141f | (state_reg << 5))
            && (w3 & 0xff00001f) == 0x54000001
        {
            resumes.push((p + 8, tgt));
        }
        p += 4;
    }
    if resumes.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 state-5 resume dispatch site, found {}",
            resumes.len()
        )));
    }
    let (resume_site, store_return) = resumes[0];
    if rd_u32(img, store_return) != (0xb9001000 | (self_reg << 5) | state_reg)
        || rd_u32(img, store_return + 4) != 0x52800020
    {
        return Err(MatchError(format!(
            "unexpected coroutine return tail at {store_return:#x}"
        )));
    }

    // Locate GUI_EulaHandler.get_Accepted in the adjacent splash coroutine.
    let scan_end = text_end.min(fn_end + 0x2000);
    let mut accepted_hits = BTreeSet::new();
    let strb_mask = 0x39000000 | (splash_off << 10) | (obj_reg << 5);
    let mut p = fn_end;
    while p < scan_end - 24 {
        let w0 = rd_u32(img, p);
        let w2 = rd_u32(img, p + 8);
        if w0 == 0xaa1f03e0
            && let Some(tgt) = bl_target(img, p + 4)
            && (w2 & 0xfff8001f) == 0x36000000
        {
            let mut q = p + 12;
            let q_end = (p + 0x28).min(scan_end);
            while q < q_end {
                if (rd_u32(img, q) & 0xffffffe0) == strb_mask {
                    accepted_hits.insert(tgt);
                    break;
                }
                q += 4;
            }
        }
        p += 4;
    }
    if accepted_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 GUI_EulaHandler.get_Accepted target, found {}",
            accepted_hits.len()
        )));
    }
    let get_accepted = *accepted_hits.iter().next().unwrap();

    Ok((
        fn_start,
        Found {
            values: vec![
                ("load_delta", vec![load_site - fn_start]),
                ("resume_delta", vec![resume_site - fn_start]),
                ("store_delta", vec![store_return - fn_start]),
                ("get_accepted", vec![get_accepted]),
                ("load_reg", vec![load_reg as i64]),
                ("state_reg", vec![state_reg as i64]),
                ("self_reg", vec![self_reg as i64]),
                ("boot_reg", vec![boot_reg as i64]),
                ("obj_reg", vec![obj_reg as i64]),
                ("splash_off", vec![splash_off as i64]),
                ("next_state", vec![6]),
                ("load_orig", vec![rd_u32(img, load_site) as i64]),
                ("resume_orig", vec![rd_u32(img, resume_site) as i64]),
            ],
            others: Vec::new(),
        },
    ))
}

/// Bootstrap.<Preload>.MoveNext sets preloadFinished before requesting the scene. Keep that store so the splash can show the license. Use the game's
/// saved-acceptance check to keep parallel scene loading on repeat boots.
fn order_first_run_loads(ctx: &mut StubCtx) -> Res<()> {
    let load_site = ctx.base + ctx.found_get("load_delta")?[0];
    let resume_site = ctx.base + ctx.found_get("resume_delta")?[0];
    let store_return = ctx.base + ctx.found_get("store_delta")?[0];
    let get_accepted = ctx.found_get("get_accepted")?[0];
    let load_reg = ctx.found_get("load_reg")?[0] as u32;
    let state_reg = ctx.found_get("state_reg")?[0] as u32;
    let self_reg = ctx.found_get("self_reg")?[0] as u32;
    let boot_reg = ctx.found_get("boot_reg")?[0] as u32;
    let obj_reg = ctx.found_get("obj_reg")?[0] as u32;
    let splash_off = ctx.found_get("splash_off")?[0] as u32;
    let next_state = ctx.found_get("next_state")?[0] as u32;
    let load_orig = ctx.found_get("load_orig")?[0] as u32;
    let resume_orig = ctx.found_get("resume_orig")?[0] as u32;

    ctx.site(load_site, &word_hex(load_orig))?;
    ctx.site(resume_site, &word_hex(resume_orig))?;
    let slot = ctx.address(load_site, None)?;
    let start = ctx.here();
    let wait = start + 3 * 4;
    let load = wait + 5 * 4;
    ctx.emit(asm::movx(0, 31));
    let w = bl(ctx.here(), get_accepted)?; // GUI_EulaHandler.get_Accepted
    ctx.emit(w);
    let w = cbnzw(0, ctx.here(), load)?;
    ctx.emit(w);
    if ctx.here() != wait {
        return Err(Fail::new("AssertionError"));
    }
    ctx.emit(0x39400000 | (splash_off << 10) | (obj_reg << 5) | state_reg); // ldrb w<state>, [x<obj>, #splashFinished]
    let w = cbnzw(state_reg, ctx.here(), load)?;
    ctx.emit(w);
    ctx.emit(asm::strx(31, self_reg, 3)); // yield null (clear the current object)
    ctx.emit(0x52800000 | (next_state << 5) | state_reg); // mov w<state>, #6 (new coroutine state)
    let w = b(ctx.here(), store_return)?; // store state, return true
    ctx.emit(w);
    if ctx.here() != load {
        return Err(Fail::new("AssertionError"));
    }
    let w = asm::adrp(load_reg, ctx.here(), slot)?;
    ctx.emit(w);
    let w = b(ctx.here(), load_site + 4)?; // original scene load with activateOnLoad=false
    ctx.emit(w);

    let resume = ctx.here();
    ctx.emit(0x7100001f | (next_state << 10) | (state_reg << 5)); // cmp w<state>, #6
    let w = beq(ctx.here(), resume + 4 * 4)?;
    ctx.emit(w);
    ctx.emit(resume_orig); // original state dispatch
    let w = b(ctx.here(), resume_site + 4)?;
    ctx.emit(w);
    ctx.emit(asm::movx(obj_reg, boot_reg)); // dispatch has the Bootstrap instance
    let w = b(ctx.here(), wait)?;
    ctx.emit(w);

    let w = b(load_site, start)?;
    ctx.put(
        load_site,
        &[w],
        "finish the first-run license before queuing the inactive menu scene",
    );
    let w = b(resume_site, resume)?;
    ctx.put(
        resume_site,
        &[w],
        "resume first-run preload after its license wait",
    );
    Ok(())
}
