//! Romancing SaGa 3 (0100D0400D27A000): `MATCH_STUBS` of `dm/games/0100D0400D27A000/patches.py`: under the Unity 60 fps target, scripts, sprites and field movement keep
//! counting 30 Hz game ticks and fades a 60 Hz counter. A leaf (`timing_steps`) reads the live vSyncCount through Unity's QualitySettings (`ctx.unity_qs`, found by
//! `unity_fps.py`) and GS.m_framecount, and returns the transition step in w16 and the script tick in w17; the timers' sites add those instead of their constants. The rule
//! has `fps_required`: native engine frame targets stay off unless every correction is installed (`ctx.fps_ready`), which needs all 13 other functions and the QualitySettings.

use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, orig_word, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, bl, cbnzw, ldrx};
use ibuilder_a64::bits::{adrp_page, rd32, sx};
use std::collections::BTreeSet;

pub static PORT: GamePort = GamePort {
    profile: "0100D0400D27A000",
    digest: "5e5fb5b8238aff89",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: correct_timers,
            find: None,
            locate: Some(locate_script_and_transition_timing),
        }],
    )],
};

fn b_or_bl(w: u32, pc: i64) -> Option<(i64, bool)> {
    let op = w & 0xfc00_0000;
    if op != 0x1400_0000 && op != 0x9400_0000 {
        return None;
    }
    Some((pc + (sx(w & 0x03ff_ffff, 26) << 2), op == 0x9400_0000))
}

fn decode_adrp_ldr(img: &[u8], pc: i64) -> Option<(i64, u32, u32)> {
    if pc < 0 || (pc as usize) + 8 > img.len() {
        return None;
    }
    let w0 = rd32(img, pc as usize);
    let w1 = rd32(img, pc as usize + 4);
    if (w0 & 0x9f00_0000) != 0x9000_0000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0xffc0_03e0) != (0xf940_0000 | (rd << 5)) {
        return None;
    }
    let page = adrp_page(w0, pc);
    let off12 = (((w1 >> 10) & 0xfff) as i64) << 3;
    Some((page + off12, rd, w1 & 0x1f))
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

