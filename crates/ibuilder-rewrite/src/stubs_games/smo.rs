//! Super Mario Odyssey (Switch 1 `0100000000010000` and Switch 2 `0400000000010000`):
//! `smo_opening_init_order` from `dm/tools/engine_patches.py`.
//!
//! Serializes fresh-save `InitSystem` (`AsyncFunctorThread::start` / `isDone`) before the opening
//! scene's `InitializeThread` (`HakoniwaStateDemoOpening::exeStart`) so both priority-47 core-0
//! threads do not race unlocked `StationedResourceHeap` and `al::ResourceSystem` tables.

use std::collections::{BTreeSet, HashMap};

use crate::Res;
use crate::fde::try_got_values;
use crate::matching::{Image, MatchError, adrp_of, ldr64_of, text_words_vec};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{b, bl, cbnzw, ldrx};
use ibuilder_a64::bits::sx;

const DMB_ISH: u32 = 0xd503_3bbf;
const NOP: u32 = 0xd503_201f;
const RET_WORDS: [u32; 2] = [0xd65f_03c0, 0xd65f_0fff];

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[RulePort {
        stub: smo_opening_init_order_stub,
        find: None,
        locate: Some(locate_smo_opening_init_order),
    }],
)];

pub static PORT_S1: GamePort = GamePort {
    profile: "0100000000010000",
    digest: "754221db6c41397a",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

pub static PORT_S2: GamePort = GamePort {
    profile: "0400000000010000",
    ..PORT_S1
};

#[inline]
fn cbz_w(rt: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    if !(-(1 << 20)..(1 << 20)).contains(&off) || off % 4 != 0 {
        return Err(crate::Fail::new(format!(
            "cbz_w out of range: {frm:#x} -> {to:#x}"
        )));
    }
    Ok(0x3400_0000 | ((((off >> 2) as u32) & 0x7ffff) << 5) | (rt & 31))
}

#[inline]
fn cbz_x(rt: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    if !(-(1 << 20)..(1 << 20)).contains(&off) || off % 4 != 0 {
        return Err(crate::Fail::new(format!(
            "cbz_x out of range: {frm:#x} -> {to:#x}"
        )));
    }
    Ok(0xb400_0000 | ((((off >> 2) as u32) & 0x7ffff) << 5) | (rt & 31))
}

#[inline]
fn ldrb(rt: u32, rn: u32, imm: u32) -> Res<u32> {
    if imm >= 4096 {
        return Err(crate::Fail::new(format!("ldrb imm out of range: {imm}")));
    }
    Ok(0x3940_0000 | (imm << 10) | ((rn & 31) << 5) | (rt & 31))
}

#[inline]
fn is_relative_branch(w: u32) -> bool {
    (w & 0x7c00_0000) == 0x1400_0000
        || (w & 0xff00_0010) == 0x5400_0000
        || (w & 0x7e00_0000) == 0x3400_0000
        || (w & 0x7e00_0000) == 0x3600_0000
}

#[inline]
fn branch_target(at: i64, w: u32) -> Option<(bool, i64)> {
    if (w & 0x7c00_0000) == 0x1400_0000 {
        let is_bl = (w >> 31) != 0;
        let target = at + sx(w & 0x03ff_ffff, 26) * 4;
        Some((is_bl, target))
    } else {
        None
    }
}

fn unique_cstring(img: &[u8], start: i64, needle: &[u8]) -> Option<i64> {
    let st = start.max(0) as usize;
    if st > img.len() {
        return None;
    }
    let rel = memchr::memmem::find(&img[st..], needle)?;
    let pos = st + rel;
    if memchr::memmem::find(&img[pos + 1..], needle).is_some() {
        return None;
    }
    Some(pos as i64)
}

fn fn_bounds(function_list: &[(i64, i64)], addr: i64) -> Option<(i64, i64)> {
    let i = function_list.partition_point(|&(s, _)| s <= addr);
    if i > 0 {
        let (s, e) = function_list[i - 1];
        if s <= addr && addr < e {
            return Some((s, e));
        }
    }
    None
}

fn find_string_refs(
    words: &[u32],
    function_list: &[(i64, i64)],
    str_addr: i64,
) -> Vec<(i64, i64, i64, u32)> {
    let want_page = str_addr & !0xfff;
    let want_off = (str_addr & 0xfff) as u32;
    let n = words.len();
    let mut hits = Vec::new();
    for i in 0..n.saturating_sub(1) {
        let pc = (i * 4) as i64;
        let Some((rd, page)) = adrp_of(words[i], pc) else {
            continue;
        };
        if page != want_page {
            continue;
        }
        let Some((fs, fe)) = fn_bounds(function_list, pc) else {
            continue;
        };
        let max_j = n.min((fe / 4) as usize).min(i + 5);
        for (j, &w2) in words.iter().enumerate().take(max_j).skip(i + 1) {
            if (w2 & 0xffc0_03e0) == (0x9100_0000 | (rd << 5)) && ((w2 >> 10) & 0xfff) == want_off {
                hits.push((fs, fe, (j * 4) as i64, w2 & 31));
                break;
            }
            if is_relative_branch(w2) || (w2 & 0xfe00_0000) == 0xd600_0000 {
                break;
            }
            if adrp_of(w2, (j * 4) as i64).is_some() && (w2 & 31) == rd {
                break;
            }
        }
    }
    hits
}

fn writes_zero(words: &[u32], idx: usize, rt: u32) -> bool {
    if rt == 31 {
        return true;
    }
    if idx > 0 {
        let prev = words[idx - 1];
        if prev == (0x5280_0000 | rt)
            || prev == (0xd280_0000 | rt)
            || prev == (0x2a1f_03e0 | rt)
            || prev == (0xaa1f_03e0 | rt)
        {
            return true;
        }
    }
    false
}

fn extract_init_system_done_off(module: &Image, words: &[u32], tgt: i64) -> Option<i64> {
    let &end = module.functions.get(&tgt)?;
    if end - tgt < 12 {
        return None;
    }
    let mut done_off: Option<u32> = None;
    let mut body_start: Option<i64> = None;
    let mut this_reg: u32 = 0;

    // Form A (shrink-wrapped, e.g. 1.4.1): `ldrb wR, [x0, #done_off]; cbz wR, tgt+12; ret`.
    let t0 = (tgt / 4) as usize;
    let (w0, w1, w2) = (words[t0], words[t0 + 1], words[t0 + 2]);
    if (w0 & 0xffc0_03e0) == 0x3940_0000 && !matches!(w0 & 31, 0 | 31) && w2 == 0xd65f_03c0 {
        let r = w0 & 31;
        let cand = (w0 >> 10) & 0xfff;
        if (w1 & 0xff00_001f) == (0x3400_0000 | r)
            && (tgt + 4 + sx((w1 >> 5) & 0x7ffff, 19) * 4) == tgt + 12
        {
            done_off = Some(cand);
            body_start = Some(tgt + 12);
        }
    }

    // Form B (non-shrink-wrapped prologue, e.g. 1.0.0): `mov xThis, x0; ldrb wR, [xThis, #done_off]; cbnz wR, epilogue`.
    if done_off.is_none() {
        let scan_hi = (end - 4).min(tgt + 0x30);
        let mut a = tgt;
        while a < scan_hi {
            let w = words[(a / 4) as usize];
            if (w & 0xffff_ffe0) == 0xaa00_03e0 && (19..=28).contains(&(w & 31)) {
                this_reg = w & 31;
                a += 4;
                continue;
            }
            if (w & 0xffc0_03e0) == (0x3940_0000 | (this_reg << 5))
                && (w & 31) != this_reg
                && (w & 31) != 31
            {
                let r = w & 31;
                let cand = (w >> 10) & 0xfff;
                let wn = words[(a / 4 + 1) as usize];
                if (wn & 0xff00_001f) == (0x3500_0000 | r) {
                    let ep = (a + 4) + sx((wn >> 5) & 0x7ffff, 19) * 4;
                    if a + 4 < ep && ep < end {
                        let ep_lo = (ep / 4) as usize;
                        let ep_hi = ((end / 4) as usize).min(ep_lo + 6);
                        if words[ep_lo..ep_hi].iter().any(|x| RET_WORDS.contains(x)) {
                            done_off = Some(cand);
                            body_start = Some(a + 8);
                            break;
                        }
                    }
                }
            }
            if is_relative_branch(w) || (w & 0xfe00_0000) == 0xd600_0000 {
                break;
            }
            a += 4;
        }
    }

    let (done_off, body_start) = (done_off?, body_start?);

    // In shrink-wrapped bodies (or if `ldrb` preceded `mov xThis, x0`), `this` is saved in the body prologue.
    if this_reg == 0 {
        let scan_hi = end.min(body_start + 0x80);
        let mut a = body_start;
        while a < scan_hi {
            let w = words[(a / 4) as usize];
            if (w & 0xffff_ffe0) == 0xaa00_03e0 && (19..=28).contains(&(w & 31)) {
                this_reg = w & 31;
                break;
            }
            if is_relative_branch(w) || (w & 0xfe00_0000) == 0xd600_0000 {
                break;
            }
            a += 4;
        }
    }

    let mut store_end = end;
    if this_reg == 0 {
        let mut a = body_start;
        while a < end {
            let w = words[(a / 4) as usize];
            if is_relative_branch(w) || (w & 0xfe00_0000) == 0xd600_0000 {
                store_end = a;
                break;
            }
            a += 4;
        }
    }

    let mut done_stores = Vec::new();
    let (lo, hi) = ((body_start / 4) as usize, (store_end / 4) as usize);
    for (k, &wk) in words.iter().enumerate().take(hi).skip(lo) {
        if (wk & 0xffc0_03e0) == (0x3900_0000 | (this_reg << 5)) && ((wk >> 10) & 0xfff) == done_off
        {
            done_stores.push((k, wk & 31));
        }
    }
    if done_stores.is_empty() || done_stores.iter().any(|&(k, rt)| writes_zero(words, k, rt)) {
        return None;
    }
    Some(done_off as i64)
}

fn locate_init_system_done_off(module: &Image, words: &[u32]) -> Result<(i64, i64), MatchError> {
    let demo_str = unique_cstring(module.image, module.text_end, b"StartOpeningDemo\0");
    let init_str = unique_cstring(module.image, module.text_end, b"InitSystem\0");
    let (Some(demo_str), Some(init_str)) = (demo_str, init_str) else {
        return Err(MatchError(
            "StartOpeningDemo or InitSystem string not unique".into(),
        ));
    };

    let demo_refs = find_string_refs(words, &module.function_list, demo_str);
    let demo_ctors: Vec<i64> = demo_refs
        .iter()
        .map(|&(fs, _, _, _)| fs)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if demo_ctors.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HakoniwaStateDemoOpening constructor, found {}",
            demo_ctors.len()
        )));
    }
    let demo_ctor = demo_ctors[0];

    let init_refs = find_string_refs(words, &module.function_list, init_str);
    let mut seq_inits = Vec::new();
    for (fs, fe, pc, _) in init_refs {
        let mut calls_demo = false;
        let mut a = fs;
        while a < fe {
            if branch_target(a, words[(a / 4) as usize]) == Some((true, demo_ctor)) {
                calls_demo = true;
                break;
            }
            a += 4;
        }
        if calls_demo {
            seq_inits.push((fs, fe, pc));
        }
    }
    if seq_inits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HakoniwaSequence::init creating InitSystem + DemoOpening, found {}",
            seq_inits.len()
        )));
    }
    let (fs, fe, init_pc) = seq_inits[0];

    let gots = try_got_values(module.image).map_err(MatchError)?;
    let win_lo = fs.max(init_pc - 0x40);
    let win_hi = fe.min(init_pc + 0x50);
    let mut adrp_pages: HashMap<u32, i64> = HashMap::new();
    let mut functor_hits = Vec::new();
    let mut a = win_lo;
    while a < win_hi {
        let w = words[(a / 4) as usize];
        if let Some((rd, page)) = adrp_of(w, a) {
            adrp_pages.insert(rd, page);
            a += 4;
            continue;
        }
        if let Some((_, rn, imm)) = ldr64_of(w)
            && let Some(&page) = adrp_pages.get(&rn)
        {
            let slot = page + imm;
            if let Some(tgt) = gots.get(slot)
                && let Some(done_off) = extract_init_system_done_off(module, words, tgt)
            {
                functor_hits.push((tgt, done_off));
            }
        }
        a += 4;
    }
    if functor_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 InitSystem functor with done-byte guard, found {}",
            functor_hits.len()
        )));
    }
    Ok(functor_hits[0])
}

