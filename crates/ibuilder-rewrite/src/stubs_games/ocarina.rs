//! The Legend of Zelda: Ocarina of Time (Switch 2, 0400486024DEC000): `MATCH_FRAME_STEP` of `dm/games/0400486024DEC000/patches.py`:
//! the frame ratio from the host's step in ticks of 1/120 s (`FRAME_STEP_120`), the dynamic resolution, and the render scale of the 3D view-size update,
//! located structurally by the frame-ratio division and DRS / render-scale call chain.

use crate::Res;
use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{self, b};
use ibuilder_a64::bits::rd32;
use ibuilder_a64::cs;
use std::collections::{BTreeMap, HashMap, HashSet};

pub static PORT: GamePort = GamePort {
    profile: "0400486024DEC000",
    digest: "7a62a5a9e1179cd4",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: frame_step,
            find: None,
            locate: Some(locate_ocarina),
        }],
    )],
    match_stubs: &[],
};

/// `frame_ratio`: after the ADRP of the state page into x16; the ADRP into x17 after the first 7 words (the add has read x17 then), a B back to the site + 4 after words
/// 14 and 15. The ratio is step x base / unit, the unit the ticks a second the host counts the step in (state +0x38: 120, written by the loader for this stub; 0 divides by 60),
/// and the units stepped are counted at +0x30. Until the host has decided a step, and at fps_target 0, the division runs
const FRAME_RATIO: [u32; 15] = [
    0xb9400211, // ldr w17,[x16]          target fps (0 = off)
    0x340001f1, // cbz w17,orig (+15)
    0xb9402211, // ldr w17,[x16,#0x20]    step
    0x340001b1, // cbz w17,orig (+13)     not decided yet
    0x1e230220, // ucvtf s0,w17
    0xf9401a10, // ldr x16,[x16,#0x30]
    0x8b110210, // add x16,x16,x17
    0xf9001a30, // str x16,[x17,#0x30]    units stepped
    0x1e210808, // fmul s8,s0,s1          step x base rate
    0xb9403a30, // ldr w16,[x17,#0x38]    the step's ticks a second (0 = 60)
    0x35000050, // cbnz w16,+2
    0x52800790, // mov w16,#60
    0x1e230200, // ucvtf s0,w16
    0x1e201908, // fdiv s8,s8,s0          / the unit
    0x1e201828, // orig: fdiv s8,s1,s0
];

/// `frame_step_at`: the frame ratio at `base + at` (fdiv s8,s1,s0), then the dynamic resolution and the render scale
fn frame_step_at(ctx: &mut StubCtx, at: i64) -> Res<()> {
    let (st, base) = (ctx.state, ctx.base);
    let site = base + at;
    ctx.site(site, "2818201e")?; // fdiv s8,s1,s0
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    for &w in &FRAME_RATIO[..7] {
        ctx.emit(w);
    }
    let w = asm::adrp(17, ctx.here(), st)?;
    ctx.emit(w);
    for &w in &FRAME_RATIO[7..14] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    ctx.emit(FRAME_RATIO[14]); // orig: fdiv s8,s1,s0; back
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], "frame ratio: the host's step \u{d7} base rate / its unit (state +0x38: 120 = ticks of 1/120 s, else 60) instead of base rate / the game's frame rate (state page target fps; 0 = the game's ratio)");
    // takes its step in ticks of 1/120 s: the loader writes 120 at +0x38, and 40 fps (3 ticks) is offered
    ctx.add_capability("FRAME_STEP_120");
    dynamic_resolution(ctx)?;
    render_scale(ctx)
}

pub fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let frame_off = ctx
        .found
        .as_ref()
        .and_then(|f| f.get("frame_off"))
        .and_then(|v| v.first().copied())
        .unwrap_or(0xe4);
    frame_step_at(ctx, frame_off)
}

