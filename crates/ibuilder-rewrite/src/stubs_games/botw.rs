//! The Legend of Zelda: Breath of the Wild (01007EF00011E000): `MATCH_FRAME_STEP` and `MATCH_STUBS` of `dm/games/01007EF00011E000/patches.py`.
//! Both rules use structural locators (no whole-function fingerprints or fixed build offsets):
//! - VFR frame step: anchored on the unique caller of nn::oe::TryPopNotificationMessage

#![allow(clippy::needless_range_loop)]
//!   (sead::GameFrameworkNx::procFrame_), locating the framework vtable, interval controller,
//!   ksys::VFR::updateInterval, sead::ControllerBase::updateDerivativeParams_, and Havok
//!   world/body deactivation pacing sites.
//! - render scale: anchored on the uking_dynamic_resolution_ratio shader uniform string.

use crate::fde::Rel;
use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res, hx};
use ibuilder_a64::asm::{self, b, bl, cbnzw, ldrx};
use ibuilder_a64::cs;
use std::collections::{HashMap, HashSet};

pub static PORT: GamePort = GamePort {
    profile: "01007EF00011E000",
    digest: "adacc347ecfbf05e",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: clock_step,
            find: Some(find_clock),
            locate: None,
        }],
    )],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: render_step,
            find: None,
            locate: Some(locate_render_scale),
        }],
    )],
};

fn signed(n: u32, bits: u32) -> i64 {
    let n = n as i64;
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn fn_of(starts: &[i64], functions: &HashMap<i64, i64>, addr: i64) -> Option<i64> {
    let pos = starts.partition_point(|&s| s <= addr);
    if pos > 0 {
        let s = starts[pos - 1];
        if s <= addr && addr < functions[&s] {
            return Some(s);
        }
    }
    None
}

fn relative(w: u32) -> Option<(u32, i64)> {
    if w & 0x7c00_0000 == 0x1400_0000 {
        return Some((0x03ff_ffff, signed(w & 0x3ff_ffff, 26) * 4));
    }
    if w & 0xff00_0010 == 0x5400_0000 || w & 0x7e00_0000 == 0x3400_0000 {
        return Some((0x00ff_ffe0, signed((w >> 5) & 0x7_ffff, 19) * 4));
    }
    if w & 0x7e00_0000 == 0x3600_0000 {
        return Some((0x0007_ffe0, signed((w >> 5) & 0x3fff, 14) * 4));
    }
    None
}

fn pc_relative(w: u32) -> bool {
    relative(w).is_some() || w & 0x1f00_0000 == 0x1000_0000 || w & 0x3b00_0000 == 0x1800_0000
}

fn adrp_decode(w: u32, pc: i64) -> Option<(u32, i64)> {
    if (w & 0x9f00_0000) != 0x9000_0000 {
        return None;
    }
    let imm = (((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3);
    Some((w & 31, (pc & !0xfff) + (signed(imm, 21) << 12)))
}

fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    let o = usize::try_from(at).ok()?;
    let b = img.get(o..o.checked_add(8)?)?;
    let w0 = u32::from_le_bytes(b[0..4].try_into().unwrap());
    let w1 = u32::from_le_bytes(b[4..8].try_into().unwrap());
    if (w0 & 0x9f00_0000) != 0x9000_0000 || (w1 & 0xff80_0000) != 0x9100_0000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0x1f) != rd || ((w1 >> 5) & 0x1f) != rd {
        return None;
    }
    let imm = (((w0 >> 5) & 0x7ffff) << 2) | ((w0 >> 29) & 3);
    let page = (at & !0xfff) + (signed(imm, 21) << 12);
    let mut off = ((w1 >> 10) & 0xfff) as i64;
    if ((w1 >> 22) & 1) != 0 {
        off <<= 12;
    }
    Some(page + off)
}

fn read_u32(img: &[u8], at: i64) -> Result<u32, MatchError> {
    let o = usize::try_from(at).map_err(|_| MatchError(format!("BotW: bad offset {}", hx(at))))?;
    let b = img
        .get(o..o + 4)
        .ok_or_else(|| MatchError(format!("BotW: offset {} out of range", hx(at))))?;
    Ok(u32::from_le_bytes(b.try_into().unwrap()))
}

fn find_bytes(img: &[u8], pat: &[u8], pos: usize) -> Option<usize> {
    if pos >= img.len() {
        return None;
    }
    img[pos..]
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|i| pos + i)
}

fn clock_branch(module: &Image, at: i64, opcode: u32) -> Result<i64, MatchError> {
    let word = read_u32(module.image, at)?;
    if word & 0xfc00_0000 != opcode {
        return Err(MatchError(format!("BotW: unexpected branch at {}", hx(at))));
    }
    let target = at + 4 * signed(word & 0x3ff_ffff, 26);
    if !(0 <= target && target < module.text_end) {
        return Err(MatchError(format!(
            "BotW: branch at {} leaves the text segment",
            hx(at)
        )));
    }
    Ok(target)
}

fn regs_of(op: &cs::Ins) -> Result<(Vec<&'static str>, Vec<&'static str>), MatchError> {
    let Some((read, written)) = &op.regs else {
        return Err(MatchError(format!(
            "cannot read the registers of {} at {}",
            op.mn(),
            hx(op.address)
        )));
    };
    Ok((
        read.iter().map(|&r| cs::reg_name(r)).collect(),
        written.iter().map(|&r| cs::reg_name(r)).collect(),
    ))
}

fn overwrites_reg(module: &Image, addr: i64, names: &[&str]) -> Result<bool, MatchError> {
    let lo = (addr.max(0) as usize).min(module.image.len());
    let hi = ((addr + 4).max(0) as usize).min(module.image.len());
    let ins = cs::disasm(&module.image[lo..hi], addr);
    if ins.len() != 1 {
        return Ok(false);
    }
    let (read, written) = regs_of(&ins[0])?;
    let any = |v: &[&str]| v.iter().any(|r| names.contains(r));
    Ok(any(&written) && !any(&read))
}

fn reg_dead_before_read(
    module: &Image,
    f: &Function,
    start_idx: usize,
    names: &[&str],
) -> Result<bool, MatchError> {
    let ins = f.decoded()?;
    let n = ins.len();
    let mut work = vec![start_idx];
    let mut seen = HashSet::new();
    let base_owned: Vec<String> = names
        .iter()
        .map(|&r| {
            let b = r.as_bytes();
            if b.len() >= 2
                && matches!(b[0], b'b' | b'h' | b's' | b'd' | b'q' | b'v')
                && b[1..].iter().all(|c| c.is_ascii_digit())
            {
                format!("v{}", &r[1..])
            } else if b.len() >= 2 && b[0] == b'w' && b[1..].iter().all(|c| c.is_ascii_digit()) {
                format!("x{}", &r[1..])
            } else {
                r.to_string()
            }
        })
        .collect();
    let base_refs: Vec<&str> = base_owned.iter().map(|s| s.as_str()).collect();

    while let Some(mut i) = work.pop() {
        let mut fell_off = true;
        while i < n {
            if !seen.insert(i) {
                fell_off = false;
                break;
            }
            let op = &ins[i];
            let (read, written) = regs_of(op)?;
            if read.iter().any(|r| names.contains(r)) {
                return Ok(false);
            }
            if written.iter().any(|r| names.contains(r)) {
                fell_off = false;
                break;
            }
            let w = f.words[i];
            if w & 0xfc00_0000 == 0x9400_0000 {
                // direct bl: safe only if callee does not touch names
                let tgt = f.start + 4 * i as i64 + 4 * signed(w & 0x3ff_ffff, 26);
                if !module.functions.contains_key(&tgt) {
                    return Ok(false);
                }
                if !module
                    .function(tgt, Vec::new())
                    .uses(&base_refs)?
                    .is_empty()
                {
                    return Ok(false);
                }
                i += 1;
                continue;
            }
            if w & 0xfc00_0000 == 0x1400_0000 {
                // unconditional b
                let t = i as i64 + signed(w & 0x3ff_ffff, 26);
                if !(0 <= t && t < n as i64) {
                    return Ok(false);
                }
                i = t as usize;
                continue;
            }
            if w & 0xff00_0010 == 0x5400_0000 || w & 0x7e00_0000 == 0x3400_0000 {
                // b.cc / cbz / cbnz
                let t = i as i64 + signed((w >> 5) & 0x7_ffff, 19);
                if !(0 <= t && t < n as i64) {
                    return Ok(false);
                }
                work.push(t as usize);
                i += 1;
                continue;
            }
            if w & 0x7e00_0000 == 0x3600_0000 {
                // tbz / tbnz
                let t = i as i64 + signed((w >> 5) & 0x3fff, 14);
                if !(0 <= t && t < n as i64) {
                    return Ok(false);
                }
                work.push(t as usize);
                i += 1;
                continue;
            }
            if matches!(op.mn(), "br" | "blr" | "ret") {
                return Ok(false);
            }
            i += 1;
        }
        if fell_off {
            return Ok(false);
        }
    }
    Ok(true)
}

