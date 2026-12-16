//! Romance of the Three Kingdoms XIV (0100ED7012DB2000): `MATCH_STUBS` of `dm/games/0100ED7012DB2000/patches.py`.

use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::{GamePort, f32_bits, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0100ED7012DB2000",
    digest: "5df58d2d9970e78d",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: enable_60_fps_base,
                find: None,
                locate: None,
            },
            RulePort {
                stub: enable_60_fps_1010,
                find: None,
                locate: None,
            },
        ],
    )],
};

fn load_s1(address: i64) -> u32 {
    0xbd400101 | ((((address & 0xfff) / 4) as u32) << 10)
}

fn enable_60_fps(ctx: &mut StubCtx, mode_offset: i64) -> Res<()> {
    if ctx.others.iter().any(|(_, o)| o.is_none()) {
        return Ok(());
    }
    let other = |ctx: &StubCtx, label: &str| {
        ctx.other(label)
            .ok_or_else(|| Fail::new(format!("KeyError: '{label}'")))
    };
    let mode = ctx.base + mode_offset;
    let interval = other(ctx, "display setup")? + 0x1908;
    let clock = other(ctx, "fixed-step clock")?;
    let cursor_divide = other(ctx, "map cursor")? + 0x2014;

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

fn enable_60_fps_base(ctx: &mut StubCtx) -> Res<()> {
    enable_60_fps(ctx, 0x2d98)
}

fn enable_60_fps_1010(ctx: &mut StubCtx) -> Res<()> {
    enable_60_fps(ctx, 0x2fa0)
}