/// the level function of the game's dynamic resolution, held at full resolution (state +0x40 = 0) or climbing on the load measured at each level (DM_DYNAMIC_RESOLUTION).
/// c12000da: the threshold (+0x10) is the game's at 60 fps; under a host target below 60 (state +0, a float: DM_FPS_TARGET 30) it is scaled by 60 / target (83 -> 166)
const DRS_CONTROLLER: [u32; 68] = [
    0xb9404211, 0x35000071, 0x2a1f03e0, 0xd65f03c0, // off (state +0x40 0): level 0
    0xbd401001, 0xbd400202, 0x1e202048, 0x540000ed, 0x52a84e0a, 0x1e270140, 0x1e202040, 0x5400006a,
    0x1e200821, 0x1e221821, // threshold x 60 / the target fps under 60
    0xbd400800, 0xb9417402, 0xb941a003, 0x7100005f, 0x1a9fa042, 0x528001e9, 0x6b09005f, 0x1a89d042,
    0xb9420204, 0x11000484, 0xb9020204, 0xb9420605, 0xb9420a06, 0x6b0200bf, 0x1a8617e6, 0xb9020602,
    0xb9020a06, 0x35000046, 0xb9020e1f, 0x91084207, 0x91094208, 0x710020df, 0x540003cb, 0x1e212000,
    0x540001ad, 0xb9420e0b, 0x1100056b, 0xb9020e0b, 0x7100217f, 0x540002eb, 0xbc2258e0, 0xb8225904,
    0x51000469, 0x1100044a, 0x6b09015f, 0x1a89d140, 0xd65f03c0, 0xb9020e1f, 0xbc2258e0, 0xb8225904,
    0x34000182, 0x51000449, 0xb869590a, 0x340000ea, 0x4b0a008a, 0x7109615f, 0x54000088, 0xbc6958e2,
    0x1e212040, 0x5400006a, 0x2a0903e0, 0xd65f03c0, 0x2a0203e0, 0xd65f03c0,
];

/// b3d287fe: under a host render scale below 1.0 (state +0x10, float bits in 1..0x3f7fffff) level 0, so DM_DYNAMIC_RESOLUTION=1 does not fight DM_RENDER_SCALE;
/// emitted before the controller only when the render scale function was found
const DRS_RENDER_SCALE_GUARD: [u32; 7] = [
    0xb9401211, // ldr w17,[x16,#0x10]   the host render scale's bits
    0x340000d1, // cbz w17,+6            unset: the controller
    0x52a7f002, // mov w2,#0x3f800000    1.0
    0x6b02023f, // cmp w17,w2
    0x54000062, // b.hs +3               1.0 or more, negative or NaN: the controller
    0x2a1f03e0, // mov w0,wzr            level 0
    0xd65f03c0, // ret
];

fn dynamic_resolution(ctx: &mut StubCtx) -> Res<()> {
    let st = ctx.state;
    // not both found in this build (a red line from the locator): the game's own dynamic resolution
    let (Some(site), Some(_)) = (
        ctx.other("dynamic resolution"),
        ctx.other("dynamic resolution update"),
    ) else {
        return Ok(());
    };
    ctx.site(site, "017c40bd")?; // ldr s1,[x0,#0x7c]
    let has_render_scale = ctx.other("render scale").is_some();
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    if has_render_scale {
        for w in DRS_RENDER_SCALE_GUARD {
            ctx.emit(w);
        }
    }
    for w in DRS_CONTROLLER {
        ctx.emit(w);
    }
    let w = b(site, start)?;
    let why = if has_render_scale {
        "dynamic resolution level: 0 (full resolution) also under a render scale below 1.0, or with state +0x40 (DM_DYNAMIC_RESOLUTION) a climb on the load measured at each level"
    } else {
        "dynamic resolution level: 0 (full resolution), or with state +0x40 (DM_DYNAMIC_RESOLUTION) a climb on the load measured at each level"
    };
    ctx.put(site, &[w], why);
    ctx.add_capability("DYNAMIC_RESOLUTION");
    Ok(())
}

// ---- the render scale stubs (b3d287fe): DM_RENDER_SCALE (state +0x10) on the 3D view-size update ----

/// `_bcond` / `_cbz_w` of the render scale stubs (offsets inside a stub body, in bytes)
fn rs_bcond(frm: i64, to: i64, cond: u32) -> u32 {
    0x54000000 | ((((to - frm) >> 2) & 0x7ffff) as u32) << 5 | cond
}
fn rs_cbz_w(frm: i64, to: i64, rt: u32) -> u32 {
    0x34000000 | ((((to - frm) >> 2) & 0x7ffff) as u32) << 5 | rt
}