fn locate_script_and_transition_timing(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let n_words = (text_end.min(img.len() as i64) / 4) as usize;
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

    // 1. ScriptDrive.Update: contains 999999 cap, two countdowns, virtual frame increment, Process1Step, ActionVM loop, and EventUtil.UpdateFade.
    let mut sd_hits = Vec::new();
    for p in scan_words(img, text_end, &[0x5288_47e8, 0x72a0_01e8]) {
        let Some((s, e)) = fn_of(p) else {
            continue;
        };
        let mut subs = Vec::new();
        let mut q = s;
        while q < e - 16 {
            let w0 = rd32(img, q as usize);
            let w1 = rd32(img, (q + 4) as usize);
            let w2 = rd32(img, (q + 8) as usize);
            let w3 = rd32(img, (q + 12) as usize);
            if w0 == 0x7100_0508
                && (w1 & 0xff00_001f) == 0x5400_000b
                && (w2 & 0xffc0_03ff) == 0xb900_0268
                && (w3 & 0xff00_001f) == 0x5400_0001
            {
                let imm19 = sx((w3 >> 5) & 0x7ffff, 19);
                subs.push((q, (q + 12) + (imm19 << 2)));
            }
            q += 4;
        }
        if subs.len() != 2 {
            continue;
        }
        let ((sub1, after1), (sub2, after2)) = (subs[0], subs[1]);
        if !(sub1 < p && p < sub2) {
            continue;
        }
        let mut vframes = Vec::new();
        let mut q = sub1;
        while q < p {
            if rd32(img, q as usize) == 0x9100_0508 {
                vframes.push(q);
            }
            q += 4;
        }
        let mut step_calls = Vec::new();
        let mut q = sub1 + 16;
        let step_hi = (sub1 + 0x40).min(p);
        while q < step_hi {
            let w0 = rd32(img, q as usize);
            let w1 = rd32(img, (q + 4) as usize);
            if let Some((t, true)) = b_or_bl(w0, q)
                && (w1 & 0xfff8_001f) == 0x3600_0000
            {
                step_calls.push((q, t));
            }
            q += 4;
        }
        let mut act_calls = Vec::new();
        let mut q = sub1 + 16;
        while q < p {
            let w0 = rd32(img, q as usize);
            let w1 = rd32(img, (q + 4) as usize);
            let w2 = rd32(img, (q + 8) as usize);
            if let Some((t, true)) = b_or_bl(w0, q)
                && w1 == 0x9100_06b5
                && w2 == 0xf101_02bf
            {
                act_calls.push((q, t));
            }
            q += 4;
        }
        let mut fade_calls = Vec::new();
        let mut q = p + 8;
        while q < sub2 {
            if let Some((t, true)) = b_or_bl(rd32(img, q as usize), q) {
                fade_calls.push((q, t));
            }
            q += 4;
        }
        if vframes.len() != 1
            || step_calls.len() != 1
            || act_calls.len() != 1
            || fade_calls.is_empty()
        {
            continue;
        }
        let ev_fade = fade_calls.last().unwrap().1;
        if fn_of(ev_fade).is_none()
            || fn_of(step_calls[0].1).is_none()
            || fn_of(act_calls[0].1).is_none()
        {
            continue;
        }
        sd_hits.push((
            s,
            sub1,
            after1,
            sub2,
            after2,
            vframes[0],
            step_calls[0],
            act_calls[0],
            ev_fade,
        ));
    }
    if sd_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ScriptDrive.Update candidate, found {}",
            sd_hits.len()
        )));
    }
    let (sd_s, sub1, after1, sub2, after2, vf, (step_bl, step_fn), (act_bl, act_fn), ev_fade) =
        sd_hits[0];

    // 2. EventUtil.UpdateFade: unique add w1, w9, #2 followed by bl clamp_fn.
    let (ef_s, ef_e) = fn_of(ev_fade).unwrap();
    let mut ef_adds = Vec::new();
    let mut q = ef_s;
    while q < ef_e - 8 {
        if rd32(img, q as usize) == 0x1100_0921
            && let Some((t, true)) = b_or_bl(rd32(img, (q + 4) as usize), q + 4)
        {
            ef_adds.push((q, t));
        }
        q += 4;
    }
    if ef_adds.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 EventUtil.UpdateFade step site, found {}",
            ef_adds.len()
        )));
    }
    let (ef_add, clamp_fn) = ef_adds[0];

    // 3. GS.UpdateFade and GS.SwapBuffer via unique (add w1, w9, #2; mov x0, xzr; mov x3, xzr) before clamp_fn.
    let gs_hits = scan_words(img, text_end, &[0x1100_0921, 0xaa1f_03e0, 0xaa1f_03e3]);
    if gs_hits.len() != 2 {
        return Err(MatchError(format!(
            "expected 2 GS fade/swap add sites, found {}",
            gs_hits.len()
        )));
    }
    #[allow(clippy::type_complexity)]
    let mut gs_uf: Option<(i64, i64, Vec<(i64, i64)>)> = None;
    let mut gs_sb: Option<(i64, i64, i64)> = None;
    for q in gs_hits {
        let Some((s, e)) = fn_of(q) else {
            return Err(MatchError(format!(
                "GS candidate at {q:#x} outside unwind functions"
            )));
        };
        if b_or_bl(rd32(img, (q + 12) as usize), q + 12) != Some((clamp_fn, true)) {
            return Err(MatchError(format!(
                "GS candidate at {q:#x} does not clamp through {clamp_fn:#x}"
            )));
        }
        let mut children = Vec::new();
        let mut r = s;
        while r < e - 4 {
            if let Some((tr_t, true)) = b_or_bl(rd32(img, r as usize), r)
                && let Some((cs, ce)) = fn_of(tr_t)
            {
                let mut c_adds = Vec::new();
                let mut cq = cs;
                while cq < ce - 4 {
                    if rd32(img, cq as usize) == 0x1100_0921
                        && [4i64, 8, 12].into_iter().any(|d| {
                            cq + d < ce
                                && b_or_bl(rd32(img, (cq + d) as usize), cq + d)
                                    == Some((clamp_fn, true))
                        })
                    {
                        c_adds.push(cq);
                    }
                    cq += 4;
                }
                if c_adds.len() == 1 {
                    children.push((cs, c_adds[0]));
                }
            }
            r += 4;
        }
        if children.len() == 2 {
            if gs_uf.is_some() {
                return Err(MatchError("ambiguous GS.UpdateFade candidate".into()));
            }
            gs_uf = Some((s, q, children));
        } else {
            if gs_sb.is_some() {
                return Err(MatchError("ambiguous GS.SwapBuffer candidate".into()));
            }
            let mut has_close = false;
            let mut r = s.max(e - 0x40);
            while r < e {
                if rd32(img, r as usize) == 0x3211_0129 {
                    has_close = true;
                    break;
                }
                r += 4;
            }
            if !has_close {
                return Err(MatchError(
                    "GS.SwapBuffer missing closing 0x8000 bit set".into(),
                ));
            }
            let mut ldr_x8 = Vec::new();
            let mut r = s.max(q - 0x20);
            while r < q {
                if (rd32(img, r as usize) & 0xffff_fc1f) == 0xf940_0008 {
                    ldr_x8.push(r);
                }
                r += 4;
            }
            if ldr_x8.len() != 1 {
                return Err(MatchError(
                    "GS.SwapBuffer missing singleton load register".into(),
                ));
            }
            let reg_r = (rd32(img, ldr_x8[0] as usize) >> 5) & 0x1f;
            let mut slots = Vec::new();
            let mut r = s;
            while r < ldr_x8[0] {
                if let Some((_, d1, d2)) = decode_adrp_ldr(img, r)
                    && d1 == reg_r
                    && d2 == reg_r
                {
                    slots.push(r);
                }
                r += 4;
            }
            if slots.len() != 1 {
                return Err(MatchError(format!(
                    "expected 1 GS_Slot load in GS.SwapBuffer, found {}",
                    slots.len()
                )));
            }
            gs_sb = Some((s, q, slots[0]));
        }
    }
    let (Some((gs_uf_s, gs_uf_add, fade_children)), Some((gs_sb_s, gs_sb_add, gs_slot_off))) =
        (gs_uf, gs_sb)
    else {
        return Err(MatchError(
            "failed to distinguish GS.UpdateFade and GS.SwapBuffer".into(),
        ));
    };
    let ((gs_tr_s, gs_tr_add), (gs_fl_s, gs_fl_add)) = (fade_children[0], fade_children[1]);

    // 4. Openning.Update + EventUtil.UpdateSSMovie: caller of ScriptDrive.Update with 90-frame logo timers.
    let mut op_hits = Vec::new();
    for i in 0..n_words {
        let pc = (i as i64) * 4;
        if b_or_bl(rd32(img, i * 4), pc) == Some((sd_s, true))
            && let Some((s, e)) = fn_of(pc)
        {
            let mut c1 = Vec::new();
            let mut q = s;
            while q < e - 16 {
                if (
                    rd32(img, q as usize),
                    rd32(img, (q + 4) as usize),
                    rd32(img, (q + 8) as usize),
                    rd32(img, (q + 12) as usize),
                ) == (0x1100_0528, 0xb900_1268, 0x3940_9268, 0x7101_653f)
                {
                    c1.push(q);
                }
                q += 4;
            }
            let mut c2 = Vec::new();
            let mut q = s;
            while q < e - 12 {
                if (
                    rd32(img, q as usize),
                    rd32(img, (q + 4) as usize),
                    rd32(img, (q + 8) as usize),
                ) == (0x1100_0509, 0x7101_691f, 0xb900_1269)
                {
                    c2.push(q);
                }
                q += 4;
            }
            if c1.len() == 1 && c2.len() == 1 {
                let mut movies = Vec::new();
                let mut r = pc + 4;
                let r_hi = e.min(pc + 0x80);
                while r < r_hi {
                    if let Some((tr_t, true)) = b_or_bl(rd32(img, r as usize), r)
                        && let Some((ms, me)) = fn_of(tr_t)
                    {
                        let mut m_adds = Vec::new();
                        let mut mq = ms;
                        while mq < me - 8 {
                            if (
                                rd32(img, mq as usize),
                                rd32(img, (mq + 4) as usize),
                                rd32(img, (mq + 8) as usize),
                            ) == (0xb901_5a7f, 0x1100_0508, 0xb901_5668)
                            {
                                m_adds.push(mq + 4);
                            }
                            mq += 4;
                        }
                        if m_adds.len() == 1 {
                            movies.push((ms, m_adds[0]));
                        }
                    }
                    r += 4;
                }
                if movies.len() == 1 {
                    op_hits.push((s, c1[0], c2[0], movies[0]));
                }
            }
        }
    }
    if op_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Openning.Update candidate, found {}",
            op_hits.len()
        )));
    }
    let (op_s, op_add1, op_add2, (mv_s, mv_add)) = op_hits[0];

    // 5. BattleFader.Fader via unique battle fade scene setup (mov w20, #0x1392) calling Fader twice.
    let bf_markers = scan_words(img, text_end, &[0x5282_7254]);
    if bf_markers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 BattleFader caller marker, found {}",
            bf_markers.len()
        )));
    }
    let mp = bf_markers[0];
    let t1 = b_or_bl(rd32(img, (mp - 0x28) as usize), mp - 0x28);
    let t2 = b_or_bl(rd32(img, (mp - 0x18) as usize), mp - 0x18);
    let Some((bf_s, bf_e)) = (match (t1, t2) {
        (Some((a, true)), Some((b, true))) if a == b => fn_of(a),
        _ => None,
    }) else {
        return Err(MatchError(
            "BattleFader caller does not target a unique Fader function".into(),
        ));
    };
    let mut bf_adds = Vec::new();
    let mut q = bf_s;
    while q < bf_e - 12 {
        if rd32(img, q as usize) == 0x1100_0901
            && b_or_bl(rd32(img, (q + 8) as usize), q + 8) == Some((clamp_fn, true))
        {
            bf_adds.push(q);
        }
        q += 4;
    }
    if bf_adds.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 BattleFader.Fader step site, found {}",
            bf_adds.len()
        )));
    }
    let bf_add = bf_adds[0];

    // 6. SSObject.Update via its unique caller updating sprite state counters.
    let ss_callers = scan_words(
        img,
        text_end,
        &[0xb941_9a68, 0xb941_9269, 0x1100_0508, 0x7100_293f],
    );
    let Some((ssc_s, _)) = (ss_callers.len() == 1)
        .then(|| fn_of(ss_callers[0]))
        .flatten()
    else {
        return Err(MatchError(format!(
            "expected 1 SSObject caller, found {}",
            ss_callers.len()
        )));
    };
    let mut bl_ss = Vec::new();
    let mut q = ssc_s;
    while q < ss_callers[0] {
        if let Some((t, true)) = b_or_bl(rd32(img, q as usize), q) {
            bl_ss.push(t);
        }
        q += 4;
    }
    if bl_ss.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 SSObject.Update call in caller, found {}",
            bl_ss.len()
        )));
    }
    let Some((ss_s, ss_e)) = fn_of(bl_ss[0]) else {
        return Err(MatchError(
            "SSObject.Update outside unwind functions".into(),
        ));
    };
    let mut has_inc = false;
    let mut q = ss_s;
    while q < ss_e {
        if rd32(img, q as usize) == 0x1100_052b {
            has_inc = true;
            break;
        }
        q += 4;
    }
    if !has_inc {
        return Err(MatchError(
            "SSObject.Update missing frame index increment".into(),
        ));
    }
    let ss_pro = rd32(img, ss_s as usize);
    if word_hex(ss_pro) != "f50f1df8" {
        return Err(MatchError(format!(
            "unexpected SSObject.Update prologue {}",
            word_hex(ss_pro)
        )));
    }

    // 7. Field.UpdateEventScroll and Field.CharaUpdate.
    let scroll_tails = scan_words(
        img,
        text_end,
        &[0x295b_a668, 0xf80d_c27f, 0x291a_a668, 0xf80e_c27f],
    );
    let Some((fs_s, _)) = (scroll_tails.len() == 1)
        .then(|| fn_of(scroll_tails[0]))
        .flatten()
    else {
        return Err(MatchError(format!(
            "expected 1 Field.UpdateEventScroll tail, found {}",
            scroll_tails.len()
        )));
    };
    let mut fs_adds = Vec::new();
    let mut q = fs_s;
    while q < scroll_tails[0] {
        if rd32(img, q as usize) == 0x1100_0529 {
            fs_adds.push(q);
        }
        q += 4;
    }
    if fs_adds.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 scroll increment in Field.UpdateEventScroll, found {}",
            fs_adds.len()
        )));
    }
    let fs_add = fs_adds[0];

    let mut fc_targets = BTreeSet::new();
    for i in 0..n_words {
        let pc = (i as i64) * 4;
        if b_or_bl(rd32(img, i * 4), pc) == Some((fs_s, true))
            && let Some((cs, _)) = fn_of(pc)
        {
            let mut loop_calls = Vec::new();
            let mut q = cs.max(pc - 0x60);
            while q < pc {
                if let Some((tr_t, true)) = b_or_bl(rd32(img, q as usize), q)
                    && q - 8 >= cs
                    && rd32(img, (q - 8) as usize) == 0xaa00_03e1
                    && rd32(img, (q - 4) as usize) == 0xaa13_03e0
                {
                    loop_calls.push(tr_t);
                }
                q += 4;
            }
            if loop_calls.len() != 1 {
                return Err(MatchError(format!(
                    "expected 1 Field.CharaUpdate call before UpdateEventScroll at {pc:#x}"
                )));
            }
            fc_targets.insert(loop_calls[0]);
        }
    }
    let Some(&fc_s) = (fc_targets.len() == 1)
        .then(|| fc_targets.iter().next())
        .flatten()
        .filter(|&&s| fn_of(s).is_some())
    else {
        return Err(MatchError(format!(
            "expected 1 Field.CharaUpdate target, found {}",
            fc_targets.len()
        )));
    };
    let fc_pro = rd32(img, fc_s as usize);
    if word_hex(fc_pro) != "f85fbca9" {
        return Err(MatchError(format!(
            "unexpected Field.CharaUpdate prologue {}",
            word_hex(fc_pro)
        )));
    }

    Ok((
        sd_s,
        Found {
            values: vec![
                ("intro_add1", vec![op_add1 - op_s]),
                ("intro_add2", vec![op_add2 - op_s]),
                ("movie_add", vec![mv_add - mv_s]),
                ("vframe_add", vec![vf - sd_s]),
                ("scroll_add", vec![fs_add - fs_s]),
                ("sub1", vec![sub1 - sd_s]),
                ("sub1_after", vec![after1 - sd_s]),
                ("sub2", vec![sub2 - sd_s]),
                ("sub2_after", vec![after2 - sd_s]),
                ("ef_add", vec![ef_add - ef_s]),
                ("gs_uf_add", vec![gs_uf_add - gs_uf_s]),
                ("gs_tr_add", vec![gs_tr_add - gs_tr_s]),
                ("gs_fl_add", vec![gs_fl_add - gs_fl_s]),
                ("gs_sb_add", vec![gs_sb_add - gs_sb_s]),
                ("gs_slot_off", vec![gs_slot_off - gs_sb_s]),
                ("bf_add", vec![bf_add - bf_s]),
                ("step_call", vec![step_bl - sd_s]),
                ("act_call", vec![act_bl - sd_s]),
                ("ss_pro", vec![ss_pro as i64]),
                ("fc_pro", vec![fc_pro as i64]),
            ],
            others: vec![
                ("GS.SwapBuffer", gs_sb_s),
                ("Openning.Update", op_s),
                ("EventUtil.UpdateSSMovie", mv_s),
                ("EventUtil.UpdateFade", ef_s),
                ("GS.UpdateFade", gs_uf_s),
                ("GS.TransitionUpdate", gs_tr_s),
                ("GS.FlashUpdate", gs_fl_s),
                ("BattleFader.Fader", bf_s),
                ("ScriptDrive.Process1Step", step_fn),
                ("ActionVM.Process1Action", act_fn),
                ("SSObject.Update", ss_s),
                ("Field.CharaUpdate", fc_s),
                ("Field.UpdateEventScroll", fs_s),
            ],
        },
    ))
}

