//! The engine-wide stubs of `dm/tools/engine_patches.py`: its `MATCH_STUBS` (applied to every game's module of the named kind, `SDK_MATCH_STUBS` of `patch_nso.py`,
//! located by `nso_match.locate_stubs` with a plain line where nothing matches), and the shared rules profiles import into their own `MATCH_STUBS`.

#![allow(clippy::needless_range_loop)]
//!
//! * REDengine 3 (The Witcher 3: Wild Hunt) clears its 256-bin luminance histogram SSBO with a compute shader and dispatches the atomic fill into the same SSBO with no
//!   `nvnCommandBufferBarrier` between them; Metal 4's concurrent compute encoder can overlap the two (GitHub issue #3048). 4.04's ClearBuffer (a standalone helper)
//!   tail-calls the game's own Barrier(0x21) wrapper; 3.7's eye adaptation (ClearBuffer and the barrier inlined) calls nvnCommandBufferBarrier(cmd, 0x21) before the fill.
//! * METAL GEAR SOLID: Peace Walker (Master Collection, Western and Japanese Program 1 profiles import it): its render thread handshake (kick_render / wait_render on two
//!   manual-clear events) is made to keep "+0x480 == 1 iff RenderThread is idle", and the kick is deferred past set_resolve.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, bl, cbnzw, cmpr, ldrx, ldur, subi};
use ibuilder_a64::bits::rd32;
use ibuilder_a64::cs;

pub static PORT: GamePort = GamePort {
    profile: "engine_patches.py",
    digest: "3e4ddc7850ef5d2c",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: unreal_movie_end_marker,
                find: None,
                locate: Some(locate_unreal_movie_end_marker),
            },
            RulePort {
                stub: saber_visibility_barrier,
                find: None,
                locate: Some(locate_saber_visibility_barrier),
            },
            RulePort {
                stub: idtech_adaptive_present,
                find: None,
                locate: Some(locate_idtech_adaptive_present),
            },
            RulePort {
                stub: idtech_immediate_tick_scale,
                find: None,
                locate: Some(locate_idtech_immediate_tick_scale),
            },
            RulePort {
                stub: gsys_model_cmd_pool_round,
                find: None,
                locate: Some(locate_gsys_model_cmd_pool),
            },
            RulePort {
                stub: ktgl_batch_inflate_tasks,
                find: None,
                locate: Some(locate_ktgl_batch_inflate_tasks),
            },
            RulePort {
                stub: hal_basil_initialize_base_system,
                find: None,
                locate: Some(locate_hal_basil_init),
            },
            RulePort {
                stub: unity_wait_before_renderer_release,
                find: None,
                locate: Some(locate_unity_renderer_cleanup),
            },
            RulePort {
                stub: anvil_indirect_count_barrier,
                find: None,
                locate: Some(locate_anvil_indirect_count_barrier),
            },
            RulePort {
                stub: redengine_histogram_clear_barrier_404,
                find: None,
                locate: Some(locate_redengine_histogram_clear_barrier_404),
            },
            RulePort {
                stub: redengine_histogram_clear_barrier_37,
                find: None,
                locate: Some(locate_redengine_histogram_clear_barrier_3x),
            },
        ],
    )],
};

// ---------------------------------------------------------------------------
// Shared AArch64 / module inspection helpers
// ---------------------------------------------------------------------------

#[inline]
fn signed_i64(n: i64, bits: u32) -> i64 {
    let sign = 1i64 << (bits - 1);
    if n & sign != 0 { n - (sign << 1) } else { n }
}

#[inline]
fn bl_target(w: u32, pc: i64) -> Option<i64> {
    if (w & 0xfc00_0000) != 0x9400_0000 {
        return None;
    }
    Some(pc + signed_i64((w & 0x03ff_ffff) as i64, 26) * 4)
}

#[inline]
fn relative_delta(w: u32) -> Option<i64> {
    if (w & 0x7c00_0000) == 0x1400_0000 {
        return Some(signed_i64((w & 0x03ff_ffff) as i64, 26) * 4);
    }
    if (w & 0xff00_0010) == 0x5400_0000 || (w & 0x7e00_0000) == 0x3400_0000 {
        return Some(signed_i64(((w >> 5) & 0x7ffff) as i64, 19) * 4);
    }
    if (w & 0x7e00_0000) == 0x3600_0000 {
        return Some(signed_i64(((w >> 5) & 0x3fff) as i64, 14) * 4);
    }
    None
}

#[inline]
fn is_ret_word(w: u32) -> bool {
    matches!(w, 0xd65f_03c0 | 0xd65f_0bff | 0xd65f_0fff)
}

#[inline]
fn is_branch_or_ret(w: u32) -> bool {
    relative_delta(w).is_some()
        || is_ret_word(w)
        || matches!(w & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000)
}

#[inline]
fn is_pc_relative(w: u32) -> bool {
    relative_delta(w).is_some()
        || (w & 0x1f00_0000) == 0x1000_0000
        || (w & 0x3b00_0000) == 0x1800_0000
}

#[inline]
fn adrp_of(w: u32, pc: i64) -> Option<(u32, i64)> {
    ibuilder_a64::bits::is_adrp(w).then_some((w & 31, ibuilder_a64::bits::adrp_page(w, pc)))
}

#[inline]
fn ldr64_of(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffc0_0000 == 0xf940_0000).then_some((
        w & 31,
        (w >> 5) & 31,
        ((w >> 10) & 0xfff) as i64 * 8,
    ))
}

fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    if at < 0 || (at as usize) + 8 > img.len() {
        return None;
    }
    let w0 = rd32(img, at as usize);
    let w1 = rd32(img, at as usize + 4);
    if (w0 & 0x9f00_0000) != 0x9000_0000 || (w1 & 0xff80_0000) != 0x9100_0000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0x1f) != rd || ((w1 >> 5) & 0x1f) != rd {
        return None;
    }
    let (_, page) = adrp_of(w0, at)?;
    let mut off = ((w1 >> 10) & 0xfff) as i64;
    if ((w1 >> 22) & 1) != 0 {
        off <<= 12;
    }
    Some(page + off)
}

fn text_words(module: &Image) -> Vec<u32> {
    let lim = (module.text_end.max(0).min(module.image.len() as i64) as usize) & !3;
    module.image[..lim]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

fn sorted_starts(module: &Image) -> Vec<i64> {
    let mut s: Vec<i64> = module.functions.keys().copied().collect();
    s.sort_unstable();
    s
}

fn fn_of(starts: &[i64], functions: &HashMap<i64, i64>, addr: i64) -> Option<i64> {
    let i = starts.partition_point(|&s| s <= addr);
    if i > 0 {
        let s = starts[i - 1];
        if s <= addr && addr < functions[&s] {
            return Some(s);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// REDengine 3 luminance histogram clear barrier (4.04 & 3.x)
// ---------------------------------------------------------------------------

fn locate_redengine_histogram_clear_barrier_404(
    module: &mut Image,
) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let te = (text_end.max(0) as usize).min(img.len());
    let ws = text_words(module);

    let needle = b"nvnCommandBufferBarrier\0";
    let Some(rel) = memchr::memmem::find(&img[te..], needle) else {
        return Err(MatchError(
            "expected unique nvnCommandBufferBarrier string".into(),
        ));
    };
    let s_off = (te + rel) as i64;
    if memchr::memmem::find(&img[te + rel + 1..], needle).is_some() {
        return Err(MatchError(
            "expected unique nvnCommandBufferBarrier string".into(),
        ));
    }

    let refs: Vec<usize> = (0..ws.len().saturating_sub(1))
        .filter(|&i| {
            (ws[i] & 0x9f00_001f) == 0x9000_0001
                && adrp_add_target(img, (i * 4) as i64) == Some(s_off)
        })
        .collect();
    if refs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 nvnCommandBufferBarrier string reference, found {}",
            refs.len()
        )));
    }

    // Follow the GetProcAddress call after the string load to find where the function pointer is stored.
    let ref_i = refs[0];
    let mut call_i = None;
    for (k, &w) in ws
        .iter()
        .enumerate()
        .take(ws.len().min(ref_i + 14))
        .skip(ref_i + 2)
    {
        if (w & 0xffff_fc1f) == 0xd63f_0000 || (w & 0xfc00_0000) == 0x9400_0000 {
            call_i = Some(k);
            break;
        }
        if relative_delta(w).is_some() || is_ret_word(w) || (w & 0xffff_fc1f) == 0xd61f_0000 {
            break;
        }
    }
    let Some(call_i) = call_i else {
        return Err(MatchError(
            "no GetProcAddress call after nvnCommandBufferBarrier string load".into(),
        ));
    };

    let mut bar_slot: Option<i64> = None;
    let mut is_got = false;
    let mut adrp_page: HashMap<u32, i64> = HashMap::new();
    let mut got_addr: HashMap<u32, i64> = HashMap::new();
    for (k, &w) in ws
        .iter()
        .enumerate()
        .take(ws.len().min(call_i + 18))
        .skip(call_i + 1)
    {
        if relative_delta(w).is_some()
            || matches!(w & 0xffff_fc1f, 0xd63f_0000 | 0xd61f_0000)
            || is_ret_word(w)
        {
            break;
        }
        if let Some((r, pg)) = adrp_of(w, (k * 4) as i64) {
            adrp_page.insert(r, pg);
            got_addr.remove(&r);
        } else if let Some((rd, rn, off)) = ldr64_of(w) {
            if let Some(&pg) = adrp_page.get(&rn) {
                got_addr.insert(rd, pg + off);
            } else {
                got_addr.remove(&rd);
            }
            adrp_page.remove(&rd);
        } else if (w & 0xffc0_001f) == 0xf900_0000 {
            // str x0, [xRn, #imm]
            let rn = (w >> 5) & 31;
            let off = ((w >> 10) & 0xfff) as i64 * 8;
            if off == 0
                && let Some(&ga) = got_addr.get(&rn)
            {
                bar_slot = Some(ga);
                is_got = true;
                break;
            }
            if let Some(&pg) = adrp_page.get(&rn) {
                bar_slot = Some(pg + off);
                is_got = false;
                break;
            }
        }
    }
    let Some(bar_slot) = bar_slot else {
        return Err(MatchError(
            "cannot locate nvnCommandBufferBarrier proc-pointer slot".into(),
        ));
    };

    // Locate Barrier0x21: sole 0-arg void 1-bl tail-call wrapper invoking nvnCommandBufferBarrier(cmd, 0x21).
    let starts = sorted_starts(module);
    let mut barriers = Vec::new();
    for &fn_s in &starts {
        let end = module.functions[&fn_s];
        if !(0x18..=0x50).contains(&(end - fn_s)) || end > text_end {
            continue;
        }
        let fws = &ws[(fn_s / 4) as usize..(end / 4) as usize];
        let last = fws.len() - 1;
        if (fws[last] & 0xffff_fc1f) != 0xd61f_0000 {
            continue;
        }
        let tail_reg = (fws[last] >> 5) & 31;
        if tail_reg == 31 || !fws.contains(&0x5280_0421) {
            continue;
        }
        if !fws[..last]
            .iter()
            .any(|&w| (w & 0xffff_fc1f) == 0x9101_0000 && ((w >> 5) & 31) != 31)
        {
            continue;
        }
        let mut bl_count = 0usize;
        let mut bad = false;
        let mut b_adrp: HashMap<u32, i64> = HashMap::new();
        let mut b_got: HashSet<u32> = HashSet::new();
        let mut b_fn: HashSet<u32> = HashSet::new();
        for (k, &w) in fws[..last].iter().enumerate() {
            if (w & 0xfc00_0000) == 0x9400_0000 {
                bl_count += 1;
                for r in 0..19 {
                    b_adrp.remove(&r);
                    b_got.remove(&r);
                    b_fn.remove(&r);
                }
                continue;
            }
            if relative_delta(w).is_some()
                || matches!(w & 0xffff_fc1f, 0xd63f_0000 | 0xd61f_0000)
                || is_ret_word(w)
            {
                bad = true;
                break;
            }
            if let Some((r, pg)) = adrp_of(w, fn_s + (k * 4) as i64) {
                b_adrp.insert(r, pg);
                b_got.remove(&r);
                b_fn.remove(&r);
            } else if let Some((rd, rn, off)) = ldr64_of(w) {
                if is_got {
                    if off == 0 && b_got.contains(&rn) {
                        b_fn.insert(rd);
                        b_got.remove(&rd);
                    } else if b_adrp.get(&rn).is_some_and(|&pg| pg + off == bar_slot) {
                        b_got.insert(rd);
                        b_fn.remove(&rd);
                    } else {
                        b_got.remove(&rd);
                        b_fn.remove(&rd);
                    }
                } else if b_adrp.get(&rn).is_some_and(|&pg| pg + off == bar_slot) {
                    b_fn.insert(rd);
                } else {
                    b_fn.remove(&rd);
                }
                b_adrp.remove(&rd);
            }
        }
        if !bad && bl_count == 1 && b_fn.contains(&tail_reg) {
            barriers.push(fn_s);
        }
    }
    if barriers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 REDengine 3 4.04 Barrier0x21 wrapper, found {}",
            barriers.len()
        )));
    }
    let barrier_fn = barriers[0];

    let has_vtable68_dispatch_1d = |seq: &[u32]| -> bool {
        if !seq.iter().any(|&w| matches!(w, 0x5280_0022 | 0x3200_03e2)) {
            return false;
        }
        if !seq.iter().any(|&w| matches!(w, 0x5280_0023 | 0x3200_03e3)) {
            return false;
        }
        for k in 0..seq.len().saturating_sub(2) {
            let (w0, w1, w2) = (seq[k], seq[k + 1], seq[k + 2]);
            if (w0 & 0xffff_ffe0) == 0xf940_0000 {
                let d = w0 & 31;
                if d != 31 && w1 == (0xf940_3400 | (d << 5) | d) && w2 == (0xd63f_0000 | (d << 5)) {
                    return true;
                }
            }
        }
        false
    };

    let is_clear_buffer = |fn_s: i64| -> bool {
        let Some(&end) = module.functions.get(&fn_s) else {
            return false;
        };
        if !(0x40..=0x200).contains(&(end - fn_s)) || end > text_end {
            return false;
        }
        let fws = &ws[(fn_s / 4) as usize..(end / 4) as usize];
        let last = fws.len() - 1;
        if fws[last] != 0xd65f_03c0 {
            return false;
        }
        for (k, &w) in fws[..last].iter().enumerate() {
            if is_ret_word(w) || (w & 0xffff_fc1f) == 0xd61f_0000 {
                return false;
            }
            if (w & 0xfc00_0000) == 0x9400_0000 {
                continue;
            }
            if let Some(delta) = relative_delta(w) {
                let tgt = fn_s + (k * 4) as i64 + delta;
                if !(fn_s <= tgt && tgt < end) {
                    return false;
                }
            }
        }
        if !has_vtable68_dispatch_1d(fws) {
            return false;
        }
        for (i, &w) in fws.iter().enumerate() {
            if (w & 0xffff_fc00) != 0x5302_7c00 {
                continue;
            }
            let ra = w & 31;
            for (j, &wj) in fws
                .iter()
                .enumerate()
                .take(fws.len().min(i + 6))
                .skip(i + 1)
            {
                if (wj & 0xffff_fc00) == 0x1100_fc00 && ((wj >> 5) & 31) == ra {
                    let rc = wj & 31;
                    for &wm in fws.iter().take(fws.len().min(j + 6)).skip(j + 1) {
                        if (wm & 0xffff_fc1f) == 0x5306_7c01 && ((wm >> 5) & 31) == rc {
                            return true;
                        }
                    }
                }
            }
        }
        false
    };

    let mut bar_calls = Vec::new();
    for (i, &w) in ws.iter().enumerate() {
        let pc = (i * 4) as i64;
        if bl_target(w, pc) == Some(barrier_fn)
            && let Some(cfn) = fn_of(&starts, &module.functions, pc)
        {
            bar_calls.push((cfn, pc));
        }
    }

    let mut clear_hits: HashSet<i64> = HashSet::new();
    for (cfn, bar_at) in bar_calls {
        for i in (cfn / 4) as usize..(bar_at / 4) as usize {
            if let Some(callee) = bl_target(ws[i], (i * 4) as i64)
                && is_clear_buffer(callee)
                && has_vtable68_dispatch_1d(&ws[i + 1..(bar_at / 4) as usize])
            {
                clear_hits.insert(callee);
            }
        }
    }
    if clear_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 REDengine 3 4.04 ClearBuffer helper, found {}",
            clear_hits.len()
        )));
    }
    let clear_fn = *clear_hits.iter().next().unwrap();
    let ret_off = (module.functions[&clear_fn] - 4) - clear_fn;
    if (barrier_fn - (clear_fn + ret_off)).abs() >= 0x800_0000 {
        return Err(MatchError(
            "REDengine 3 4.04 Barrier0x21 out of direct branch range from ClearBuffer".into(),
        ));
    }
    Ok((
        clear_fn,
        Found {
            values: vec![("ret_off", vec![ret_off])],
            others: vec![("barrier", barrier_fn)],
        },
    ))
}

/// 4.04: ClearBuffer's final `ret` becomes `b Barrier0x21`, a 0-arg tail-call wrapper of nvnCommandBufferBarrier(cmd, 0x21)
fn redengine_histogram_clear_barrier_404(ctx: &mut StubCtx) -> Res<()> {
    let Some(barrier) = ctx.other("barrier") else {
        return Ok(());
    };
    let ret_off = ctx.base + ctx.found_get("ret_off")?[0];
    ctx.site(ret_off, "c0035fd6")?;
    let w = b(ret_off, barrier)?;
    ctx.put(
        ret_off,
        &[w],
        "REDengine 3 ClearBuffer: tail-call nvnCommandBufferBarrier(0x21) after compute clear",
    );
    Ok(())
}

fn locate_redengine_histogram_clear_barrier_3x(
    module: &mut Image,
) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let te = (text_end.max(0) as usize).min(img.len());
    let starts = sorted_starts(module);
    const PAT: [u8; 8] = [0x21, 0x04, 0x80, 0x52, 0x00, 0x01, 0x3f, 0xd6]; // mov w1, #0x21; blr x8

    let mut hits: Vec<(i64, Found)> = Vec::new();
    let mut pos = 0usize;
    while pos < te {
        let Some(rel) = memchr::memmem::find(&img[pos..te], &PAT) else {
            break;
        };
        let idx = pos + rel;
        pos = idx + 4;
        if idx < 48 {
            continue;
        }
        let idx_i = idx as i64;
        let Some(fn_s) = fn_of(&starts, &module.functions, idx_i) else {
            continue;
        };
        let fn_end = module.functions[&fn_s];
        if fn_end - fn_s < 0x4000 || idx_i - fn_s < 0x80 {
            continue;
        }
        let w_add = rd32(img, idx - 12);
        let w_bar_adrp = rd32(img, idx - 8);
        let w_bar_ldr = rd32(img, idx - 4);
        if w_add != 0x9101_0100
            || (w_bar_adrp & 0x9f00_001f) != 0x9000_0008
            || (w_bar_ldr & 0xffc0_03ff) != 0xf940_0108
        {
            continue;
        }
        let mut lu = [0u32; 9];
        for (i, slot) in lu.iter_mut().enumerate() {
            *slot = rd32(img, idx - 48 + i * 4);
        }
        if !((lu[0] & 0xffe0_001f) == 0x5280_0009
            && lu[1] == 0x72a0_0029
            && lu[2] == 0x5284_5e0a
            && lu[3] == 0xb869_6909
            && lu[4] == 0x5100_0529
            && lu[5] == 0x9baa_2128
            && (lu[6] & 0xffe0_001f) == 0x5280_0009
            && lu[7] == 0x72a0_0ec9
            && lu[8] == 0xf869_6908)
        {
            continue;
        }
        let lo = fn_s.max(idx_i - 0x160);
        let mut fill_hits = Vec::new();
        let mut off = idx_i - 48 - 28;
        while off >= lo {
            let ou = off as usize;
            if rd32(img, ou) == 0xd63f_0100 {
                let p0 = rd32(img, ou + 4);
                let p1 = rd32(img, ou + 8);
                let p2 = rd32(img, ou + 12);
                let p3 = rd32(img, ou + 16);
                let p4 = rd32(img, ou + 20);
                let p5 = rd32(img, ou + 24);
                if (p0 & 0xffc0_03ff) == 0x9100_03e0
                    && p1 == 0x2a1f_03e1
                    && (p2 & 0xffc0_03ff) == 0xb900_03ff
                    && (p3 & 0xfc00_0000) == 0x9400_0000
                    && (p4 & 0x9f00_001f) == 0x9000_0008
                    && (p5 & 0xffc0_03ff) == 0xf940_0108
                {
                    let pre_lo = fn_s.max(off - 40);
                    let pre: Vec<u32> = (pre_lo..off)
                        .step_by(4)
                        .map(|p| rd32(img, p as usize))
                        .collect();
                    let vt_last = (0..pre.len().saturating_sub(1))
                        .rfind(|&k| pre[k] == 0xf940_0008 && pre[k + 1] == 0xf940_3508);
                    if let Some(vt) = vt_last {
                        let tail = &pre[vt + 2..];
                        if !tail
                            .iter()
                            .any(|&u| relative_delta(u).is_some() || is_ret_word(u))
                            && tail.contains(&0x3200_03e2)
                            && tail.contains(&0x3200_03e3)
                            && tail.iter().any(|&u| (u & 0xffe0_ffff) == 0x2a00_03e1)
                        {
                            fill_hits.push(off);
                        }
                    }
                }
            }
            off -= 4;
        }
        if fill_hits.len() == 1 {
            hits.push((
                fn_s,
                Found {
                    values: vec![
                        ("fill_off", vec![fill_hits[0] - fn_s]),
                        ("dev_off", vec![fill_hits[0] + 20 - fn_s]),
                        ("lookup_off", vec![idx_i - 48 - fn_s]),
                        ("barrier_off", vec![idx_i - 8 - fn_s]),
                        ("lookup", lu.iter().map(|&w| w as i64).collect()),
                    ],
                    others: Vec::new(),
                },
            ));
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 REDengine 3.x histogram fill/barrier site, found {}",
            hits.len()
        )));
    }
    Ok(hits.pop().unwrap())
}