fn verify_async_functor_thread(module: &Image, words: &[u32], start_fn: i64) -> Option<(i64, i64)> {
    let &start_end = module.functions.get(&start_fn)?;
    if !(0x20..=0x60).contains(&(start_end - start_fn)) {
        return None;
    }
    let mut saw_blr = false;
    let mut thr_done_off: Option<u32> = None;
    let mut a = start_fn;
    while a < start_end {
        let w = words[(a / 4) as usize];
        if (w & 0xffff_fc1f) == 0xd63f_0000 {
            saw_blr = true;
        } else if saw_blr && (w & 0xffc0_001f) == 0x3900_001f {
            thr_done_off = Some((w >> 10) & 0xfff);
            break;
        }
        a += 4;
    }
    let thr_done_off = thr_done_off?;

    let want_w0 = 0x3940_0000 | (thr_done_off << 10);
    let aligned = (start_end + 15) & !15;
    let cands: &[i64] = if aligned != start_end {
        &[start_end, aligned]
    } else {
        &[start_end]
    };
    for &cand in cands {
        if let Some(&cand_end) = module.functions.get(&cand)
            && cand_end - cand == 8
        {
            let idx = (cand / 4) as usize;
            if words[idx] == want_w0 && words[idx + 1] == 0xd65f_03c0 {
                return Some((cand, thr_done_off as i64));
            }
        }
    }
    None
}