/// `render_scale_status_body`: 19 words, `state_adrp` is word 4 (ADRP x16 to the state page). At the update's answer (ubfx of its status byte) a host scale in
/// (0.0, 1.0) whose last stored value (state +0x290) does not match `[x<reg>, #<field>]` turns any status but 1 into 0, so that frame recomputes the 3D sizes
pub fn render_scale_status_body(state_adrp: u32, reg: u32, field: u32) -> [u32; 19] {
    let at = |k: i64| 4 * k;
    [
        0xd3609c08, // ubfx x8,x0,#32,#8      the original
        0xa9be47f0, // stp x16,x17,[sp,#-32]!
        0xd53b4210, // mrs x16,nzcv
        0xf9000bf0, // str x16,[sp,#16]
        state_adrp, // x16 = state page
        0xb9401211, // ldr w17,[x16,#0x10]    the host scale's bits
        rs_cbz_w(at(6), at(16), 17),
        0x53177e31,                   // lsr w17,w17,#23        sign + exponent
        0x7101fe3f,                   // cmp w17,#0x7f
        rs_bcond(at(9), at(16), 0x2), // b.hs done
        0xb9429210,                   // ldr w16,[x16,#0x290]   last scaled value stored
        0xb9400011 | ((field / 4) << 10) | (reg << 5), // ldr w17,[x<reg>,#<field>] current view scale
        0x6b11021f,                                    // cmp w16,w17
        rs_bcond(at(13), at(16), 0x0),                 // b.eq done
        0x7100051f,                                    // cmp w8,#1
        0x1a9f0108, // csel w8,w8,wzr,eq      keep status 1; any other -> 0
        0xf9400bf0, // done: ldr x16,[sp,#16]
        0xd51b4210, // msr nzcv,x16
        0xa8c247f0, // ldp x16,x17,[sp],#32
    ]
}

/// `render_scale_store_body`: 16 words, `state_adrp` is word 2. At the store (`str s0,[x<reg>,#<field>]`) the game's scale times the host's below 1.0, recorded at state +0x290
pub fn render_scale_store_body(state_adrp: u32, reg: u32, field: u32) -> [u32; 16] {
    let at = |k: i64| 4 * k;
    [
        0xadbf7ffe,                                    // stp q30,q31,[sp,#-32]!
        0xa9bf47f0,                                    // stp x16,x17,[sp,#-16]!
        state_adrp,                                    // x16 = state page
        0xd53b4211,                                    // mrs x17,nzcv
        0xbd40121e,                                    // ldr s30,[x16,#0x10]    the host scale
        0x1e2023c8,                                    // fcmp s30,#0.0
        rs_bcond(at(6), at(12), 0xd),                  // b.le original
        0x1e2e101f,                                    // fmov s31,#1.0
        0x1e3f23c0,                                    // fcmp s30,s31
        rs_bcond(at(9), at(12), 0xa),                  // b.ge original
        0x1e3e0800,                                    // fmul s0,s0,s30
        0xbd029200,                                    // str s0,[x16,#0x290]
        0xbd000000 | ((field / 4) << 10) | (reg << 5), // original: str s0,[x<reg>,#<field>]
        0xd51b4211,                                    // msr nzcv,x17
        0xa8c147f0,                                    // ldp x16,x17,[sp],#16
        0xacc17ffe,                                    // ldp q30,q31,[sp],#32
    ]
}

fn render_scale(ctx: &mut StubCtx) -> Res<()> {
    // not found in this build: the game's own sizes
    let Some(f) = ctx.other("render scale") else {
        return Ok(());
    };
    let (status_off, store_off, reg, field) = ctx
        .found
        .as_ref()
        .and_then(|found| found.get("render_scale"))
        .filter(|v| v.len() == 4)
        .map(|v| (v[0], v[1], v[2] as u32, v[3] as u32))
        .unwrap_or((0xce4, 0xd48, 20, 0xe5c));
    let (status, store) = (f + status_off, f + store_off);
    let store_word = 0xbd000000 | ((field / 4) << 10) | (reg << 5);
    ctx.site(status, "089c60d3")?; // ubfx x8,x0,#32,#8: the update's status byte
    let s = ctx.here();
    for w in render_scale_status_body(asm::adrp(16, s + 4 * 4, ctx.state)?, reg, field) {
        ctx.emit(w);
    }
    let w = b(ctx.here(), status + 4)?;
    ctx.emit(w);
    let w = b(status, s)?;
    ctx.put(
        status,
        &[w],
        "dynamic-resolution status: a host render scale not yet stored asks for new 3D sizes (state +0x10)",
    );
    ctx.site(store, &word_hex(store_word))?; // str s0,[x<reg>,#<field>]
    let s = ctx.here();
    for w in render_scale_store_body(asm::adrp(16, s + 4 * 2, ctx.state)?, reg, field) {
        ctx.emit(w);
    }
    let w = b(ctx.here(), store + 4)?;
    ctx.emit(w);
    let w = b(store, s)?;
    ctx.put(
        store,
        &[w],
        "final 3D view scale x the host render scale below 1.0 (1.0 = the game's own)",
    );
    ctx.render_scale = 1;
    Ok(())
}