/// 3.7: the fill's call goes through a trampoline that calls nvnCommandBufferBarrier(cmd, 0x21) first, with the command-buffer lookup the game uses after
/// the fill, then makes the original call with its arguments and return address
fn redengine_histogram_clear_barrier_37(ctx: &mut StubCtx) -> Res<()> {
    let base = ctx.base;
    let fill_call = base + ctx.found_get("fill_off")?[0];
    let dev_off = base + ctx.found_get("dev_off")?[0];
    let lookup_off = base + ctx.found_get("lookup_off")?[0];
    let barrier_off = base + ctx.found_get("barrier_off")?[0];
    let lookup: Vec<u32> = ctx.found_get("lookup")?.iter().map(|&w| w as u32).collect();

    ctx.site(fill_call, "00013fd6")?;
    let mut lookup_hex = String::with_capacity(lookup.len() * 8 + 8);
    for &w in &lookup {
        lookup_hex.push_str(&word_hex(w));
    }
    lookup_hex.push_str("00010191");
    ctx.site(lookup_off, &lookup_hex)?;
    ctx.site(barrier_off + 8, "2104805200013fd6")?;
    let device_state = ctx.address(dev_off, None)?;
    let barrier = ctx.address(barrier_off, None)?;
    let start = ctx.here();

    ctx.emit(asm::stp_pre(0, 1, 31, -0x30));
    ctx.emit(asm::stp(2, 3, 31, 0x10));
    ctx.emit(asm::stp(8, 30, 31, 0x20));

    // The same current-command-buffer lookup the game uses after the fill.
    let w = asm::adrp(8, ctx.here(), device_state)?;
    ctx.emit(w);
    ctx.emit(asm::ldrx(8, 8, ((device_state & 0xFFF) / 8) as u32));
    for word in lookup {
        ctx.emit(word);
    }
    ctx.emit(asm::addi(0, 8, 0x40, 0));
    let w = asm::adrp(8, ctx.here(), barrier)?;
    ctx.emit(w);
    ctx.emit(asm::ldrx(8, 8, ((barrier & 0xFFF) / 8) as u32));
    ctx.emit(0x52800421); // mov w1, #0x21
    ctx.emit(asm::blr(8));

    ctx.emit(asm::ldp(8, 30, 31, 0x20));
    ctx.emit(asm::ldp(2, 3, 31, 0x10));
    ctx.emit(asm::ldp_post(0, 1, 31, 0x30));
    ctx.emit(asm::br(8)); // Original fill call with its arguments and return address.
    let w = bl(fill_call, start)?;
    ctx.put(
        fill_call,
        &[w],
        "REDengine 3 histogram: wait for luminance histogram clear before dispatching fill",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Peace Walker shared stub (imported by peacewalker.rs)
// ---------------------------------------------------------------------------

/// `_locate_peace_walker_render_thread_sync` (engine_patches.py): locate Peace Walker's render-thread
/// handshake structurally without whole-function hashes.
pub fn locate_peace_walker_render_thread_sync(
    module: &mut Image,
) -> Result<(i64, Found), MatchError> {
    let text_end = module.text_end;
    let img = module.image;
    let w_at = |off: i64| -> u32 { rd32(img, off as usize) };
    let signed26 = |w: u32| -> i64 {
        let v = (w & 0x03ff_ffff) as i64;
        if v & (1 << 25) != 0 { v - (1 << 26) } else { v }
    };
    let branch_target = |off: i64| -> Option<i64> {
        let w = w_at(off);
        if (w & 0x7c00_0000) == 0x1400_0000 {
            Some(off + signed26(w) * 4)
        } else {
            None
        }
    };
    let mut resolve_thunk = |sym: &str| -> Vec<i64> {
        let mut hits = Vec::new();
        let mut off = 0i64;
        while off + 4 <= text_end {
            let w = rd32(module.image, off as usize);
            if (w & 0xfc00_0000) == 0x1400_0000 {
                let tgt = off + signed26(w) * 4;
                if module.plt_import(tgt).as_deref() == Some(sym) {
                    hits.push(off);
                }
            }
            off += 4;
        }
        hits
    };

    let sig_thunks = resolve_thunk("_ZN2nn2os11SignalEventEPNS0_9EventTypeE");
    let wait_thunks = resolve_thunk("_ZN2nn2os9WaitEventEPNS0_9EventTypeE");
    let clr_thunks = resolve_thunk("_ZN2nn2os10ClearEventEPNS0_9EventTypeE");
    if clr_thunks.len() != 1 || sig_thunks.is_empty() || wait_thunks.is_empty() {
        return Err(MatchError(
            "missing unique nn::os event thunks for Peace Walker handshake".into(),
        ));
    }
    let clr_thunk = clr_thunks[0];

    let fns: Vec<(i64, i64)> = module.functions.iter().map(|(&s, &e)| (s, e)).collect();

    // Locate the unique `ldr x0, [x0]; b nn::os::ClearEvent` wrapper.
    let clr_wraps: Vec<i64> = fns
        .iter()
        .filter(|&&(s, e)| {
            e - s == 8
                && w_at(s) == 0xf940_0000
                && (w_at(s + 4) & 0xfc00_0000) == 0x1400_0000
                && branch_target(s + 4) == Some(clr_thunk)
        })
        .map(|&(s, _)| s)
        .collect();
    if clr_wraps.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ClearEvent wrapper, found {}",
            clr_wraps.len()
        )));
    }
    let clr_wrap = clr_wraps[0];

    // 1. wait_render: caller of clr_wrap tail-calling it after wait_wrap(done_event) and 4 slot resets.
    let mut wait_cands: Vec<(i64, i64, i64, i64, i64)> = Vec::new();
    for &(s, e) in &fns {
        if e - s < 0x40
            || (w_at(e - 4) & 0xfc00_0000) != 0x1400_0000
            || branch_target(e - 4) != Some(clr_wrap)
        {
            continue;
        }
        let epi = e - 16;
        if [w_at(epi), w_at(epi + 4), w_at(epi + 8)] != [0xaa13_03e0, 0xa941_4ff4, 0xa8c2_7bfd] {
            continue;
        }
        let bl_wait = e - 20;
        let add_done = e - 32;
        let w_add = w_at(add_done);
        if (w_add & 0xffc0_03ff) != 0x9100_0273
            || w_at(add_done + 4) != 0x2a1f_03e1
            || w_at(add_done + 8) != 0xaa13_03e0
            || (w_at(bl_wait) & 0xfc00_0000) != 0x9400_0000
        {
            continue;
        }
        let Some(wait_wrap) = branch_target(bl_wait) else {
            continue;
        };
        let Some(&we) = module.functions.get(&wait_wrap) else {
            continue;
        };
        let mut found_wait_thunk = None;
        let mut p = wait_wrap;
        while p + 8 < we {
            if w_at(p) == 0xf940_0000
                && (w_at(p + 4) & 0xfc00_0000) == 0x9400_0000
                && w_at(p + 8) == 0x5280_0020
                && let Some(t) = branch_target(p + 4)
                && wait_thunks.contains(&t)
            {
                found_wait_thunk = Some(t);
            }
            p += 4;
        }
        let Some(wait_thunk) = found_wait_thunk else {
            continue;
        };
        let has_48 = (s..add_done).step_by(4).any(|p| w_at(p) == 0x5280_0909);
        let has_umaddl = (s..add_done).step_by(4).any(|p| w_at(p) == 0x9ba9_0114);
        if !has_48 || !has_umaddl {
            continue;
        }
        let done_off = ((w_add >> 10) & 0xfff) as i64;
        wait_cands.push((s, epi - s, done_off, wait_wrap, wait_thunk));
    }
    if wait_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Peace Walker wait_render, found {}",
            wait_cands.len()
        )));
    }
    let (wait_fn, wait_epi_off, done_off, wait_wrap, wait_thunk) = wait_cands[0];

    // 2. render_thread: calls wait_wrap, clr_wrap, sig_wrap; sets up kick_event = done_event - 0x10 and reads do_render.
    let mut render_cands: Vec<(i64, i64, i64, i64, i64)> = Vec::new();
    let kick_off = done_off - 0x10;
    let want_add_x20 = 0x9100_0014u32 | ((kick_off as u32) << 10);
    let want_add_x21 = 0x9100_0275u32 | ((done_off as u32) << 10);
    for &(s, e) in &fns {
        if s == wait_fn || e - s < 0x80 {
            continue;
        }
        let calls_clr = (s..e)
            .step_by(4)
            .any(|p| (w_at(p) & 0xfc00_0000) == 0x9400_0000 && branch_target(p) == Some(clr_wrap));
        let calls_wait = (s..e)
            .step_by(4)
            .any(|p| (w_at(p) & 0xfc00_0000) == 0x9400_0000 && branch_target(p) == Some(wait_wrap));
        if !(calls_clr && calls_wait) {
            continue;
        }
        if !(s..e).step_by(4).any(|p| w_at(p) == want_add_x20)
            || !(s..e).step_by(4).any(|p| w_at(p) == want_add_x21)
        {
            continue;
        }
        let (mut sig_wrap, mut found_sig_thunk, mut do_render_off) = (None, None, None);
        let mut p = s;
        while p + 4 < e {
            let w = w_at(p);
            if (w & 0xfc00_0000) == 0x9400_0000
                && let Some(t) = branch_target(p)
                && module.functions.get(&t).is_some_and(|&te| te - t == 8)
                && w_at(t) == 0xf940_0000
                && (w_at(t + 4) & 0xfc00_0000) == 0x1400_0000
                && let Some(st) = branch_target(t + 4)
                && sig_thunks.contains(&st)
            {
                sig_wrap = Some(t);
                found_sig_thunk = Some(st);
            }
            if (w & 0xffc0_03ff) == 0x3940_0268 && p + 4 < e && w_at(p + 4) == 0x7100_011f {
                do_render_off = Some(((w >> 10) & 0xfff) as i64);
            }
            p += 4;
        }
        if let (Some(sw), Some(st), Some(dro)) = (sig_wrap, found_sig_thunk, do_render_off) {
            render_cands.push((s, sw, st, kick_off, dro));
        }
    }
    if render_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Peace Walker render_thread, found {}",
            render_cands.len()
        )));
    }
    let (render_fn, sig_wrap, sig_thunk, kick_off, do_render_off) = render_cands[0];

    // 3. kick_render: caller of sig_wrap matching the exact prologue, strb w1,[x0,#do_render_off], add x0,x0,#kick_off, bl sig_wrap, and x23 slot base.
    let mut kick_cands: Vec<(i64, i64, i64)> = Vec::new();
    let want_prologue = [
        0xa9bc_7bfd,
        0xa901_5ff8,
        0xa902_57f6,
        0xa903_4ff4,
        0x9100_03fd,
        0xaa00_03f3,
    ];
    let want_epilogue = [0xa943_4ff4, 0xa942_57f6, 0xa941_5ff8, 0xa8c4_7bfd];
    for &(s, e) in &fns {
        if e - s < 0x140 {
            continue;
        }
        if [
            w_at(s),
            w_at(s + 4),
            w_at(s + 8),
            w_at(s + 12),
            w_at(s + 16),
            w_at(s + 20),
        ] != want_prologue
        {
            continue;
        }
        if w_at(s + 0x18) != (0x3900_0001 | ((do_render_off as u32) << 10))
            || w_at(s + 0x1c) != (0x9100_0000 | ((kick_off as u32) << 10))
        {
            continue;
        }
        if (w_at(s + 0x20) & 0xfc00_0000) != 0x9400_0000
            || branch_target(s + 0x20) != Some(sig_wrap)
        {
            continue;
        }
        if (w_at(s + 0x24) & 0xffc0_03ff) != 0xb940_0268
            || w_at(s + 0x28) != 0xaa13_03e0
            || w_at(s + 0x2c) != 0x9240_0114
        {
            continue;
        }
        let add_x23: Vec<i64> = ((s + 0x30)..(s + 0x60).min(e))
            .step_by(4)
            .filter(|&p| (w_at(p) & 0xffc0_03ff) == 0x9100_0277)
            .collect();
        if add_x23.len() != 1 {
            continue;
        }
        let slot_base = ((w_at(add_x23[0]) >> 10) & 0xfff) as i64;
        let x23_kick_off = kick_off - slot_base;
        if x23_kick_off < 0 || x23_kick_off % 8 != 0 {
            continue;
        }
        let ends: Vec<i64> = ((s + 0x40)..(e - 16))
            .step_by(4)
            .filter(|&p| {
                [w_at(p), w_at(p + 4), w_at(p + 8), w_at(p + 12)] == want_epilogue
                    && (w_at(p + 16) & 0x7c00_0000) == 0x1400_0000
            })
            .collect();
        if ends.len() != 1 || ends[0] + 20 != e {
            continue;
        }
        kick_cands.push((s, x23_kick_off, ends[0] - s));
    }
    if kick_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Peace Walker kick_render, found {}",
            kick_cands.len()
        )));
    }
    let (kick_fn, x23_kick_off, end_off) = kick_cands[0];
    if done_off % 8 != 0 {
        return Err(MatchError(format!(
            "Peace Walker done_event offset {done_off:#x} is not 8-byte aligned"
        )));
    }
    Ok((
        kick_fn,
        Found {
            values: vec![
                ("do_render_off", vec![do_render_off]),
                ("done_off", vec![done_off]),
                ("x23_kick_off", vec![x23_kick_off]),
                ("end_off", vec![end_off]),
                ("wait_epilogue_off", vec![wait_epi_off]),
            ],
            others: vec![
                ("wait_render", wait_fn),
                ("render_thread", render_fn),
                ("nn_signal_event", sig_thunk),
                ("nn_wait_event", wait_thunk),
                ("nn_clear_event", clr_thunk),
            ],
        },
    ))
}

/// `peace_walker_render_thread_sync_stub` (engine_patches.py), imported by both METAL GEAR SOLID: Peace Walker - Master Collection Version Program 1 profiles
/// (010099801C4FA001, 0100C6F01C4F8001) into their `MATCH_STUBS`: ctx.base is kick_render.
pub fn peace_walker_render_thread_sync_stub(ctx: &mut StubCtx) -> Res<()> {
    let wait_fn = ctx.other("wait_render");
    let render_fn = ctx.other("render_thread");
    let sig_ev = ctx.other("nn_signal_event");
    let wait_ev = ctx.other("nn_wait_event");
    let clr_ev = ctx.other("nn_clear_event");
    let (Some(wait_fn), Some(_render_fn), Some(sig_ev), Some(wait_ev), Some(clr_ev)) =
        (wait_fn, render_fn, sig_ev, wait_ev, clr_ev)
    else {
        return Ok(());
    };
    let (do_render, done_off, x23_kick, end_off, wait_epi) = if let Some(f) = &ctx.found {
        (
            f.get("do_render_off").map(|v| v[0] as u32).unwrap_or(0x454),
            f.get("done_off").map(|v| v[0]).unwrap_or(0x480),
            f.get("x23_kick_off").map(|v| v[0]).unwrap_or(0x2f0),
            f.get("end_off").map(|v| v[0]).unwrap_or(0x190),
            f.get("wait_epilogue_off").map(|v| v[0]).unwrap_or(0x60),
        )
    } else {
        (0x454u32, 0x480i64, 0x2f0i64, 0x190i64, 0x60i64)
    };
    let kick = ctx.base;
    let strb_w1_orig = word_hex(0x3900_0001 | (do_render << 10));
    ctx.site(kick + 0x18, &strb_w1_orig)?;
    ctx.site(kick + end_off, "f44f43a9")?; // ldp x20, x19, [sp, #0x30]
    ctx.site(wait_fn + wait_epi, "e00313aaf44f41a9fd7bc2a8")?; // mov x0, x19; ldp x20, x19, [sp, #0x10]; ldp x29, x30, [sp], #0x20

    let begin = ctx.here();
    ctx.emit(asm::movx(20, 1)); // save do_render flag (x20 is callee-saved, dead until kick + 0x2c)
    ctx.emit(asm::ldrx(0, 19, (done_off / 8) as u32)); // ldr x0, [x19, #done_off] (done EventType*)
    let w = bl(ctx.here(), wait_ev)?; // wait until RenderThread is idle
    ctx.emit(w);
    ctx.emit(asm::ldrx(0, 19, (done_off / 8) as u32)); // ldr x0, [x19, #done_off]
    let w = bl(ctx.here(), clr_ev)?; // mark RenderThread busy
    ctx.emit(w);
    ctx.emit(0x3900_0274 | (do_render << 10)); // strb w20, [x19, #do_render] (original instruction while RenderThread is idle)
    let w = b(ctx.here(), kick + 0x24)?; // skip original add x0, x0, #kick_off; bl SignalEvent
    ctx.emit(w);

    let end = ctx.here();
    ctx.emit(asm::ldrx(0, 23, (x23_kick / 8) as u32)); // ldr x0, [x23, #x23_kick] (x23 == mgr + slot_base -> kick EventType*)
    let w = bl(ctx.here(), sig_ev)?; // wake RenderThread after set_resolve has published resolve target
    ctx.emit(w);
    ctx.emit(asm::ldp(20, 19, 31, 0x30)); // ldp x20, x19, [sp, #0x30] (original instruction)
    let w = b(ctx.here(), kick + end_off + 4)?;
    ctx.emit(w);

    let w = b(kick + 0x18, begin)?;
    ctx.put(
        kick + 0x18,
        &[w],
        &format!(
            "kick_render: wait+clear done event (+{done_off:#x}) before writing frame state, defer kick (+{:#x})",
            done_off - 0x10
        ),
    );
    let w = b(kick + end_off, end)?;
    ctx.put(
        kick + end_off,
        &[w],
        &format!(
            "kick_render: signal RenderThread (+{:#x}) after set_resolve",
            done_off - 0x10
        ),
    );
    ctx.put(
        wait_fn + wait_epi,
        &[
            asm::ldp(20, 19, 31, 0x10),
            asm::ldp_post(29, 30, 31, 0x20),
            0xD65F03C0,
        ],
        &format!(
            "wait_render: keep done event (+{done_off:#x}) signaled while RenderThread is idle"
        ),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// KTGL register liveness helpers (also used by id Tech)
// ---------------------------------------------------------------------------

fn is_ktgl_flag_only_op(mn: &str) -> bool {
    matches!(
        mn,
        "cmp" | "cmn" | "tst" | "fcmp" | "fcmpe" | "ccmp" | "ccmn"
    )
}

fn is_ktgl_flag_reader(mn: &str) -> bool {
    matches!(
        mn,
        "b.eq"
            | "b.ne"
            | "b.cs"
            | "b.hs"
            | "b.cc"
            | "b.lo"
            | "b.mi"
            | "b.pl"
            | "b.vs"
            | "b.vc"
            | "b.hi"
            | "b.ls"
            | "b.ge"
            | "b.lt"
            | "b.gt"
            | "b.le"
            | "csel"
            | "csinc"
            | "csinv"
            | "csneg"
            | "cset"
            | "csetm"
            | "cinc"
            | "cinv"
            | "cneg"
            | "ccmp"
            | "ccmn"
            | "fcsel"
            | "fccmp"
            | "fccmpe"
            | "adc"
            | "adcs"
            | "sbc"
            | "sbcs"
            | "ngc"
            | "ngcs"
            | "mrs"
    )
}

fn ktgl_gpr_num(name: &str) -> Option<u32> {
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && (bytes[0] == b'x' || bytes[0] == b'w') {
        name[1..].parse::<u32>().ok()
    } else {
        None
    }
}

fn ktgl_op_gprs(op: &cs::Ins) -> (HashSet<u32>, HashSet<u32>) {
    let Some((rd, wr)) = &op.regs else {
        return (HashSet::new(), HashSet::new());
    };
    let rset: HashSet<u32> = rd
        .iter()
        .filter_map(|&r| ktgl_gpr_num(cs::reg_name(r)))
        .collect();
    let wset = if is_ktgl_flag_only_op(op.mn()) {
        HashSet::new()
    } else {
        wr.iter()
            .filter_map(|&r| ktgl_gpr_num(cs::reg_name(r)))
            .collect()
    };
    (rset, wset)
}

fn ktgl_reg_dead_at(fn_: &Function, ops: &[cs::Ins], start_idx: usize, reg_num: u32) -> bool {
    let n = ops.len();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut stack: Vec<usize> = vec![start_idx];
    while let Some(i) = stack.pop() {
        if i >= n || !seen.insert(i) {
            continue;
        }
        let op = &ops[i];
        let (rset, wset) = ktgl_op_gprs(op);
        if rset.contains(&reg_num) {
            return false;
        }
        if wset.contains(&reg_num) {
            continue;
        }
        let mn = op.mn();
        if matches!(mn, "ret" | "retaa" | "retab") {
            continue;
        }
        if mn == "br" {
            return false;
        }
        if matches!(mn, "bl" | "blr") && reg_num < 19 {
            continue;
        }
        if let Some(delta) = relative_delta(fn_.words[i]) {
            let tgt = (op.address + delta - fn_.start) / 4;
            if mn == "b" {
                if tgt < 0 || (tgt as usize) >= n {
                    return false;
                }
                stack.push(tgt as usize);
            } else {
                if tgt >= 0 && (tgt as usize) < n {
                    stack.push(tgt as usize);
                }
                stack.push(i + 1);
            }
        } else {
            stack.push(i + 1);
        }
    }
    true
}

// ---------------------------------------------------------------------------
// id Tech 6 adaptive gameplay present interval & immediate tick scale
// ---------------------------------------------------------------------------

fn idtech_find_all_cstrs(img: &[u8], text_end: i64, text: &[u8]) -> Vec<i64> {
    let mut needle = Vec::with_capacity(text.len() + 2);
    needle.push(0);
    needle.extend_from_slice(text);
    needle.push(0);
    let mut out = Vec::new();
    let mut pos = (text_end.max(0) as usize).min(img.len());
    while pos < img.len() {
        let Some(rel) = memchr::memmem::find(&img[pos..], &needle) else {
            break;
        };
        let i = pos + rel;
        out.push((i + 1) as i64);
        pos = i + 1;
    }
    out
}

fn idtech_find_adrp_add_refs(ws: &[u32], target_vas: &[i64]) -> Vec<(usize, usize, u32, i64)> {
    let mut pages: HashMap<i64, HashSet<i64>> = HashMap::new();
    for &va in target_vas {
        pages.entry(va & !0xfff).or_default().insert(va & 0xfff);
    }
    let mut hits = Vec::new();
    let n = ws.len();
    for (i, &w) in ws.iter().enumerate() {
        if (w & 0x9f00_0000) != 0x9000_0000 {
            continue;
        }
        let Some((_, page)) = adrp_of(w, (i * 4) as i64) else {
            continue;
        };
        let Some(los) = pages.get(&page) else {
            continue;
        };
        let rd = w & 31;
        for (j, &u) in ws.iter().enumerate().take(n.min(i + 10)).skip(i + 1) {
            if (u & 0xffc0_0000) == 0x9100_0000 && ((u >> 5) & 31) == rd {
                let lo = ((u >> 10) & 0xfff) as i64;
                if los.contains(&lo) {
                    hits.push((i, j, u & 31, page + lo));
                }
                break;
            }
            if relative_delta(u).is_some() || is_ret_word(u) {
                break;
            }
        }
    }
    hits
}

fn idtech_find_cvar_got(module: &Image, ws: &[u32], cvar_name: &[u8]) -> Result<i64, MatchError> {
    let name_str = String::from_utf8_lossy(cvar_name);
    let vas = idtech_find_all_cstrs(module.image, module.text_end, cvar_name);
    if vas.is_empty() {
        return Err(MatchError(format!(
            "id Tech CVar string '{name_str}' not found"
        )));
    }
    let n = ws.len();
    let mut gots: HashSet<i64> = HashSet::new();
    for (adrp_i, add_i, name_reg, _) in idtech_find_adrp_add_refs(ws, &vas) {
        if name_reg != 1 {
            continue;
        }
        let mut lo_i = adrp_i.saturating_sub(8);
        for k in (lo_i..adrp_i).rev() {
            if (ws[k] & 0xfc00_0000) == 0x9400_0000 {
                lo_i = k + 1;
                break;
            }
        }
        let mut hi_i = n.min(add_i + 14);
        for (k, &wk) in ws.iter().enumerate().take(hi_i).skip(add_i + 1) {
            if (wk & 0xfc00_0000) == 0x9400_0000 {
                hi_i = k;
                break;
            }
        }
        let mut obj_reg = 0u32;
        for &u in ws.iter().take(hi_i).skip(add_i + 1) {
            if (u & 0xffe0_ffe0) == 0xaa00_03e0 && (u & 31) == 0 {
                obj_reg = (u >> 16) & 31;
                break;
            }
        }
        for k in lo_i..hi_i {
            let wk = ws[k];
            if (wk & 0x9f00_0000) != 0x9000_0000 {
                continue;
            }
            let Some((_, page)) = adrp_of(wk, (k * 4) as i64) else {
                continue;
            };
            let rp = wk & 31;
            for &um in ws.iter().take(hi_i.min(k + 8)).skip(k + 1) {
                if (um & 0xffc0_03ff) == (0xf940_0000 | (rp << 5) | obj_reg) {
                    gots.insert(page + ((um >> 10) & 0xfff) as i64 * 8);
                    break;
                }
            }
        }
    }
    if gots.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 GOT slot for id Tech CVar '{name_str}', found {}",
            gots.len()
        )));
    }
    Ok(*gots.iter().next().unwrap())
}

fn idtech_got_load_sites(
    ws: &[u32],
    starts: &[i64],
    functions: &HashMap<i64, i64>,
    got_va: i64,
) -> HashMap<i64, Vec<(usize, usize, u32)>> {
    let page = got_va & !0xfff;
    let lo = got_va & 0xfff;
    if (lo & 7) != 0 {
        return HashMap::new();
    }
    let imm_bits = ((lo / 8) as u32) << 10;
    let mut out: HashMap<i64, Vec<(usize, usize, u32)>> = HashMap::new();
    let n = ws.len();
    for (i, &w) in ws.iter().enumerate() {
        if (w & 0x9f00_0000) != 0x9000_0000 {
            continue;
        }
        let Some((_, pg)) = adrp_of(w, (i * 4) as i64) else {
            continue;
        };
        if pg != page {
            continue;
        }
        let rp = w & 31;
        for (j, &u) in ws.iter().enumerate().take(n.min(i + 8)).skip(i + 1) {
            if (u & 0xffff_ffe0) == (0xf940_0000 | imm_bits | (rp << 5)) {
                if let Some(fn_s) = fn_of(starts, functions, (i * 4) as i64) {
                    out.entry(fn_s).or_default().push((i, j, u & 31));
                }
                break;
            }
            if relative_delta(u).is_some() || is_ret_word(u) {
                break;
            }
        }
    }
    out
}

fn idtech_parse_got_load(
    fws: &[u32],
    base_idx: usize,
    start_k: usize,
    end_k: usize,
) -> Option<(usize, usize, u32, i64)> {
    for k in start_k..end_k {
        let wk = fws[k];
        if (wk & 0x9f00_0000) != 0x9000_0000 {
            continue;
        }
        let Some((_, page)) = adrp_of(wk, ((base_idx + k) * 4) as i64) else {
            continue;
        };
        let rp = wk & 31;
        for (m, &um) in fws.iter().enumerate().take(end_k.min(k + 6)).skip(k + 1) {
            if (um & 0xffc0_03e0) == (0xf940_0000 | (rp << 5)) {
                return Some((k, m, um & 31, page + ((um >> 10) & 0xfff) as i64 * 8));
            }
        }
    }
    None
}