fn adrp_mem_target(
    words: &[u32],
    start: i64,
    idx: usize,
    low_opcode: u32,
    scale: i64,
) -> Option<(i64, usize, u32)> {
    let (rd, base) = adrp_decode(words[idx], start + 4 * idx as i64)?;
    for (j, &u) in words
        .iter()
        .enumerate()
        .take(words.len().min(idx + 9))
        .skip(idx + 1)
    {
        if u & 0xffc0_0000 == low_opcode && ((u >> 5) & 31) == rd {
            return Some((base + (((u >> 10) & 0xfff) as i64) * scale, j, u));
        }
        if u & 0x7c00_0000 == 0x1400_0000 || u & 0xfe00_0000 == 0xd600_0000 {
            break;
        }
    }
    None
}

fn find_interval_gpu(module: &mut Image, f: &Function) -> Result<Vec<(i64, u32, u32)>, MatchError> {
    let words = &f.words;
    let mut imports: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, &w) in words.iter().enumerate() {
        if w & 0xfc00_0000 == 0x9400_0000 {
            let tgt = f.start + 4 * i as i64 + 4 * signed(w & 0x3ff_ffff, 26);
            if let Some(sym) = module.plt_import(tgt) {
                imports.entry(sym).or_default().push(i);
            }
        }
    }
    for req in [
        "_ZN2nn2oe16GetOperationModeEv",
        "_ZN2nn2oe18GetPerformanceModeEv",
    ] {
        if !imports.contains_key(req) {
            return Err(MatchError(format!(
                "BotW interval_gpu: missing expected import {req}"
            )));
        }
    }
    let tick_calls = imports
        .get("_ZN2nn2os13GetSystemTickEv")
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if tick_calls.len() < 3 {
        return Err(MatchError(
            "BotW interval_gpu: expected at least three GetSystemTick calls".into(),
        ));
    }

    let targets = f.branch_targets();
    let mut hits = Vec::new();
    for i in 1..words.len().saturating_sub(4) {
        let (w0, w1, w2) = (words[i], words[i + 1], words[i + 2]);
        if w0 & 0xff00_001f != 0xb400_0000 {
            // cbz x0, +skip
            continue;
        }
        let skip = signed((w0 >> 5) & 0x7_ffff, 19) * 4;
        if skip <= 12 || w1 & 0xfc00_0000 != 0x9400_0000 {
            // bl helper
            continue;
        }
        if w2 & 0xfff8_001f != 0x3600_0000 {
            // tbz w0, #0, +(skip - 8)
            continue;
        }
        if signed((w2 >> 5) & 0x3fff, 14) * 4 != skip - 8 {
            continue;
        }
        let mut flag_reg = None;
        for p in [i.checked_sub(1), i.checked_sub(2)].into_iter().flatten() {
            if words[p] & 0xffff_fc1f == 0xf940_0000 {
                flag_reg = Some((words[p] >> 5) & 31);
                break;
            }
        }
        let Some(flag_reg) = flag_reg else { continue };
        let site = f.start + 4 * i as i64;
        if targets.contains(&(site + 4)) || targets.contains(&(site + 8)) {
            continue;
        }
        let helper = site + 4 + 4 * signed(w1 & 0x3ff_ffff, 26);
        hits.push((i, skip, flag_reg, helper, w0));
    }
    if hits.len() != 2 {
        return Err(MatchError(format!(
            "BotW interval_gpu: found {} GPU-time gates (need 2)",
            hits.len()
        )));
    }
    if hits[0].2 != hits[1].2 || hits[0].3 != hits[1].3 {
        return Err(MatchError(
            "BotW interval_gpu: the two GPU-time gates do not share flag and helper".into(),
        ));
    }
    let (i2, skip2) = (hits[1].0, hits[1].1);
    let pre2 = &words[i2.saturating_sub(4)..i2];
    let post2_end = (i2 + (skip2 / 4) as usize).min(words.len());
    let post2 = &words[i2 + 3..post2_end];
    let str_self = pre2
        .iter()
        .find(|&&u| u & 0xffc0_0000 == 0xf900_0000 && ((u >> 10) & 0xfff) * 8 == 0x220)
        .map(|&u| (u >> 5) & 31);
    let Some(str_self) = str_self else {
        return Err(MatchError(
            "BotW interval_gpu: gate 2 does not follow GPU tick store at +0x220".into(),
        ));
    };
    if !post2.contains(&(0x9108_8001 | (str_self << 5)))
        || !tick_calls.contains(&(i2 + (skip2 / 4) as usize))
    {
        return Err(MatchError(
            "BotW interval_gpu: gate 2 does not feed max(CPU, GPU) before GetSystemTick".into(),
        ));
    }
    let repl = b(0, 0xc).map_err(|e| MatchError(e.to_string()))?;
    Ok(hits
        .into_iter()
        .map(|(i, _, _, _, w0)| (4 * i as i64, w0, repl))
        .collect())
}

fn find_vtable_and_setter(
    module: &Image,
    gpu_start: i64,
    relocated: &Rel,
) -> Result<(i64, i64, i64, u32), MatchError> {
    let slots: Vec<i64> = relocated
        .iter()
        .filter(|&(_, t)| t == gpu_start)
        .map(|(s, _)| s)
        .collect();
    if slots.len() != 1 {
        return Err(MatchError(format!(
            "BotW: expected one framework vtable slot for interval_gpu, found {}",
            slots.len()
        )));
    }
    let vtable = slots[0] - 0xe8;
    let floor = relocated.get(vtable + 0xe0);
    let setter = relocated.get(vtable + 0x130);
    let getter = relocated.get(vtable + 0x138);
    let check_fn = |label: &str, addr: Option<i64>| -> Result<i64, MatchError> {
        match addr {
            Some(a) if module.functions.contains_key(&a) => Ok(a),
            _ => Err(MatchError(format!(
                "BotW: framework vtable {label} ({addr:?}) is not a verified function"
            ))),
        }
    };
    let floor = check_fn("interval_floor", floor)?;
    let setter = check_fn("setter", setter)?;
    let getter = check_fn("getter", getter)?;
    let distinct: HashSet<i64> = [floor, gpu_start, setter, getter].into_iter().collect();
    if distinct.len() != 4 {
        return Err(MatchError(
            "BotW: framework vtable entries are not distinct".into(),
        ));
    }

    if module.functions[&getter] != getter + 8 {
        return Err(MatchError(
            "BotW: interval getter is not an 8-byte controller thunk".into(),
        ));
    }
    let g_w0 = read_u32(module.image, getter)?;
    if g_w0 & 0xffc0_03ff != 0x9100_0000 {
        return Err(MatchError(
            "BotW: interval getter does not add controller offset to x0".into(),
        ));
    }
    let ctrl_off = (g_w0 >> 10) & 0xfff;
    let read = clock_branch(module, getter + 4, 0x1400_0000)?;
    if module.functions.get(&read) != Some(&(read + 8)) {
        return Err(MatchError(
            "BotW: interval getter target is not an 8-byte reader".into(),
        ));
    }
    let r_w0 = read_u32(module.image, read)?;
    let r_w1 = read_u32(module.image, read + 4)?;
    if r_w0 & 0xffc0_03ff != 0xb940_0000 || r_w1 != 0xd65f_03c0 {
        return Err(MatchError(
            "BotW: interval getter target does not read the controller interval".into(),
        ));
    }
    let iv_off = ((r_w0 >> 10) & 0xfff) * 4;

    let sfn = module.function(setter, Vec::new());
    let s_w0 = sfn.words[0];
    if s_w0 & 0xffc0_7fff != 0xa980_7bfd || (s_w0 & (1 << 21)) == 0 {
        return Err(MatchError(
            "BotW: setter does not open with stp x29, x30, [sp, #-frame]!".into(),
        ));
    }
    let add_ctrl = 0x9100_0000 | (ctrl_off << 10);
    let bl_idxs: Vec<usize> = sfn
        .words
        .iter()
        .enumerate()
        .filter(|&(_, &w)| w & 0xfc00_0000 == 0x9400_0000)
        .map(|(i, _)| i)
        .collect();
    if bl_idxs.len() != 1 || !sfn.words[..bl_idxs[0]].contains(&add_ctrl) {
        return Err(MatchError(
            "BotW: setter does not forward controller +0x228 to interval writer".into(),
        ));
    }
    let write = clock_branch(module, setter + 4 * bl_idxs[0] as i64, 0x9400_0000)?;
    if !module.functions.contains_key(&write) {
        return Err(MatchError(
            "BotW: setter interval writer is not a verified function".into(),
        ));
    }
    let wfn = module.function(write, Vec::new());
    if wfn.words.len() < 6
        || *wfn.words.last().unwrap() != 0xd65f_03c0
        || wfn.words[wfn.words.len() - 2] & 0xffff_ffe0 != (0xb900_0000 | ((iv_off / 4) << 10))
    {
        return Err(MatchError(
            "BotW: interval setter and getter do not share the controller interval".into(),
        ));
    }
    if !wfn.words.contains(&0x7100_043f) || !wfn.words.contains(&0x1e2e_1000) {
        return Err(MatchError(
            "BotW: interval writer does not accept interval 1 (e.g. 1.0.0 clamps at 2)".into(),
        ));
    }
    Ok((vtable, floor, setter, s_w0))
}