/// `CBNZW(t, frm, to) ^ 0x81000000`: cbz xt
fn cbzx(t: u32, frm: i64, to: i64) -> Res<u32> {
    Ok(cbnzw(t, frm, to)? ^ 0x8100_0000)
}

/// Emit a leaf that returns the transition step in w16 and script tick in w17.
fn timing_steps(ctx: &mut StubCtx, gs_slot: i64) -> Res<i64> {
    let (pointer, level, levels, stride, count) = ctx
        .unity_qs
        .ok_or_else(|| Fail::new("TypeError: cannot unpack non-iterable NoneType object"))?;
    let start = ctx.here();
    let stock = start + 21 * 4;
    let w = asm::adrp(16, ctx.here(), pointer)?;
    ctx.emit(w);
    ctx.emit(ldrx(16, 16, ((pointer & 0xfff) / 8) as u32));
    let w = cbzx(16, ctx.here(), stock)?; // cbz x16
    ctx.emit(w);
    ctx.emit((0xb9800211i64 | (level.div_euclid(4) << 10)) as u32); // ldrsw x17, [x16, level]
    ctx.emit(ldrx(16, 16, levels.div_euclid(8) as u32));
    let w = cbzx(16, ctx.here(), stock)?; // cbz x16
    ctx.emit(w);
    ctx.emit((0x5280000fi64 | (stride << 5)) as u32); // mov w15, stride
    ctx.emit(0x9b0f4230); // madd x16, x17, x15, x16
    ctx.emit((0xb9400210i64 | (count.div_euclid(4) << 10)) as u32); // ldr w16, [x16, count]
    ctx.emit(0x51000610); // sub w16, w16, #1
    let w = cbnzw(16, ctx.here(), stock)?;
    ctx.emit(w);
    let w = asm::adrp(17, ctx.here(), gs_slot)?;
    ctx.emit(w);
    ctx.emit(ldrx(17, 17, ((gs_slot & 0xfff) / 8) as u32));
    ctx.emit(ldrx(17, 17, 0)); // GS's managed class
    let w = cbzx(17, ctx.here(), stock)?; // cbz x17
    ctx.emit(w);
    ctx.emit(ldrx(17, 17, 0xa0 / 8)); // static fields
    let w = cbzx(17, ctx.here(), stock)?; // cbz x17
    ctx.emit(w);
    ctx.emit(0xb9400e31); // ldr w17, [x17, #12] (GS.m_framecount)
    ctx.emit(0x12000231); // and w17, w17, #1
    ctx.emit(0x52800030); // mov w16, #1
    ctx.emit(0xd65f03c0); // ret
    if ctx.here() != stock {
        return Err(Fail::new("AssertionError"));
    }
    ctx.emit(0x52800050); // mov w16, #2
    ctx.emit(0x52800031); // mov w17, #1
    ctx.emit(0xd65f03c0); // ret
    Ok(start)
}