fn locate_idtech_session_getter(
    module: &Image,
    ws: &[u32],
    starts: &[i64],
) -> Result<(i64, i64, i64), MatchError> {
    let vas = idtech_find_all_cstrs(
        module.image,
        module.text_end,
        b"GetState: Unknown state in idSessionLocal",
    );
    if vas.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 idSessionLocal::GetState diagnostic string, found {}",
            vas.len()
        )));
    }
    let refs = idtech_find_adrp_add_refs(ws, &vas);
    if refs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 idSessionLocal::GetState reference, found {}",
            refs.len()
        )));
    }
    let err_adrp_abs = refs[0].0;
    let Some(fn_start) = fn_of(starts, &module.functions, (err_adrp_abs * 4) as i64) else {
        return Err(MatchError(
            "idSessionLocal::GetState reference is outside unwind functions".into(),
        ));
    };
    let fn_end = module.functions[&fn_start];
    let fws = &ws[(fn_start / 4) as usize..(fn_end / 4) as usize];
    if !(7..=32).contains(&fws.len()) {
        return Err(MatchError(format!(
            "unexpected idSessionLocal::GetState size {:#x}",
            fn_end - fn_start
        )));
    }
    let (w0, w1, w2) = (fws[0], fws[1], fws[2]);
    // `ldr w` (0xb940_0000) needs bit 22 kept: upstream engine_patches.py masks with 0xff80_03e0, which clears it and so never matched that form
    // (a deliberate divergence, bug hunt R9 C-9.1.0)
    if (w0 & 0xffc0_03e0) != 0xb940_0000 && (w0 & 0xffc0_03e0) != 0xb980_0000 {
        return Err(MatchError(
            "idSessionLocal::GetState lacks raw-state load from [x0, #off]".into(),
        ));
    }
    let r_idx = w0 & 31;
    let state_off = ((w0 >> 10) & 0xfff) as i64 * 4;
    if (w1 & 0xffc0_03ff) != (0x7100_001f | (r_idx << 5)) {
        return Err(MatchError(
            "idSessionLocal::GetState lacks table bounds cmp".into(),
        ));
    }
    let table_len = ((w1 >> 10) & 0xfff) as usize;
    if table_len < 7 || (w2 & 0xff00_001f) != 0x5400_0002 {
        return Err(MatchError(
            "idSessionLocal::GetState lacks b.hs bounds branch".into(),
        ));
    }
    let Some((p_rd, p_page)) = adrp_of(fws[3], fn_start + 12) else {
        return Err(MatchError(
            "idSessionLocal::GetState table address load does not match".into(),
        ));
    };
    if (fws[4] & 0xffc0_03e0) != (0x9100_0000 | (p_rd << 5)) {
        return Err(MatchError(
            "idSessionLocal::GetState table address load does not match".into(),
        ));
    }
    let r_tbl = fws[4] & 31;
    let table = p_page + ((fws[4] >> 10) & 0xfff) as i64;
    if fws[5] != (0xb860_7800 | (r_idx << 16) | (r_tbl << 5)) || fws[6] != 0xd65f_03c0 {
        return Err(MatchError(
            "idSessionLocal::GetState table lookup / ret does not match".into(),
        ));
    }
    if !(module.text_end <= table && table <= module.image.len() as i64 - (table_len as i64) * 4) {
        return Err(MatchError(
            "id Tech session-state table is outside the data segments".into(),
        ));
    }
    let states: Vec<u32> = (0..table_len)
        .map(|i| rd32(module.image, table as usize + i * 4))
        .collect();
    if states.iter().filter(|&&v| v == 6).count() != 1 {
        return Err(MatchError(
            "id Tech session-state table has no unique live-play state".into(),
        ));
    }
    let live_play = states.iter().position(|&v| v == 6).unwrap() as i64;
    Ok((fn_start, state_off, live_play))
}

fn locate_idtech_adaptive_present(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let starts = sorted_starts(module);
    let ws = text_words(module);

    let (getter, state_off, live_play) = locate_idtech_session_getter(module, &ws, &starts)?;
    let swap_got = idtech_find_cvar_got(module, &ws, b"r_swapInterval")?;
    let fixed_tic_got = idtech_find_cvar_got(module, &ws, b"com_fixedTic")?;
    let adaptive_tick_got = idtech_find_cvar_got(module, &ws, b"com_adaptiveTick")?;
    let immediate_got = idtech_find_cvar_got(module, &ws, b"com_adaptiveTickImmediateMode")?;

    // 1. Derive (session_got, timing_got, vtable_off, timing_flag_off, cvar_val_off) from the clock guard chain.
    let fixed_users = idtech_got_load_sites(&ws, &starts, &module.functions, fixed_tic_got);
    let adapt_users = idtech_got_load_sites(&ws, &starts, &module.functions, adaptive_tick_got);
    let imm_users = idtech_got_load_sites(&ws, &starts, &module.functions, immediate_got);
    let mut clock_cands: Vec<i64> = fixed_users
        .keys()
        .filter(|k| adapt_users.contains_key(k) && imm_users.contains_key(k))
        .copied()
        .collect();
    clock_cands.sort_unstable();

    type ClockContract = (i64, i64, i64, i64, i64);
    let mut clock_contracts: HashMap<ClockContract, Vec<(i64, i64)>> = HashMap::new();
    for fn_start in clock_cands {
        let fn_end = module.functions[&fn_start];
        let base_i = (fn_start / 4) as usize;
        let fws = &ws[base_i..(fn_end / 4) as usize];
        for &(_, ldr_abs, r_fix) in &fixed_users[&fn_start] {
            let k0 = ldr_abs - base_i;
            let mut cvar_val_off = None;
            let mut cbz1_k = None;
            for k in (k0 + 1)..fws.len().saturating_sub(1).min(k0 + 5) {
                let u = fws[k];
                if (u & 0xffc0_03e0) == (0xb940_0000 | (r_fix << 5)) {
                    let r_val = u & 31;
                    if (fws[k + 1] & 0xff00_001f) == (0x3400_0000 | r_val) {
                        cvar_val_off = Some(((u >> 10) & 0xfff) as i64 * 4);
                        cbz1_k = Some(k + 1);
                        break;
                    }
                }
            }
            let (Some(cvar_val_off), Some(cbz1_k)) = (cvar_val_off, cbz1_k) else {
                continue;
            };
            let Some((_, ad_ldr_k, r_ad, ad_got)) =
                idtech_parse_got_load(fws, base_i, cbz1_k + 1, fws.len().min(cbz1_k + 6))
            else {
                continue;
            };
            if ad_got != adaptive_tick_got || ad_ldr_k + 2 >= fws.len() {
                continue;
            }
            let u_ad = fws[ad_ldr_k + 1];
            if (u_ad & 0xffff_ffe0)
                != (0xb940_0000 | (((cvar_val_off / 4) as u32) << 10) | (r_ad << 5))
            {
                continue;
            }
            let r_adval = u_ad & 31;
            if (fws[ad_ldr_k + 2] & 0xff00_001f) != (0x3400_0000 | r_adval) {
                continue;
            }
            let cbz2_k = ad_ldr_k + 2;
            let Some((_, s_k, r_s, session_got)) =
                idtech_parse_got_load(fws, base_i, cbz2_k + 1, fws.len().min(cbz2_k + 6))
            else {
                continue;
            };
            if s_k + 6 >= fws.len() || fws[s_k + 1] != (0xf940_0000 | (r_s << 5)) {
                continue;
            }
            let (w_vt, w_fn, w_blr, w_cmp, w_bne) = (
                fws[s_k + 2],
                fws[s_k + 3],
                fws[s_k + 4],
                fws[s_k + 5],
                fws[s_k + 6],
            );
            if (w_vt & 0xffff_ffe0) != 0xf940_0000 {
                continue;
            }
            let r_vt = w_vt & 31;
            if (w_fn & 0xffc0_03e0) != (0xf940_0000 | (r_vt << 5)) {
                continue;
            }
            let r_fn = w_fn & 31;
            let vtable_off = ((w_fn >> 10) & 0xfff) as i64 * 8;
            if w_blr != (0xd63f_0000 | (r_fn << 5))
                || w_cmp != 0x7100_181f
                || (w_bne & 0xff00_001f) != 0x5400_0001
            {
                continue;
            }
            let Some((_, t_k, r_tm, timing_got)) =
                idtech_parse_got_load(fws, base_i, s_k + 7, fws.len().min(s_k + 12))
            else {
                continue;
            };
            if t_k + 3 >= fws.len() {
                continue;
            }
            let (w_tptr, w_tflg, w_tcbz) = (fws[t_k + 1], fws[t_k + 2], fws[t_k + 3]);
            if (w_tptr & 0xffff_ffe0) != (0xf940_0000 | (r_tm << 5)) {
                continue;
            }
            let r_tptr = w_tptr & 31;
            if (w_tflg & 0xffc0_03e0) != (0x3940_0000 | (r_tptr << 5)) {
                continue;
            }
            let r_tflg = w_tflg & 31;
            let timing_flag_off = ((w_tflg >> 10) & 0xfff) as i64;
            if (w_tcbz & 0xff00_001f) != (0x3400_0000 | r_tflg) {
                continue;
            }
            let contract = (
                session_got,
                timing_got,
                vtable_off,
                timing_flag_off,
                cvar_val_off,
            );
            clock_contracts
                .entry(contract)
                .or_default()
                .push((fn_end - fn_start, fn_start));
        }
    }
    if clock_contracts.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 unique id Tech adaptive clock contract, found {}",
            clock_contracts.len()
        )));
    }
    let ((session_got, timing_got, vtable_off, timing_flag_off, cvar_val_off), clocks) =
        clock_contracts.into_iter().next().unwrap();
    let clock_start = clocks.into_iter().max().unwrap().1;

    // 2. Locate the unique presenter reading r_swapInterval and applying the two-refresh floor before NVN present interval.
    let swap_users = idtech_got_load_sites(&ws, &starts, &module.functions, swap_got);
    let mut pres_hits: Vec<(i64, Found)> = Vec::new();
    for (fn_start, sites) in swap_users {
        let fn_end = module.functions[&fn_start];
        let base_i = (fn_start / 4) as usize;
        let fws = &ws[base_i..(fn_end / 4) as usize];
        let fn_ = module.function(fn_start, Vec::new());
        let targets = fn_.branch_targets();
        let mut ops: Option<Vec<cs::Ins>> = None;
        for (_, ldr_abs, r_cvar) in sites {
            let k = ldr_abs - base_i;
            if k + 6 >= fws.len() {
                continue;
            }
            let w_req = fws[k + 1];
            if (w_req & 0xffff_ffe0)
                != (0xb940_0000 | (((cvar_val_off / 4) as u32) << 10) | (r_cvar << 5))
            {
                continue;
            }
            let r_req = w_req & 31;
            let (w_tst, w_mov2, w_csel1, w_cmp, w_csel2) =
                (fws[k + 2], fws[k + 3], fws[k + 4], fws[k + 5], fws[k + 6]);
            if (w_tst & 0xffff_fc1f) != 0x7200_001f {
                continue;
            }
            let r_flag = (w_tst >> 5) & 31;
            if r_flag == r_req || r_flag == 31 {
                continue;
            }
            if !matches!(w_mov2 & 0xffff_ffe0, 0x321f_03e0 | 0x5280_0040) {
                continue;
            }
            let r_floor = w_mov2 & 31;
            if r_floor == r_req || r_floor == r_flag || r_floor == 31 {
                continue;
            }
            if w_csel1 != (0x1a9f_1000 | (r_floor << 5) | r_floor) {
                continue;
            }
            if w_cmp != (0x6b00_001f | (r_req << 16) | (r_floor << 5)) {
                continue;
            }
            if (w_csel2 & 0xffff_ffe0) != (0x1a80_c000 | (r_req << 16) | (r_floor << 5)) {
                continue;
            }
            let r_out = w_csel2 & 31;
            let site_k = k + 3;
            if (k + 2..k + 7).any(|j| targets.contains(&(fn_start + (j * 4) as i64))) {
                continue;
            }
            let tail = &fws[k + 7..fws.len().min(k + 26)];
            let cmp_out = 0x6b00_001f | (r_out << 16);
            let mov_w1 = 0x2a00_03e1 | (r_out << 16);
            let blr_idxs: Vec<usize> = tail
                .iter()
                .enumerate()
                .filter_map(|(j, &u)| ((u & 0xffff_fc1f) == 0xd63f_0000).then_some(j))
                .collect();
            if blr_idxs.len() < 2 {
                continue;
            }
            let (b1, b2) = (blr_idxs[0], blr_idxs[1]);
            if b1 + 2 >= b2
                || tail[b1 + 1] != cmp_out
                || (tail[b1 + 2] & 0xff00_001f) != 0x5400_0000
                || !tail[b1 + 3..b2].contains(&mov_w1)
            {
                continue;
            }
            if ops.is_none() {
                ops = Some(fn_.decoded()?);
            }
            let ops_ref = ops.as_ref().unwrap();
            let scratch: Vec<i64> = [10u32, 11, 12, 13, 14, 15, 16, 17, 8, 9]
                .into_iter()
                .filter(|&r| {
                    r != r_floor
                        && r != r_req
                        && r != r_flag
                        && ktgl_reg_dead_at(&fn_, ops_ref, site_k, r)
                })
                .take(3)
                .map(|r| r as i64)
                .collect();
            if scratch.len() < 3 {
                continue;
            }
            pres_hits.push((
                fn_start,
                Found {
                    values: vec![
                        ("site_off", vec![(site_k * 4) as i64]),
                        ("orig_word", vec![w_mov2 as i64]),
                        ("tst_word", vec![w_tst as i64]),
                        ("r_floor", vec![r_floor as i64]),
                        ("r_req", vec![r_req as i64]),
                        ("r_flag", vec![r_flag as i64]),
                        ("scratch", scratch),
                        ("fixed_tic", vec![fixed_tic_got]),
                        ("adaptive_tick", vec![adaptive_tick_got]),
                        ("session", vec![session_got]),
                        ("timing", vec![timing_got]),
                        ("cvar_val_off", vec![cvar_val_off]),
                        ("timing_flag_off", vec![timing_flag_off]),
                        ("vtable_off", vec![vtable_off]),
                        ("state_off", vec![state_off]),
                        ("live_play", vec![live_play]),
                    ],
                    others: vec![("clock", clock_start), ("session getter", getter)],
                },
            ));
        }
    }
    if pres_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 id Tech adaptive present site, found {}",
            pres_hits.len()
        )));
    }
    Ok(pres_hits.pop().unwrap())
}

fn idtech_adaptive_present(ctx: &mut StubCtx) -> Res<()> {
    let _clock = ctx
        .other("clock")
        .ok_or_else(|| Fail::new("KeyError: 'clock'"))?;
    let getter = ctx
        .other("session getter")
        .ok_or_else(|| Fail::new("KeyError: 'session getter'"))?;
    let fixed_tic = ctx.found_get("fixed_tic")?[0];
    let adaptive_tick = ctx.found_get("adaptive_tick")?[0];
    let session = ctx.found_get("session")?[0];
    let timing = ctx.found_get("timing")?[0];
    let site = ctx.base + ctx.found_get("site_off")?[0];
    let orig_word = ctx.found_get("orig_word")?[0] as u32;
    let tst_word = ctx.found_get("tst_word")?[0] as u32;
    let r_floor = ctx.found_get("r_floor")?[0] as u32;
    let r_req = ctx.found_get("r_req")?[0] as u32;
    let scratch = ctx.found_get("scratch")?;
    let (s0, s1, s2) = (scratch[0] as u32, scratch[1] as u32, scratch[2] as u32);
    let cvar_val_off = ctx.found_get("cvar_val_off")?[0] as u32;
    let timing_flag_off = ctx.found_get("timing_flag_off")?[0] as u32;
    let vtable_off = ctx.found_get("vtable_off")?[0] as u32;
    let state_off = ctx.found_get("state_off")?[0] as u32;
    let live_play = ctx.found_get("live_play")?[0] as u32;

    ctx.site(site, &word_hex(orig_word))?;
    let start = ctx.here();
    let mut words: Vec<u32> = Vec::new();
    let mut branches: Vec<(usize, u32)> = Vec::new();
    let keep_floor_if = |words: &mut Vec<u32>, branches: &mut Vec<(usize, u32)>, cond: u32| {
        branches.push((words.len(), cond));
        words.push(0);
    };
    let load_got = |words: &mut Vec<u32>, address: i64| -> Res<()> {
        let w = asm::adrp(s0, start + 4 * words.len() as i64, address)?;
        words.push(w);
        words.push(ldrx(s0, s0, ((address & 0xfff) / 8) as u32));
        Ok(())
    };
    words.push(0x5280_0040 | r_floor);
    keep_floor_if(&mut words, &mut branches, 0);
    words.push(0x7100_041f | (r_req << 5));
    keep_floor_if(&mut words, &mut branches, 1);
    for setting in [fixed_tic, adaptive_tick] {
        load_got(&mut words, setting)?;
        words.extend([
            0xb940_0000 | ((cvar_val_off / 4) << 10) | (s0 << 5) | s0,
            0x7100_001f | (s0 << 5),
        ]);
        keep_floor_if(&mut words, &mut branches, 0);
    }
    load_got(&mut words, timing)?;
    words.extend([
        ldrx(s0, s0, 0),
        0x3940_0000 | (timing_flag_off << 10) | (s0 << 5) | s0,
        0x7100_001f | (s0 << 5),
    ]);
    keep_floor_if(&mut words, &mut branches, 0);
    load_got(&mut words, session)?;
    words.extend([ldrx(s0, s0, 0), 0xf100_001f | (s0 << 5)]);
    keep_floor_if(&mut words, &mut branches, 0);
    words.extend([ldrx(s1, s0, 0), ldrx(s1, s1, vtable_off / 8)]);
    let w = asm::adrp(s2, start + 4 * words.len() as i64, getter)?;
    words.push(w);
    words.extend([asm::addi(s2, s2, (getter & 0xfff) as u32, 0), cmpr(s1, s2)]);
    keep_floor_if(&mut words, &mut branches, 1);
    words.push(0xb940_0000 | ((state_off / 4) << 10) | (s0 << 5) | s0);
    words.push(0x7100_001f | (live_play << 10) | (s0 << 5));
    keep_floor_if(&mut words, &mut branches, 1);
    words.push(0x5280_0000 | r_floor);
    let done = start + 4 * words.len() as i64;
    words.push(tst_word);
    words.push(b(done + 4, site + 4)?);
    for (index, condition) in branches {
        words[index] = beq(start + 4 * index as i64, done)? | condition;
    }
    for word in words {
        ctx.emit(word);
    }
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "id Tech: honor one refresh only while the gameplay clock is adaptive",
    );
    Ok(())
}

fn locate_idtech_immediate_tick_scale(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let starts = sorted_starts(module);
    let ws = text_words(module);
    let max_hz_got = idtech_find_cvar_got(module, &ws, b"com_adaptiveTickMaxHz")?;
    let users = idtech_got_load_sites(&ws, &starts, &module.functions, max_hz_got);
    let mut hits: Vec<(i64, Found)> = Vec::new();

    for fn_start in users.into_keys() {
        let fn_end = module.functions[&fn_start];
        if fn_end - fn_start > 0x400 {
            continue;
        }
        let base_i = (fn_start / 4) as usize;
        let fws = &ws[base_i..(fn_end / 4) as usize];
        let mut us_regs: HashSet<u32> = HashSet::new();
        for (k, &u) in fws.iter().enumerate() {
            if (u & 0xffff_ffe0) == 0x5288_4800 {
                let r = u & 31;
                if fws[k + 1..fws.len().min(k + 6)].contains(&(0x72a0_01e0 | r)) {
                    us_regs.insert(r);
                }
            } else if (u & 0xffff_ffe0) == 0x52a0_01e0 {
                let r = u & 31;
                if fws[k + 1..fws.len().min(k + 6)].contains(&(0x7288_4800 | r)) {
                    us_regs.insert(r);
                }
            }
        }
        if !fws
            .iter()
            .any(|&u| (u & 0xffe0_fc00) == 0x9ac0_0800 && us_regs.contains(&((u >> 5) & 31)))
        {
            continue;
        }
        let fn_ = module.function(fn_start, Vec::new());
        let targets = fn_.branch_targets();
        let mut fn_hits = Vec::new();
        let mut adrp_pages: HashMap<u32, i64> = HashMap::new();
        for (k, &u) in fws.iter().enumerate() {
            if targets.contains(&(fn_start + (k * 4) as i64)) {
                adrp_pages.clear();
            }
            if (u & 0x9f00_0000) == 0x9000_0000 {
                if let Some((rd, pg)) = adrp_of(u, ((base_i + k) * 4) as i64) {
                    adrp_pages.insert(rd, pg);
                }
                continue;
            }
            if (u & 0xffc0_0000) == 0xbd40_0000 {
                let rn = (u >> 5) & 31;
                if let Some(&pg) = adrp_pages.get(&rn) {
                    let literal = pg + ((u >> 10) & 0xfff) as i64 * 4;
                    if module.text_end <= literal
                        && literal <= module.image.len() as i64 - 4
                        && rd32(module.image, literal as usize) == 0x3f75_c290
                    {
                        let s_reg = u & 31;
                        let has_ucvtf = fws[k.saturating_sub(8)..k]
                            .iter()
                            .any(|&v| (v & 0xffff_fc00) == 0x9e23_0000);
                        let fmadd_k = (k + 1..fws.len().min(k + 8)).find(|&m| {
                            (fws[m] & 0xffe0_8000) == 0x1f00_0000
                                && (((fws[m] >> 5) & 31) == s_reg || ((fws[m] >> 16) & 31) == s_reg)
                        });
                        if has_ucvtf && let Some(fmadd_k) = fmadd_k {
                            let s_out = fws[fmadd_k] & 31;
                            let has_fcvtzu = fws[fmadd_k + 1..fws.len().min(fmadd_k + 6)]
                                .iter()
                                .any(|&v| (v & 0xffff_fce0) == (0x9e39_0000 | (s_out << 5)));
                            if has_fcvtzu && !targets.contains(&(fn_start + (k * 4) as i64)) {
                                fn_hits.push(((k * 4) as i64, u, s_reg));
                            }
                        }
                    }
                }
            }
            let rd = u & 0x1f;
            if adrp_pages.contains_key(&rd) && (u & 0xffc0_0000) != 0xbd40_0000 {
                adrp_pages.remove(&rd);
            }
        }
        if fn_hits.len() == 1 {
            let (site_off, orig_word, s_reg) = fn_hits[0];
            hits.push((
                fn_start,
                Found {
                    values: vec![
                        ("site_off", vec![site_off]),
                        ("orig_word", vec![orig_word as i64]),
                        ("s_reg", vec![s_reg as i64]),
                    ],
                    others: Vec::new(),
                },
            ));
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 id Tech immediate adaptive tick scale site, found {}",
            hits.len()
        )));
    }
    Ok(hits.pop().unwrap())
}