// ---- Structural locators (survive updates that move code, spill registers or change callees) ----

const S0_REGS: &[&str] = &["s0", "d0", "q0", "v0", "b0", "h0"];

fn signed(n: i64, bits: u32) -> i64 {
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn relative(w: u32) -> Option<(u32, i64)> {
    if w & 0x7c00_0000 == 0x1400_0000 {
        return Some((0x03ff_ffff, signed((w & 0x03ff_ffff) as i64, 26) * 4));
    }
    if w & 0xff00_0010 == 0x5400_0000 || w & 0x7e00_0000 == 0x3400_0000 {
        return Some((0x00ff_ffe0, signed(((w >> 5) & 0x7ffff) as i64, 19) * 4));
    }
    if w & 0x7e00_0000 == 0x3600_0000 {
        return Some((0x0007_ffe0, signed(((w >> 5) & 0x3fff) as i64, 14) * 4));
    }
    None
}

fn find_word(img: &[u8], te: i64, word: u32) -> Vec<i64> {
    let lim = (te.min(img.len() as i64) / 4 * 4).max(0) as usize;
    let mut out = Vec::new();
    let mut i = 0;
    while i < lim {
        if rd32(img, i) == word {
            out.push(i as i64);
        }
        i += 4;
    }
    out
}

fn enclosing_fn(starts: &[i64], functions: &HashMap<i64, i64>, addr: i64) -> Option<i64> {
    let idx = starts.partition_point(|&s| s <= addr);
    if idx == 0 {
        return None;
    }
    let s = starts[idx - 1];
    (addr < functions[&s]).then_some(s)
}

fn reg_dead_after(
    fn_: &Function,
    start_off: i64,
    regs: &[&str],
    kill_on_bl: bool,
) -> Result<bool, MatchError> {
    let ops = fn_.decoded()?;
    let n = ops.len() as i64;
    let mut seen: HashSet<i64> = HashSet::new();
    let mut stack = vec![start_off / 4];
    while let Some(i) = stack.pop() {
        if seen.contains(&i) || !(0 <= i && i < n) {
            continue;
        }
        seen.insert(i);
        let op = &ops[i as usize];
        let Some((rd, wr)) = &op.regs else {
            return Err(MatchError(format!(
                "cannot read registers at {:#x}",
                op.address
            )));
        };
        if rd.iter().any(|&r| regs.contains(&cs::reg_name(r))) {
            return Ok(false);
        }
        if wr.iter().any(|&r| regs.contains(&cs::reg_name(r))) {
            continue;
        }
        let mn = op.mn();
        if matches!(mn, "ret" | "retaa" | "retab") || (kill_on_bl && mn == "bl") {
            continue;
        }
        if matches!(mn, "br" | "blr") {
            return Ok(false);
        }
        if let Some((_, disp)) = relative(fn_.words[i as usize]) {
            let tgt = (op.address + disp - fn_.start) / 4;
            if mn == "b" {
                if !(0 <= tgt && tgt < n) {
                    return Ok(false);
                }
                stack.push(tgt);
            } else {
                if 0 <= tgt && tgt < n {
                    stack.push(tgt);
                }
                stack.push(i + 1);
            }
        } else {
            stack.push(i + 1);
        }
    }
    Ok(true)
}

fn s0_dead_after(fn_: &Function, start_off: i64) -> Result<bool, MatchError> {
    reg_dead_after(fn_, start_off, S0_REGS, true)
}

fn callers_of(module: &Image, target: i64) -> BTreeMap<i64, Vec<i64>> {
    let lim = (module.text_end.min(module.image.len() as i64) / 4 * 4).max(0) as usize;
    let mut out: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for &(start, end) in &module.function_list {
        for i in (start / 4)..(end / 4) {
            let off = (i * 4) as usize;
            if off + 4 > lim {
                break;
            }
            let w = rd32(module.image, off);
            if w & 0xfc00_0000 != 0x9400_0000 {
                continue;
            }
            if 4 * i + signed((w & 0x03ff_ffff) as i64, 26) * 4 == target {
                out.entry(start).or_default().push(4 * i - start);
            }
        }
    }
    out
}

fn locate_frame_ratio(module: &Image, starts: &[i64]) -> Result<(i64, i64), MatchError> {
    let mut hits = Vec::new();
    for addr in find_word(module.image, module.text_end, 0x1e20_1828) {
        // fdiv s8, s1, s0
        let Some(start) = enclosing_fn(starts, &module.functions, addr) else {
            continue;
        };
        let fn_ = module.function(start, Vec::new());
        let idx = ((addr - start) / 4) as usize;
        if idx < 8 {
            continue;
        }
        let words = &fn_.words;
        if !words[idx.saturating_sub(4)..idx].contains(&0x1e22_0c21) {
            // fcsel s1, s1, s2, eq
            continue;
        }
        let win = &words[idx.saturating_sub(24)..idx];
        if !win.contains(&0x1e27_d002) || !win.contains(&0x5e21_d800) {
            // fmov s2, #30.0; scvtf s0, s0
            continue;
        }
        // 60.0f loaded into s1 via mov wR, #0x42700000; fmov s1, wR
        let has_60 = win.iter().enumerate().any(|(k, &w)| {
            (w & 0xffff_ffe0) == 0x52a8_4e00
                && win[k + 1..(k + 5).min(win.len())].contains(&(0x1e27_0001 | ((w & 31) << 5)))
        });
        if !has_60 {
            continue;
        }
        // ldr s0, [xB, #0x2c8] and ldrb wF, [xB, #0x24f]; tst wF, #1 on the same base register xB
        let bases: HashSet<u32> = win
            .iter()
            .filter(|&&w| (w & 0xffff_fc1f) == 0xbd42_c800)
            .map(|&w| (w >> 5) & 31)
            .collect();
        let has_flag = win.iter().enumerate().any(|(k, &w)| {
            (w & 0xffff_fc00) == 0x3949_3c00
                && bases.contains(&((w >> 5) & 31))
                && win[k + 1..].contains(&(0x7200_001f | ((w & 31) << 5)))
        });
        if !has_flag {
            continue;
        }
        if !fn_.uses(&["x16", "x17"])?.is_empty() {
            return Err(MatchError(format!(
                "frame ratio at {start:#x} uses x16/x17"
            )));
        }
        if !s0_dead_after(&fn_, ((idx + 1) * 4) as i64)? {
            return Err(MatchError(format!(
                "frame ratio at {start:#x}+{:#x} reads s0 after fdiv",
                idx * 4
            )));
        }
        hits.push((start, (idx * 4) as i64));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "{} frame-ratio functions match (need exactly one)",
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn locate_drs(module: &Image) -> Result<(i64, i64), MatchError> {
    let mut hits = Vec::new();
    for &(start, end) in &module.function_list {
        let size = end - start;
        if !(0x100..=0x600).contains(&size) {
            continue;
        }
        if rd32(module.image, start as usize) != 0xbd40_7c01 {
            // ldr s1, [x0, #0x7c]
            continue;
        }
        let fn_ = module.function(start, Vec::new());
        let ws = &fn_.words;
        if ws.iter().any(|&w| (w & 0xfc00_0000) == 0x9400_0000) || !ws.contains(&0xd65f_03c0) {
            // must be a leaf returning via ret
            continue;
        }
        if !(ws.iter().any(|&w| (w & 0xffff_ffe0) == 0xbd40_1000)
            && ws.iter().any(|&w| (w & 0xffff_ffe0) == 0xb941_a000)
            && ws.iter().any(|&w| (w & 0xffff_ffe0) == 0xbd40_a800))
        {
            continue;
        }
        let callers = callers_of(module, start);
        if callers.len() != 1 {
            continue;
        }
        let (&du_start, call_offs) = callers.iter().next().unwrap();
        if call_offs.len() != 2 {
            continue;
        }
        let du = module.function(du_start, Vec::new());
        let du_ws = &du.words;
        // Controller this saved from x0 into a callee-saved register xR (mov xR, x0)
        let this_regs: Vec<u32> = du_ws[..24.min(du_ws.len())]
            .iter()
            .filter_map(|&w| {
                let r = w & 31;
                ((w & 0xffff_ffe0) == 0xaa00_03e0 && (19..=28).contains(&r)).then_some(r)
            })
            .collect();
        let ok = this_regs.iter().any(|&r| {
            du_ws
                .iter()
                .any(|&w| (w & 0xffff_ffe0) == (0xbd00_0800 | (r << 5)))
                && du_ws
                    .iter()
                    .any(|&w| (w & 0xffff_ffe0) == (0xbd00_1000 | (r << 5)))
                && du_ws
                    .iter()
                    .any(|&w| (w & 0xffff_ffe0) == (0xb941_7400 | (r << 5)))
                && du_ws
                    .iter()
                    .any(|&w| (w & 0xffff_ffe0) == (0xb901_7400 | (r << 5)))
        });
        if ok {
            hits.push((start, du_start));
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "{} dynamic-resolution pairs match (need exactly one)",
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn locate_render_scale(module: &Image, du_start: i64) -> Result<(i64, [i64; 4]), MatchError> {
    let callers = callers_of(module, du_start);
    if callers.len() != 1 {
        return Err(MatchError(format!(
            "{} callers of dynamic-resolution update {du_start:#x} (need exactly one)",
            callers.len()
        )));
    }
    let (&rs_start, call_offs) = callers.iter().next().unwrap();
    if call_offs.len() != 1 {
        return Err(MatchError(format!(
            "render-scale function {rs_start:#x} calls dynamic-resolution update {} times (need 1)",
            call_offs.len()
        )));
    }
    let fn_ = module.function(rs_start, Vec::new());
    let ws = &fn_.words;
    let status_idx = (call_offs[0] / 4 + 1) as usize;
    if status_idx >= ws.len() || ws[status_idx] != 0xd360_9c08 {
        // ubfx x8, x0, #32, #8
        return Err(MatchError(format!(
            "render-scale function {rs_start:#x} lacks ubfx x8,x0,#32,#8 after update call"
        )));
    }
    let hi = ws.len().min(status_idx + 0x28);
    let win = &ws[status_idx + 1..hi];
    if !win.contains(&0x1e2c_1000) || !win.contains(&0x1e2d_1001) || !win.contains(&0x1e27_0000) {
        // 0.5f, 0.75f, fmov s0, w0
        return Err(MatchError(format!(
            "render-scale function {rs_start:#x} lacks expected scale constants after status"
        )));
    }
    let mut stores = Vec::new();
    for i in (status_idx + 5)..hi {
        let (w0, w1, w2, w3, w4) = (ws[i - 4], ws[i - 3], ws[i - 2], ws[i - 1], ws[i]);
        if w1 != 0x1e20_0820 || w3 != 0x1e21_1800 {
            // fmul s0, s1, s0; fdiv s0, s0, s1
            continue;
        }
        if (w0 & 0xffc0_001f) != 0xbd40_0001 || (w2 & 0xffc0_001f) != 0xbd40_0001 {
            // ldr s1, [xR, #a/#b]
            continue;
        }
        let reg = (w0 >> 5) & 31;
        if !(19..=28).contains(&reg) || ((w2 >> 5) & 31) != reg {
            continue;
        }
        if (w4 & 0xffc0_03ff) != (0xbd00_0000 | (reg << 5)) {
            // str s0, [xR, #field]
            continue;
        }
        let field = ((w4 >> 10) & 0xfff) * 4;
        if field < 0x4000 {
            stores.push(((i * 4) as i64, reg as i64, field as i64));
        }
    }
    if stores.len() != 1 {
        return Err(MatchError(format!(
            "render-scale function {rs_start:#x} has {} scale stores (need 1)",
            stores.len()
        )));
    }
    let (store_off, reg, field) = stores[0];
    let status_off = (status_idx * 4) as i64;
    let store_idx = (store_off / 4) as usize;
    for (i, &w) in ws.iter().enumerate() {
        if status_idx <= i && i < store_idx {
            continue;
        }
        if let Some((_, disp)) = relative(w) {
            let tgt = (i as i64) * 4 + disp;
            if status_off < tgt && tgt <= store_off {
                return Err(MatchError(format!(
                    "render-scale function {rs_start:#x} enters status..store window at +{tgt:#x}"
                )));
            }
        }
    }
    let xreg = format!("x{reg}");
    let wreg = format!("w{reg}");
    let decoded = fn_.decoded()?;
    for op in &decoded[status_idx + 1..store_idx] {
        let Some((_, wr)) = &op.regs else {
            return Err(MatchError(format!(
                "cannot read registers at {:#x}",
                op.address
            )));
        };
        if wr.iter().any(|&r| {
            let n = cs::reg_name(r);
            n == xreg || n == wreg
        }) {
            return Err(MatchError(format!(
                "render-scale function {rs_start:#x}+{:#x} overwrites x{reg}",
                op.address - rs_start
            )));
        }
    }
    if !s0_dead_after(&fn_, store_off + 4)? {
        return Err(MatchError(format!(
            "render-scale function {rs_start:#x}+{store_off:#x} reads s0 after scale store"
        )));
    }
    Ok((rs_start, [status_off, store_off, reg, field]))
}

fn locate_ocarina(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let mut starts: Vec<i64> = module.function_list.iter().map(|&(s, _)| s).collect();
    starts.sort_unstable();
    let (fr_start, fr_off) = locate_frame_ratio(module, &starts)?;
    let (dl_start, du_start) = locate_drs(module)?;
    let (rs_start, rs_info) = locate_render_scale(module, du_start)?;
    let found = Found {
        values: vec![
            ("frame_off", vec![fr_off]),
            ("render_scale", rs_info.to_vec()),
        ],
        others: vec![
            ("dynamic resolution", dl_start),
            ("dynamic resolution update", du_start),
            ("render scale", rs_start),
        ],
    };
    Ok((fr_start, found))
}

#[cfg(test)]
mod tests {
    use super::*;

    // the words of dm/games/0400486024DEC000/patches.py, printed by the Python with an ADRP word of
    // 0x90000010; upstream's test_ocarina_drs.py runs them natively
    #[rustfmt::skip]
    const PY_STATUS: [u32; 19] = [0xd3609c08, 0xa9be47f0, 0xd53b4210, 0xf9000bf0, 0x90000010, 0xb9401211, 0x34000151, 0x53177e31, 0x7101fe3f, 0x540000e2,
        0xb9429210, 0xb94e5e91, 0x6b11021f, 0x54000060, 0x7100051f, 0x1a9f0108, 0xf9400bf0, 0xd51b4210, 0xa8c247f0];
    #[rustfmt::skip]
    const PY_STORE: [u32; 16] = [0xadbf7ffe, 0xa9bf47f0, 0x90000010, 0xd53b4211, 0xbd40121e, 0x1e2023c8, 0x540000cd, 0x1e2e101f, 0x1e3f23c0, 0x5400006a,
        0x1e3e0800, 0xbd029200, 0xbd0e5e80, 0xd51b4211, 0xa8c147f0, 0xacc17ffe];
    #[rustfmt::skip]
    const PY_GUARD: [u32; 7] = [0xb9401211, 0x340000d1, 0x52a7f002, 0x6b02023f, 0x54000062, 0x2a1f03e0, 0xd65f03c0];

    #[test]
    fn render_scale_stub_bodies_are_the_pythons() {
        assert_eq!(render_scale_status_body(0x90000010, 20, 0xe5c), PY_STATUS);
        assert_eq!(render_scale_store_body(0x90000010, 20, 0xe5c), PY_STORE);
        assert_eq!(DRS_RENDER_SCALE_GUARD, PY_GUARD);
    }

    #[test]
    fn drs_controller_keeps_its_off_prefix_and_scales_the_threshold() {
        // the off check first (state +0x40 0: level 0), then the threshold load, the target fps (state +0, a float) and the 60.0 constant of c12000da
        assert_eq!(
            DRS_CONTROLLER[..4],
            [0xb9404211, 0x35000071, 0x2a1f03e0, 0xd65f03c0]
        );
        assert_eq!(
            DRS_CONTROLLER[4..9],
            [0xbd401001, 0xbd400202, 0x1e202048, 0x540000ed, 0x52a84e0a]
        );
        assert_eq!(DRS_CONTROLLER.len(), 68);
    }

    #[test]
    fn frame_ratio_takes_its_unit_from_the_state_page() {
        // the v1.5.3 ratio: step x base / (state +0x38, else 60), the original division last
        assert_eq!(FRAME_RATIO.len(), 15);
        assert_eq!(FRAME_RATIO[9], 0xb9403a30); // ldr w16,[x17,#0x38]
        assert_eq!(FRAME_RATIO[11], 0x52800790); // mov w16,#60
        assert_eq!(FRAME_RATIO[14], 0x1e201828); // orig: fdiv s8,s1,s0
    }
}