fn find_interval_floor_cuts(
    module: &mut Image,
    floor_start: i64,
    relocated: &Rel,
) -> Result<Vec<(i64, u32, u32)>, MatchError> {
    let freq_callers = module.callers("_ZN2nn2os22GetSystemTickFrequencyEv");
    if freq_callers.len() != 1 {
        return Err(MatchError(format!(
            "BotW: expected one GetSystemTickFrequency caller, found {}",
            freq_callers.len()
        )));
    }
    let (writer_start, ref writer_calls) = freq_callers[0];
    let wfn = module.function(writer_start, writer_calls.clone());
    let mut freq_addr = None;
    for i in (writer_calls[0] / 4) as usize + 1..wfn.words.len() {
        if let Some((target, _, lo_word)) =
            adrp_mem_target(&wfn.words, writer_start, i, 0xf900_0000, 8)
            && (lo_word & 31) == 0
        {
            freq_addr = Some(target);
            break;
        }
    }
    let Some(freq_addr) = freq_addr else {
        return Err(MatchError(
            "BotW: cannot locate system tick frequency global stored by initializer".into(),
        ));
    };

    let f = module.function(floor_start, Vec::new());
    let words = &f.words;
    let mut has_freq = false;
    let mut has_09 = false;
    let f09 = 0.9f32.to_le_bytes();
    for i in 0..words.len() {
        if let Some((target, _, _)) = adrp_mem_target(words, floor_start, i, 0xf940_0000, 8)
            && (target == freq_addr || relocated.get(target) == Some(freq_addr))
        {
            has_freq = true;
        }
        if let Some((target, _, _)) = adrp_mem_target(words, floor_start, i, 0xbd40_0000, 4)
            && target >= module.text_end
            && let Ok(o) = usize::try_from(target)
            && module.image.get(o..o + 4) == Some(&f09[..])
        {
            has_09 = true;
        }
    }
    if !has_freq {
        return Err(MatchError(
            "BotW: interval controller does not read the system tick frequency".into(),
        ));
    }
    if !has_09 {
        return Err(MatchError(
            "BotW: interval controller does not read the 0.9f rounding threshold".into(),
        ));
    }
    if !words.iter().any(|&w| w & 0xffff_fc00 == 0xf940_7400)
        || !words.iter().any(|&w| w & 0xffff_fc00 == 0xf940_9800)
    {
        return Err(MatchError(
            "BotW: interval controller missing virtual calls to procFrame_ (+0xe8) or setter (+0x130)"
                .into(),
        ));
    }

    let ones: Vec<u32> = words
        .iter()
        .filter(|&&w| w & 0xffff_ffe0 == 0x1e2e_1000 && (8..=15).contains(&(w & 31)))
        .map(|&w| w & 31)
        .collect();
    let twos: Vec<u32> = words
        .iter()
        .filter(|&&w| w & 0xffff_ffe0 == 0x1e20_1000 && (8..=15).contains(&(w & 31)))
        .map(|&w| w & 31)
        .collect();
    if ones.len() != 1 || twos.len() != 1 {
        return Err(MatchError(
            "BotW interval_floor: expected unique callee-saved 1.0f and 2.0f constants".into(),
        ));
    }
    let (s_one, s_two) = (ones[0], twos[0]);

    let fmov_two = 0x1e20_4000 | (s_two << 5);
    let fmov_one = 0x1e20_4000 | (s_one << 5);
    let mut cand_hits = Vec::new();
    for i in 0..words.len().saturating_sub(5) {
        if words[i] != fmov_two {
            continue;
        }
        let w_cmp = words[i + 1];
        if w_cmp & 0xffff_fc1f != 0x7100_081f {
            continue;
        }
        let cand = (w_cmp >> 5) & 31;
        if words[i + 2] & 0xff00_001f == 0x5400_000b
            && words[i + 3] == 0x1e22_0001
            && words[i + 4] == (0x1e22_0000 | (cand << 5))
            && words[i + 5] == 0x1e21_2000
        {
            cand_hits.push((i, cand, w_cmp));
        }
    }
    if cand_hits.len() != 1 {
        return Err(MatchError(format!(
            "BotW interval_floor: found {} candidate floor clamps (need 1)",
            cand_hits.len()
        )));
    }
    let (i_cand, cand_reg, w_cand_cmp) = cand_hits[0];

    let mut up_hits = Vec::new();
    for i in 0..words.len().saturating_sub(6) {
        let w_cmp = words[i];
        if w_cmp & 0xffff_fc1f != 0x7100_0c1f {
            continue;
        }
        let cur = (w_cmp >> 5) & 31;
        let win = &words[i + 1..words.len().min(i + 9)];
        let str_270: Vec<u32> = win
            .iter()
            .copied()
            .filter(|&u| u & 0xffff_fc1f == (0xb902_7000 | cur))
            .collect();
        let csels: Vec<u32> = win
            .iter()
            .copied()
            .filter(|&u| u & 0xffe0_ffe0 == (0x1a80_c000 | (cur << 5)))
            .collect();
        if str_270.len() != 1 || csels.len() != 1 {
            continue;
        }
        let self_reg = (str_270[0] >> 5) & 31;
        let csel = csels[0];
        let (tmp_reg, r3_reg) = (csel & 31, (csel >> 16) & 31);
        if !(19..=28).contains(&r3_reg) {
            continue;
        }
        let sub1 = 0x5100_0400 | (tmp_reg << 5) | tmp_reg;
        let str_274 = 0xb902_7400 | (self_reg << 5) | tmp_reg;
        if win.contains(&sub1) && win.contains(&str_274) {
            up_hits.push((i, cur, r3_reg, self_reg, w_cmp));
        }
    }
    if up_hits.len() != 1 {
        return Err(MatchError(format!(
            "BotW interval_floor: found {} step-up clamps (need 1)",
            up_hits.len()
        )));
    }
    let (i_up, cur_reg, r3_reg, self_reg, w_up_cmp) = up_hits[0];

    let mov3 = 0x5280_0060 | r3_reg;
    let mov2 = 0x5280_0040 | r3_reg;
    let r3_inits: Vec<usize> = words
        .iter()
        .enumerate()
        .filter(|&(_, &w)| w == mov3)
        .map(|(i, _)| i)
        .collect();
    if r3_inits.len() != 1 {
        return Err(MatchError(format!(
            "BotW interval_floor: found {} mov w{r3_reg},#3 initializers (need 1)",
            r3_inits.len()
        )));
    }
    let i_r3 = r3_inits[0];
    let (xr3, wr3) = (format!("x{r3_reg}"), format!("w{r3_reg}"));
    for (idx, op) in f.decoded()?.iter().enumerate() {
        if idx == i_r3 || matches!(op.mn(), "stp" | "ldp" | "str" | "ldr") {
            continue;
        }
        let (_, written) = regs_of(op)?;
        if written.iter().any(|&r| r == xr3 || r == wr3) {
            return Err(MatchError(format!(
                "BotW interval_floor: unexpected write to w{r3_reg} at {}",
                hx(op.address)
            )));
        }
    }

    let mut dn_hits = Vec::new();
    for i in 1..words.len().saturating_sub(2) {
        let w_ld = words[i - 1];
        if w_ld & 0xffff_ffe0 != (0xb942_7400 | (self_reg << 5)) {
            continue;
        }
        let t = w_ld & 31;
        let w_cmp = words[i];
        if w_cmp == (0x7100_0c1f | (t << 5))
            && words[i + 1] == (0xb902_7000 | (self_reg << 5) | t)
            && words[i + 2] & 0xff00_001f == 0x5400_000b
        {
            dn_hits.push((i, t, w_cmp));
        }
    }
    if dn_hits.len() != 1 {
        return Err(MatchError(format!(
            "BotW interval_floor: found {} step-down stops (need 1)",
            dn_hits.len()
        )));
    }
    let (i_dn, dn_reg, w_dn_cmp) = dn_hits[0];

    Ok(vec![
        (4 * i_cand as i64, fmov_two, fmov_one),
        (
            4 * (i_cand + 1) as i64,
            w_cand_cmp,
            0x7100_041f | (cand_reg << 5),
        ),
        (4 * i_r3 as i64, mov3, mov2),
        (4 * i_up as i64, w_up_cmp, 0x7100_081f | (cur_reg << 5)),
        (4 * i_dn as i64, w_dn_cmp, 0x7100_081f | (dn_reg << 5)),
    ])
}