fn idtech_immediate_tick_scale(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + ctx.found_get("site_off")?[0];
    let orig_word = ctx.found_get("orig_word")?[0] as u32;
    let s_reg = ctx.found_get("s_reg")?[0] as u32;
    ctx.site(site, &word_hex(orig_word))?;
    ctx.put(
        site,
        &[0x1e2e_1000 | s_reg],
        "id Tech: replace 0.96f scale with 1.0f in immediate adaptive tick",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// gsys ModelResource command pool rounding
// ---------------------------------------------------------------------------

fn locate_gsys_model_cmd_pool(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let ws = text_words(module);
    let starts = sorted_starts(module);

    let parse_alloc_impl = |fn_s: i64| -> Option<(i64, i64, i64, i64)> {
        let fn_e = *module.functions.get(&fn_s)?;
        if fn_e - fn_s > 0x100 || fn_e > module.text_end {
            return None;
        }
        let fws = &ws[(fn_s / 4) as usize..(fn_e / 4) as usize];
        if !fws.iter().any(|&u| (u & 0xffff_ffe0) == 0x3940_a000) {
            return None;
        }
        if !fws.contains(&0x7900_541f) || !fws.contains(&0xf900_181f) {
            return None;
        }
        let mut adrps: HashMap<u32, i64> = HashMap::new();
        let mut got_pair: Option<(i64, i64, u32)> = None;
        let mut mgr_alloc: Option<i64> = None;
        for (idx, &u) in fws.iter().enumerate() {
            let pc = fn_s + (idx * 4) as i64;
            if let Some((rd, _)) = adrp_of(u, pc) {
                adrps.insert(rd, pc);
                continue;
            }
            if got_pair.is_none()
                && let Some((rd, rn, _)) = ldr64_of(u)
                && let Some(adrp_pc) = adrps.remove(&rn)
            {
                got_pair = Some((adrp_pc - fn_s, pc - fn_s, rd));
            } else if let Some(t2) = bl_target(u, pc)
                && module.functions.contains_key(&t2)
            {
                mgr_alloc = Some(t2);
            }
        }
        let (adrp_off, ldr_off, got_reg) = got_pair?;
        let mgr_alloc = mgr_alloc?;
        if !fws[(ldr_off / 4) as usize + 1..].contains(&(0xf940_0000 | (got_reg << 5))) {
            return None;
        }
        Some((fn_s, adrp_off, ldr_off, mgr_alloc))
    };

    let mut hits: Vec<(i64, Found)> = Vec::new();
    for (k, &w) in ws.iter().enumerate() {
        if (w & 0xffff_fc00) != 0x9108_0c00 {
            continue;
        }
        let (r_tmp, r_size) = (w & 31, (w >> 5) & 31);
        if r_tmp == 31 || r_size == 31 || r_tmp == r_size {
            continue;
        }
        let Some(s) = fn_of(&starts, &module.functions, (k * 4) as i64) else {
            continue;
        };
        let end_k = (module.functions[&s] / 4) as usize;
        let (mut and_k, mut bl_k, mut alloc_fn) = (None, None, None);
        let (mut has_w3_4, mut has_w4_1) = (false, false);
        for (j, &u) in ws.iter().enumerate().take(end_k.min(k + 12)).skip(k + 1) {
            if u == (0x927e_f401 | (r_tmp << 5)) {
                and_k = Some(j);
            } else if matches!(u, 0x5280_0083 | 0x321e_03e3) {
                has_w3_4 = true;
            } else if matches!(u, 0x5280_0024 | 0x3200_03e4) {
                has_w4_1 = true;
            } else if let Some(t) = bl_target(u, (j * 4) as i64) {
                bl_k = Some(j);
                alloc_fn = Some(t);
                break;
            } else if is_branch_or_ret(u) {
                break;
            }
        }
        let (Some(and_k), Some(bl_k), Some(alloc_fn)) = (and_k, bl_k, alloc_fn) else {
            continue;
        };
        if !has_w3_4 || !has_w4_1 || !module.functions.contains_key(&alloc_fn) {
            continue;
        }
        if !ws[bl_k + 1..end_k.min(bl_k + 28)].contains(&(0x9108_0000 | (r_size << 5) | r_size)) {
            continue;
        }
        let fn_ = module.function(s, Vec::new());
        let targets = fn_.branch_targets();
        if (k + 1..=bl_k).any(|j| targets.contains(&((j * 4) as i64))) {
            continue;
        }
        let mid_bytes = &module.image[(and_k + 1) * 4..bl_k * 4];
        let mid_ins = cs::disasm(mid_bytes, ((and_k + 1) * 4) as i64);
        if mid_ins.len() * 4 != mid_bytes.len() {
            continue;
        }
        let bad_mid = mid_ins.iter().any(|op| {
            let Some((rd, wr)) = &op.regs else {
                return true;
            };
            let reads_scratch = rd.iter().any(|&r| {
                matches!(
                    cs::reg_name(r),
                    "x8" | "w8" | "x9" | "w9" | "x10" | "w10" | "nzcv"
                )
            });
            let writes_x1 = wr.iter().any(|&r| matches!(cs::reg_name(r), "x1" | "w1"));
            reads_scratch || writes_x1
        });
        if bad_mid {
            continue;
        }

        let mut impl_info = parse_alloc_impl(alloc_fn);
        if impl_info.is_none() && module.functions[&alloc_fn] - alloc_fn <= 0xa0 {
            let mut p = alloc_fn;
            while p < module.functions[&alloc_fn] {
                if let Some(t2) = bl_target(ws[(p / 4) as usize], p)
                    && module.functions.contains_key(&t2)
                    && let Some(info) = parse_alloc_impl(t2)
                {
                    impl_info = Some(info);
                    break;
                }
                p += 4;
            }
        }
        let Some((alloc_impl, adrp_off, ldr_off, mgr_alloc)) = impl_info else {
            continue;
        };

        let me = module.functions[&mgr_alloc];
        let mws = &ws[(mgr_alloc / 4) as usize..(me / 4) as usize];
        if !mws.iter().any(|&u| (u & 0xffff_ffe0) == 0x913f_fc60) {
            continue;
        }
        if !mws.iter().any(|&u| (u & 0xffff_ffe0) == 0x5280_2100) {
            continue;
        }
        let mut flags_cands: HashSet<(u32, i64)> = HashSet::new();
        for idx in 0..mws.len().saturating_sub(1) {
            let (u, u1) = (mws[idx], mws[idx + 1]);
            if (u & 0xffc0_0000) == 0x3940_0000 {
                let (rd, rn, off) = (u & 31, (u >> 5) & 31, ((u >> 10) & 0xfff) as i64);
                if (19..=28).contains(&rn) && u1 == (0x5301_0400 | (rd << 5) | rd) {
                    let has_prev_tbz = (0..idx).any(|j| {
                        (mws[j] & 0xffff_ffe0) == (0x3940_0000 | ((off as u32) << 10) | (rn << 5))
                            && (j + 1..mws.len().min(j + 4))
                                .any(|j2| (mws[j2] & 0xfff8_001f) == (0x3600_0000 | (mws[j] & 31)))
                    });
                    if has_prev_tbz {
                        flags_cands.insert((rn, off));
                    }
                }
            }
        }
        if flags_cands.len() != 1 {
            continue;
        }
        let (mgr_reg, flags_off) = *flags_cands.iter().next().unwrap();
        let mut pool_cands: HashSet<i64> = HashSet::new();
        for (idx, &u) in mws.iter().enumerate() {
            if (u & 0xffc0_03e0) == (0xf940_0000 | (mgr_reg << 5)) {
                let rp = u & 31;
                let poff = ((u >> 10) & 0xfff) as i64 * 8;
                for j in (idx + 1)..mws.len().saturating_sub(1).min(idx + 12) {
                    if mws[j] == (0x913f_fc00 | (rp << 5) | rp)
                        && mws[j + 1] == (0x9274_cc06 | (rp << 5))
                    {
                        pool_cands.insert(poff);
                    }
                }
            }
        }
        if pool_cands.len() != 1 {
            continue;
        }
        let min_pool_off = *pool_cands.iter().next().unwrap();
        if min_pool_off % 8 != 0 || min_pool_off >= 0x8000 || flags_off >= 0x1000 {
            continue;
        }
        hits.push((
            s,
            Found {
                values: vec![
                    ("site_off", vec![(and_k * 4) as i64 - s]),
                    ("src_reg", vec![r_tmp as i64]),
                    ("adrp_off", vec![adrp_off]),
                    ("ldr_off", vec![ldr_off]),
                    ("flags_off", vec![flags_off]),
                    ("min_pool_off", vec![min_pool_off]),
                ],
                others: vec![
                    ("GPUMemBlockBase::allocImpl", alloc_impl),
                    ("GPUMemMgr::alloc", mgr_alloc),
                ],
            },
        ));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 gsys ModelResource::create cmd pool site, found {}",
            hits.len()
        )));
    }
    Ok(hits.pop().unwrap())
}

fn gsys_model_cmd_pool_round(ctx: &mut StubCtx) -> Res<()> {
    let (Some(alloc_impl), Some(_)) = (
        ctx.other("GPUMemBlockBase::allocImpl"),
        ctx.other("GPUMemMgr::alloc"),
    ) else {
        return Ok(());
    };
    let (site_off, src_reg, adrp_off, ldr_off, flags_off, min_pool_off) =
        if let Some(f) = &ctx.found {
            (
                f.get("site_off").unwrap()[0],
                f.get("src_reg").unwrap()[0] as u32,
                f.get("adrp_off").unwrap()[0],
                f.get("ldr_off").unwrap()[0],
                f.get("flags_off").unwrap()[0] as u32,
                f.get("min_pool_off").unwrap()[0] as u32,
            )
        } else {
            (0xc1c, 8, 0x2c, 0x34, 0x80, 0x78)
        };
    let gpumem_got = ctx.address(alloc_impl + adrp_off, Some(alloc_impl + ldr_off))?;
    if gpumem_got % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    let site = ctx.base + site_off;
    let orig_word = 0x927e_f401 | (src_reg << 5);
    ctx.site(site, &word_hex(orig_word))?;
    let start = ctx.here();
    ctx.emit(orig_word);
    ctx.emit(0x913f_fc28);
    ctx.emit(0x9274_cd08);
    let w = asm::adrp(9, ctx.here(), gpumem_got)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((gpumem_got & 0xfff) / 8) as u32));
    ctx.emit(0xf940_0129);
    let cbz_at = ctx.here();
    ctx.emit(0xb400_0109);
    ctx.emit(0x3940_012a | (flags_off << 10));
    let tbnz_at = ctx.here();
    ctx.emit(0x3700_00ca);
    ctx.emit(0xf940_0129 | ((min_pool_off / 8) << 10));
    ctx.emit(0x913f_fd29);
    ctx.emit(0x9274_cd29);
    ctx.emit(0xeb09_011f);
    ctx.emit(0x9a89_8101);
    if ctx.here() != cbz_at + 32 || ctx.here() != tbnz_at + 24 {
        return Err(Fail::new("AssertionError"));
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "gsys::ModelResource::create: round one-shot command pool request to pool size to avoid unused GPUMemMgr free-list metadata",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// KTGL compressed stream parallel inflate batching
// ---------------------------------------------------------------------------

fn locate_ktgl_batch_inflate_tasks(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let ws = text_words(module);
    let starts = sorted_starts(module);
    let mut hits: Vec<(i64, Found)> = Vec::new();
    let mut seen_fns: HashSet<i64> = HashSet::new();

    for (idx_abs, &w_cap) in ws.iter().enumerate() {
        if (w_cap & 0xffff_fc00) != 0xd34e_fc00 {
            continue;
        }
        let (r_chunks, r_rem) = (w_cap & 31, (w_cap >> 5) & 31);
        if !(19..=28).contains(&r_chunks) || r_rem == 31 || r_chunks == r_rem {
            continue;
        }
        let Some(fn_start) = fn_of(&starts, &module.functions, (idx_abs * 4) as i64) else {
            continue;
        };
        if seen_fns.contains(&fn_start) {
            continue;
        }
        let fn_end = module.functions[&fn_start];
        let fws = &ws[(fn_start / 4) as usize..(fn_end / 4) as usize];
        if !fws.iter().any(|&u| {
            (u & 0xffc0_0000) == 0xf940_0000
                && (0x4000..0x4100).contains(&(((u >> 10) & 0xfff) * 8))
        }) {
            continue;
        }
        seen_fns.insert(fn_start);
        let fn_ = module.function(fn_start, Vec::new());
        let ops = fn_.decoded()?;
        let targets = fn_.branch_targets();
        let cap_idx = idx_abs - (fn_start / 4) as usize;

        // 1. Straight-line from cap_site -> cbz w/xChunks -> cmp wChunks, #1 -> b.ne loop_entry.
        let (mut zero_idx, mut cmp_idx, mut loop_idx) = (None, None, None);
        let mut cap_ok = true;
        for j in (cap_idx + 1)..fws.len().saturating_sub(1).min(cap_idx + 10) {
            if targets.contains(&(fn_start + (j * 4) as i64)) {
                cap_ok = false;
                break;
            }
            let u = fws[j];
            if zero_idx.is_none() && (u & 0x7f00_001f) == (0x3400_0000 | r_chunks) {
                zero_idx = Some(j as i64 + signed_i64(((u >> 5) & 0x7ffff) as i64, 19));
                continue;
            }
            if u == (0x7100_041f | (r_chunks << 5)) {
                let nxt = fws[j + 1];
                if (nxt & 0xff00_001f) == 0x5400_0001
                    && !targets.contains(&(fn_start + ((j + 1) * 4) as i64))
                {
                    cmp_idx = Some(j);
                    loop_idx = Some((j + 1) as i64 + signed_i64(((nxt >> 5) & 0x7ffff) as i64, 19));
                }
                break;
            }
            let mn = ops[j].mn();
            if is_ktgl_flag_reader(mn)
                || relative_delta(u).is_some()
                || matches!(mn, "bl" | "br" | "blr" | "ret" | "retaa" | "retab")
            {
                cap_ok = false;
                break;
            }
        }
        let (Some(zero_idx), Some(_cmp_idx), Some(loop_idx)) = (zero_idx, cmp_idx, loop_idx) else {
            continue;
        };
        if !cap_ok || loop_idx <= cap_idx as i64 || (loop_idx as usize) >= fws.len() {
            continue;
        }
        let loop_idx = loop_idx as usize;

        // 2. At loop_entry: load [xSelf, #0x40xx], compute chunks + 1, atomically publish to [xSync, #cnt_off].
        let (mut r_self, mut r_sync, mut cnt_off, mut add1_reg, mut pub_idx) =
            (None, None, None, None, None);
        for (j, &u) in fws
            .iter()
            .enumerate()
            .take(fws.len().min(loop_idx + 14))
            .skip(loop_idx)
        {
            if r_sync.is_none() && (u & 0xffc0_0000) == 0xf940_0000 {
                let off = ((u >> 10) & 0xfff) * 8;
                let (rs, rb) = (u & 31, (u >> 5) & 31);
                if (0x4000..0x4100).contains(&off) && (19..=28).contains(&rb) && rs != 31 {
                    r_sync = Some(rs);
                    r_self = Some(rb);
                }
            }
            if add1_reg.is_none() && (u & 0xffff_ffe0) == (0x1100_0400 | (r_chunks << 5)) {
                add1_reg = Some(u & 31);
            }
            if let Some(rs) = r_sync
                && cnt_off.is_none()
                && (u & 0xffc0_03e0) == (0x9100_0000 | (rs << 5))
            {
                let cand_off = (u >> 10) & 0xfff;
                let r_cnt = u & 31;
                if cand_off > 0 {
                    for (k, &uk) in fws
                        .iter()
                        .enumerate()
                        .take(fws.len().min(j + 6))
                        .skip(j + 1)
                    {
                        let is_swpal =
                            (uk & 0xffe0_fc00) == 0xb8e0_8000 && ((uk >> 5) & 31) == r_cnt;
                        let is_stlxr =
                            (uk & 0xffe0_fc00) == 0x8800_fc00 && ((uk >> 5) & 31) == r_cnt;
                        if is_swpal || is_stlxr {
                            cnt_off = Some(cand_off);
                            pub_idx = Some(k);
                            break;
                        }
                    }
                }
            }
        }
        let (Some(r_self), Some(r_sync), Some(cnt_off), Some(_add1_reg), Some(pub_idx)) =
            (r_self, r_sync, cnt_off, add1_reg, pub_idx)
        else {
            continue;
        };

        // 3. Per-chunk dispatch loop: vtable +0x40 call on xSelf, fixed +0x4000 stride on xDone, loop count == wChunks.
        let (mut disp_back_idx, mut r_done, mut add_done_idx) = (None, None, None);
        for (j, &u) in fws.iter().enumerate().skip(pub_idx + 1) {
            if (u & 0xff00_001f) != 0x5400_0001 {
                continue;
            }
            let disp_body_i = j as i64 + signed_i64(((u >> 5) & 0x7ffff) as i64, 19);
            if !((pub_idx as i64) < disp_body_i && disp_body_i < j as i64) {
                continue;
            }
            let disp_body = disp_body_i as usize;
            let seg = &fws[disp_body..j];
            let vt_regs: HashSet<u32> = seg
                .iter()
                .filter_map(|&s| {
                    ((s & 0xffff_ffe0) == (0xf940_0000 | (r_self << 5))).then_some(s & 31)
                })
                .collect();
            let fn_regs: HashSet<u32> = seg
                .iter()
                .filter_map(|&s| {
                    ((s & 0xffff_fc00) == 0xf940_2000 && vt_regs.contains(&((s >> 5) & 31)))
                        .then_some(s & 31)
                })
                .collect();
            let has_vcall = seg
                .iter()
                .any(|&s| (s & 0xffff_fc1f) == 0xd63f_0000 && fn_regs.contains(&((s >> 5) & 31)));
            if !has_vcall {
                continue;
            }
            let done_hits: Vec<(usize, u32)> = seg
                .iter()
                .enumerate()
                .filter_map(|(k, &s)| {
                    let rd = s & 31;
                    ((s & 0xffff_fc00) == 0x9140_1000
                        && rd == ((s >> 5) & 31)
                        && (19..=28).contains(&rd)
                        && rd != r_self)
                        .then_some((disp_body + k, rd))
                })
                .collect();
            if done_hits.len() != 1 || j < 2 {
                continue;
            }
            let (cand_done_idx, cand_done) = done_hits[0];
            let w_cmp = fws[j - 1];
            let mut r_idx = None;
            if (w_cmp & 0xffe0_fc1f) == 0x6b00_001f {
                let (a, b_r) = ((w_cmp >> 5) & 31, (w_cmp >> 16) & 31);
                if a == r_chunks {
                    r_idx = Some(b_r);
                } else if b_r == r_chunks {
                    r_idx = Some(a);
                }
            }
            let Some(r_idx) = r_idx else {
                continue;
            };
            let tail_start = seg.len().saturating_sub(6);
            if !seg[tail_start..].contains(&(0x1100_0400 | (r_idx << 5) | r_idx)) {
                continue;
            }
            disp_back_idx = Some(j);
            r_done = Some(cand_done);
            add_done_idx = Some(cand_done_idx);
            break;
        }
        let (Some(disp_back_idx), Some(r_done), Some(add_done_idx)) =
            (disp_back_idx, r_done, add_done_idx)
        else {
            continue;
        };

        // 4. Drain loop -> next_site: subs xTotal, xTotal, xDone; b.hi tail_inflate.
        let (mut next_idx, mut r_total) = (None, None);
        for j in (disp_back_idx + 1)..fws.len().saturating_sub(1).min(disp_back_idx + 48) {
            let u = fws[j];
            if (u & 0xffe0_fc00) != 0xeb00_0000 {
                continue;
            }
            let (rd, rn, rm) = (u & 31, (u >> 5) & 31, (u >> 16) & 31);
            if rd != rn
                || rm != r_done
                || !(19..=28).contains(&rd)
                || rd == r_self
                || rd == r_done
                || rd == r_chunks
                || rd == r_rem
            {
                continue;
            }
            let nxt = fws[j + 1];
            if (nxt & 0xff00_001f) != 0x5400_0008 {
                continue;
            }
            let tail_idx = (j + 1) as i64 + signed_i64(((nxt >> 5) & 0x7ffff) as i64, 19);
            if !(((j + 1) as i64) < tail_idx && (tail_idx as usize) < fws.len()) {
                continue;
            }
            next_idx = Some(j);
            r_total = Some(rd);
            break;
        }
        let (Some(next_idx), Some(r_total)) = (next_idx, r_total) else {
            continue;
        };
        if zero_idx < next_idx as i64 {
            continue;
        }

        let parallel_seg = &fws[loop_idx..next_idx];
        if parallel_seg
            .iter()
            .any(|&u| (u & 0xffe0_fc00) == 0x1ac0_0800)
        {
            continue;
        }
        let drain_seg = &fws[disp_back_idx + 1..next_idx];
        let has_drain_cnt = drain_seg
            .iter()
            .any(|&u| (u & 0xffff_ffe0) == (0x9100_0000 | (cnt_off << 10) | (r_sync << 5)));
        let has_drain_bl = drain_seg.iter().any(|&u| (u & 0xfc00_0000) == 0x9400_0000);
        if !(has_drain_cnt && has_drain_bl) {
            continue;
        }

        // 5. Confirm xRem before cap_site was computed as xTotal - xDone (or x3 - xDone with mov xTotal, x3).
        let has_mov_x3 = fws[..cap_idx].contains(&(0xaa03_03e0 | r_total));
        let rem_ok = fws[cap_idx.saturating_sub(24)..cap_idx].iter().any(|&u| {
            let rn = (u >> 5) & 31;
            (u & 0xdfe0_fc00) == 0xcb00_0000
                && (u & 31) == r_rem
                && ((u >> 16) & 31) == r_done
                && (rn == r_total || (has_mov_x3 && rn == 3))
        });
        if !rem_ok {
            continue;
        }

        // 6. Verify loop-invariant preservation and scratch liveness.
        let mut preserved_ok = true;
        for (j, op) in ops.iter().enumerate().take(next_idx).skip(loop_idx) {
            if let Some((_, wr)) = &op.regs
                && wr.iter().any(|&r| cs::reg_name(r) == "sp")
            {
                preserved_ok = false;
                break;
            }
            let (_, wset) = ktgl_op_gprs(op);
            if wset.contains(&r_self) || wset.contains(&r_total) {
                preserved_ok = false;
                break;
            }
            if wset.contains(&r_done) && j != add_done_idx {
                preserved_ok = false;
                break;
            }
        }
        if !preserved_ok {
            continue;
        }
        if !ktgl_reg_dead_at(&fn_, &ops, loop_idx, r_rem) {
            continue;
        }
        if !(ktgl_reg_dead_at(&fn_, &ops, next_idx + 1, r_rem)
            && ktgl_reg_dead_at(&fn_, &ops, next_idx + 1, r_chunks))
        {
            continue;
        }

        hits.push((
            fn_start,
            Found {
                values: vec![
                    ("cap_off", vec![(cap_idx * 4) as i64]),
                    ("loop_off", vec![(loop_idx * 4) as i64]),
                    ("next_off", vec![(next_idx * 4) as i64]),
                    ("r_chunks", vec![r_chunks as i64]),
                    ("r_rem", vec![r_rem as i64]),
                    ("r_total", vec![r_total as i64]),
                    ("r_done", vec![r_done as i64]),
                    ("loop_word", vec![fws[loop_idx] as i64]),
                ],
                others: Vec::new(),
            },
        ));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 KTGL unbatched parallel inflate reader, found {}",
            hits.len()
        )));
    }
    Ok(hits.pop().unwrap())
}

