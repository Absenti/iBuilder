//! Romance of the Three Kingdoms XIV (0100ED7012DB2000): `MATCH_STUBS` of `dm/games/0100ED7012DB2000/patches.py`.

use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, f32_bits, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0100ED7012DB2000",
    digest: "97635a7f4cd78c4f",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: enable_60_fps,
            find: None,
            locate: Some(locate_romance_xiv_60fps),
        }],
    )],
};

fn load_s1(address: i64) -> u32 {
    0xbd400101 | ((((address & 0xfff) / 4) as u32) << 10)
}

fn u32_at(img: &[u8], off: i64) -> Option<u32> {
    let o = usize::try_from(off).ok()?;
    let bytes: [u8; 4] = img.get(o..o.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn signed21(w: u32) -> i64 {
    let v = ((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) as i64;
    if v & (1 << 20) != 0 { v - (1 << 21) } else { v }
}

fn adrp_page(w: u32, pc: i64) -> Option<i64> {
    if (w & 0x9f000000) != 0x90000000 {
        return None;
    }
    Some((pc & !0xfff) + (signed21(w) << 12))
}

fn locate_romance_xiv_60fps(module: &mut Image) -> Result<(i64, Found), MatchError> {
    // 1. Startup initializer calling nn::oe::SetCpuBoostMode and clearing timing mode `[x8, #8]`.
    let mut boost_callers: Vec<i64> = module
        .callers("_ZN2nn2oe15SetCpuBoostModeENS0_12CpuBoostModeE")
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    boost_callers.sort_unstable();
    boost_callers.dedup();
    if boost_callers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 SetCpuBoostMode caller, found {}",
            boost_callers.len()
        )));
    }

    let img = module.image;
    let text_end = module.text_end;
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();

    let fn_of = |addr: i64| -> Option<i64> {
        let i = starts.partition_point(|&s| s <= addr);
        if i == 0 {
            return None;
        }
        let s = starts[i - 1];
        (addr < module.functions[&s]).then_some(s)
    };

    let startup = boost_callers[0];
    let startup_end = module.functions[&startup];
    let mut mode_hits = Vec::new();
    let mut p = startup;
    while p < startup_end {
        if u32_at(img, p) == Some(0xb900091f) {
            mode_hits.push(p);
        }
        p += 4;
    }
    if mode_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 timing mode write in {startup:#x}, found {}",
            mode_hits.len()
        )));
    }
    let mode_off = mode_hits[0] - startup;

    // 2. KTGL display setup: `mov x9, #5; mov x8, #0x780; movk x9, #2, lsl #32; movk x8, #0x438, lsl #32`.
    const PAT_DISP: [u8; 16] = [
        0xa9, 0x00, 0x80, 0xd2, 0x08, 0xf0, 0x80, 0xd2, 0x49, 0x00, 0xc0, 0xf2, 0x08, 0x87, 0xc0,
        0xf2,
    ];
    let te = (text_end.max(0) as usize).min(img.len());
    let mut disp_hits = Vec::new();
    let mut pos = 0usize;
    while pos + PAT_DISP.len() <= te {
        let Some(rel) = img[pos..te]
            .windows(PAT_DISP.len())
            .position(|w| w == PAT_DISP)
        else {
            break;
        };
        let idx = pos + rel;
        disp_hits.push(idx as i64 + 8);
        pos = idx + 4;
    }
    if disp_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 KTGL interval setup, found {}",
            disp_hits.len()
        )));
    }
    let Some(disp_fn) = fn_of(disp_hits[0]) else {
        return Err(MatchError(
            "KTGL interval setup outside unwind function".into(),
        ));
    };
    let interval_off = disp_hits[0] - disp_fn;

    // 3. Fixed-step 1/30 s clock leaf: `adrp x8; ldr s0, [x0, #0xa0]; ldr s1, [x8, #lo]; fadd s0, s0, s1; str s0, [x0, #0xa0]; ret`.
    let mut clock_hits = Vec::new();
    for (&s, &e) in &module.functions {
        if e - s != 0x18 {
            continue;
        }
        let (Some(w0), Some(w1), Some(w2), Some(w3), Some(w4), Some(w5)) = (
            u32_at(img, s),
            u32_at(img, s + 4),
            u32_at(img, s + 8),
            u32_at(img, s + 12),
            u32_at(img, s + 16),
            u32_at(img, s + 20),
        ) else {
            continue;
        };
        if let Some(page) = adrp_page(w0, s)
            && (w0 & 31) == 8
            && w1 == 0xbd40a000
            && (w2 & 0xffc003ff) == 0xbd400101
            && (w3, w4, w5) == (0x1e212800, 0xbd00a000, 0xd65f03c0)
        {
            let lit = page + (((w2 >> 10) & 0xfff) as i64) * 4;
            if text_end <= lit
                && lit <= img.len() as i64 - 4
                && u32_at(img, lit) == Some(0x3d088889)
            {
                clock_hits.push(s);
            }
        }
    }
    if clock_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 fixed 1/30 s clock leaf, found {}",
            clock_hits.len()
        )));
    }
    let clock_fn = clock_hits[0];

    // 4. Map cursor divisor (55000.0f) immediately after `fdiv s10, s1, s0; ldr d0, [x19, #0x90]`.
    let f55 = 55000.0f32.to_le_bytes();
    let mut lit_hits = Vec::new();
    let mut p = text_end;
    while p < img.len() as i64 - 4 {
        let pu = p as usize;
        if img.get(pu..pu + 4) == Some(&f55[..]) {
            lit_hits.push(p);
        }
        p += 4;
    }
    if lit_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 55000.0f literal, found {}",
            lit_hits.len()
        )));
    }
    let lit = lit_hits[0];
    let lit_page = lit & !0xfff;
    let lit_lo = ((lit & 0xfff) / 4) as u32;
    const PAT_DIV: [u8; 8] = [0x2a, 0x18, 0x20, 0x1e, 0x60, 0x4a, 0x40, 0xfd];
    let mut cursor_hits = Vec::new();
    let te_div = te.saturating_sub(16);
    let mut pos = 0usize;
    while pos + PAT_DIV.len() <= te_div {
        let Some(rel) = img[pos..te_div]
            .windows(PAT_DIV.len())
            .position(|w| w == PAT_DIV)
        else {
            break;
        };
        let idx = pos + rel;
        let at = idx as i64 + 8;
        if let (Some(w0), Some(w1)) = (u32_at(img, at), u32_at(img, at + 4))
            && adrp_page(w0, at) == Some(lit_page)
            && (w0 & 31) == 8
            && (w1 & 0xffc003ff) == 0xbd400101
            && ((w1 >> 10) & 0xfff) == lit_lo
        {
            cursor_hits.push(at);
        }
        pos = idx + 4;
    }
    if cursor_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 map cursor divisor load, found {}",
            cursor_hits.len()
        )));
    }
    let Some(cursor_fn) = fn_of(cursor_hits[0]) else {
        return Err(MatchError(
            "map cursor divisor outside unwind function".into(),
        ));
    };
    let cursor_off = cursor_hits[0] - cursor_fn;

    Ok((
        startup,
        Found {
            values: vec![
                ("mode_off", vec![mode_off]),
                ("interval_off", vec![interval_off]),
                ("cursor_off", vec![cursor_off]),
            ],
            others: vec![
                ("display setup", disp_fn),
                ("fixed-step clock", clock_fn),
                ("map cursor", cursor_fn),
            ],
        },
    ))
}