fn resolve_vfr_in_caller(
    cfn: &Function,
    call_off: i64,
    relocated: &Rel,
) -> Result<i64, MatchError> {
    let words = &cfn.words;
    let call_i = (call_off / 4) as usize;
    let mut obj_reg = None;
    let mut mov_i = 0usize;
    for i in (call_i.saturating_sub(5)..call_i).rev() {
        let w = words[i];
        if w & 0xffe0_ffff == 0xaa00_03e0 {
            // mov x0, x<obj>
            obj_reg = Some((w >> 16) & 31);
            mov_i = i;
            break;
        }
    }
    let Some(obj_reg) = obj_reg else {
        return Err(MatchError(format!(
            "BotW: caller at {} does not pass VFR pointer in x0",
            hx(cfn.start + call_off)
        )));
    };
    let mut slot_reg = None;
    let mut slot_i = 0usize;
    for j in (mov_i.saturating_sub(15)..mov_i).rev() {
        let w = words[j];
        if w & 0xffff_fc1f == (0xf940_0000 | obj_reg) {
            // ldr x<obj>, [x<slot>, #0]
            slot_reg = Some((w >> 5) & 31);
            slot_i = j;
            break;
        }
    }
    let Some(slot_reg) = slot_reg else {
        return Err(MatchError(format!(
            "BotW: cannot trace VFR pointer load in caller {}",
            hx(cfn.start)
        )));
    };
    for k in (slot_i.saturating_sub(39)..slot_i).rev() {
        if words[k] & 0x9f00_001f != (0x9000_0000 | slot_reg) {
            continue;
        }
        if let Some((target, _, lo_word)) = adrp_mem_target(words, cfn.start, k, 0x9100_0000, 1)
            && (lo_word & 31) == slot_reg
        {
            return Ok(target);
        }
        if let Some((target, _, lo_word)) = adrp_mem_target(words, cfn.start, k, 0xf940_0000, 8)
            && (lo_word & 31) == slot_reg
            && let Some(val) = relocated.get(target)
        {
            return Ok(val);
        }
    }
    Err(MatchError(format!(
        "BotW: cannot resolve VFR global address in caller {}",
        hx(cfn.start)
    )))
}

fn find_vfr_update(
    module: &Image,
    text: &[u32],
    starts: &[i64],
    relocated: &Rel,
) -> Result<(i64, i64, u32), MatchError> {
    let mut v138_targets: HashMap<i64, Vec<i64>> = HashMap::new();
    for i in 0..text.len().saturating_sub(6) {
        let w = text[i];
        if w & 0xffff_fc00 != 0xf940_9c00 {
            // ldr xR, [xB, #0x138]
            continue;
        }
        let r = w & 31;
        for j in i + 1..(text.len() - 3).min(i + 4) {
            if text[j] == (0xd63f_0000 | (r << 5)) {
                // blr xR
                for k in j + 1..text.len().min(j + 6) {
                    if text[k] & 0xfc00_0000 == 0x9400_0000 {
                        if text[j + 1..k].contains(&0x2a00_03e1) {
                            // mov w1, w0
                            let tgt = 4 * k as i64 + 4 * signed(text[k] & 0x3ff_ffff, 26);
                            v138_targets.entry(tgt).or_default().push(4 * k as i64);
                        }
                        break;
                    }
                }
                break;
            }
        }
    }
    if v138_targets.len() != 1 {
        return Err(MatchError(format!(
            "BotW: found {} VFR update candidates via getter vtable +0x138 (need 1)",
            v138_targets.len()
        )));
    }
    let (update, call_sites) = v138_targets.into_iter().next().unwrap();
    if !module.functions.contains_key(&update) || call_sites.len() != 2 {
        return Err(MatchError(format!(
            "BotW: expected VFR update with 2 getter-fed callers, got {}",
            call_sites.len()
        )));
    }

    let incoming: HashSet<i64> = text
        .iter()
        .enumerate()
        .filter(|&(i, &w)| {
            w & 0x7c00_0000 == 0x1400_0000 && (i as i64 + signed(w & 0x3ff_ffff, 26)) * 4 == update
        })
        .map(|(i, _)| 4 * i as i64)
        .collect();
    let call_set: HashSet<i64> = call_sites.iter().copied().collect();
    let in_rel = relocated.iter().any(|(_, t)| t == update);
    if incoming != call_set || in_rel {
        return Err(MatchError(
            "BotW: unexpected callers of the VFR update".into(),
        ));
    }

    let ufn = module.function(update, Vec::new());
    let u_w0 = ufn.words[0];
    if u_w0 & 0xffc0_7fff != 0xa980_7bfd || (u_w0 & (1 << 21)) == 0 {
        return Err(MatchError(
            "BotW: VFR update does not open with stp x29, x30, [sp, #-frame]!".into(),
        ));
    }
    let w16 = &ufn.words[..ufn.words.len().min(16)];
    let w24 = &ufn.words[..ufn.words.len().min(24)];
    let has_override = w16.iter().any(|&w| w & 0xffff_ffe0 == 0x3940_a400)
        && w16.iter().any(|&w| w & 0xffff_ffe0 == 0xb940_2c00)
        && w24.iter().any(|&w| w & 0xffe0_ffe0 == 0x1a80_0020);
    let has_ratio = ufn.words.iter().any(|&w| w & 0xffff_fc00 == 0xbd41_5000)
        && ufn.words.iter().any(|&w| w & 0xffff_fc00 == 0xbd00_3000)
        && ufn.words.iter().any(|&w| w & 0xffff_fc00 == 0xbd00_3c00);
    if !(has_override && has_ratio) {
        return Err(MatchError(
            "BotW: VFR update does not match expected override and ratio fields".into(),
        ));
    }

    let mut vfrs = HashSet::new();
    for c in call_sites {
        let Some(cs) = fn_of(starts, &module.functions, c) else {
            return Err(MatchError(format!(
                "BotW: VFR caller at {} is not inside a verified function",
                hx(c)
            )));
        };
        let cfn = module.function(cs, Vec::new());
        vfrs.insert(resolve_vfr_in_caller(&cfn, c - cs, relocated)?);
    }
    if vfrs.len() != 1 {
        return Err(MatchError(
            "BotW: the two VFR updates do not load the same global instance".into(),
        ));
    }
    let vfr = *vfrs.iter().next().unwrap();
    let mod0 = read_u32(module.image, 4)? as i64;
    let bss_lo = read_u32(module.image, mod0 + 8)? as i32 as i64;
    let bss_hi = read_u32(module.image, mod0 + 12)? as i32 as i64;
    if vfr & 7 != 0 || !(mod0 + bss_lo <= vfr && vfr <= mod0 + bss_hi - 8) {
        return Err(MatchError(format!(
            "BotW: VFR global {} is outside BSS",
            hx(vfr)
        )));
    }
    Ok((update, vfr, u_w0))
}