fn ktgl_batch_inflate_tasks(ctx: &mut StubCtx) -> Res<()> {
    let (cap_off, loop_off, next_off, r_chunks, r_rem, r_total, r_done, loop_word) =
        if let Some(f) = &ctx.found {
            (
                f.get("cap_off").unwrap()[0],
                f.get("loop_off").unwrap()[0],
                f.get("next_off").unwrap()[0],
                f.get("r_chunks").unwrap()[0] as u32,
                f.get("r_rem").unwrap()[0] as u32,
                f.get("r_total").unwrap()[0] as u32,
                f.get("r_done").unwrap()[0] as u32,
                f.get("loop_word").unwrap()[0] as u32,
            )
        } else {
            (0x84, 0x140, 0x2a0, 26, 24, 23, 19, 0xf960_1a98)
        };
    let cap_site = ctx.base + cap_off;
    let loop_entry = ctx.base + loop_off;
    let next_site = ctx.base + next_off;

    let batch = 512u32;
    let lsr_chunks = 0xd34e_fc00 | (r_rem << 5) | r_chunks;
    let cmp_batch = 0xf100_001f | (batch << 10) | (r_chunks << 5);
    let bls_skip_mov = 0x5400_0049u32;
    let mov_batch = 0x5280_0000 | (batch << 5) | r_chunks;
    let sub_rem = 0xcb00_0000 | (r_done << 16) | (r_total << 5) | r_rem;
    let subs_total = 0xeb00_0000 | (r_done << 16) | (r_total << 5) | r_total;

    ctx.site(cap_site, &word_hex(lsr_chunks))?;
    ctx.site(loop_entry, &word_hex(loop_word))?;
    ctx.site(next_site, &word_hex(subs_total))?;

    let cap_stub = ctx.here();
    ctx.emit(lsr_chunks);
    ctx.emit(cmp_batch);
    ctx.emit(bls_skip_mov);
    ctx.emit(mov_batch);
    let w = b(ctx.here(), cap_site + 4)?;
    ctx.emit(w);

    let next_stub = ctx.here();
    ctx.emit(sub_rem);
    ctx.emit(lsr_chunks);
    let cbz_at = ctx.here();
    ctx.emit(0xb400_0000 | (5 << 5) | r_chunks);
    ctx.emit(cmp_batch);
    ctx.emit(bls_skip_mov);
    ctx.emit(mov_batch);
    let w = b(ctx.here(), loop_entry)?;
    ctx.emit(w);
    if ctx.here() != cbz_at + 20 {
        return Err(Fail::new("AssertionError"));
    }
    ctx.emit(subs_total);
    let w = b(ctx.here(), next_site + 4)?;
    ctx.emit(w);

    let w = b(cap_site, cap_stub)?;
    ctx.put(
        cap_site,
        &[w],
        "KTGL: cap parallel CInflateTask batch to 512 chunks",
    );
    let w = b(next_site, next_stub)?;
    ctx.put(
        next_site,
        &[w],
        "KTGL: loop remaining 16 KiB chunks after draining CInflateTask batch",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// HAL Basil BaseSystem initialization
// ---------------------------------------------------------------------------

const HAL_BASIL_ADD_HASH: u32 = 0x8d9b_cd82;
const HAL_BASIL_EXEC_HASH: u32 = 0x0b8e_a035;
const HAL_BASIL_CREATE_MASTER_HASH: u32 = 0xf5f9_771c;
const HAL_BASIL_ONSETUP_FMT: &[u8] = b"%s.OnSetup(UiSys.Master)\0";
const HAL_BASIL_DEFER_CAP: u32 = 12;

fn hal_basil_hash_refs(
    module: &Image,
    ws: &[u32],
    starts: &[i64],
    hash_val: u32,
) -> Vec<(i64, i64, i64)> {
    let lo16 = hash_val & 0xffff;
    let hi16 = (hash_val >> 16) & 0xffff;
    let w_lo = 0x5280_0000 | (lo16 << 5);
    let w_hi = 0x72a0_0000 | (hi16 << 5);
    let mut hits = Vec::new();
    for i in 0..ws.len().saturating_sub(5) {
        if (ws[i] & 0xffff_ffe0) != w_lo
            || (ws[i + 1] & 0xffff_ffe0) != w_hi
            || (ws[i] & 31) != (ws[i + 1] & 31)
        {
            continue;
        }
        let Some(reg_fn) = fn_of(starts, &module.functions, (i * 4) as i64) else {
            continue;
        };
        let end = module.functions[&reg_fn];
        let j_lim = ((end / 4) as usize).saturating_sub(1).min(i + 6);
        for j in (i + 2)..j_lim {
            if let Some(tgt) = adrp_add_target(module.image, (j * 4) as i64)
                && module.functions.contains_key(&tgt)
            {
                hits.push((reg_fn, (i * 4) as i64, tgt));
                break;
            }
        }
    }
    hits
}

fn hal_basil_parse_add(
    module: &Image,
    ws: &[u32],
    add_fn: i64,
    relocs: &crate::fde::Rel,
) -> Result<(u32, i64, i64), MatchError> {
    let end = module.functions[&add_fn];
    if !(0x40..=0x200).contains(&(end - add_fn)) {
        return Err(MatchError(format!(
            "HAL Basil Add {add_fn:#x} has unexpected size {:#x}",
            end - add_fn
        )));
    }
    let lo = (add_fn / 4) as usize;
    let hi = ((end / 4) as usize).min(lo + 24);
    let add_prologue = ws[lo];
    if (add_prologue & 0xff80_03ff) != 0xd100_03ff {
        return Err(MatchError(format!(
            "HAL Basil Add {add_fn:#x} prologue is not sub sp, sp, #imm"
        )));
    }
    let (mut ctx_reg, mut args_reg, mut args_offset) = (None, None, None);
    let (mut has_ldp, mut has_ldr10) = (false, false);
    let mut vtable_runners: HashSet<i64> = HashSet::new();
    for (idx, &w) in ws.iter().enumerate().take(hi).skip(lo + 1) {
        if ctx_reg.is_none() && (w & 0xffff_ffe0) == 0xf940_0000 {
            ctx_reg = Some(w & 31);
        } else if let Some(cr) = ctx_reg
            && args_reg.is_none()
            && (w & 0xffc0_03e0) == (0xf940_0000 | (cr << 5))
        {
            let off = ((w >> 10) & 0xfff) as i64 * 8;
            if 0 < off && off <= 0x7ff8 {
                args_reg = Some(w & 31);
                args_offset = Some(off);
            }
        } else if let Some(ar) = args_reg {
            if (w & 0xffff_83e0) == (0xa940_0000 | (ar << 5)) {
                has_ldp = true;
            } else if (w & 0xffff_ffe0) == (0xf940_0800 | (ar << 5)) {
                has_ldr10 = true;
            }
        }
        if idx + 1 < hi
            && let Some(vt) = adrp_add_target(module.image, (idx * 4) as i64)
            && let Some(runner) = relocs.get(vt + 0x18)
            && module.functions.contains_key(&runner)
        {
            vtable_runners.insert(runner);
        }
    }
    let Some(args_offset) = args_offset.filter(|_| has_ldp && has_ldr10) else {
        return Err(MatchError(format!(
            "HAL Basil Add {add_fn:#x} missing expected VM argument-slot layout"
        )));
    };
    if vtable_runners.len() != 1 {
        return Err(MatchError(format!(
            "HAL Basil Add {add_fn:#x}: expected 1 task-vtable runner, found {}",
            vtable_runners.len()
        )));
    }
    let runner = *vtable_runners.iter().next().unwrap();
    Ok((add_prologue, args_offset, runner))
}

fn hal_basil_parse_execute(
    module: &Image,
    ws: &[u32],
    exec_fn: i64,
    expected_args_offset: i64,
) -> Result<u32, MatchError> {
    let end = module.functions[&exec_fn];
    if !(0x40..=0x200).contains(&(end - exec_fn)) {
        return Err(MatchError(format!(
            "HAL Basil ExecuteAndWait {exec_fn:#x} has unexpected size {:#x}",
            end - exec_fn
        )));
    }
    let lo = (exec_fn / 4) as usize;
    let hi = ((end / 4) as usize).min(lo + 16);
    let exec_prologue = ws[lo];
    if (exec_prologue & 0xffc0_03e0) != 0xa980_03e0 && (exec_prologue & 0xff80_03ff) != 0xd100_03ff
    {
        return Err(MatchError(format!(
            "HAL Basil ExecuteAndWait {exec_fn:#x} has unexpected prologue {exec_prologue:#x}"
        )));
    }
    let (mut ctx_reg, mut args_reg) = (None, None);
    let mut has_queue_load = false;
    for &w in ws.iter().take(hi).skip(lo + 1) {
        if ctx_reg.is_none() && (w & 0xffff_ffe0) == 0xf940_0000 {
            ctx_reg = Some(w & 31);
        } else if let Some(cr) = ctx_reg
            && args_reg.is_none()
            && (w & 0xffc0_03e0) == (0xf940_0000 | (cr << 5))
        {
            if ((w >> 10) & 0xfff) as i64 * 8 != expected_args_offset {
                return Err(MatchError(format!(
                    "HAL Basil ExecuteAndWait {exec_fn:#x} args_offset mismatch"
                )));
            }
            args_reg = Some(w & 31);
        } else if let Some(ar) = args_reg
            && (w & 0xffff_ffe0) == (0xf940_0000 | (ar << 5))
        {
            has_queue_load = true;
            break;
        }
    }
    if !has_queue_load {
        return Err(MatchError(format!(
            "HAL Basil ExecuteAndWait {exec_fn:#x} missing VM queue argument load"
        )));
    }
    Ok(exec_prologue)
}

/// The task runner's first instruction, once it is known to load `[self + 0x10]` -> `[instance - 8]` -> `[type + 8]` (the class name)
fn hal_basil_verify_runner(module: &Image, ws: &[u32], runner_fn: i64) -> Result<u32, MatchError> {
    let end = module.functions[&runner_fn];
    let lo = (runner_fn / 4) as usize;
    let hi = (end / 4) as usize;
    let runner_prologue = ws[lo];
    if (runner_prologue & 0xff80_03ff) != 0xd100_03ff {
        return Err(MatchError(format!(
            "HAL Basil task runner {runner_fn:#x} prologue is not sub sp, sp, #imm"
        )));
    }
    let mut self_reg = None;
    for &w in ws.iter().take(hi.min(lo + 16)).skip(lo) {
        if (w & 0xffe0_ffe0) == 0xaa00_03e0
            && ((w >> 16) & 31) == 0
            && (19..=28).contains(&(w & 31))
        {
            self_reg = Some(w & 31);
            break;
        }
    }
    let Some(self_reg) = self_reg else {
        return Err(MatchError(format!(
            "HAL Basil task runner {runner_fn:#x} does not save task pointer x0"
        )));
    };
    for idx in lo..hi.saturating_sub(2) {
        let (w0, w1, w2) = (ws[idx], ws[idx + 1], ws[idx + 2]);
        let inst_reg = if (w0 & 0xffff_83e0) == (0xa941_0000 | (self_reg << 5))
            || (w0 & 0xffff_ffe0) == (0xf940_0800 | (self_reg << 5))
        {
            Some(w0 & 31)
        } else {
            None
        };
        let Some(inst_reg) = inst_reg.filter(|&r| r != 31) else {
            continue;
        };
        if (w1 & 0xffff_ffe0) == (0xf85f_8000 | (inst_reg << 5)) {
            let type_reg = w1 & 31;
            if type_reg != 31 && (w2 & 0xffff_ffe0) == (0xf940_0400 | (type_reg << 5)) {
                return Ok(runner_prologue);
            }
        }
    }
    Err(MatchError(format!(
        "HAL Basil task runner {runner_fn:#x} missing [instance - 8] -> [type + 8] class-name load"
    )))
}

/// `UiSys.Master`'s OnSetup helper (the one function that names its trace format) and its one call, inside `UiSys.Manager.CreateMaster`:
/// (CreateMaster, OnSetup, the call's offset in CreateMaster)
fn hal_basil_locate_ui_onsetup(
    module: &Image,
    ws: &[u32],
    starts: &[i64],
) -> Result<(i64, i64, i64), MatchError> {
    let mut strings = memchr::memmem::find_iter(module.image, HAL_BASIL_ONSETUP_FMT);
    let (Some(str_va), None) = (strings.next(), strings.next()) else {
        return Err(MatchError(
            "HAL Basil \"%s.OnSetup(UiSys.Master)\" string not found uniquely".into(),
        ));
    };
    let str_va = str_va as i64;
    let mut onsetup_fns: BTreeSet<i64> = BTreeSet::new();
    for i in 0..ws.len().saturating_sub(1) {
        let at = (i * 4) as i64;
        if adrp_add_target(module.image, at) == Some(str_va)
            && let Some(f) = fn_of(starts, &module.functions, at)
        {
            onsetup_fns.insert(f);
        }
    }
    if onsetup_fns.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HAL Basil UiSys.Master OnSetup function, found {}",
            onsetup_fns.len()
        )));
    }
    let onsetup_fn = *onsetup_fns.first().unwrap();
    let mut call_sites = Vec::new();
    for (i, &w) in ws.iter().enumerate() {
        let at = (i * 4) as i64;
        if bl_target(w, at) == Some(onsetup_fn)
            && let Some(f) = fn_of(starts, &module.functions, at)
        {
            call_sites.push((f, at));
        }
    }
    if call_sites.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HAL Basil OnSetup call site, found {}",
            call_sites.len()
        )));
    }
    let (create_master_fn, call_site) = call_sites[0];
    let named: BTreeSet<i64> =
        hal_basil_hash_refs(module, ws, starts, HAL_BASIL_CREATE_MASTER_HASH)
            .into_iter()
            .map(|(_, _, f)| f)
            .collect();
    if named != BTreeSet::from([create_master_fn]) {
        return Err(MatchError(format!(
            "HAL Basil CreateMaster hash (0xf5f9771c) does not match OnSetup caller {create_master_fn:#x}"
        )));
    }
    Ok((create_master_fn, onsetup_fn, call_site - create_master_fn))
}

fn locate_hal_basil_init(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let ws = text_words(module);
    let starts = sorted_starts(module);
    let add_hits = hal_basil_hash_refs(module, &ws, &starts, HAL_BASIL_ADD_HASH);
    if add_hits.is_empty() {
        return Err(MatchError(
            "HAL Basil Parallel.Manager.Add hash (0x8d9bcd82) not found".into(),
        ));
    }
    let exec_hits = hal_basil_hash_refs(module, &ws, &starts, HAL_BASIL_EXEC_HASH);
    if exec_hits.is_empty() {
        return Err(MatchError(
            "HAL Basil Parallel.Manager.ExecuteAndWait hash (0x0b8ea035) not found".into(),
        ));
    }
    let mut pairs: BTreeSet<(i64, i64)> = BTreeSet::new();
    for &(reg_a, _, add_fn) in &add_hits {
        for &(reg_e, _, exec_fn) in &exec_hits {
            if reg_a == reg_e && add_fn != exec_fn {
                pairs.insert((add_fn, exec_fn));
            }
        }
    }
    if pairs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HAL Basil Add/ExecuteAndWait pair, found {}",
            pairs.len()
        )));
    }
    let (add_fn, exec_fn) = *pairs.iter().next().unwrap();
    let relocs = crate::fde::got_values(module.image);
    let (add_prologue, args_offset, runner_fn) = hal_basil_parse_add(module, &ws, add_fn, &relocs)?;
    let exec_prologue = hal_basil_parse_execute(module, &ws, exec_fn, args_offset)?;
    let runner_prologue = hal_basil_verify_runner(module, &ws, runner_fn)?;
    let (create_master_fn, onsetup_fn, onsetup_call_off) =
        hal_basil_locate_ui_onsetup(module, &ws, &starts)?;
    Ok((
        add_fn,
        Found {
            values: vec![
                ("args_offset", vec![args_offset]),
                ("add_prologue", vec![add_prologue as i64]),
                ("execute_prologue", vec![exec_prologue as i64]),
                ("runner_prologue", vec![runner_prologue as i64]),
                ("onsetup_call_off", vec![onsetup_call_off]),
            ],
            others: vec![
                ("execute and wait", exec_fn),
                ("task runner", runner_fn),
                ("create master", create_master_fn),
                ("ui onsetup", onsetup_fn),
            ],
        },
    ))
}