/// `ctx.others[label]` of a stub that checked every other function matched
fn function(ctx: &StubCtx, label: &str) -> Res<i64> {
    ctx.other(label)
        .ok_or_else(|| Fail::new(format!("KeyError: '{label}'")))
}

fn start_stub(ctx: &mut StubCtx, steps: i64) -> Res<i64> {
    let start = ctx.here();
    ctx.emit(asm::stp_pre(15, 16, 31, -32));
    ctx.emit(asm::stp(17, 30, 31, 16));
    let w = bl(ctx.here(), steps)?;
    ctx.emit(w);
    Ok(start)
}

fn restore(ctx: &mut StubCtx) {
    ctx.emit(asm::ldp(17, 30, 31, 16));
    ctx.emit(asm::ldp_post(15, 16, 31, 32));
}

fn advance(
    ctx: &mut StubCtx,
    steps: i64,
    site: i64,
    original: &str,
    register: u32,
    reason: &str,
) -> Res<()> {
    ctx.site(site, original)?;
    let start = start_stub(ctx, steps)?;
    // Keep the ADD's width and operands. Use the step register in place of its immediate.
    let add = orig_word(original);
    ctx.emit((add & 0x800003ff) | 0x0b000000 | (register << 16));
    restore(ctx);
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], reason);
    Ok(())
}