fn find_menu_repeat(
    module: &mut Image,
    relocated: &Rel,
) -> Result<(i64, i64, u32, u32, u32), MatchError> {
    let f10 = 1.0f32.to_le_bytes();
    let mut hits = Vec::new();
    let callers = module.callers("fmodf");
    for (start, call_offs) in callers {
        let f = module.function(start, call_offs.clone());
        let words = &f.words;
        let targets = f.branch_targets();
        for off in call_offs {
            let ci = (off / 4) as usize;
            if ci < 12 || ci + 2 >= words.len() {
                continue;
            }
            let (w_cmp, w_br) = (words[ci + 1], words[ci + 2]);
            if w_cmp & 0xffe0_ffff != 0x1e20_2000 || w_br & 0xff00_001f != 0x5400_0005 {
                continue;
            }
            let step_reg = (w_cmp >> 16) & 31;
            if !(8..=15).contains(&step_reg) {
                continue;
            }
            let pre = &words[ci - 8..ci];
            if !pre.contains(&0x1e20_2008) || !pre.iter().any(|&u| u & 0xffff_fc1f == 0x1e23_0001) {
                continue;
            }
            for j in (ci.saturating_sub(31)..ci).rev() {
                let w_ld = words[j];
                if w_ld & 0xffff_fc1f != (0xbd40_0000 | step_reg) {
                    continue;
                }
                let base_reg = (w_ld >> 5) & 31;
                if base_reg >= 19 {
                    continue;
                }
                let mut lit = None;
                for k in (j.saturating_sub(7)..j).rev() {
                    if let Some((target, _, lo_word)) =
                        adrp_mem_target(words, start, k, 0xf940_0000, 8)
                        && (lo_word & 31) == base_reg
                        && let Some(val) = relocated.get(target)
                    {
                        lit = Some(val);
                        break;
                    }
                }
                let Some(lit) = lit else { continue };
                let ok_lit = lit >= module.text_end
                    && usize::try_from(lit)
                        .ok()
                        .and_then(|o| module.image.get(o..o + 4))
                        == Some(&f10[..]);
                if !ok_lit {
                    continue;
                }
                let site_addr = start + 4 * j as i64;
                if targets.contains(&site_addr) {
                    continue;
                }
                let (xb, wb) = (format!("x{base_reg}"), format!("w{base_reg}"));
                if !overwrites_reg(module, site_addr + 4, &[&xb, &wb])? {
                    continue;
                }
                if !reg_dead_before_read(module, &f, j + 1, &["s0", "d0", "q0", "v0"])? {
                    continue;
                }
                hits.push((start, 4 * j as i64, w_ld, base_reg, step_reg));
                break;
            }
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "BotW menu: found {} held-button repeat sites (need 1)",
            hits.len()
        )));
    }
    Ok(hits[0])
}

type WorldHit = (i64, i64, u32, i64);

fn find_havok_worlds(
    module: &Image,
    text: &[u32],
    starts: &[i64],
    relocated: &Rel,
) -> Result<(WorldHit, WorldHit), MatchError> {
    let mut hits = Vec::new();
    for i in 0..text.len().saturating_sub(21) {
        let w0 = text[i];
        if w0 & 0xffff_fc00 != 0x394f_bc00 {
            // ldrb wA, [xW, #0x3ef]
            continue;
        }
        let (wa, xw) = (w0 & 31, (w0 >> 5) & 31);
        if xw != 8 || matches!(wa, 8 | 9 | 31) {
            continue;
        }
        if text[i + 1] != (0x1100_0409 | (wa << 5))
            || text[i + 2] != (0x1100_1400 | (wa << 5) | wa)
            || text[i + 3] != 0x390f_bd09
        {
            continue;
        }
        let win = &text[i + 4..i + 22];
        if !win.contains(&(0x394f_b500 | wa))
            || !win.contains(&(0x5200_0100 | (wa << 5) | wa))
            || !win.contains(&(0x521f_0100 | (wa << 5) | wa))
        {
            continue;
        }
        let Some(andf) = win.iter().position(|&u| u == 0x1200_0d29) else {
            continue;
        };
        if andf + 5 >= win.len() {
            continue;
        }
        let cbnz = win[andf + 1];
        if cbnz & 0xff00_001f != 0x3500_0009 {
            continue;
        }
        let skip_target = 4 * (i + 4 + andf + 1) as i64 + 4 * signed((cbnz >> 5) & 0x7_ffff, 19);
        let skip_i = (skip_target / 4) as usize;
        if skip_target < 0 || skip_i <= i + 4 + andf + 2 || skip_i > i + 26 || skip_i > text.len() {
            continue;
        }
        if text[skip_i - 1] != 0x390f_bd1f {
            // strb wzr, [x8, #0x3ef]
            continue;
        }
        let site = 4 * i as i64;
        let Some(fn_start) = fn_of(starts, &module.functions, site) else {
            continue;
        };
        if skip_target >= module.functions[&fn_start] {
            continue;
        }
        let f = module.function(fn_start, Vec::new());
        let lands_inside = f.words.iter().enumerate().any(|(j, &u)| {
            let pc = f.start + 4 * j as i64;
            if site <= pc && pc < skip_target {
                return false;
            }
            relative(u).is_some_and(|(_, disp)| {
                let t = pc + disp;
                site < t && t < skip_target
            })
        });
        if lands_inside {
            continue;
        }
        hits.push((fn_start, site - fn_start, w0, skip_target - site));
    }
    if hits.len() != 2 || hits[0].0 == hits[1].0 {
        return Err(MatchError(format!(
            "BotW Havok world: found {} deactivation counter functions (need 2)",
            hits.len()
        )));
    }
    let rel_targets: HashSet<i64> = relocated.iter().map(|(_, t)| t).collect();
    let (h0_in, h1_in) = (
        rel_targets.contains(&hits[0].0),
        rel_targets.contains(&hits[1].0),
    );
    let (st, mt) = if h0_in != h1_in {
        if h0_in {
            (hits[1], hits[0])
        } else {
            (hits[0], hits[1])
        }
    } else if hits[0] <= hits[1] {
        (hits[0], hits[1])
    } else {
        (hits[1], hits[0])
    };
    Ok((st, mt))
}

type BodyHit = (i64, i64, u32, u32, i64);

fn find_havok_bodies(
    module: &Image,
    text: &[u32],
    starts: &[i64],
) -> Result<(BodyHit, BodyHit), MatchError> {
    let mut hits = Vec::new();
    for i in 0..text.len().saturating_sub(8) {
        let w0 = text[i];
        if w0 & 0xffff_fc1f != 0x3940_3408 {
            // ldrb w8, [xM, #0xd]
            continue;
        }
        let xm = (w0 >> 5) & 31;
        if matches!(xm, 8 | 9 | 10 | 11 | 31) {
            continue;
        }
        if text[i + 1] != 0x1100_0508
            || text[i + 2] != (0x3900_3408 | (xm << 5))
            || text[i + 3] != 0x1200_0509
            || text[i + 4] & 0xff00_001f != 0x3500_0009
        {
            continue;
        }
        let site = 4 * i as i64;
        let skip_target = 4 * (i + 4) as i64 + 4 * signed((text[i + 4] >> 5) & 0x7_ffff, 19);
        let skip_off = skip_target - site;
        if !(0x100..=0x300).contains(&skip_off) {
            continue;
        }
        let Some(fn_start) = fn_of(starts, &module.functions, site) else {
            continue;
        };
        if skip_target + 8 > module.functions[&fn_start] {
            continue;
        }
        let skip_i = (skip_target / 4) as usize;
        let body = &text[i + 5..skip_i];
        if !body.contains(&0x1200_0d09)
            || !body.contains(&0x7104_011f)
            || !body.contains(&(0x3900_341f | (xm << 5)))
        {
            continue;
        }
        if !(overwrites_reg(module, skip_target, &["w8", "x8"])?
            && overwrites_reg(module, skip_target + 4, &["w9", "x9"])?)
        {
            continue;
        }
        let mut load_hits = Vec::new();
        for k in i + 5..skip_i.saturating_sub(4) {
            if text[k] & 0xffff_ffe0 != (0x3943_3000 | (xm << 5)) {
                // ldrb wC, [xM, #0xcc]
                continue;
            }
            let wc = text[k] & 31;
            for m in k + 1..(skip_i - 2).min(k + 5) {
                let wm = text[m];
                let is_fp = wm & 0xffe0_0fe0 == 0xf840_03a0; // ldur xS, [x29, #simm9]
                let is_sp = wm & 0xffc0_03e0 == 0xf940_03e0; // ldr  xS, [sp, #imm]
                if !(is_fp || is_sp) {
                    continue;
                }
                let xs = wm & 31;
                let after = &text[m + 1..skip_i.min(m + 5)];
                let has_class = after
                    .iter()
                    .any(|&u| u & 0xffff_ffe0 == (0x8b00_1400 | (wc << 16) | (xs << 5)));
                let has_74 = after
                    .iter()
                    .any(|&u| u & 0xffc0_0000 == 0x9100_0000 && ((u >> 10) & 0xfff) == 0x74);
                if has_class && has_74 {
                    load_hits.push((m, wm, is_fp));
                }
            }
        }
        if load_hits.len() != 1 {
            continue;
        }
        let (load_idx, load_word, is_fp) = load_hits[0];
        let f = module.function(fn_start, Vec::new());
        let base_names: &[&str] = if is_fp { &["x29", "fp"] } else { &["sp"] };
        let rel_site = ((site - fn_start) / 4) as usize;
        let rel_load = ((4 * load_idx as i64 - fn_start) / 4) as usize;
        let dec = f.decoded()?;
        let mut base_touched = false;
        for op in &dec[rel_site..rel_load] {
            let (_, written) = regs_of(op)?;
            if written.iter().any(|r| base_names.contains(r)) {
                base_touched = true;
                break;
            }
        }
        if base_touched {
            continue;
        }
        let load_x8 = (load_word & !0x1f) | 8;
        hits.push(((fn_start, site - fn_start, w0, load_x8, skip_off), is_fp));
    }
    if hits.len() != 2 || hits[0].0.0 == hits[1].0.0 {
        return Err(MatchError(format!(
            "BotW Havok body: found {} deactivation functions (need 2)",
            hits.len()
        )));
    }
    let (bf, bc) = if hits[0].1 != hits[1].1 {
        if hits[0].1 {
            (hits[0].0, hits[1].0)
        } else {
            (hits[1].0, hits[0].0)
        }
    } else if hits[0].0 <= hits[1].0 {
        (hits[0].0, hits[1].0)
    } else {
        (hits[1].0, hits[0].0)
    };
    Ok((bf, bc))
}