/// Where a word of [`BasilStub`] points: one of its labels, or an address of the module
#[derive(Clone, Copy)]
enum To {
    Label(&'static str),
    At(i64),
}

/// The word at a pc that reaches an address
type Encode = Box<dyn Fn(i64, i64) -> ibuilder_a64::asm::Result<u32>>;

/// The stub's words, assembled once every label is known (the Python's list of words and `lambda pc`)
struct BasilStub {
    start: i64,
    words: Vec<(To, Encode)>,
    labels: BTreeMap<&'static str, i64>,
}

impl BasilStub {
    fn label(&mut self, name: &'static str) {
        self.labels
            .insert(name, self.start + 4 * self.words.len() as i64);
    }
    fn raw(&mut self, words: &[u32]) {
        for &w in words {
            self.words.push((To::At(0), Box::new(move |_, _| Ok(w))));
        }
    }
    fn to(
        &mut self,
        to: To,
        encode: impl Fn(i64, i64) -> ibuilder_a64::asm::Result<u32> + 'static,
    ) {
        self.words.push((to, Box::new(encode)));
    }
    /// adrp + add
    fn addr(&mut self, reg: u32, to: To) {
        self.to(to, move |pc, t| asm::adrp(reg, pc, t));
        self.to(to, move |_, t| {
            Ok(asm::addi(reg, reg, (t & 0xfff) as u32, 0))
        });
    }
    fn cbz_x(&mut self, reg: u32, label: &'static str) {
        self.to(To::Label(label), move |pc, t| {
            Ok(cbnzw(reg, pc, t)? ^ 0x8100_0000)
        });
    }
    fn cbnz_x(&mut self, reg: u32, label: &'static str) {
        self.to(To::Label(label), move |pc, t| {
            Ok(cbnzw(reg, pc, t)? ^ 0x8000_0000)
        });
    }
    /// b.<cond>: 1 ne, 2 hs
    fn b_cond(&mut self, cond: u32, label: &'static str) {
        self.to(To::Label(label), move |pc, t| Ok(beq(pc, t)? | cond));
    }
    /// The string at x9 against `text`, its NUL included: past the loop when they are equal, else to `fail` (x10-x12 lost)
    fn match_string(&mut self, text: &'static str, fail: &'static str, again: &'static str) {
        self.addr(10, To::Label(text));
        self.label(again);
        self.raw(&[0x3840_152b, 0x3840_154c, 0x6b0c_017f]); // ldrb w11,[x9],#1; ldrb w12,[x10],#1; cmp w11,w12
        self.b_cond(1, fail);
        self.to(To::Label(again), |pc, t| cbnzw(11, pc, t));
    }
}

/// Complete BaseSystem before Info / Decor, its `UiSys.Master::OnSetup` calls held back until Info is done (upstream 4cf671e2).
///
/// `Scn.Step.Modules.Initialize` queues InitializeBaseSystem, InitializeInfo and InitializeDecor in one parallel batch. Info reads managers BaseSystem makes, so the
/// Add of BaseSystem runs it at once (ExecuteAndWait). But BaseSystem makes an AdviceWindow whose OnSetup reads what Info makes first (a save in the middle of
/// Forgotten Land: null read at main+0x6da824), so the OnSetup calls made on BaseSystem's worker are kept and made after the batch of Info and Decor.
fn hal_basil_initialize_base_system(ctx: &mut StubCtx) -> Res<()> {
    let (Some(execute), Some(runner), Some(create_master), Some(onsetup)) = (
        ctx.other("execute and wait"),
        ctx.other("task runner"),
        ctx.other("create master"),
        ctx.other("ui onsetup"),
    ) else {
        return Ok(()); // a missing companion: install nothing
    };
    let scratch = ctx.scratch;
    if scratch == 0 {
        return Ok(());
    }
    let args_slot = (ctx.found_get("args_offset")?[0] / 8) as u32;
    let add_prologue = ctx.found_get("add_prologue")?[0] as u32;
    let execute_prologue = ctx.found_get("execute_prologue")?[0] as u32;
    let runner_prologue = ctx.found_get("runner_prologue")?[0] as u32;
    let add = ctx.base;
    let onsetup_call = create_master + ctx.found_get("onsetup_call_off")?[0];
    ctx.site(add, &word_hex(add_prologue))?;
    ctx.site(execute, &word_hex(execute_prologue))?;
    ctx.site(runner, &word_hex(runner_prologue))?;
    ctx.site(onsetup_call, &word_hex(bl(onsetup_call, onsetup)?))?;

    // Scratch layout at `scratch` (128 bytes, zero-initialized on the timing page):
    //   +0x00 defer_active  (1 while InitializeBaseSystem drains inside Add)
    //   +0x08 worker_sp     (sp of the InitializeBaseSystem worker inside the task runner)
    //   +0x10 pending_queue (Parallel.Manager* awaiting the deferred OnSetup calls)
    //   +0x18 count         (number of deferred UiSys.Master* in slots[0..11])
    //   +0x20 slots[12]     (deferred UiSys.Master* pointers)
    const DMB_ISH: u32 = 0xd503_3bbf;
    const RET: u32 = 0xd65f_03c0;
    const MOV_FP_SP: u32 = 0x9100_03fd;
    let slots = To::At(scratch);
    let mut s = BasilStub {
        start: ctx.here(),
        words: Vec::new(),
        labels: BTreeMap::new(),
    };

    // 1) Parallel.Manager.Add: drain InitializeBaseSystem before Info / Decor are added
    s.label("add_wrapper");
    s.raw(&[
        asm::stp_pre(29, 30, 31, -0x20),
        MOV_FP_SP,
        asm::strx(0, 31, 2),
    ]);
    s.to(To::Label("add_original"), bl);
    s.raw(&[
        ldrx(0, 31, 2),
        ldrx(8, 0, 0),
        ldrx(8, 8, args_slot),
        ldrx(9, 8, 2),
    ]);
    s.cbz_x(9, "add_return");
    s.match_string("method", "add_return", "add_method_loop");
    s.raw(&[ldrx(9, 8, 1)]);
    s.cbz_x(9, "add_return");
    s.raw(&[ldur(9, 9, -8), ldrx(9, 9, 1)]);
    s.cbz_x(9, "add_return");
    s.match_string("class", "add_return", "add_class_loop");
    s.addr(10, slots);
    s.raw(&[
        asm::strx(31, 10, 1), // worker_sp = 0
        asm::strx(31, 10, 2), // pending_queue = 0
        asm::strx(31, 10, 3), // count = 0
        0x5280_002b,          // mov w11, #1
        DMB_ISH,
        asm::strx(11, 10, 0), // defer_active = 1
        DMB_ISH,
        ldrx(0, 31, 2),
    ]);
    s.to(To::Label("exec_original"), bl);
    s.addr(10, slots);
    s.raw(&[
        asm::strx(31, 10, 0), // defer_active = 0
        asm::strx(31, 10, 1), // worker_sp = 0
        DMB_ISH,
        ldrx(11, 10, 3), // count
    ]);
    s.cbz_x(11, "add_return");
    s.raw(&[
        ldrx(0, 31, 2),
        ldrx(8, 0, 0),
        ldrx(8, 8, args_slot),
        ldrx(8, 8, 0),       // Parallel.Manager* queue
        asm::strx(8, 10, 2), // pending_queue = queue
    ]);
    s.label("add_return");
    s.raw(&[asm::ldp_post(29, 30, 31, 0x20), RET]);
    s.label("add_original");
    s.raw(&[add_prologue]);
    s.to(To::At(add + 4), b);

    // 2) The task runner: record worker_sp while Scn.Step.Modules runs under defer_active
    s.label("runner_wrapper");
    s.addr(16, slots);
    s.raw(&[ldrx(17, 16, 0)]); // defer_active
    s.cbnz_x(17, "runner_defer");
    s.label("runner_original");
    s.raw(&[runner_prologue]);
    s.to(To::At(runner + 4), b);
    s.label("runner_defer");
    s.raw(&[ldrx(9, 0, 2)]); // [task + 0x10] = instance
    s.cbz_x(9, "runner_original");
    s.raw(&[ldur(9, 9, -8), ldrx(9, 9, 1)]);
    s.cbz_x(9, "runner_original");
    s.match_string("class", "runner_original", "runner_class_loop");
    s.raw(&[
        asm::stp_pre(29, 30, 31, -0x10),
        MOV_FP_SP,
        asm::addi(17, 31, 0, 0), // mov x17, sp
        asm::strx(17, 16, 1),    // worker_sp = sp
        DMB_ISH,
    ]);
    s.to(To::Label("runner_original"), bl);
    s.addr(16, slots);
    s.raw(&[
        asm::strx(31, 16, 1), // worker_sp = 0
        DMB_ISH,
        asm::ldp_post(29, 30, 31, 0x10),
        RET,
    ]);

    // 3) CreateMaster's call of UiSys.Master::OnSetup: defer only on the BaseSystem worker's stack
    s.label("onsetup_wrapper");
    s.addr(16, slots);
    s.raw(&[ldrx(17, 16, 1)]); // worker_sp
    s.cbz_x(17, "onsetup_run");
    s.raw(&[
        asm::addi(9, 31, 0, 0), // mov x9, sp
        0xcb09_0229,            // sub x9, x17, x9
        0xf140_213f,            // cmp x9, #0x8000 (32 KiB)
    ]);
    s.b_cond(2, "onsetup_run");
    s.cbz_x(9, "onsetup_run");
    s.raw(&[
        ldrx(10, 16, 3),                                       // count
        0xf100_001f | (HAL_BASIL_DEFER_CAP << 10) | (10 << 5), // cmp x10, #12
    ]);
    s.b_cond(2, "onsetup_run");
    s.raw(&[
        asm::addi(11, 16, 0x20, 0), // &slots[0]
        0xf82a_7960,                // str x0, [x11, x10, lsl #3]
        asm::addi(10, 10, 1, 0),
        asm::strx(10, 16, 3), // count = count + 1
        RET,                  // deferred
    ]);
    s.label("onsetup_run");
    s.addr(16, To::At(onsetup));
    s.raw(&[asm::br(16)]);

    // 4) Parallel.Manager.ExecuteAndWait: make the deferred OnSetup calls once Info / Decor are done
    s.label("exec_wrapper");
    s.addr(16, slots);
    s.raw(&[ldrx(17, 16, 2)]); // pending_queue
    s.cbnz_x(17, "exec_check");
    s.label("exec_original");
    s.raw(&[execute_prologue]);
    s.to(To::At(execute + 4), b);
    s.label("exec_check");
    s.raw(&[
        ldrx(8, 0, 0),
        ldrx(8, 8, args_slot),
        ldrx(8, 8, 0), // queue
        cmpr(8, 17),
    ]);
    s.b_cond(1, "exec_original");
    s.raw(&[
        asm::stp_pre(29, 30, 31, -0x30),
        MOV_FP_SP,
        asm::stp(19, 20, 31, 0x10),
        asm::strx(21, 31, 4),
    ]);
    s.to(To::Label("exec_original"), bl);
    s.addr(19, slots);
    s.raw(&[
        asm::strx(31, 19, 2), // pending_queue = 0
        ldrx(20, 19, 3),      // total = count
        asm::strx(31, 19, 3), // count = 0
        asm::movx(21, 31),    // i = 0
    ]);
    s.label("flush_loop");
    s.raw(&[cmpr(21, 20)]);
    s.b_cond(2, "flush_done");
    s.raw(&[
        asm::addi(8, 19, 0x20, 0),
        0xf875_7900, // ldr x0, [x8, x21, lsl #3]
        asm::addi(21, 21, 1, 0),
    ]);
    s.addr(16, To::At(onsetup));
    s.raw(&[asm::blr(16)]);
    s.to(To::Label("flush_loop"), b);
    s.label("flush_done");
    s.raw(&[
        ldrx(21, 31, 4),
        asm::ldp(19, 20, 31, 0x10),
        asm::ldp_post(29, 30, 31, 0x30),
        RET,
    ]);

    for (name, text) in [
        ("method", b"InitializeBaseSystem\0".as_slice()),
        ("class", b"Scn.Step.Modules\0".as_slice()),
    ] {
        s.label(name);
        let mut padded = text.to_vec();
        padded.resize(text.len().next_multiple_of(4), 0);
        for w in padded.as_chunks::<4>().0 {
            s.raw(&[u32::from_le_bytes(*w)]);
        }
    }
    for (to, encode) in &s.words {
        let target = match to {
            To::Label(name) => s.labels[name],
            To::At(at) => *at,
        };
        let w = encode(ctx.here(), target)?;
        ctx.emit(w);
    }
    for (at, w, why) in [
        (
            add,
            b(add, s.labels["add_wrapper"])?,
            "HAL Basil: complete Modules.InitializeBaseSystem before Info/Decor are added",
        ),
        (
            runner,
            b(runner, s.labels["runner_wrapper"])?,
            "HAL Basil: track InitializeBaseSystem worker stack for deferred UiSys OnSetup",
        ),
        (
            onsetup_call,
            bl(onsetup_call, s.labels["onsetup_wrapper"])?,
            "HAL Basil: defer UiSys.Master::OnSetup during InitializeBaseSystem until Info completes",
        ),
        (
            execute,
            b(execute, s.labels["exec_wrapper"])?,
            "HAL Basil: flush deferred UiSys.Master::OnSetup after Info/Decor complete",
        ),
    ] {
        ctx.put(at, &[w], why);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unity 2019.3 SRP renderer cleanup after culling
// ---------------------------------------------------------------------------

const UNITY_SRP_RECURSIVE_STR: &[u8] = b"Recursive rendering is not supported in SRP";

fn unity_direct_calls(module: &Image, ws: &[u32], start: i64) -> Vec<(i64, i64, bool)> {
    let end = module.functions[&start];
    let mut out = Vec::new();
    for idx in (start / 4) as usize..(end / 4) as usize {
        let w = ws[idx];
        if (w & 0x7c00_0000) == 0x1400_0000 {
            let addr = (idx * 4) as i64;
            let tgt = addr + signed_i64((w & 0x03ff_ffff) as i64, 26) * 4;
            out.push((addr, tgt, (w >> 31) != 0));
        }
    }
    out
}

fn unity_direct_callers(module: &Image, ws: &[u32], target: i64) -> Vec<(i64, i64, bool)> {
    let mut out = Vec::new();
    for (&fs, &fe) in &module.functions {
        for idx in (fs / 4) as usize..(fe / 4) as usize {
            let w = ws[idx];
            if (w & 0x7c00_0000) == 0x1400_0000 {
                let addr = (idx * 4) as i64;
                if addr + signed_i64((w & 0x03ff_ffff) as i64, 26) * 4 == target {
                    out.push((fs, addr, (w >> 31) != 0));
                }
            }
        }
    }
    out
}

fn unity_parse_base_wrapper(
    module: &Image,
    ws: &[u32],
    base: i64,
    render_cameras: i64,
) -> Result<(i64, i64, i64), MatchError> {
    let end = module.functions[&base];
    if !(0x20..=0xc0).contains(&(end - base)) {
        return Err(MatchError(format!(
            "Unity SRP wrapper {base:#x} has unexpected size {:#x}",
            end - base
        )));
    }
    let bls: Vec<(i64, i64)> = unity_direct_calls(module, ws, base)
        .into_iter()
        .filter_map(|(addr, tgt, is_bl)| is_bl.then_some((addr, tgt)))
        .collect();
    if bls.len() != 3 || bls[0].1 != render_cameras {
        return Err(MatchError(format!(
            "Unity SRP wrapper {base:#x} does not have the 3 expected bl calls"
        )));
    }
    let (render_call, get_mgr_call, release_call) = (bls[0], bls[1], bls[2]);
    let mut saved_x1 = None;
    for &w in &ws[(base / 4) as usize..(render_call.0 / 4) as usize] {
        if (w & 0xffe0_ffe0) == 0xaa00_03e0 {
            let (rd, rm) = (w & 31, (w >> 16) & 31);
            if rd == 0 && rm != 0 {
                return Err(MatchError(format!(
                    "Unity SRP wrapper {base:#x} overwrites x0 before render_cameras"
                )));
            }
            if rm == 1 && (19..=28).contains(&rd) {
                saved_x1 = Some(rd);
            }
        } else if (w & 0x1f) == 0
            && !matches!(w & 0xffc0_03e0, 0xa900_03e0 | 0xa980_03e0 | 0xf900_03e0)
            && (w & 0xffe0_0fe0) != 0xf800_0fe0
        {
            return Err(MatchError(format!(
                "Unity SRP wrapper {base:#x} clobbers x0 before render_cameras"
            )));
        }
    }
    let Some(saved_x1) = saved_x1 else {
        return Err(MatchError(format!(
            "Unity SRP wrapper {base:#x} does not save camera-list pointer x1"
        )));
    };
    let lo = (get_mgr_call.0 / 4) as usize + 1;
    let hi = (release_call.0 / 4) as usize;
    let has_cnt_load = ws[lo..hi]
        .iter()
        .any(|&w| (w & 0xffff_ffe0) == (0xf940_0800 | (saved_x1 << 5)));
    let has_x2_zero = ws[lo.max(hi.saturating_sub(4))..hi]
        .iter()
        .any(|&w| matches!(w, 0xaa1f_03e2 | 0xd280_0002 | 0x2a1f_03e2 | 0x5280_0002));
    if !(has_cnt_load && has_x2_zero) {
        return Err(MatchError(format!(
            "Unity SRP wrapper {base:#x} missing camera-trim loop before release_renderers"
        )));
    }
    Ok((render_call.0 - base, get_mgr_call.1, release_call.1))
}

fn unity_parse_cleanup_frame(
    module: &Image,
    ws: &[u32],
    cleanup: i64,
    release_renderers: i64,
) -> Result<(i64, i64, i64), MatchError> {
    let end = module.functions[&cleanup];
    let lo = (cleanup / 4) as usize;
    let hi = (end / 4) as usize;
    let mut ctx_regs: HashMap<u32, i64> = HashMap::from([(0, 0)]);
    let mut imm_vals: HashMap<u32, i64> = HashMap::new();
    let mut loaded_ctx_offs: HashSet<i64> = HashSet::new();
    let mut hits: Vec<(i64, i64)> = Vec::new();

    for idx in lo..hi {
        let w = ws[idx];
        if (w & 0xffff_fc00) == 0xf940_0000 {
            let (rt, rn) = (w & 31, (w >> 5) & 31);
            if let Some(&off) = ctx_regs.get(&rn) {
                loaded_ctx_offs.insert(off);
            }
            ctx_regs.remove(&rt);
            imm_vals.remove(&rt);
            continue;
        }
        if (w & 0x9f00_0000) == 0x9000_0000 {
            let rd = w & 31;
            ctx_regs.remove(&rd);
            imm_vals.remove(&rd);
            continue;
        }
        if (w & 0xffe0_ffe0) == 0xaa00_03e0 {
            let (rd, rm) = (w & 31, (w >> 16) & 31);
            if rd != 31 {
                if let Some(&v) = ctx_regs.get(&rm) {
                    ctx_regs.insert(rd, v);
                } else {
                    ctx_regs.remove(&rd);
                }
                imm_vals.remove(&rd);
            }
        } else if (w & 0xff80_0000) == 0x5280_0000 {
            let rd = w & 31;
            let shift = ((w >> 21) & 3) * 16;
            if rd != 31 {
                imm_vals.insert(rd, (((w >> 5) & 0xffff) as i64) << shift);
                ctx_regs.remove(&rd);
            }
        } else if (w & 0xff80_0000) == 0x7280_0000 {
            let rd = w & 31;
            let shift = ((w >> 21) & 3) * 16;
            if let Some(cur) = imm_vals.get_mut(&rd) {
                *cur = (*cur & !(0xffffi64 << shift)) | ((((w >> 5) & 0xffff) as i64) << shift);
            }
        } else if (w & 0xff20_fc00) == 0x8b00_0000 {
            let (rd, rn, rm) = (w & 31, (w >> 5) & 31, (w >> 16) & 31);
            if rd != 31 {
                if let (Some(&c), Some(&iv)) = (ctx_regs.get(&rn), imm_vals.get(&rm)) {
                    ctx_regs.insert(rd, c + iv);
                } else if let (Some(&c), Some(&iv)) = (ctx_regs.get(&rm), imm_vals.get(&rn)) {
                    ctx_regs.insert(rd, c + iv);
                } else {
                    ctx_regs.remove(&rd);
                }
            }
        } else if (w & 0xff80_0000) == 0x9100_0000 {
            let (rd, rn) = (w & 31, (w >> 5) & 31);
            if rd != 31 {
                if rn != 31
                    && let Some(&c) = ctx_regs.get(&rn)
                {
                    let imm =
                        (((w >> 10) & 0xfff) as i64) << (if ((w >> 22) & 1) != 0 { 12 } else { 0 });
                    ctx_regs.insert(rd, c + imm);
                } else {
                    ctx_regs.remove(&rd);
                }
                imm_vals.remove(&rd);
            }
        } else if (w & 0xfc00_0000) == 0x9400_0000 {
            let tgt = (idx * 4) as i64 + signed_i64((w & 0x03ff_ffff) as i64, 26) * 4;
            if tgt == release_renderers {
                for j in (idx + 1)..hi.min(idx + 8) {
                    let wj = ws[j];
                    if (wj & 0xfc00_0000) == 0x9400_0000 {
                        let fcr = (j * 4) as i64 + signed_i64((wj & 0x03ff_ffff) as i64, 26) * 4;
                        if module.functions.contains_key(&fcr) && j >= lo + 2 {
                            let (w_arr, w_elem) = (ws[j - 2], ws[j - 1]);
                            if (w_arr & 0xffff_fc00) == 0xf940_0000
                                && (w_elem & 0xffe0_4c1f) == 0xf860_4800
                            {
                                let (arr_ptr_reg, arr_reg) = (w_arr & 31, (w_arr >> 5) & 31);
                                if ((w_elem >> 5) & 31) == arr_ptr_reg
                                    && let Some(&arr_off) = ctx_regs.get(&arr_reg)
                                {
                                    hits.push((arr_off, fcr));
                                }
                            }
                        }
                        break;
                    }
                    if (wj & 0x7c00_0000) == 0x1400_0000
                        || (wj & 0xfe00_0000) == 0x5400_0000
                        || (wj & 0x7e00_0000) == 0x3400_0000
                    {
                        break;
                    }
                }
            }
            ctx_regs.retain(|&r, _| (19..=28).contains(&r));
            imm_vals.clear();
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "Unity cleanup_frame {cleanup:#x}: expected 1 cull-results free site, found {}",
            hits.len()
        )));
    }
    let (arr_off, free_cull_results) = hits[0];
    let cnt_off = arr_off + 0x10;
    if !loaded_ctx_offs.contains(&cnt_off) {
        return Err(MatchError(format!(
            "Unity cleanup_frame {cleanup:#x}: missing results-count load at +{cnt_off:#x}"
        )));
    }
    let page = arr_off & !0xfff;
    if arr_off <= 0 || arr_off % 8 != 0 || page > 0xfff_000 || cnt_off - page > 0x7ff8 {
        return Err(MatchError(format!(
            "Unity cleanup_frame {cleanup:#x}: unencodable results offsets {arr_off:#x}/{cnt_off:#x}"
        )));
    }
    Ok((arr_off, cnt_off, free_cull_results))
}

fn unity_verify_cull_wait_chain(
    module: &Image,
    ws: &[u32],
    free_cull_results: i64,
) -> Result<(i64, i64), MatchError> {
    let f_end = module.functions[&free_cull_results];
    if !(0x20..=0x100).contains(&(f_end - free_cull_results)) {
        return Err(MatchError(format!(
            "Unity free_cull_results {free_cull_results:#x} has unexpected size {:#x}",
            f_end - free_cull_results
        )));
    }
    let f_lo = (free_cull_results / 4) as usize;
    let f_hi = (f_end / 4) as usize;
    if (ws[f_lo] & 0xff00_001f) != 0xb400_0000 {
        return Err(MatchError(format!(
            "Unity free_cull_results {free_cull_results:#x} missing null guard"
        )));
    }
    let mut saved = None;
    for &w in ws.iter().take(f_hi.min(f_lo + 8)).skip(f_lo + 1) {
        if (w & 0xffe0_ffe0) == 0xaa00_03e0
            && ((w >> 16) & 31) == 0
            && (19..=28).contains(&(w & 31))
        {
            saved = Some(w & 31);
            break;
        }
    }
    let Some(saved) = saved else {
        return Err(MatchError(format!(
            "Unity free_cull_results {free_cull_results:#x} does not save x0"
        )));
    };
    let mov_x0_saved = 0xaa00_03e0 | (saved << 16);
    let mut destroy_hits = Vec::new();
    for idx in (f_lo + 1)..f_hi {
        let w = ws[idx];
        if (w & 0xfc00_0000) == 0x9400_0000
            && ws[f_lo.max(idx.saturating_sub(2))..idx].contains(&mov_x0_saved)
            && let Some(tgt) = bl_target(w, (idx * 4) as i64)
            && module.functions.contains_key(&tgt)
        {
            destroy_hits.push(tgt);
        }
    }
    if destroy_hits.len() != 1 {
        return Err(MatchError(format!(
            "Unity free_cull_results {free_cull_results:#x}: expected 1 destroy_cull_state call, found {}",
            destroy_hits.len()
        )));
    }
    let destroy = destroy_hits[0];

    let d_end = module.functions[&destroy];
    let d_lo = (destroy / 4) as usize;
    let d_hi = (d_end / 4) as usize;
    let mut wait = None;
    for idx in d_lo..d_hi.min(d_lo + 16) {
        let w = ws[idx];
        if (w & 0xfc00_0000) == 0x9400_0000 {
            if let Some(tgt) = bl_target(w, (idx * 4) as i64)
                && module.functions.contains_key(&tgt)
            {
                wait = Some(tgt);
            }
            break;
        }
        if (w & 0xffe0_ffe0) == 0xaa00_03e0 && (w & 31) == 0 && ((w >> 16) & 31) != 0 {
            break;
        }
    }
    let Some(wait) = wait else {
        return Err(MatchError(format!(
            "Unity destroy_cull_state {destroy:#x}: missing initial wait_for_culling call"
        )));
    };

    let w_bls: Vec<(i64, i64)> = unity_direct_calls(module, ws, wait)
        .into_iter()
        .filter_map(|(addr, tgt, is_bl)| is_bl.then_some((addr, tgt)))
        .collect();
    if w_bls.len() < 6 || !w_bls.len().is_multiple_of(2) {
        return Err(MatchError(format!(
            "Unity wait_for_culling {wait:#x}: expected >=3 fence-drain pairs, found {} calls",
            w_bls.len()
        )));
    }
    let (sync_fn, clear_fn) = (w_bls[0].1, w_bls[1].1);
    if sync_fn == clear_fn {
        return Err(MatchError(format!(
            "Unity wait_for_culling {wait:#x}: sync and clear callees are identical"
        )));
    }
    for (k, &(addr, tgt)) in w_bls.iter().enumerate() {
        let expect = if k % 2 == 0 { sync_fn } else { clear_fn };
        if tgt != expect {
            return Err(MatchError(format!(
                "Unity wait_for_culling {wait:#x}: call {k} breaks alternating sync/clear pattern"
            )));
        }
        if k % 2 == 0 {
            let cidx = (addr / 4) as usize;
            let lo = ((wait / 4) as usize).max(cidx.saturating_sub(3));
            if !ws[lo..cidx]
                .iter()
                .any(|&u| matches!(u, 0x2a1f_03e1 | 0x5280_0001))
            {
                return Err(MatchError(format!(
                    "Unity wait_for_culling {wait:#x}: sync call at {addr:#x} missing w1 = 0"
                )));
            }
        }
    }
    Ok((destroy, wait))
}

fn locate_unity_renderer_cleanup(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let Some(pos) = memchr::memmem::find(img, UNITY_SRP_RECURSIVE_STR) else {
        return Err(MatchError(
            "Unity SRP recursive-rendering diagnostic string not found uniquely".into(),
        ));
    };
    if memchr::memmem::find(&img[pos + 1..], UNITY_SRP_RECURSIVE_STR).is_some() {
        return Err(MatchError(
            "Unity SRP recursive-rendering diagnostic string not found uniquely".into(),
        ));
    }
    let pos_i = pos as i64;
    let mut rc_hits = Vec::new();
    for (&s, &e) in &module.functions {
        let mut a = s;
        while a < e - 4 {
            if adrp_add_target(img, a) == Some(pos_i) {
                rc_hits.push(s);
                break;
            }
            a += 4;
        }
    }
    if rc_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Unity SRP render_cameras function, found {}",
            rc_hits.len()
        )));
    }
    let render_cameras = rc_hits[0];
    let ws = text_words(module);

    let rc_callers = unity_direct_callers(module, &ws, render_cameras);
    if rc_callers.len() != 1 || !rc_callers[0].2 {
        return Err(MatchError(format!(
            "expected 1 Unity SRP render_cameras wrapper caller, found {}",
            rc_callers.len()
        )));
    }
    let base = rc_callers[0].0;
    let (render_call_off, get_manager, release_renderers) =
        unity_parse_base_wrapper(module, &ws, base, render_cameras)?;

    let base_callers = unity_direct_callers(module, &ws, base);
    if base_callers.is_empty() {
        return Err(MatchError(format!(
            "Unity SRP wrapper {base:#x} has no callers"
        )));
    }
    let mut post_callees: BTreeSet<i64> = BTreeSet::new();
    for (fs, call_addr, _) in base_callers {
        for (addr, tgt, is_bl) in unity_direct_calls(module, &ws, fs) {
            if is_bl && addr > call_addr && module.functions.contains_key(&tgt) {
                post_callees.insert(tgt);
            }
        }
    }
    let mut cleanup_cands = Vec::new();
    for cand in post_callees {
        let targets: HashSet<i64> = unity_direct_calls(module, &ws, cand)
            .into_iter()
            .filter_map(|(_, tgt, is_bl)| is_bl.then_some(tgt))
            .collect();
        if targets.contains(&get_manager) && targets.contains(&release_renderers) {
            cleanup_cands.push(cand);
        }
    }
    if cleanup_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Unity SRP cleanup_frame callee, found {}",
            cleanup_cands.len()
        )));
    }
    let cleanup_frame = cleanup_cands[0];

    let (arr_off, cnt_off, free_cull_results) =
        unity_parse_cleanup_frame(module, &ws, cleanup_frame, release_renderers)?;
    let (destroy_cull_state, wait_for_culling) =
        unity_verify_cull_wait_chain(module, &ws, free_cull_results)?;

    Ok((
        base,
        Found {
            values: vec![
                ("render_call_off", vec![render_call_off]),
                ("arr_off", vec![arr_off]),
                ("cnt_off", vec![cnt_off]),
            ],
            others: vec![
                ("render cameras", render_cameras),
                ("release renderers", release_renderers),
                ("cleanup frame", cleanup_frame),
                ("free cull results", free_cull_results),
                ("destroy cull state", destroy_cull_state),
                ("wait for culling", wait_for_culling),
            ],
        },
    ))
}