fn locate_smo_opening_init_order(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let words = text_words_vec(module.image, module.text_end);
    let (init_fn, done_off) = locate_init_system_done_off(module, &words)?;

    let Some(seq_str) =
        unique_cstring(module.image, module.text_end, b"Sequence=ProductSequence\0")
    else {
        return Err(MatchError(
            "Sequence=ProductSequence string not unique".into(),
        ));
    };

    let mut matches = Vec::new();
    for (fs, fe, str_pc, str_reg) in find_string_refs(&words, &module.function_list, seq_str) {
        if str_reg != 5 {
            continue;
        }
        let mut create_call = None;
        let scan_hi = fe.min(str_pc + 56);
        let mut a = str_pc + 4;
        while a < scan_hi {
            if let Some((is_bl, _)) = branch_target(a, words[(a / 4) as usize]) {
                if is_bl {
                    create_call = Some(a);
                }
                break;
            }
            a += 4;
        }
        let Some(create_call) = create_call else {
            continue;
        };
        if create_call + 12 > fe {
            continue;
        }

        // Immediately after createSceneAsync: `ldr x0, [xThis, #init_thr_off]; bl start_fn`.
        let w_ldr = words[(create_call / 4 + 1) as usize];
        let w_bl = words[(create_call / 4 + 2) as usize];
        if (w_ldr & 0xffc0_001f) != 0xf940_0000 {
            continue;
        }
        let this_reg = (w_ldr >> 5) & 31;
        if !(19..=28).contains(&this_reg) {
            continue;
        }
        let init_thr_off = (((w_ldr >> 10) & 0xfff) as i64) * 8;
        let Some((true, start_fn)) = branch_target(create_call + 8, w_bl) else {
            continue;
        };
        let Some((is_done_fn, thr_done_off)) =
            verify_async_functor_thread(module, &words, start_fn)
        else {
            continue;
        };

        // Verify `mov xThis, x0; bl isFirstStep; tbz w0, #0, check_60f` near function entry.
        let mut tbz_addr = None;
        let mut check_60f = None;
        let mut saw_this_mov = false;
        let entry_hi = str_pc.min(fs + 0x30);
        let mut a = fs;
        while a < entry_hi {
            let w = words[(a / 4) as usize];
            if w == (0xaa00_03e0 | this_reg) {
                saw_this_mov = true;
            } else if saw_this_mov
                && (w & 0xfff8_001f) == 0x3600_0000
                && a >= 4
                && matches!(
                    branch_target(a - 4, words[(a / 4 - 1) as usize]),
                    Some((true, _))
                )
            {
                let tgt = a + sx((w >> 5) & 0x3fff, 14) * 4;
                if create_call + 12 < tgt && tgt < fe {
                    tbz_addr = Some(a);
                    check_60f = Some(tgt);
                    break;
                }
            }
            a += 4;
        }
        let (Some(tbz_addr), Some(check_60f)) = (tbz_addr, check_60f) else {
            continue;
        };

        // Extract mSequence and mFirstScene offsets from `ldp xRt1, x1, [xThis, #seq_off]` before str_pc
        // and confirm `str x*, [xThis, #scene_off]` stores a non-null newly constructed scene.
        let mut seq_off = None;
        let mut scene_off = None;
        let mut ldp_pc = None;
        let mut a = str_pc - 4;
        while a > tbz_addr {
            let w = words[(a / 4) as usize];
            if (w & 0xffc0_7fe0) == (0xa940_0400 | (this_reg << 5)) && (w & 31) != 31 {
                let imm = sx((w >> 15) & 0x7f, 7) * 8;
                if (0..0x200).contains(&imm) {
                    seq_off = Some(imm);
                    scene_off = Some(imm + 8);
                    ldp_pc = Some(a);
                    break;
                }
            }
            a -= 4;
        }
        let (Some(seq_off), Some(scene_off), Some(ldp_pc)) = (seq_off, scene_off, ldp_pc) else {
            continue;
        };

        let mut scene_stores = Vec::new();
        let mut a = tbz_addr + 4;
        while a < create_call {
            let w = words[(a / 4) as usize];
            if (w & 0xffc0_03e0) == (0xf900_0000 | (this_reg << 5))
                && (((w >> 10) & 0xfff) as i64) * 8 == scene_off
            {
                scene_stores.push((a, w & 31));
            } else if (w & 0xffc0_03e0) == (0xa900_0000 | (this_reg << 5)) {
                let imm = sx((w >> 15) & 0x7f, 7) * 8;
                if imm == scene_off {
                    scene_stores.push((a, w & 31));
                } else if imm + 8 == scene_off {
                    scene_stores.push((a, (w >> 10) & 31));
                }
            }
            a += 4;
        }
        if !scene_stores.iter().any(|&(sa, _)| sa < ldp_pc)
            || scene_stores
                .iter()
                .any(|&(sa, rt)| writes_zero(&words, (sa / 4) as usize, rt))
        {
            continue;
        }

        // Verify `mov w1, #0x3c; [mov x0, xThis;] bl isGreaterEqualStep; tbz w0, #0, epilogue` at check_60f.
        let mut epilogue = None;
        let mov_x0_this = 0xaa00_03e0 | (this_reg << 16);
        let c60_hi = (fe - 8).min(check_60f + 0x28);
        let mut a = check_60f;
        while a < c60_hi {
            let wa = words[(a / 4) as usize];
            if !matches!(wa, 0x5280_0781 | 0x321e_0fe1) {
                a += 4;
                continue;
            }
            let bl_at = if a + 12 < fe && words[(a / 4 + 1) as usize] == mov_x0_this {
                a + 8
            } else {
                a + 4
            };
            if bl_at + 8 > fe {
                a += 4;
                continue;
            }
            let w1 = words[(bl_at / 4) as usize];
            let w2 = words[(bl_at / 4 + 1) as usize];
            if matches!(branch_target(bl_at, w1), Some((true, _)))
                && (w2 & 0xfff8_001f) == 0x3600_0000
            {
                let ep = (bl_at + 4) + sx((w2 >> 5) & 0x3fff, 14) * 4;
                if bl_at + 4 < ep && ep < fe {
                    let ep_lo = (ep / 4) as usize;
                    let ep_hi = ((fe / 4) as usize).min(ep_lo + 8);
                    if words[ep_lo..ep_hi].iter().any(|x| RET_WORDS.contains(x)) {
                        epilogue = Some(ep);
                        break;
                    }
                }
            }
            a += 4;
        }
        let Some(epilogue) = epilogue else {
            continue;
        };

        let found = Found {
            values: vec![
                ("tbz_delta", vec![tbz_addr - fs]),
                ("tbz_orig", vec![words[(tbz_addr / 4) as usize] as i64]),
                ("start_call_delta", vec![(create_call + 8) - fs]),
                ("start_call_orig", vec![w_bl as i64]),
                ("check_60f_delta", vec![check_60f - fs]),
                ("epilogue_delta", vec![epilogue - fs]),
                ("this_reg", vec![this_reg as i64]),
                ("seq_off", vec![seq_off]),
                ("scene_off", vec![scene_off]),
                ("init_thr_off", vec![init_thr_off]),
                ("done_off", vec![done_off]),
                ("thr_done_off", vec![thr_done_off]),
            ],
            others: vec![
                ("InitSystem functor", init_fn),
                ("AsyncFunctorThread::start", start_fn),
                ("AsyncFunctorThread::isDone", is_done_fn),
            ],
        };
        matches.push((fs, found));
    }

    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HakoniwaStateDemoOpening::exeStart site, found {}",
            matches.len()
        )));
    }
    Ok(matches.pop().unwrap())
}