fn correct_timers(ctx: &mut StubCtx) -> Res<()> {
    if ctx.others.iter().any(|(_, a)| a.is_none()) || ctx.unity_qs.is_none() {
        return Ok(());
    }
    let gs_slot_off = ctx.found_get("gs_slot_off")?[0];
    let intro_add1 = ctx.found_get("intro_add1")?[0];
    let intro_add2 = ctx.found_get("intro_add2")?[0];
    let movie_add = ctx.found_get("movie_add")?[0];
    let vframe_add = ctx.found_get("vframe_add")?[0];
    let scroll_add = ctx.found_get("scroll_add")?[0];
    let sub1 = ctx.found_get("sub1")?[0];
    let sub1_after = ctx.found_get("sub1_after")?[0];
    let sub2 = ctx.found_get("sub2")?[0];
    let sub2_after = ctx.found_get("sub2_after")?[0];
    let ef_add = ctx.found_get("ef_add")?[0];
    let gs_uf_add = ctx.found_get("gs_uf_add")?[0];
    let gs_tr_add = ctx.found_get("gs_tr_add")?[0];
    let gs_fl_add = ctx.found_get("gs_fl_add")?[0];
    let gs_sb_add = ctx.found_get("gs_sb_add")?[0];
    let bf_add = ctx.found_get("bf_add")?[0];
    let step_call = ctx.found_get("step_call")?[0];
    let act_call = ctx.found_get("act_call")?[0];
    let ss_pro = ctx.found_get("ss_pro")?[0] as u32;
    let fc_pro = ctx.found_get("fc_pro")?[0] as u32;

    let gs_slot = ctx.address(function(ctx, "GS.SwapBuffer")? + gs_slot_off, None)?;
    let steps = timing_steps(ctx, gs_slot)?;

    let intro = function(ctx, "Openning.Update")?;
    let movie = function(ctx, "EventUtil.UpdateSSMovie")?;
    let script = ctx.base;
    advance(
        ctx,
        steps,
        intro + intro_add1,
        "28050011",
        17,
        "opening logo timer advances on game ticks",
    )?;
    advance(
        ctx,
        steps,
        intro + intro_add2,
        "09050011",
        17,
        "second opening logo timer advances on game ticks",
    )?;
    advance(
        ctx,
        steps,
        movie + movie_add,
        "08050011",
        17,
        "sprite movie opacity timer advances on game ticks",
    )?;
    advance(
        ctx,
        steps,
        script + vframe_add,
        "08050091",
        17,
        "script virtual frame counts game ticks",
    )?;
    let scroll = function(ctx, "Field.UpdateEventScroll")?;
    advance(
        ctx,
        steps,
        scroll + scroll_add,
        "29050011",
        17,
        "scripted camera scroll advances on game ticks",
    )?;

    for (offset, after) in [(sub1, sub1_after), (sub2, sub2_after)] {
        let site = script + offset;
        ctx.site(site, "08050071")?; // subs w8, w8, #1
        let start = start_stub(ctx, steps)?;
        let w = cbnzw(17, ctx.here(), ctx.here() + 16)?;
        ctx.emit(w);
        restore(ctx);
        let w = b(ctx.here(), script + after)?; // skip the store and expiry handling on a draw-only tick
        ctx.emit(w);
        restore(ctx);
        ctx.emit(0x71000508); // subs w8, w8, #1
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            "script countdown and expiry advance on game ticks",
        );
    }

    for (name, offset, original) in [
        ("EventUtil.UpdateFade", ef_add, "21090011"),
        ("GS.UpdateFade", gs_uf_add, "21090011"),
        ("GS.TransitionUpdate", gs_tr_add, "21090011"),
        ("GS.FlashUpdate", gs_fl_add, "21090011"),
        ("GS.SwapBuffer", gs_sb_add, "21090011"),
        ("BattleFader.Fader", bf_add, "01090011"),
    ] {
        let at = function(ctx, name)? + offset;
        advance(
            ctx,
            steps,
            at,
            original,
            16,
            &format!("{name} advances one 60 Hz step per draw"),
        )?;
    }

    for (offset, name) in [
        (step_call, "ScriptDrive.Process1Step"),
        (act_call, "ActionVM.Process1Action"),
    ] {
        let site = script + offset;
        let target = function(ctx, name)?;
        ctx.site(site, &word_hex(bl(site, target)?))?;
        let start = start_stub(ctx, steps)?;
        let w = cbnzw(17, ctx.here(), ctx.here() + 20)?;
        ctx.emit(w);
        restore(ctx);
        ctx.emit(0x2a1f03e0); // mov w0, wzr
        ctx.emit(0xd65f03c0); // ret
        restore(ctx);
        let w = b(ctx.here(), target)?;
        ctx.emit(w);
        let w = bl(site, start)?;
        ctx.put(site, &[w], &format!("{name} runs on game ticks"));
    }

    // These void updates change state that separate draw routines consume every frame.
    for (name, prologue, reason) in [
        (
            "SSObject.Update",
            ss_pro,
            "sprite animation frame indices advance on game ticks",
        ),
        (
            "Field.CharaUpdate",
            fc_pro,
            "character position advances on game ticks",
        ),
    ] {
        let site = function(ctx, name)?;
        ctx.site(site, &word_hex(prologue))?;
        let start = start_stub(ctx, steps)?;
        let w = cbnzw(17, ctx.here(), ctx.here() + 16)?;
        ctx.emit(w);
        restore(ctx);
        ctx.emit(0xd65f03c0); // ret
        restore(ctx);
        ctx.emit(prologue);
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(site, &[w], reason);
    }
    ctx.fps_ready = true;
    Ok(())
}