fn unity_wait_before_renderer_release(ctx: &mut StubCtx) -> Res<()> {
    let (Some(render), Some(_), Some(_), Some(_), Some(_), Some(wait)) = (
        ctx.other("render cameras"),
        ctx.other("release renderers"),
        ctx.other("cleanup frame"),
        ctx.other("free cull results"),
        ctx.other("destroy cull state"),
        ctx.other("wait for culling"),
    ) else {
        return Ok(());
    };
    let (render_call_off, arr_off, cnt_off) = if let Some(f) = &ctx.found {
        (
            f.get("render_call_off").unwrap()[0],
            f.get("arr_off").unwrap()[0],
            f.get("cnt_off").unwrap()[0],
        )
    } else {
        (0x14, 0x10138, 0x10148)
    };
    let site = ctx.base + render_call_off;
    let page = arr_off & !0xfff;
    let arr_lo = arr_off - page;
    let cnt_lo = cnt_off - page;
    let orig = bl(site, render)?;
    ctx.site(site, &word_hex(orig))?;

    let entry = ctx.here();
    ctx.emit(asm::stp_pre(21, 30, 31, -32));
    ctx.emit(asm::stp(22, 23, 31, 16));
    ctx.emit(asm::addi(21, 0, (page >> 12) as u32, 1));
    let w = bl(ctx.here(), render)?;
    ctx.emit(w);
    ctx.emit(ldrx(22, 21, (arr_lo / 8) as u32));
    ctx.emit(ldrx(23, 21, (cnt_lo / 8) as u32));
    ctx.emit(asm::movx(21, 0));
    let loop_pc = ctx.here();
    ctx.emit(cmpr(23, 31));
    let w = beq(ctx.here(), ctx.here() + 0x18)?;
    ctx.emit(w);
    ctx.emit(ldrx(0, 22, 0));
    let w = bl(ctx.here(), wait)?;
    ctx.emit(w);
    ctx.emit(asm::addi(22, 22, 8, 0));
    ctx.emit(subi(23, 23, 1, 0));
    let w = b(ctx.here(), loop_pc)?;
    ctx.emit(w);
    ctx.emit(asm::movx(0, 21));
    ctx.emit(asm::ldp(22, 23, 31, 16));
    ctx.emit(asm::ldp_post(21, 30, 31, 32));
    ctx.emit(0xd65f03c0);
    let w = bl(site, entry)?;
    ctx.put(
        site,
        &[w],
        "Unity: join camera culling jobs before releasing renderer caches",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Anvil indirect culling count barrier
// ---------------------------------------------------------------------------

fn anvil_nvn_global(
    img: &[u8],
    text: &[u32],
    text_end: i64,
    sym: &[u8],
) -> Result<i64, MatchError> {
    let sym_str = String::from_utf8_lossy(sym);
    let mut needle = Vec::with_capacity(sym.len() + 1);
    needle.extend_from_slice(sym);
    needle.push(0);
    let te = (text_end.max(0) as usize).min(img.len());
    let Some(rel) = memchr::memmem::find(&img[te..], &needle) else {
        return Err(MatchError(format!(
            "Anvil: expected unique {sym_str} string"
        )));
    };
    let pos = (te + rel) as i64;
    if memchr::memmem::find(&img[te + rel + 1..], &needle).is_some() {
        return Err(MatchError(format!(
            "Anvil: expected unique {sym_str} string"
        )));
    }
    let refs: Vec<usize> = (0..text.len().saturating_sub(1))
        .filter(|&i| {
            (text[i] & 0x9f00_0000) == 0x9000_0000
                && adrp_add_target(img, (i * 4) as i64) == Some(pos)
        })
        .collect();
    if refs.len() != 1 {
        return Err(MatchError(format!(
            "Anvil: expected 1 reference to {sym_str}, found {}",
            refs.len()
        )));
    }
    let ri = refs[0];
    let call_i = (ri + 1..text.len().saturating_sub(2).min(ri + 10)).find(|&j| {
        (text[j] & 0xfc00_0000) == 0x9400_0000 || (text[j] & 0xffff_fc1f) == 0xd63f_0000
    });
    let Some(call_i) = call_i else {
        return Err(MatchError(format!(
            "Anvil: no GetProcAddress call after {sym_str}"
        )));
    };
    let mut stores = Vec::new();
    for j in (call_i + 1)..text.len().saturating_sub(1).min(call_i + 10) {
        if (text[j] & 0xfc00_0000) == 0x9400_0000 || (text[j] & 0xffff_fc1f) == 0xd63f_0000 {
            break;
        }
        let Some((rd, page)) = adrp_of(text[j], (j * 4) as i64) else {
            continue;
        };
        for &u in text.iter().take(text.len().min(j + 6)).skip(j + 1) {
            if (u & 0xffc0_001f) == 0xf900_0000 && ((u >> 5) & 31) == rd {
                stores.push(page + ((u >> 10) & 0xfff) as i64 * 8);
                break;
            }
        }
    }
    if stores.len() != 1 {
        return Err(MatchError(format!(
            "Anvil: expected 1 global store for {sym_str}, found {}",
            stores.len()
        )));
    }
    Ok(stores[0])
}

fn anvil_loads_global(
    words: &[u32],
    fn_start: i64,
    target_addr: i64,
    idx: usize,
) -> Option<(usize, u32)> {
    let (rd, page) = adrp_of(words[idx], fn_start + (idx * 4) as i64)?;
    if page != (target_addr & !0xfff) {
        return None;
    }
    let lo = ((target_addr & 0xfff) / 8) as u32;
    for (j, &u) in words
        .iter()
        .enumerate()
        .take(words.len().min(idx + 6))
        .skip(idx + 1)
    {
        if (u & 0xffc0_0000) == 0xf940_0000 && ((u >> 5) & 31) == rd && ((u >> 10) & 0xfff) == lo {
            return Some((j, u & 31));
        }
        if (u & 0x7c00_0000) == 0x1400_0000 || (u & 0xfe00_0000) == 0xd600_0000 {
            break;
        }
    }
    None
}

fn anvil_1d_dispatch_info(fn_: &Function, disp_g: i64, bar_g: i64) -> Option<(u32, i64, i64)> {
    let words = &fn_.words;
    let start = fn_.start;
    let mut hits = Vec::new();
    for i in 6..words.len().saturating_sub(6) {
        let Some((lo_j, fn_reg)) = anvil_loads_global(words, start, disp_g, i) else {
            continue;
        };
        let win = &words[i..words.len().min(lo_j + 6)];
        if !((win.contains(&0x3200_03e2) || win.contains(&0x5280_0022))
            && (win.contains(&0x3200_03e3) || win.contains(&0x5280_0023)))
        {
            continue;
        }
        if !win.contains(&(0xd63f_0000 | (fn_reg << 5))) {
            continue;
        }
        let cbuf_loads: Vec<u32> = win
            .iter()
            .copied()
            .filter(|&u| (u & 0xffc0_001f) == 0xf940_0000 && ((u >> 5) & 31) != fn_reg)
            .collect();
        if cbuf_loads.len() != 1 {
            continue;
        }
        let wrap_reg = (cbuf_loads[0] >> 5) & 31;
        let cbuf_off = ((cbuf_loads[0] >> 10) & 0xfff) as i64 * 8;
        if words[i - 1] != (0xf900_101f | (wrap_reg << 5)) {
            continue;
        }
        let cbnz_w = words[i - 2];
        if (cbnz_w & 0xff00_001f) != 0x3500_0001 {
            continue;
        }
        let bar_i_signed = (i - 2) as i64 + signed_i64(((cbnz_w >> 5) & 0x7ffff) as i64, 19);
        if bar_i_signed < 0 || (bar_i_signed as usize) + 4 > words.len() {
            continue;
        }
        let bar_i = bar_i_signed as usize;
        let Some((bar_lo, bar_reg)) = anvil_loads_global(words, start, bar_g, bar_i) else {
            continue;
        };
        let bar_win = &words[bar_i..words.len().min(bar_lo + 3)];
        if !bar_win.contains(&(0xf940_0000 | (((cbuf_off / 8) as u32) << 10) | (wrap_reg << 5))) {
            continue;
        }
        if !bar_win.contains(&(0xd63f_0000 | (bar_reg << 5))) {
            continue;
        }
        let pre = &words[i.saturating_sub(9)..i - 3];
        let Some(wrap_ldr) = pre
            .iter()
            .position(|&u| (u & 0xffff_fc1f) == (0xf940_0000 | wrap_reg))
        else {
            continue;
        };
        if wrap_ldr == 0 {
            continue;
        }
        let t_reg = (pre[wrap_ldr] >> 5) & 31;
        let cmd_ldr = pre[wrap_ldr - 1];
        if (cmd_ldr & 0xffc0_001f) != (0xf940_0000 | t_reg) {
            continue;
        }
        let ctx_reg = (cmd_ldr >> 5) & 31;
        let cmd_off = ((cmd_ldr >> 10) & 0xfff) as i64 * 8;
        hits.push((ctx_reg, cmd_off, cbuf_off));
    }
    if hits.len() == 1 { Some(hits[0]) } else { None }
}

fn locate_anvil_indirect_count_barrier(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let te = (text_end.max(0) as usize).min(img.len());
    let text = text_words(module);

    let layout_needle = b"FillBatchInstanceBufferLayout\0";
    let Some(rel) = memchr::memmem::find(&img[te..], layout_needle) else {
        return Err(MatchError(
            "Anvil: FillBatchInstanceBufferLayout string not found uniquely".into(),
        ));
    };
    let layout_pos = (te + rel) as i64;
    if memchr::memmem::find(&img[te + rel + 1..], layout_needle).is_some() {
        return Err(MatchError(
            "Anvil: FillBatchInstanceBufferLayout string not found uniquely".into(),
        ));
    }

    let bar_g = anvil_nvn_global(img, &text, text_end, b"nvnCommandBufferBarrier")?;
    let disp_g = anvil_nvn_global(img, &text, text_end, b"nvnCommandBufferDispatchCompute")?;
    let starts = sorted_starts(module);

    // 1. Locate FillBatchInstanceBufferLayout constructor.
    let layout_refs: Vec<i64> = (0..text.len().saturating_sub(1))
        .filter_map(|i| {
            let pc = (i * 4) as i64;
            ((text[i] & 0x9f00_0000) == 0x9000_0000 && adrp_add_target(img, pc) == Some(layout_pos))
                .then_some(pc)
        })
        .collect();
    if layout_refs.len() != 1 {
        return Err(MatchError(format!(
            "Anvil: expected 1 FillBatchInstanceBufferLayout reference, found {}",
            layout_refs.len()
        )));
    }
    let Some(ctor) = fn_of(&starts, &module.functions, layout_refs[0]) else {
        return Err(MatchError(
            "Anvil: FillBatchInstanceBufferLayout reference outside unwind function".into(),
        ));
    };

    // 2. Among callers of ctor, find the unique 1D compute clear binder taking graphics context in x1.
    let mut ctor_caller_fns: BTreeSet<i64> = BTreeSet::new();
    for (i, &w) in text.iter().enumerate() {
        let pc = (i * 4) as i64;
        if bl_target(w, pc) == Some(ctor)
            && let Some(s) = fn_of(&starts, &module.functions, pc)
        {
            ctor_caller_fns.insert(s);
        }
    }
    let mut clear_hits = Vec::new();
    for s in ctor_caller_fns {
        let fn_ = module.function(s, Vec::new());
        let Some((binder_ctx, cmd_off, cbuf_off)) = anvil_1d_dispatch_info(&fn_, disp_g, bar_g)
        else {
            continue;
        };
        let prologue = &fn_.words[..fn_.words.len().min(24)];
        if !(19..=28).contains(&binder_ctx) || !prologue.contains(&(0xaa01_03e0 | binder_ctx)) {
            continue;
        }
        clear_hits.push((s, cmd_off, cbuf_off));
    }
    if clear_hits.len() != 1 {
        return Err(MatchError(format!(
            "Anvil: expected 1 clear compute binder, found {}",
            clear_hits.len()
        )));
    }
    let (clear_start, cmd_off, cbuf_off) = clear_hits[0];

    // 3. Among callers of clear, find the unique culling pass calling clear (x5=x6=0) then a second 1D cull binder with no barrier between.
    let mut pass_hits: Vec<(i64, Found)> = Vec::new();
    for (i, &w) in text.iter().enumerate() {
        let pc = (i * 4) as i64;
        if bl_target(w, pc) != Some(clear_start) {
            continue;
        }
        let Some(caller_start) = fn_of(&starts, &module.functions, pc) else {
            continue;
        };
        let cfn = module.function(caller_start, Vec::new());
        let ci = ((pc - caller_start) / 4) as usize;
        let pre = &cfn.words[ci.saturating_sub(8)..ci];
        if !pre.contains(&0xaa1f_03e5) || !pre.contains(&0xaa1f_03e6) {
            continue;
        }
        let ctx_moves: Vec<u32> = pre
            .iter()
            .filter_map(|&u| {
                let rm = (u >> 16) & 31;
                ((u & 0xffe0_ffff) == 0xaa00_03e1 && (19..=28).contains(&rm)).then_some(rm)
            })
            .collect();
        if ctx_moves.len() != 1 {
            continue;
        }
        let ctx_reg = ctx_moves[0];
        if ci + 1 >= cfn.words.len() {
            continue;
        }
        let post_w = cfn.words[ci + 1];
        if matches!(post_w & 0x7e00_001f, 0x3400_0000 | 0x3600_0000) {
            continue;
        }
        let Some(post_ins) = cs::decode(post_w, caller_start + ((ci + 1) * 4) as i64) else {
            continue;
        };
        if let Some((rd, _)) = &post_ins.regs
            && rd
                .iter()
                .any(|&r| matches!(cs::reg_name(r), "x0" | "w0" | "x1" | "w1" | "x8" | "w8"))
        {
            continue;
        }
        let mut cull_matches = Vec::new();
        for k in (ci + 1)..cfn.words.len().min(ci + 24) {
            if anvil_loads_global(&cfn.words, caller_start, bar_g, k).is_some() {
                break;
            }
            let wk = cfn.words[k];
            let Some(tgt) = bl_target(wk, caller_start + (k * 4) as i64) else {
                continue;
            };
            if tgt == clear_start || !module.functions.contains_key(&tgt) {
                continue;
            }
            let win_lo = (ci + 1).max(k.saturating_sub(6));
            if !cfn.words[win_lo..k].contains(&(0xaa00_03e2 | (ctx_reg << 16))) {
                continue;
            }
            let cfn_tgt = module.function(tgt, Vec::new());
            if let Some((_, c_cmd, c_cbuf)) = anvil_1d_dispatch_info(&cfn_tgt, disp_g, bar_g)
                && (c_cmd, c_cbuf) == (cmd_off, cbuf_off)
            {
                cull_matches.push(((k * 4) as i64, tgt));
            }
        }
        if cull_matches.len() == 1 {
            let (cull_call_off, cull_start) = cull_matches[0];
            pass_hits.push((
                caller_start,
                Found {
                    values: vec![
                        ("clear_call", vec![(ci * 4) as i64]),
                        ("cull_call", vec![cull_call_off]),
                        ("ctx_reg", vec![ctx_reg as i64]),
                        ("cmd_off", vec![cmd_off]),
                        ("cbuf_off", vec![cbuf_off]),
                        ("barrier", vec![bar_g - caller_start]),
                    ],
                    others: vec![("clear", clear_start), ("cull", cull_start)],
                },
            ));
        }
    }
    if pass_hits.len() != 1 {
        return Err(MatchError(format!(
            "Anvil: expected 1 indirect culling pass, found {}",
            pass_hits.len()
        )));
    }
    Ok(pass_hits.pop().unwrap())
}

fn anvil_indirect_count_barrier(ctx: &mut StubCtx) -> Res<()> {
    let (Some(clear), Some(cull)) = (ctx.other("clear"), ctx.other("cull")) else {
        return Ok(());
    };
    let clear_call = ctx.base + ctx.found_get("clear_call")?[0];
    let cull_call = ctx.base + ctx.found_get("cull_call")?[0];
    let ctx_reg = ctx.found_get("ctx_reg")?[0] as u32;
    let cmd_off = ctx.found_get("cmd_off")?[0] as u32;
    let cbuf_off = ctx.found_get("cbuf_off")?[0] as u32;
    let barrier = ctx.base + ctx.found_get("barrier")?[0];
    let w = bl(clear_call, clear)?;
    ctx.site(clear_call, &word_hex(w))?;
    let w = bl(cull_call, cull)?;
    ctx.site(cull_call, &word_hex(w))?;
    let entry = ctx.here();
    ctx.emit(asm::stp_pre(31, 30, 31, -16));
    let w = bl(ctx.here(), clear)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, ctx_reg, cmd_off / 8));
    ctx.emit(ldrx(8, 8, 0));
    ctx.emit(ldrx(0, 8, cbuf_off / 8));
    ctx.emit(0x5280_0221); // mov w1, #0x11 (ORDER_PRIMITIVES | INVALIDATE_TEXTURE)
    let w = asm::adrp(8, ctx.here(), barrier)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((barrier & 0xfff) / 8) as u32));
    ctx.emit(asm::blr(8));
    ctx.emit(asm::ldp_post(31, 30, 31, 16));
    ctx.emit(asm::br(30));
    let w = bl(clear_call, entry)?;
    ctx.put(
        clear_call,
        &[w],
        "Anvil: order the indirect count clear before culling",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Unreal movie end marker timing
// ---------------------------------------------------------------------------

fn locate_unreal_movie_end_marker(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    if memchr::memmem::find(img, b"_ZN5movie7Decoder").is_none() {
        return Err(MatchError(
            "module does not reference movie::Decoder".into(),
        ));
    }

    let base_reg_num = |reg_id: u16| -> Option<u32> {
        let name = cs::reg_name(reg_id);
        let bytes = name.as_bytes();
        if bytes.len() >= 2 && (bytes[0] == b'w' || bytes[0] == b'x') {
            name[1..].parse::<u32>().ok()
        } else {
            None
        }
    };

    let mut fn_entries: Vec<(i64, i64)> = module.functions.iter().map(|(&s, &e)| (s, e)).collect();
    fn_entries.sort_unstable();

    let mut hits: Vec<(i64, Found)> = Vec::new();
    for (fn_addr, end) in fn_entries {
        let len = end - fn_addr;
        if !(0xa0..=0x400).contains(&len) || end > module.text_end {
            continue;
        }
        let fws: Vec<u32> = (fn_addr..end)
            .step_by(4)
            .map(|p| rd32(img, p as usize))
            .collect();
        if !fws.contains(&0xd503_3bbf) {
            continue;
        }
        if !fws.iter().any(|&w| (w & 0xffff_fc00) == 0xf940_3000) {
            continue;
        }

        // 1. Locate `blr xT` for AcquireOutputBufferIndex (vtable +0x60, 4 stack-slot out pointers in x1..x4) + `cbnz w0, exit`.
        let mut call_info: Option<(usize, u32, u32, u32, u32)> = None;
        for k in 6..fws.len().saturating_sub(4) {
            let w = fws[k];
            if (w & 0xffff_fc1f) != 0xd63f_0000 {
                continue;
            }
            let treg = (w >> 5) & 31;
            if treg == 31 || (fws[k + 1] & 0xff00_001f) != 0x3500_0000 {
                continue;
            }
            let mut sp_args: HashMap<u32, u32> = HashMap::new();
            let (mut vt_src, mut vt_60, mut x0_src) = (None, None, None);
            for j in (k.saturating_sub(11)..k).rev() {
                let wj = fws[j];
                if is_branch_or_ret(wj) {
                    break;
                }
                if (wj & 0xffc0_03e0) == 0x9100_03e0 && matches!(wj & 31, 1..=4) {
                    sp_args.entry(wj & 31).or_insert((wj >> 10) & 0xfff);
                } else if vt_60.is_none() && (wj & 0xffff_fc00) == 0xf940_3000 && (wj & 31) == treg
                {
                    vt_60 = Some((wj >> 5) & 31);
                } else if let Some(v60) = vt_60
                    && vt_src.is_none()
                    && (wj & 0xffff_fc00) == 0xf940_0000
                    && (wj & 31) == v60
                {
                    vt_src = Some((wj >> 5) & 31);
                } else if x0_src.is_none() && (wj & 0xffe0_ffff) == 0xaa00_03e0 {
                    x0_src = Some((wj >> 16) & 31);
                }
            }
            let distinct: HashSet<u32> = sp_args.values().copied().collect();
            if let Some(vs) = vt_src
                && sp_args.len() == 4
                && distinct.len() == 4
                && (x0_src == Some(vs) || (x0_src.is_none() && vs == 0))
                && sp_args[&2].is_multiple_of(8)
                && sp_args[&3].is_multiple_of(4)
                && sp_args[&4].is_multiple_of(4)
            {
                call_info = Some((k, vs, sp_args[&2], sp_args[&3], sp_args[&4]));
                break;
            }
        }
        let Some((call_k, dec_reg, ts_sp, flags_sp, rem_sp)) = call_info else {
            continue;
        };

        // 2. Locate the video-vs-audio decoder check right after `cbnz w0, exit`.
        let mut br_k: Option<usize> = None;
        for k in (call_k + 2)..(call_k + 8).min(fws.len().saturating_sub(2)) {
            let w = fws[k];
            if (w & 0xff00_001e) == 0x5400_0000
                && k >= call_k + 4
                && (fws[k - 1] & 0xffe0_fc1f) == 0xeb00_001f
            {
                let rn = (fws[k - 1] >> 5) & 31;
                let rm = (fws[k - 1] >> 16) & 31;
                if rn == dec_reg || rm == dec_reg {
                    let other = if rn == dec_reg { rm } else { rn };
                    if (fws[k - 2] & 0xffc0_001f) == (0xf940_0000 | other)
                        && ((fws[k - 2] >> 5) & 31) != 31
                    {
                        br_k = Some(k);
                        break;
                    }
                }
            }
        }
        let Some(br_k) = br_k else {
            continue;
        };
        let br_w = fws[br_k];
        let br_tgt =
            fn_addr + (br_k * 4) as i64 + signed_i64(((br_w >> 5) & 0x7ffff) as i64, 19) * 4;
        if !(fn_addr < br_tgt && br_tgt < end) {
            continue;
        }
        let (raw_k, video_k) = if (br_w & 1) == 0 {
            (br_k + 1, ((br_tgt - fn_addr) / 4) as usize)
        } else {
            (((br_tgt - fn_addr) / 4) as usize, br_k + 1)
        };
        if !(raw_k + 1 < fws.len() && video_k < fws.len()) {
            continue;
        }

        // 3. Verify raw_path is `ldr xTsOut, [sp, #ts_sp]; b enqueue`.
        let (raw_ldr, raw_b) = (fws[raw_k], fws[raw_k + 1]);
        let ldr_ts_sp = 0xf940_03e0 | ((ts_sp / 8) << 10);
        if (raw_ldr & 0xffff_ffe0) != ldr_ts_sp || (raw_b & 0xfc00_0000) != 0x1400_0000 {
            continue;
        }
        let ts_out_reg = raw_ldr & 31;
        if ts_out_reg == 31 {
            continue;
        }
        let enq_addr =
            fn_addr + ((raw_k + 1) * 4) as i64 + signed_i64((raw_b & 0x03ff_ffff) as i64, 26) * 4;
        if !(fn_addr + ((video_k * 4) as i64) < enq_addr && enq_addr < end) {
            continue;
        }
        let enq_k = ((enq_addr - fn_addr) / 4) as usize;

        // 4. Verify video_timing..enqueue updates a static global with a timestamp difference (`sub`)
        //    and does NOT inspect `outFlags`.
        let ldr_flags_sp = 0xb940_03e0 | ((flags_sp / 4) << 10);
        let ldr_rem_sp = 0xb940_03e0 | ((rem_sp / 4) << 10);
        let vseq = &fws[video_k..enq_k];
        if vseq.iter().any(|&w| (w & 0xffff_ffe0) == ldr_flags_sp)
            || !vseq.iter().any(|&w| (w & 0xffff_ffe0) == ldr_ts_sp)
            || !vseq.iter().any(|&w| (w & 0xff20_fc00) == 0xcb00_0000)
        {
            continue;
        }
        let mut adrp_pages: HashMap<u32, i64> = HashMap::new();
        for (j, &w) in fws.iter().enumerate().take(enq_k) {
            if let Some((rd, pg)) = adrp_of(w, fn_addr + (j * 4) as i64) {
                adrp_pages.insert(rd, pg);
            }
        }
        let mut g_stores: HashSet<i64> = HashSet::new();
        let mut g_loads: HashSet<i64> = HashSet::new();
        for &w in vseq {
            if (w & 0xffc0_0000) == 0xf900_0000 {
                let rn = (w >> 5) & 31;
                if let Some(&pg) = adrp_pages.get(&rn) {
                    g_stores.insert(pg + ((w >> 10) & 0xfff) as i64 * 8);
                }
            } else if let Some((_, rn, off)) = ldr64_of(w)
                && let Some(&pg) = adrp_pages.get(&rn)
            {
                g_loads.insert(pg + off);
            }
        }
        if g_stores.is_disjoint(&g_loads) {
            continue;
        }

        // 5. Verify enqueue..end performs TQueue enqueue (`dmb ish`), checks `outFlags == 4` (EndOfStream),
        //    and loops back on `outRemaining > 0` (`cmp wR, #0; b.gt`).
        let eseq = &fws[enq_k..];
        if !eseq.contains(&0xd503_3bbf) {
            continue;
        }
        let mut eos_ok = false;
        for j in 0..eseq.len().saturating_sub(1) {
            if (eseq[j] & 0xffff_ffe0) == ldr_flags_sp {
                let freg = eseq[j] & 31;
                if eseq[j + 1..(j + 4).min(eseq.len())].contains(&(0x7100_101f | (freg << 5))) {
                    eos_ok = true;
                    break;
                }
            }
        }
        if !eos_ok {
            continue;
        }
        let mut loop_ok = false;
        for j in 0..eseq.len().saturating_sub(2) {
            if (eseq[j] & 0xffff_ffe0) == ldr_rem_sp {
                let rreg = eseq[j] & 31;
                if eseq[j + 1] == (0x7100_001f | (rreg << 5))
                    && (eseq[j + 2] & 0xff00_001f) == 0x5400_000c
                {
                    let tgt = fn_addr
                        + ((enq_k + j + 2) * 4) as i64
                        + signed_i64(((eseq[j + 2] >> 5) & 0x7ffff) as i64, 19) * 4;
                    if fn_addr < tgt && tgt <= fn_addr + (call_k * 4) as i64 {
                        loop_ok = true;
                        break;
                    }
                }
            }
        }
        if !loop_ok {
            continue;
        }

        // 6. Verify displaced instruction at `video_k` is a non-PC-relative load writing a scratch register (0..17)
        //    that is dead on entry to `raw_path -> enqueue`.
        let site_word = fws[video_k];
        if is_pc_relative(site_word) || (site_word & 0x3fc0_0000) != 0x3940_0000 {
            continue;
        }
        let scratch_reg = site_word & 31;
        let base_rn = (site_word >> 5) & 31;
        if scratch_reg > 17 || scratch_reg == base_rn || scratch_reg == ts_out_reg {
            continue;
        }
        let enq_bytes: Vec<u8> = eseq.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut dead = false;
        for op in cs::disasm(&enq_bytes, enq_addr) {
            if op.mn() == "bl" {
                dead = true;
                break;
            }
            if let Some((reads, writes)) = &op.regs {
                if reads.iter().any(|&r| base_reg_num(r) == Some(scratch_reg)) {
                    dead = false;
                    break;
                }
                if writes.iter().any(|&r| base_reg_num(r) == Some(scratch_reg)) {
                    dead = true;
                    break;
                }
            }
            let m = op.mn();
            if m.starts_with('b') || m.starts_with("cb") || m.starts_with("tb") || m == "ret" {
                break;
            }
        }
        if !dead {
            continue;
        }

        hits.push((
            fn_addr,
            Found {
                values: vec![
                    ("site_off", vec![(video_k * 4) as i64]),
                    ("raw_off", vec![(raw_k * 4) as i64]),
                    ("flags_sp", vec![flags_sp as i64]),
                    ("scratch_reg", vec![scratch_reg as i64]),
                    ("site_word", vec![site_word as i64]),
                ],
                others: Vec::new(),
            },
        ));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Unreal movie end marker handler, found {}",
            hits.len()
        )));
    }
    Ok(hits.pop().unwrap())
}

fn unreal_movie_end_marker(ctx: &mut StubCtx) -> Res<()> {
    let f = ctx
        .found
        .as_ref()
        .ok_or_else(|| Fail::new("unreal_movie_end_marker missing found"))?;
    let site = ctx.base + f.get("site_off").unwrap()[0];
    let raw = ctx.base + f.get("raw_off").unwrap()[0];
    let flags_sp = f.get("flags_sp").unwrap()[0] as u32;
    let scratch = f.get("scratch_reg").unwrap()[0] as u32;
    let site_word = f.get("site_word").unwrap()[0] as u32;
    ctx.site(site, &word_hex(site_word))?;
    let start = ctx.here();
    ctx.emit(0xb940_03e0 | ((flags_sp / 4) << 10) | scratch); // ldr w<scratch>, [sp, #flags_sp]
    ctx.emit(0x3710_0060 | scratch); // tbnz w<scratch>, #2, +12 (BufferFlags_EndOfStream)
    ctx.emit(site_word);
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(ctx.here(), raw)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "Unreal movie player: exclude end markers from video frame timing",
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Saber visibility barrier
// ---------------------------------------------------------------------------

fn locate_saber_visibility_barrier(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let te = (text_end.max(0) as usize).min(img.len());
    let starts = sorted_starts(module);

    const PAT6: [u8; 12] = [
        0xe0, 0x07, 0x1f, 0x32, 0xe1, 0x03, 0x18, 0x2a, 0xe2, 0x03, 0x00, 0x32,
    ];
    let mut hits: Vec<i64> = Vec::new();
    let mut pos = 0usize;
    while pos < te {
        let Some(rel) = memchr::memmem::find(&img[pos..te], &PAT6) else {
            break;
        };
        let idx = pos + rel;
        hits.push(idx as i64);
        pos = idx + 4;
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Saber visibility pass-6 dispatch, found {}",
            hits.len()
        )));
    }
    let clear_setup = hits[0];
    let Some(vis) = fn_of(&starts, &module.functions, clear_setup) else {
        return Err(MatchError(format!(
            "Saber visibility pass at {clear_setup:#x} is outside unwind functions"
        )));
    };
    let vis_end = module.functions[&vis];
    let clear = clear_setup + 12;
    let Some(direct) =
        bl_target(rd32(img, clear as usize), clear).filter(|t| module.functions.contains_key(t))
    else {
        return Err(MatchError(
            "Saber visibility pass clear target missing".into(),
        ));
    };

    const PASS0_PAT: [u8; 12] = [
        0xe0, 0x03, 0x1f, 0x2a, 0xe1, 0x03, 0x18, 0x2a, 0xe2, 0x03, 0x15, 0x2a,
    ];
    let pass0_at = clear + 0x40;
    if pass0_at + 12 > vis_end || img[pass0_at as usize..pass0_at as usize + 12] != PASS0_PAT {
        return Err(MatchError(
            "Saber visibility pass 0 dispatch mismatch".into(),
        ));
    }

    const PASS2_PAT: [u8; 8] = [0x81, 0x5a, 0x45, 0xf9, 0xe0, 0x03, 0x1f, 0x32];
    const PASS3_PAT: [u8; 12] = [
        0xe0, 0x07, 0x00, 0x32, 0xe1, 0x03, 0x18, 0x2a, 0xe2, 0x03, 0x00, 0x32,
    ];
    let mut found_pass2: Option<(i64, i64, i64)> = None;
    let lim = (vis_end - 28).min(clear + 0x100);
    let mut p = clear + 0x80;
    while p < lim {
        let pu = p as usize;
        if img[pu..pu + 8] == PASS2_PAT
            && let Some(tgt) = bl_target(rd32(img, pu + 8), p + 8)
            && module.functions.contains_key(&tgt)
            && img[pu + 12..pu + 24] == PASS3_PAT
        {
            let w_ren = rd32(img, pu + 28);
            if (w_ren & 0xffc0_03ff) == 0xf940_0320 {
                let ren_off = ((w_ren >> 10) & 0xfff) as i64 * 8;
                found_pass2 = Some((p + 8, tgt, ren_off));
                break;
            }
        }
        p += 4;
    }
    let Some((test, indirect, renderer_off)) = found_pass2 else {
        return Err(MatchError(
            "Saber visibility pass 2/3 compaction pattern mismatch".into(),
        ));
    };
    if renderer_off % 8 != 0 {
        return Err(MatchError(
            "Saber visibility pass 2/3 compaction pattern mismatch".into(),
        ));
    }

    const PAT_CALL: [u8; 8] = [0x00, 0x81, 0x02, 0x91, 0x20, 0x01, 0x3f, 0xd6];
    let mut barrier_gots: HashSet<i64> = HashSet::new();
    let mut barrier_cand: Option<(i64, i64)> = None;
    pos = 0;
    while pos < te {
        let Some(rel) = memchr::memmem::find(&img[pos..te], &PAT_CALL) else {
            break;
        };
        let idx = pos + rel;
        if idx >= 16 {
            let w_ctx = rd32(img, idx - 16);
            let w_adrp = rd32(img, idx - 12);
            let w_mov = rd32(img, idx - 8);
            let w_ldr = rd32(img, idx - 4);
            if w_ctx == 0xf954_f268
                && w_mov == 0x321d_03e1
                && let Some((9, page)) = adrp_of(w_adrp, (idx - 12) as i64)
                && let Some((9, 9, off)) = ldr64_of(w_ldr)
            {
                barrier_gots.insert(page + off);
                let bi = starts.partition_point(|&s| s <= (idx - 16) as i64);
                if bi > 0
                    && (idx + 8) as i64 <= module.functions[&starts[bi - 1]]
                    && barrier_cand.is_none()
                {
                    barrier_cand = Some((starts[bi - 1], (idx - 16) as i64 - starts[bi - 1]));
                }
            }
        }
        pos = idx + 4;
    }
    let Some((barrier_fn, barrier_off)) = barrier_cand else {
        return Err(MatchError(format!(
            "expected 1 Saber NVN barrier GOT slot, found {}",
            barrier_gots.len()
        )));
    };
    if barrier_gots.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Saber NVN barrier GOT slot, found {}",
            barrier_gots.len()
        )));
    }
    Ok((
        vis,
        Found {
            values: vec![
                ("clear_off", vec![clear - vis]),
                ("pass0_off", vec![pass0_at - vis]),
                ("test_off", vec![test - vis]),
                ("renderer_off", vec![renderer_off]),
                ("barrier_off", vec![barrier_off]),
            ],
            others: vec![
                ("direct", direct),
                ("indirect", indirect),
                ("barrier", barrier_fn),
            ],
        },
    ))
}