fn smo_opening_init_order_stub(ctx: &mut StubCtx<'_, '_>) -> Res<()> {
    let (Some(start_fn), Some(is_done_fn)) = (
        ctx.other("AsyncFunctorThread::start"),
        ctx.other("AsyncFunctorThread::isDone"),
    ) else {
        return Ok(());
    };

    let base = ctx.base;
    let tbz_site = base + ctx.found_get("tbz_delta")?[0];
    let tbz_orig = ctx.found_get("tbz_orig")?[0] as u32;
    let body = tbz_site + 4;
    let start_call_site = base + ctx.found_get("start_call_delta")?[0];
    let start_call_orig = ctx.found_get("start_call_orig")?[0] as u32;
    let check_60f = base + ctx.found_get("check_60f_delta")?[0];
    let epilogue = base + ctx.found_get("epilogue_delta")?[0];
    let this_reg = ctx.found_get("this_reg")?[0] as u32;
    let seq_off = ctx.found_get("seq_off")?[0] as u32;
    let scene_off = ctx.found_get("scene_off")?[0] as u32;
    let init_thr_off = ctx.found_get("init_thr_off")?[0] as u32;
    let done_off = ctx.found_get("done_off")?[0] as u32;

    ctx.site(tbz_site, &word_hex(tbz_orig))?;
    ctx.site(start_call_site, &word_hex(start_call_orig))?;

    // Stub layout (17 words, 0x44 bytes), matching dm/tools/engine_patches.py:_smo_opening_init_order_stub:
    let stub = ctx.here();
    ctx.emit(cbz_w(0, stub, stub + 0x20)?);
    ctx.emit(ldrx(8, this_reg, seq_off / 8));
    ctx.emit(ldrb(8, 8, done_off)?);
    ctx.emit(cbz_w(8, stub + 0x0c, stub + 0x14)?);
    ctx.emit(b(stub + 0x10, body)?);
    ctx.emit(ldrx(0, this_reg, init_thr_off / 8));
    ctx.emit(bl(stub + 0x18, start_fn)?);
    ctx.emit(b(stub + 0x1c, epilogue)?);
    ctx.emit(ldrx(8, this_reg, scene_off / 8));
    ctx.emit(cbz_x(8, stub + 0x24, stub + 0x2c)?);
    ctx.emit(b(stub + 0x28, check_60f)?);
    ctx.emit(ldrx(0, this_reg, init_thr_off / 8));
    ctx.emit(bl(stub + 0x30, is_done_fn)?);
    ctx.emit(cbnzw(0, stub + 0x34, stub + 0x3c)?);
    ctx.emit(b(stub + 0x38, epilogue)?);
    ctx.emit(DMB_ISH);
    ctx.emit(b(stub + 0x40, body)?);

    ctx.put(
        tbz_site,
        &[b(tbz_site, stub)?],
        "start InitSystem first and defer FirstSequenceScene until InitSystem completes",
    );
    ctx.put(
        start_call_site,
        &[NOP],
        "InitSystem already started and completed before createSceneAsync",
    );
    Ok(())
}