fn find_clock(module: &mut Image, f: &Function) -> Result<Found, MatchError> {
    let text: Vec<u32> = f.text_words().collect();
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort();
    let relocated = crate::fde::try_got_values(module.image)
        .map_err(|e| MatchError(format!("BotW: cannot read relocations: {e}")))?;

    let gpu_cuts = find_interval_gpu(module, f)?;
    let (_, floor, setter, setter_w0) = find_vtable_and_setter(module, f.start, &relocated)?;
    let floor_cuts = find_interval_floor_cuts(module, floor, &relocated)?;
    let (update, vfr, update_w0) = find_vfr_update(module, &text, &starts, &relocated)?;
    let (menu_start, menu_off, menu_orig, menu_base, menu_step) =
        find_menu_repeat(module, &relocated)?;
    let (world_st, world_mt) = find_havok_worlds(module, &text, &starts, &relocated)?;
    let (body_free, body_constr) = find_havok_bodies(module, &text, &starts)?;

    let powf = crate::detect::ue_region::plt_stubs(module.image, module.text_end, "powf");
    if powf.len() != 1 {
        return Err(MatchError(
            "BotW: expected one powf import for Havok deactivation scaling".into(),
        ));
    }
    let powf_plt = *powf.iter().next().unwrap();

    let flatten_cuts = |cuts: &[(i64, u32, u32)]| -> Vec<i64> {
        cuts.iter()
            .flat_map(|&(off, orig, repl)| [off, orig as i64, repl as i64])
            .collect()
    };

    Ok(Found {
        values: vec![
            ("vfr", vec![vfr - f.start]),
            ("powf", vec![powf_plt - f.start]),
            ("gpu_cuts", flatten_cuts(&gpu_cuts)),
            ("floor_cuts", flatten_cuts(&floor_cuts)),
            ("setter_w0", vec![setter_w0 as i64]),
            ("update_w0", vec![update_w0 as i64]),
            (
                "menu",
                vec![
                    menu_off,
                    menu_orig as i64,
                    menu_base as i64,
                    menu_step as i64,
                ],
            ),
            ("world_st", vec![world_st.1, world_st.2 as i64, world_st.3]),
            ("world_mt", vec![world_mt.1, world_mt.2 as i64, world_mt.3]),
            (
                "body_free",
                vec![
                    body_free.1,
                    body_free.2 as i64,
                    body_free.3 as i64,
                    body_free.4,
                ],
            ),
            (
                "body_constr",
                vec![
                    body_constr.1,
                    body_constr.2 as i64,
                    body_constr.3 as i64,
                    body_constr.4,
                ],
            ),
        ],
        others: vec![
            ("update", update),
            ("interval_floor", floor),
            ("setter", setter),
            ("menu", menu_start),
            ("world_st", world_st.0),
            ("world_mt", world_mt.0),
            ("body_free", body_free.0),
            ("body_constr", body_constr.0),
        ],
    })
}

const FLOOR_REASONS: [&str; 5] = [
    "lower bound of the candidate interval (float): 2.0 \u{2192} 1.0",
    "lower bound of the candidate interval (int): 2 \u{2192} 1",
    "step-down target recorded when stepping up (init): 3 \u{2192} 2",
    "step-down target recorded when stepping up (cmp): 3 \u{2192} 2",
    "stepping down stops at < 3 \u{2192} at < 2",
];

const GPU_REASONS: [&str; 2] = [
    "interval controller always takes the GPU time path (CPU span timing): cbz x0 \u{2192} b +0xc",
    "interval controller always takes the GPU time path (takes max(CPU span, GPU time)): cbz x0 \u{2192} b +0xc",
];

#[derive(Clone, Copy)]
enum H {
    W(u32),
    AdrpState,
    AdrpVfr,
    LdrVfr,
    BlPowf,
}

#[rustfmt::skip]
const HAVOK_TICK: [H; 151] = [
    H::W(0xd10b43ff), H::W(0xa9007bfd), H::W(0x910003fd), H::W(0xa90107e0), H::W(0xa9020fe2), H::W(0xa90317e4), H::W(0xa9041fe6), H::W(0xa9052be8),
    H::W(0xa90633eb), H::W(0xa9073bed), H::W(0xa90843ef), H::W(0xa9094ff1), H::W(0xa90a57f4), H::W(0xa90b5ff6), H::W(0xd53b420a), H::W(0xa90c2bf8),
    H::W(0xad0687e0), H::W(0xad078fe2), H::W(0xad0897e4), H::W(0xad099fe6), H::W(0xad0aa7e8), H::W(0xad0bafea), H::W(0xad0cb7ec), H::W(0xad0dbfee),
    H::W(0xad0ec7f0), H::W(0xad0fcff2), H::W(0xad10d7f4), H::W(0xad11dff6), H::W(0xad12e7f8), H::W(0xad13effa), H::W(0xad14f7fc), H::W(0xad15fffe),
    H::W(0xaa0803f4), H::W(0xb4000ab4),
    H::AdrpState,
    H::W(0x910d0273), H::W(0x52800115), H::W(0xc8dffe6a), H::W(0xeb14015f), H::W(0x540001c0), H::W(0xb500012a), H::W(0xc85ffe6a), H::W(0xb500008a),
    H::W(0xc80bfe74), H::W(0x35ffffab), H::W(0x14000008), H::W(0xd5033f5f), H::W(0xeb14015f), H::W(0x540000a0), H::W(0x91020273), H::W(0x710006b5),
    H::W(0x54fffe41), H::W(0x14000042), H::W(0x1e2e1008), H::W(0x1e2e1009),
    H::AdrpVfr, H::LdrVfr,
    H::W(0xb40000ea), H::W(0xbd403d40), H::W(0x1e202008), H::W(0x5400008d), H::W(0x1e292000), H::W(0x5400004c), H::W(0x1e204008), H::W(0xbd401660),
    H::W(0x1e282800), H::W(0x5297ceea), H::W(0x72a7efea), H::W(0x1e270141), H::W(0x1e212000), H::W(0x1a9fb7f6), H::W(0x34000096), H::W(0x1e293800),
    H::W(0x2f00e402), H::W(0x1e224800), H::W(0xbd001660), H::W(0x9100426a), H::W(0x889ffd56), H::W(0x910ac28b), H::W(0xf940066c), H::W(0xeb0b019f),
    H::W(0x54000060), H::W(0x9100226a), H::W(0xc89ffd4b), H::W(0xbd401a6a), H::W(0x52800015), H::W(0x910c7297), H::W(0x91008278), H::W(0xf94002ea),
    H::W(0x1e202148), H::W(0x54000080), H::W(0xf9401b0b), H::W(0xeb0b015f), H::W(0x54000060), H::W(0xf900030a), H::W(0x14000003), H::W(0x1e2a2100),
    H::W(0x540001a0), H::W(0x2d402f00), H::W(0x1e292100), H::W(0x54000100), H::W(0x1e28096b), H::W(0x1e292000), H::W(0x540000a0), H::W(0x1e202008),
    H::W(0x5400006d), H::W(0x1e204101),
    H::BlPowf,
    H::W(0x2d002ee0), H::W(0x2d062f00), H::W(0x910082f7), H::W(0x91002318), H::W(0x110006b5), H::W(0x71001abf), H::W(0x54fffccb), H::W(0xbd001a68),
    H::W(0x2a1603e9), H::W(0x14000002), H::W(0x52800029), H::W(0xad55fffe), H::W(0xad54f7fc), H::W(0xad53effa), H::W(0xad52e7f8), H::W(0xad51dff6),
    H::W(0xad50d7f4), H::W(0xad4fcff2), H::W(0xad4ec7f0), H::W(0xad4dbfee), H::W(0xad4cb7ec), H::W(0xad4bafea), H::W(0xad4aa7e8), H::W(0xad499fe6),
    H::W(0xad4897e4), H::W(0xad478fe2), H::W(0xad4687e0), H::W(0xa94c2bf8), H::W(0xd51b420a), H::W(0xa94b5ff6), H::W(0xa94a57f4), H::W(0xa9494ff1),
    H::W(0xa94843ef), H::W(0xa9473bed), H::W(0xa94633eb), H::W(0xa9452be8), H::W(0xa9441fe6), H::W(0xa94317e4), H::W(0xa9420fe2), H::W(0xa94107e0),
    H::W(0xa9407bfd), H::W(0x910b43ff), H::W(0xd65f03c0),
];