fn enable_60_fps(ctx: &mut StubCtx) -> Res<()> {
    if ctx.others.iter().any(|(_, o)| o.is_none()) {
        return Ok(());
    }
    let other = |ctx: &StubCtx, label: &str| {
        ctx.other(label)
            .ok_or_else(|| Fail::new(format!("KeyError: '{label}'")))
    };
    let mode_offset = ctx.found_get("mode_off")?[0];
    let interval_offset = ctx.found_get("interval_off")?[0];
    let cursor_offset = ctx.found_get("cursor_off")?[0];
    let mode = ctx.base + mode_offset;
    let interval = other(ctx, "display setup")? + interval_offset;
    let clock = other(ctx, "fixed-step clock")?;
    let cursor_divide = other(ctx, "map cursor")? + cursor_offset;

    ctx.site(mode, "1f0900b9")?;
    ctx.site(interval, "4900c0f2")?;
    let old_period = ctx.address(clock, Some(clock + 8))?;
    let clock_orig = format!(
        "{}{}{}",
        word_hex(asm::adrp(8, clock, old_period)?),
        word_hex(0xbd40a000),
        word_hex(load_s1(old_period)),
    );
    ctx.site(clock, &clock_orig)?;
    let cursor_divisor = ctx.address(cursor_divide, None)?;
    let cursor_orig = format!(
        "{}{}",
        word_hex(asm::adrp(8, cursor_divide, cursor_divisor)?),
        word_hex(load_s1(cursor_divisor)),
    );
    ctx.site(cursor_divide, &cursor_orig)?;
    ctx.site(cursor_divisor, &word_hex(f32_bits(55000.0)))?;

    let select_mode = ctx.here();
    ctx.emit(0x52800029); // mov w9, #1
    ctx.emit(0xb9000909); // str w9, [x8, #8]
    let w = b(ctx.here(), mode + 4)?;
    ctx.emit(w);
    let w = b(mode, select_mode)?;
    ctx.put(mode, &[w], "initialize timing mode to the native 60 Hz row");

    ctx.put(
        interval,
        &[0xf2c00029],
        "initialize the KTGL window at one refresh per present",
    );

    let period = ctx.here();
    ctx.emit(f32_bits(1.0 / 60.0));
    let w0 = asm::adrp(8, clock, period)?;
    ctx.put(
        clock,
        &[w0, 0xbd40a000, load_s1(period)],
        "advance the fixed clock by 1/60 s",
    );

    let divisor_60_hz = ctx.here();
    ctx.emit(f32_bits(110000.0));
    let w0 = asm::adrp(8, cursor_divide, divisor_60_hz)?;
    ctx.put(
        cursor_divide,
        &[w0, load_s1(divisor_60_hz)],
        "halve the free map cursor step at 60 Hz",
    );
    Ok(())
}