fn saber_visibility_barrier(ctx: &mut StubCtx) -> Res<()> {
    let (Some(direct), Some(indirect), Some(barrier_path)) = (
        ctx.other("direct"),
        ctx.other("indirect"),
        ctx.other("barrier"),
    ) else {
        return Ok(());
    };
    let f = ctx
        .found
        .as_ref()
        .ok_or_else(|| Fail::new("saber_visibility_barrier missing found"))?;
    let clear = ctx.base + f.get("clear_off").unwrap()[0];
    let pass0 = ctx.base + f.get("pass0_off").unwrap()[0];
    let test = ctx.base + f.get("test_off").unwrap()[0];
    let renderer_off = f.get("renderer_off").unwrap()[0];
    let barrier_off = f.get("barrier_off").unwrap()[0];
    let ldr_ren = 0xf940_0320u32 | (((renderer_off / 8) as u32) << 10);
    ctx.site(clear - 12, "e0071f32e103182ae2030032")?;
    ctx.site(pass0, "e0031f2ae103182ae203152a")?;
    ctx.site(test - 8, "815a45f9e0031f32")?;
    ctx.site(test + 4, "e0070032e103182ae2030032")?;
    ctx.site(test + 0x14, &word_hex(ldr_ren))?;
    ctx.site(barrier_path + barrier_off, "68f254f9")?;
    ctx.site(barrier_path + barrier_off + 0x10, "0081029120013fd6")?;
    let barrier = ctx.address(
        barrier_path + barrier_off + 4,
        Some(barrier_path + barrier_off + 12),
    )?;
    for (call, target, why) in [
        (clear, direct, "order visibility clear before atomic writes"),
        (test, indirect, "order visibility writes before compaction"),
    ] {
        let orig_bl = bl(call, target)?;
        ctx.site(call, &word_hex(orig_bl))?;
        let entry = ctx.here();
        ctx.emit(asm::stp_pre(31, 30, 31, -16));
        let w = bl(ctx.here(), target)?;
        ctx.emit(w);
        ctx.emit(ldrx(8, 25, (renderer_off / 8) as u32));
        ctx.emit(ldrx(8, 8, 0x29e0 / 8));
        ctx.emit(asm::addi(0, 8, 0xa0, 0));
        ctx.emit(0x5280_0421); // mov w1, #0x21 (ORDER_PRIMITIVES | INVALIDATE_SHADER)
        let w = asm::adrp(9, ctx.here(), barrier)?;
        ctx.emit(w);
        ctx.emit(ldrx(9, 9, ((barrier & 0xfff) / 8) as u32));
        ctx.emit(asm::ldp_post(31, 30, 31, 16));
        ctx.emit(asm::br(9));
        let w = bl(call, entry)?;
        ctx.put(call, &[w], &format!("Saber: {why}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::unhex;

    fn put32(buf: &mut [u8], off: usize, w: u32) {
        buf[off..off + 4].copy_from_slice(&w.to_le_bytes());
    }

    #[test]
    fn locate_saber_visibility_barrier_finds_passes_and_nvn_got() {
        let mut img = vec![0u8; 0x1000];
        let vis = 0x100usize;
        let vis_end = 0x300usize;
        let direct = 0x400usize;
        let indirect = 0x500usize;
        let barrier_fn = 0x600usize;

        // pass 6 at vis + 0x10
        let clear_setup = vis + 0x10;
        let clear = clear_setup + 12;
        img[clear_setup..clear].copy_from_slice(&unhex("e0071f32e103182ae2030032"));
        put32(&mut img, clear, bl(clear as i64, direct as i64).unwrap());

        // pass 0 at clear + 0x40
        let pass0 = clear + 0x40;
        img[pass0..pass0 + 12].copy_from_slice(&unhex("e0031f2ae103182ae203152a"));

        // pass 2/3 at clear + 0x90
        let p2 = clear + 0x90;
        img[p2..p2 + 8].copy_from_slice(&unhex("815a45f9e0031f32"));
        put32(
            &mut img,
            p2 + 8,
            bl((p2 + 8) as i64, indirect as i64).unwrap(),
        );
        img[p2 + 12..p2 + 24].copy_from_slice(&unhex("e0070032e103182ae2030032"));
        // ldr x0, [x25, #0x638]
        put32(&mut img, p2 + 28, 0xf940_0320 | ((0x638 / 8) << 10));

        // barrier dispatcher at barrier_fn + 0x20
        let b_at = barrier_fn + 0x20;
        put32(&mut img, b_at, 0xf954_f268); // ldr x8, [x19, #0x29e0]
        put32(
            &mut img,
            b_at + 4,
            asm::adrp(9, (b_at + 4) as i64, 0x2000).unwrap(),
        );
        put32(&mut img, b_at + 8, 0x321d_03e1); // mov w1, #8
        put32(&mut img, b_at + 12, 0xf940_0529); // ldr x9, [x9, #8]
        img[b_at + 16..b_at + 24].copy_from_slice(&unhex("0081029120013fd6"));

        let mut module = Image::from_functions(
            &img,
            0x1000,
            vec![
                (vis as i64, vis_end as i64),
                (direct as i64, (direct + 0x20) as i64),
                (indirect as i64, (indirect + 0x20) as i64),
                (barrier_fn as i64, (barrier_fn + 0x80) as i64),
            ],
        );
        let (base, found) =
            locate_saber_visibility_barrier(&mut module).expect("Saber locator should match");
        assert_eq!(base, vis as i64);
        assert_eq!(found.get("renderer_off"), Some(&[0x638][..]));
        assert_eq!(found.get("barrier_off"), Some(&[0x20][..]));
        assert_eq!(
            found.others,
            vec![
                ("direct", direct as i64),
                ("indirect", indirect as i64),
                ("barrier", barrier_fn as i64),
            ]
        );
    }

    // ---- HAL Basil: upstream's test_hal_basil_init.py, the emitted code run instruction by instruction (its Unicorn replay)

    const ADD: i64 = 0x1000;
    const EXECUTE: i64 = 0x1100;
    const RUNNER: i64 = 0x1200;
    const CREATE: i64 = 0x1300;
    const ONSETUP: i64 = 0x1400;
    const ONSETUP_CALL: i64 = CREATE + 0x20;
    const CODE: i64 = 0x2_0000;
    const SCRATCH: i64 = 0x1_8000;
    const DATA: u64 = 0x3_0000;
    const STOP: i64 = 0x3_f000;
    const STACK: u64 = 0x4_fff0;
    const WORKER_STACK: u64 = 0x5_fff0;
    const OTHER_STACK: u64 = 0x6_fff0;
    const RUNNER_PROLOGUE: u32 = 0xd107_43ff; // sub sp, sp, #0x1d0
    /// Forgotten Land, then Dream Buffet: the arguments' offset in the VM context, ExecuteAndWait's first word
    const VARIANTS: [(i64, u32); 2] = [(0x80, 0xa9bd_57f6), (0x88, 0xa9bd_7bfd)];

    /// What the stub makes of a module that holds the five functions' first words: the module, the patch area's words
    fn basil(
        (args_offset, execute_prologue): (i64, u32),
        missing: Option<&str>,
        scratch: i64,
    ) -> (Vec<u8>, Vec<u8>, usize) {
        let opts = crate::rewriter::Options::default();
        let mut rw = crate::sites::tests::minimal_rw(&opts);
        let mut img = vec![0u8; 0x8000];
        put32(&mut img, ADD as usize, 0xd102_03ff); // sub sp, sp, #0x80
        put32(&mut img, EXECUTE as usize, execute_prologue);
        put32(&mut img, RUNNER as usize, RUNNER_PROLOGUE);
        put32(
            &mut img,
            ONSETUP_CALL as usize - 4,
            asm::stp_pre(29, 30, 31, -0x10),
        );
        put32(
            &mut img,
            ONSETUP_CALL as usize,
            bl(ONSETUP_CALL, ONSETUP).unwrap(),
        );
        put32(
            &mut img,
            ONSETUP_CALL as usize + 4,
            asm::ldp_post(29, 30, 31, 0x10),
        );
        put32(&mut img, ONSETUP_CALL as usize + 8, 0xd65f_03c0);
        rw.img = crate::rewriter::Img::new(img, 0x4000);
        rw.patch_off = CODE;
        let others = [
            ("execute and wait", EXECUTE),
            ("task runner", RUNNER),
            ("create master", CREATE),
            ("ui onsetup", ONSETUP),
        ];
        let mut ctx = StubCtx {
            rw: &mut rw,
            state: 0,
            base: ADD,
            render_scale: 0,
            step_max: 0,
            no_step: false,
            capabilities: Vec::new(),
            fps_ready: false,
            unity_qs: None,
            unity_target: None,
            ue_cvars: Vec::new(),
            others: others
                .map(|(l, at)| (l, (missing != Some(l)).then_some(at)))
                .to_vec(),
            found: Some(Found {
                values: vec![
                    ("args_offset", vec![args_offset]),
                    ("add_prologue", vec![0xd102_03ff]),
                    ("execute_prologue", vec![execute_prologue as i64]),
                    ("runner_prologue", vec![RUNNER_PROLOGUE as i64]),
                    ("onsetup_call_off", vec![ONSETUP_CALL - CREATE]),
                ],
                others: Vec::new(),
            }),
            scratch,
            fps_mode: 0,
            suffix: "",
            stat: "stub",
        };
        hal_basil_initialize_base_system(&mut ctx).unwrap();
        (rw.img.b.to_vec(), rw.patch_front.clone(), rw.cuts.len())
    }

    #[test]
    fn hal_basil_installs_nothing_without_a_companion_or_its_scratch() {
        for v in VARIANTS {
            let (_, words, cuts) = basil(v, None, SCRATCH);
            assert!(!words.is_empty() && cuts == 4);
            for missing in [
                "execute and wait",
                "task runner",
                "create master",
                "ui onsetup",
            ] {
                let (_, words, cuts) = basil(v, Some(missing), SCRATCH);
                assert!(words.is_empty() && cuts == 0, "{missing}");
            }
            let (_, words, cuts) = basil(v, None, 0);
            assert!(words.is_empty() && cuts == 0);
        }
    }

    /// The game around the stub: its functions' bodies are the `native` calls below, everything else runs as AArch64
    struct Vm {
        mem: Vec<u8>,
        /// x0-x30, then sp
        x: [u64; 32],
        pc: i64,
        /// (equal, carry)
        flags: (bool, bool),
        execute_prologue: u32,
        pending: Vec<(String, String)>,
        executed: Vec<String>,
        onsetup_ran: Vec<u64>,
        base_ready: bool,
        texture_ready: bool,
        /// BaseSystem makes this master on its worker, and another thread that one meanwhile
        masters: Option<(u64, u64)>,
    }

    impl Vm {
        fn new(v: (i64, u32)) -> Vm {
            let (img, words, _) = basil(v, None, SCRATCH);
            let mut mem = vec![0u8; 0x7_0000];
            mem[..img.len()].copy_from_slice(&img);
            mem[CODE as usize..CODE as usize + words.len()].copy_from_slice(&words);
            let mut vm = Vm {
                mem,
                x: [0; 32],
                pc: 0,
                flags: (false, false),
                execute_prologue: v.1,
                pending: Vec::new(),
                executed: Vec::new(),
                onsetup_ran: Vec::new(),
                base_ready: false,
                texture_ready: false,
                masters: None,
            };
            let (context, args, instance) = (DATA + 0x1000, DATA + 0x2000, DATA + 0x4020);
            for (at, value) in [
                (DATA, context),
                (context + v.0 as u64, args),
                (args, DATA + 0x3000), // the Parallel.Manager
                (args + 8, instance),
                (args + 16, DATA + 0x7000),
                (instance - 8, DATA + 0x5000),
                (DATA + 0x5008, DATA + 0x6000),
                (DATA + 0x4810, instance), // the task's instance
            ] {
                vm.put(at, value);
            }
            vm
        }
        fn put(&mut self, at: u64, v: u64) {
            self.mem[at as usize..at as usize + 8].copy_from_slice(&v.to_le_bytes());
        }
        fn get(&self, at: u64) -> u64 {
            u64::from_le_bytes(self.mem[at as usize..at as usize + 8].try_into().unwrap())
        }
        fn text(&mut self, at: u64, s: &str) {
            let at = at as usize;
            self.mem[at..at + s.len()].copy_from_slice(s.as_bytes());
            self.mem[at + s.len()] = 0;
        }
        fn read_text(&self, at: u64) -> String {
            let b = &self.mem[at as usize..];
            String::from_utf8(b[..b.iter().position(|&c| c == 0).unwrap()].to_vec()).unwrap()
        }

        /// One call on a stack of its own: x19-x29 and sp come back as they were
        fn call(&mut self, entry: i64, x0: u64, sp: u64) {
            let saved = (self.x, self.pc, self.flags);
            for r in 19..30 {
                self.x[r] = 0x90_0000 + r as u64;
            }
            (self.x[0], self.x[30], self.x[31], self.pc) = (x0, STOP as u64, sp, entry);
            let kept = self.x;
            for _ in 0..8000 {
                if self.pc == STOP {
                    break;
                }
                if !self.native() {
                    self.step();
                }
            }
            assert_eq!(self.pc, STOP, "{entry:#x} did not come back");
            assert_eq!(self.x[19..30], kept[19..30]);
            assert_eq!(self.x[31], sp);
            (self.x, self.pc, self.flags) = saved;
        }

        fn native(&mut self) -> bool {
            let sp = self.x[31];
            let frame = match self.pc - 4 {
                ADD => {
                    assert_eq!(self.x[0], DATA);
                    let task = (self.read_text(DATA + 0x7000), self.read_text(DATA + 0x6000));
                    self.pending.push(task);
                    self.x[0] = 0xdead;
                    0x80
                }
                EXECUTE => {
                    assert_eq!(self.x[0], DATA);
                    // the adverse schedule: InitializeInfo before any other queued task
                    let mut batch = std::mem::take(&mut self.pending);
                    batch.sort_by_key(|(task, _)| task != "InitializeInfo");
                    for (task, class) in batch {
                        self.text(DATA + 0x6000, &class);
                        self.text(DATA + 0x7000, &task);
                        self.call(RUNNER, DATA + 0x4800, WORKER_STACK);
                    }
                    assert_eq!(self.execute_prologue >> 22, 0x2a6); // stp ..., [sp, #-0x30]!
                    0x30
                }
                RUNNER => {
                    let task = self.read_text(DATA + 0x7000);
                    if task == "InitializeBaseSystem" {
                        self.base_ready = true;
                        if let Some((here, elsewhere)) = self.masters {
                            self.call(ONSETUP_CALL - 4, here, sp - 0x300);
                            self.call(ONSETUP_CALL - 4, elsewhere, OTHER_STACK);
                        }
                    } else if task == "InitializeInfo" {
                        assert!(
                            self.base_ready,
                            "Info read a manager BaseSystem had not made"
                        );
                        self.texture_ready = true;
                        self.call(ONSETUP_CALL - 4, 0xbbbb_0002, sp - 0x300);
                    }
                    self.executed.push(task);
                    0x1d0
                }
                _ if self.pc == ONSETUP => {
                    let master = self.x[0];
                    assert!(
                        master != 0xaaaa_0001 || self.texture_ready,
                        "AdviceWindow's OnSetup ran before Info made ReplaceTextureMaster"
                    );
                    self.onsetup_ran.push(master);
                    0
                }
                _ => return false,
            };
            assert_eq!(sp % 16, 0);
            self.x[31] = sp + frame;
            self.pc = self.x[30] as i64;
            true
        }

        fn step(&mut self) {
            let w = rd32(&self.mem, self.pc as usize);
            let (rd, rn, rm) = (
                (w & 31) as usize,
                ((w >> 5) & 31) as usize,
                ((w >> 16) & 31) as usize,
            );
            let rt2 = ((w >> 10) & 31) as usize;
            // register 31: zero as a value, sp as a base
            let regs = self.x;
            let x = move |r: usize| if r == 31 { 0 } else { regs[r] };
            let base = self.x[rn];
            let imm12 = ((w >> 10) & 0xfff) as u64;
            let imm7 = (signed_i64(((w >> 15) & 0x7f) as i64, 7) * 8) as u64;
            let mut next = self.pc + 4;
            match w {
                0xd503_3bbf => {}                                          // dmb ish
                0xd65f_03c0 => next = self.x[30] as i64,                   // ret
                _ if w & 0xffff_fc1f == 0xd61f_0000 => next = base as i64, // br
                _ if w & 0xffff_fc1f == 0xd63f_0000 => {
                    self.x[30] = next as u64; // blr
                    next = base as i64;
                }
                _ if w & 0x7c00_0000 == 0x1400_0000 => {
                    if w >> 31 == 1 {
                        self.x[30] = next as u64;
                    }
                    next = self.pc + relative_delta(w).unwrap();
                }
                _ if w & 0xff00_0010 == 0x5400_0000 => {
                    let taken = match w & 15 {
                        1 => !self.flags.0,
                        2 => self.flags.1,
                        c => panic!("condition {c}"),
                    };
                    if taken {
                        next = self.pc + relative_delta(w).unwrap();
                    }
                }
                _ if w & 0x7e00_0000 == 0x3400_0000 => {
                    let v = if w >> 31 == 1 {
                        x(rd)
                    } else {
                        x(rd) & 0xffff_ffff
                    };
                    if (v != 0) == (w & 0x0100_0000 != 0) {
                        next = self.pc + relative_delta(w).unwrap();
                    }
                }
                _ if w & 0x9f00_0000 == 0x9000_0000 => {
                    self.x[rd] = adrp_of(w, self.pc).unwrap().1 as u64;
                }
                _ if w & 0xffc0_0000 == 0x9100_0000 => self.x[rd] = base + imm12, // add
                _ if w & 0xffc0_0000 == 0xd100_0000 => self.x[rd] = base - imm12, // sub
                _ if w & 0xff80_001f == 0xf100_001f => {
                    let v = imm12 << (12 * ((w >> 22) & 1)); // cmp xn, #imm
                    self.flags = (x(rn) == v, x(rn) >= v);
                }
                _ if w & 0x7fe0_fc1f == 0x6b00_001f => {
                    self.flags = (x(rn) == x(rm), x(rn) >= x(rm)); // cmp xn, xm (bytes in the w form)
                }
                _ if w & 0xffe0_fc00 == 0xcb00_0000 => self.x[rd] = x(rn).wrapping_sub(x(rm)),
                _ if w & 0xffe0_ffe0 == 0xaa00_03e0 => self.x[rd] = x(rm), // mov
                _ if w & 0xffe0_0000 == 0x5280_0000 => self.x[rd] = ((w >> 5) & 0xffff) as u64,
                _ if w & 0xffc0_0000 == 0xf940_0000 => self.x[rd] = self.get(base + 8 * imm12),
                _ if w & 0xffc0_0000 == 0xf900_0000 => self.put(base + 8 * imm12, x(rd)),
                _ if w & 0xffff_fc00 == 0xf85f_8000 => self.x[rd] = self.get(base - 8), // ldur
                _ if w & 0xffe0_fc00 == 0xf820_7800 => self.put(base + 8 * x(rm), x(rd)),
                _ if w & 0xffe0_fc00 == 0xf860_7800 => self.x[rd] = self.get(base + 8 * x(rm)),
                _ if w & 0xffff_fc00 == 0x3840_1400 => {
                    self.x[rd] = self.mem[base as usize] as u64; // ldrb wt, [xn], #1
                    self.x[rn] = base + 1;
                }
                _ if matches!(w >> 22, 0x2a4 | 0x2a6) => {
                    let to = base.wrapping_add(imm7); // stp, stp !
                    let (a, b) = (x(rd), x(rt2));
                    self.put(to, a);
                    self.put(to + 8, b);
                    if w >> 22 == 0x2a6 {
                        self.x[rn] = to;
                    }
                }
                _ if matches!(w >> 22, 0x2a5 | 0x2a3) => {
                    let post = w >> 22 == 0x2a3; // ldp, ldp post
                    let from = if post { base } else { base.wrapping_add(imm7) };
                    self.x[rd] = self.get(from);
                    self.x[rt2] = self.get(from + 8);
                    if post {
                        self.x[rn] = base.wrapping_add(imm7);
                    }
                }
                _ => panic!("{w:#010x} at {:#x}", self.pc),
            }
            self.pc = next;
        }

        fn add(&mut self, method: &str, class: &str) {
            self.text(DATA + 0x6000, class);
            self.text(DATA + 0x7000, method);
            self.call(ADD, DATA, STACK);
        }
    }

    #[test]
    fn hal_basil_info_waits_for_base_system_and_its_onsetup_for_info() {
        for v in VARIANTS {
            let mut vm = Vm::new(v);
            let (args, manager) = (DATA + 0x2000, DATA + 0x3000);
            vm.masters = Some((0xaaaa_0001, 0xcccc_0003));
            vm.add("InitializeBaseSystem", "Scn.Step.Modules");
            // BaseSystem is done, the other thread's master was set up at once, AdviceWindow's waits
            assert_eq!(vm.executed, ["InitializeBaseSystem"]);
            assert_eq!(vm.onsetup_ran, [0xcccc_0003]);
            // another Parallel.Manager's ExecuteAndWait does not set it up
            vm.put(args, manager + 0x400);
            vm.call(EXECUTE, DATA, STACK);
            assert_eq!(vm.onsetup_ran, [0xcccc_0003]);
            vm.put(args, manager);
            vm.add("InitializeInfo", "Scn.Step.Modules");
            vm.add("InitializeDecor", "Scn.Step.Modules");
            assert_eq!(vm.pending.len(), 2);
            vm.call(EXECUTE, DATA, STACK);
            assert_eq!(
                vm.executed,
                ["InitializeBaseSystem", "InitializeInfo", "InitializeDecor"]
            );
            // Info's own during Info, then the one that waited; once only
            let ran = [0xcccc_0003, 0xbbbb_0002, 0xaaaa_0001];
            assert_eq!(vm.onsetup_ran, ran);
            vm.call(EXECUTE, DATA, STACK);
            assert_eq!(vm.onsetup_ran, ran);
        }
    }

    #[test]
    fn hal_basil_other_tasks_do_not_drain_the_queue() {
        for v in VARIANTS {
            let mut vm = Vm::new(v);
            for (method, class) in [
                ("OnUpdate", "Scn.Step.Modules"),
                ("InitializeBaseSystemExtra", "Scn.Step.Modules"),
                ("InitializeBaseSystem", "Scn.Step.ModulesExtra"),
                ("InitializeBaseSystem", "Other.Modules"),
            ] {
                vm.add(method, class);
            }
            // a null instance, a null method name
            for slot in [8, 16] {
                let args = DATA + 0x2000;
                let was = vm.get(args + slot);
                vm.put(args + slot, 0);
                vm.call(ADD, DATA, STACK);
                vm.put(args + slot, was);
            }
            assert_eq!(vm.pending.len(), 6);
            assert!(vm.executed.is_empty());
        }
    }

    /// The arguments of the decoder's call are looked for past an `adrp`, as `_relative` of the engine's tools does: only a branch ends the straight line
    #[test]
    fn locate_unreal_movie_end_marker_walks_across_adrp() {
        let mut ws = vec![0xd503_201fu32; 41];
        ws[0] = 0x9000_0015; // adrp x21, the page of the shared interval
        ws[2..12].copy_from_slice(&[
            0xf940_0288, // ldr x8, [x20]
            0x9100_23e1, // add x1, sp, #8
            0x9100_43e2, // add x2, sp, #0x10: the timestamp
            0x9000_0016, // adrp x22
            0x9100_33e3, // add x3, sp, #0xc: the flags
            0x9100_13e4, // add x4, sp, #4: what remains
            0xf940_3108, // ldr x8, [x8, #0x60]
            0xaa14_03e0, // mov x0, x20
            0xd63f_0100, // blr x8
            0x3500_03a0, // cbnz w0, the end
        ]);
        ws[12..23].copy_from_slice(&[
            0xf940_1269, // ldr x9, [x19, #0x20]: the video decoder
            0xeb14_013f, // cmp x9, x20
            0x5400_0060, // b.eq the video timing
            0xf940_0bea, // ldr x10, [sp, #0x10]
            0x1400_0008, // b the queue
            0x3940_4269, // ldrb w9, [x19, #0x10]: the site
            0xf940_0beb, // ldr x11, [sp, #0x10]
            0xf940_22ac, // ldr x12, [x21, #0x40]
            0xcb0c_016d, // sub x13, x11, x12
            0xf900_22ab, // str x11, [x21, #0x40]
            0xaa0b_03ea, // mov x10, x11
        ]);
        ws[24..32].copy_from_slice(&[
            0x5280_0009, // mov w9, #0
            0xd503_3bbf, // dmb ish
            0xb940_0fee, // ldr w14, [sp, #0xc]
            0x7100_11df, // cmp w14, #4
            0xd503_201f,
            0xb940_07ef, // ldr w15, [sp, #4]
            0x7100_01ff, // cmp w15, #0
            0x54ff_fc6c, // b.gt the call's arguments
        ]);
        ws[40] = 0xd65f_03c0;
        let locate = |ws: &[u32]| {
            let mut img = vec![0u8; 0x1000];
            for (i, w) in ws.iter().enumerate() {
                put32(&mut img, 0x100 + 4 * i, *w);
            }
            img[0x800..0x811].copy_from_slice(b"_ZN5movie7Decoder");
            let end = 0x100 + 4 * ws.len() as i64;
            let mut module = Image::from_functions(&img, 0x400, vec![(0x100, end)]);
            locate_unreal_movie_end_marker(&mut module).map(|(at, _)| at)
        };
        assert_eq!(locate(&ws).ok(), Some(0x100));
        ws[5] = 0xb400_0048; // cbz x8: a branch ends the walk
        assert!(locate(&ws).is_err());
    }

    #[test]
    fn locate_unreal_movie_end_marker_rejects_without_decoder_symbol() {
        let img = vec![0u8; 0x200];
        let mut module = Image::from_functions(&img, 0x200, vec![(0, 0x100)]);
        assert!(locate_unreal_movie_end_marker(&mut module).is_err());
    }
}