fn botw_other(ctx: &StubCtx, label: &str) -> Res<i64> {
    ctx.other(label)
        .ok_or_else(|| Fail::new(format!("KeyError: '{}'", label)))
}

fn found_arr<const N: usize>(ctx: &StubCtx, key: &str) -> Res<[i64; N]> {
    let v = ctx.found_get(key)?;
    <[i64; N]>::try_from(v).map_err(|_| Fail::new("ValueError: wrong number of values to unpack"))
}

fn emit_b(ctx: &mut StubCtx, to: i64) -> Res<()> {
    let w = b(ctx.here(), to)?;
    ctx.emit(w);
    Ok(())
}

fn put_b(ctx: &mut StubCtx, site: i64, start: i64, why: &str) -> Res<()> {
    let w = b(site, start)?;
    ctx.put(site, &[w], why);
    Ok(())
}

fn emit_if_zero(ctx: &mut StubCtx, reg: u32, to: i64, wide: bool) -> Res<()> {
    let w = (cbnzw(reg, ctx.here(), to)? ^ (1 << 24)) | (u32::from(wide) << 31);
    ctx.emit(w);
    Ok(())
}

fn emit_entry(ctx: &mut StubCtx, site: i64, w0: u32) -> Res<i64> {
    ctx.site(site, &word_hex(w0))?;
    let original = ctx.here();
    ctx.emit(w0);
    emit_b(ctx, site + 4)?;
    Ok(original)
}

fn clock_step(ctx: &mut StubCtx) -> Res<()> {
    let state = ctx.state;
    let vfr = ctx.base + ctx.found_get("vfr")?[0];
    let powf = ctx.base + ctx.found_get("powf")?[0];

    let floor_base = botw_other(ctx, "interval_floor")?;
    let floor_cuts = ctx.found_get("floor_cuts")?.to_vec();
    for (chunk, why) in floor_cuts.as_chunks::<3>().0.iter().zip(FLOOR_REASONS) {
        let (off, orig, repl) = (chunk[0], chunk[1] as u32, chunk[2] as u32);
        let site = floor_base + off;
        ctx.site(site, &word_hex(orig))?;
        ctx.put(site, &[repl], why);
    }

    let gpu_cuts = ctx.found_get("gpu_cuts")?.to_vec();
    for (chunk, why) in gpu_cuts.as_chunks::<3>().0.iter().zip(GPU_REASONS) {
        let (off, orig, repl) = (chunk[0], chunk[1] as u32, chunk[2] as u32);
        let site = ctx.base + off;
        ctx.site(site, &word_hex(orig))?;
        ctx.put(site, &[repl], why);
    }

    let setter_site = botw_other(ctx, "setter")?;
    let setter_w0 = ctx.found_get("setter_w0")?[0] as u32;
    let original = emit_entry(ctx, setter_site, setter_w0)?;
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), state)?;
    ctx.emit(w);
    ctx.emit(0xb940_0211); // target
    emit_if_zero(ctx, 17, original, false)?;
    let w = asm::adrp(17, ctx.here(), vfr)?;
    ctx.emit(w);
    ctx.emit(ldrx(17, 17, ((vfr & 0xfff) / 8) as u32));
    emit_if_zero(ctx, 17, original, true)?;
    ctx.emit(0x3940_a631);
    let w = cbnzw(17, ctx.here(), original)?; // the game fixes its interval
    ctx.emit(w);
    ctx.emit(0xb940_2211);
    emit_if_zero(ctx, 17, original, false)?; // host step at +0x20
    for w in [0x2a11_03e1u32, 0xf940_1a11, 0x8b21_4231, 0xf900_1a11] {
        ctx.emit(w);
    }
    emit_b(ctx, original)?;
    put_b(
        ctx,
        setter_site,
        start,
        "setWaitVsyncInterval: deliver the host whole-vsync interval",
    )?;

    let upd_site = botw_other(ctx, "update")?;
    let update_w0 = ctx.found_get("update_w0")?[0] as u32;
    let original = emit_entry(ctx, upd_site, update_w0)?;
    let fixed = ctx.here();
    ctx.emit(0xb940_2c11);
    ctx.emit(0xb900_2611);
    emit_b(ctx, original)?; // publish VFR +0x2c for the host
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), state)?;
    ctx.emit(w);
    ctx.emit(0xb940_0211);
    emit_if_zero(ctx, 17, original, false)?;
    ctx.emit(0x3940_a411);
    let w = cbnzw(17, ctx.here(), fixed)?; // override can start before the next setter call
    ctx.emit(w);
    ctx.emit(0xb900_261f); // no game-fixed interval
    emit_b(ctx, original)?;
    put_b(
        ctx,
        upd_site,
        start,
        "VFR::updateInterval: publish its own fixed step for the host",
    )?;

    let [menu_off, menu_orig, menu_base, menu_step] = found_arr::<4>(ctx, "menu")?;
    let (menu_orig, menu_base, menu_step) = (menu_orig as u32, menu_base as u32, menu_step as u32);
    let menu_site = botw_other(ctx, "menu")? + menu_off;
    ctx.site(menu_site, &word_hex(menu_orig))?;
    let start = ctx.here();
    ctx.emit(menu_orig);
    let w = asm::adrp(menu_base, ctx.here(), vfr)?;
    ctx.emit(w);
    ctx.emit(ldrx(menu_base, menu_base, ((vfr & 0xfff) / 8) as u32));
    for w in [
        0xb400_00a0 | menu_base,        // cbz x<base>,back (+5)
        0xbd40_3c00 | (menu_base << 5), // ldr s0,[x<base>,#0x3c]  its ratio
        0x1e20_2008,                    // fcmp s0,#0.0
        0x5400_004d,                    // b.le back (+2)
        0x1e20_4000 | menu_step,        // fmov s<step>,s0
    ] {
        ctx.emit(w);
    }
    emit_b(ctx, menu_site + 4)?;
    put_b(
        ctx,
        menu_site,
        start,
        "held-button counts step by the VFR ratio (menu repeat in game time at any frame step)",
    )?;

    let havok_tick = ctx.here();
    for h in HAVOK_TICK {
        match h {
            H::AdrpState => {
                let w = asm::adrp(19, ctx.here(), state)?;
                ctx.emit(w);
            }
            H::AdrpVfr => {
                let w = asm::adrp(10, ctx.here(), vfr)?;
                ctx.emit(w);
            }
            H::LdrVfr => ctx.emit(ldrx(10, 10, ((vfr & 0xfff) / 8) as u32)),
            H::BlPowf => {
                let w = bl(ctx.here(), powf)?;
                ctx.emit(w);
            }
            H::W(w) => ctx.emit(w),
        }
    }

    for (owner, why) in [
        (
            "world_st",
            "Havok ST world step: pace deactivation counter at 30 Hz and scale slow-body classes",
        ),
        (
            "world_mt",
            "Havok MT world step: pace deactivation counter at 30 Hz and scale slow-body classes",
        ),
    ] {
        let [off, orig_ldrb, skip_off] = found_arr::<3>(ctx, owner)?;
        let orig_ldrb = orig_ldrb as u32;
        let site = botw_other(ctx, owner)? + off;
        ctx.site(site, &word_hex(orig_ldrb))?;
        let start = ctx.here();
        ctx.emit(0xa9bf_7bf0); // stp x16, x30, [sp, #-16]!
        let w = bl(ctx.here(), havok_tick)?; // w9 = tick (0 or 1)
        ctx.emit(w);
        ctx.emit(0xa8c1_7bf0); // ldp x16, x30, [sp], #16
        ctx.emit(0x3500_0049); // cbnz w9, .+8
        emit_b(ctx, site + skip_off)?; // tick == 0 -> skip world deactivation counter
        ctx.emit(orig_ldrb); // original ldrb wA, [x8, #0x3ef]
        emit_b(ctx, site + 4)?;
        put_b(ctx, site, start, why)?;
    }

    for (owner, why) in [
        (
            "body_free",
            "Havok unconstrained body step: pace deactivation check to world 30 Hz tick",
        ),
        (
            "body_constr",
            "Havok constrained body step: pace deactivation check to world 30 Hz tick",
        ),
    ] {
        let [off, orig_ldrb, load_x8, skip_off] = found_arr::<4>(ctx, owner)?;
        let (orig_ldrb, load_x8) = (orig_ldrb as u32, load_x8 as u32);
        let site = botw_other(ctx, owner)? + off;
        ctx.site(site, &word_hex(orig_ldrb))?;
        let start = ctx.here();
        ctx.emit(load_x8); // ldur/ldr x8, [x29/sp, #...] (hkpSolverInfo *) before sp changes
        ctx.emit(0xa9bf_2fea); // stp x10, x11, [sp, #-16]!
        ctx.emit(0xb400_01e8); // cbz x8, run_check (+15 insns)
        let w = asm::adrp(9, ctx.here(), state)?;
        ctx.emit(w);
        for w in [
            0x910d_0129u32,
            0x5280_010b, // add x9, x9, #0x340; mov w11, #8
            0xf940_052a,
            0xcb08_014a,
            0xb400_00aa,
            0x9102_0129,
            0x5100_056b,
            0x35ff_ff6b,
            0x1400_0005,
            0xb940_112a,
            0x3500_006a,
            0xa8c1_2fea,
        ] {
            ctx.emit(w);
        }
        emit_b(ctx, site + skip_off)?;
        ctx.emit(0xa8c1_2fea);
        ctx.emit(orig_ldrb);
        emit_b(ctx, site + 4)?;
        put_b(ctx, site, start, why)?;
    }
    Ok(())
}

fn locate_render_scale(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let (img, te) = (module.image, module.text_end);
    let needle = b"uking_dynamic_resolution_ratio\0";
    let Some(pos) = find_bytes(img, needle, te.max(0) as usize) else {
        return Err(MatchError(
            "BotW render scale: expected unique uking_dynamic_resolution_ratio string".into(),
        ));
    };
    if find_bytes(img, needle, pos + 1).is_some() {
        return Err(MatchError(
            "BotW render scale: expected unique uking_dynamic_resolution_ratio string".into(),
        ));
    }
    let pos = pos as i64;
    let text_bytes = &img[..te.max(0).min(img.len() as i64) as usize];
    let text: Vec<u32> = text_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort();
    let mut hits = Vec::new();
    for i in 0..text.len().saturating_sub(1) {
        if text[i] & 0x9f00_0000 != 0x9000_0000 || adrp_add_target(img, 4 * i as i64) != Some(pos) {
            continue;
        }
        let Some(fn_start) = fn_of(&starts, &module.functions, 4 * i as i64) else {
            continue;
        };
        let f = module.function(fn_start, Vec::new());
        let words = &f.words;
        let ref_i = ((4 * i as i64 - fn_start) / 4) as usize;
        let lo_k = ref_i.saturating_sub(63).max(1);
        for k in (lo_k..ref_i).rev() {
            let w_tbnz = words[k];
            if w_tbnz & 0xfff8_0000 != 0x3720_0000 {
                // tbnz wF, #4, apply
                continue;
            }
            let wf = w_tbnz & 31;
            let w_ldrb = words[k - 1];
            if w_ldrb & 0xffff_fc1f != (0x394a_0000 | wf) {
                // ldrb wF, [xSelf, #0x280]
                continue;
            }
            let self_reg = (w_ldrb >> 5) & 31;
            let w_b = words[k + 1];
            if w_b & 0xfc00_0000 != 0x1400_0000 {
                // b skip_target
                continue;
            }
            let apply_i = k as i64 + signed((w_tbnz >> 5) & 0x3fff, 14);
            let skip_i = (k as i64 + 1) + signed(w_b & 0x3ff_ffff, 26);
            if !(k as i64 + 4 <= apply_i
                && apply_i < ref_i as i64
                && (ref_i as i64) < skip_i
                && skip_i < words.len() as i64)
            {
                continue;
            }
            let (apply_u, skip_u) = (apply_i as usize, skip_i as usize);
            let forced = &words[k + 2..apply_u];
            let f05 = forced
                .iter()
                .find(|&&u| u & 0xffff_ffe0 == 0x1e2c_1000)
                .map(|&u| u & 31);
            let f75 = forced
                .iter()
                .find(|&&u| u & 0xffff_ffe0 == 0x1e2d_1000)
                .map(|&u| u & 31);
            let (Some(f05), Some(f75)) = (f05, f75) else {
                continue;
            };
            let fcsels: Vec<u32> = forced
                .iter()
                .copied()
                .filter(|&u| u & 0xffff_ffe0 == (0x1e20_0c00 | (f05 << 16) | (f75 << 5)))
                .collect();
            if fcsels.len() != 1 {
                continue;
            }
            let scale_reg = fcsels[0] & 31;
            if !(8..=15).contains(&scale_reg) {
                continue;
            }
            let tail = &words[ref_i.max(skip_u.saturating_sub(4))..skip_u];
            if !tail
                .iter()
                .any(|&u| u & 0xffff_ffe0 == (0xb902_8000 | (self_reg << 5)))
            {
                continue;
            }
            let orig = words[apply_u];
            if pc_relative(orig) {
                continue;
            }
            if !words[apply_u + 1..words.len().min(apply_u + 5)]
                .iter()
                .any(|&u| {
                    u & 0xffe0_fc00 == 0x1e20_0800
                        && (((u >> 5) & 31) == scale_reg || ((u >> 16) & 31) == scale_reg)
                })
            {
                continue;
            }
            let (apply_addr, skip_addr) = (fn_start + 4 * apply_i, fn_start + 4 * skip_i);
            if !(overwrites_reg(module, apply_addr, &["x8", "w8"])?
                && overwrites_reg(module, skip_addr, &["x8", "w8"])?)
            {
                continue;
            }
            if !(reg_dead_before_read(module, &f, apply_u + 1, &["s0", "d0", "q0", "v0"])?
                && reg_dead_before_read(module, &f, apply_u + 1, &["s1", "d1", "q1", "v1"])?)
            {
                continue;
            }
            hits.push((
                fn_start,
                Found {
                    values: vec![
                        ("apply", vec![4 * apply_i]),
                        ("skip", vec![4 * (k as i64 + 1)]),
                        ("skip_target", vec![4 * skip_i]),
                        ("orig", vec![orig as i64]),
                        ("scale_reg", vec![scale_reg as i64]),
                    ],
                    others: Vec::new(),
                },
            ));
            break;
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "BotW render scale: found {} dynamic-resolution apply blocks (need 1)",
            hits.len()
        )));
    }
    Ok(hits.pop().unwrap())
}

fn render_step(ctx: &mut StubCtx) -> Res<()> {
    if ctx.state == 0 {
        return Ok(());
    }
    let state = ctx.state;
    let apply_site = ctx.base + ctx.found_get("apply")?[0];
    let skip_site = ctx.base + ctx.found_get("skip")?[0];
    let skip_target = ctx.base + ctx.found_get("skip_target")?[0];
    let orig = ctx.found_get("orig")?[0] as u32;
    let scale_reg = ctx.found_get("scale_reg")?[0] as u32;

    ctx.site(apply_site, &word_hex(orig))?;
    ctx.site(skip_site, &word_hex(b(skip_site, skip_target)?))?;
    let apply = ctx.here();
    let w = asm::adrp(8, ctx.here(), state)?;
    ctx.emit(w);
    for w in [
        0xbd40_1100u32,          // ldr s0,[x8,#0x10]      render scale
        0x1e20_2008,             // fcmp s0,#0.0
        0x5400_00ad,             // b.le orig (+5)         not set
        0x1e2e_1001,             // fmov s1,#1.0
        0x1e21_2000,             // fcmp s0,s1
        0x5400_0040,             // b.eq orig (+2)         1.0: the game's own scale
        0x1e20_4000 | scale_reg, // fmov s<scale_reg>,s0   the host's scale
        orig,                    // original apply_site instruction
    ] {
        ctx.emit(w);
    }
    emit_b(ctx, apply_site + 4)?;
    put_b(
        ctx,
        apply_site,
        apply,
        "3D view scale = the host render scale (1.0 = the game's dynamic resolution)",
    )?;
    ctx.render_scale = 1;

    let start = ctx.here();
    let w = asm::adrp(8, ctx.here(), state)?;
    ctx.emit(w);
    for w in [
        0xb940_1108u32, // ldr w8,[x8,#0x10]      render scale (float bits)
        0x3400_0088,    // cbz w8,skip (+4)       not set
        0x5209_1908,    // eor w8,w8,#0x3f800000
        0x3400_0048,    // cbz w8,skip (+2)       1.0
    ] {
        ctx.emit(w);
    }
    emit_b(ctx, apply_site)?;
    emit_b(ctx, skip_target)?;
    put_b(
        ctx,
        skip_site,
        start,
        "scale apply block taken every frame when the host render scale is not 1.0",
    )?;
    Ok(())
}
