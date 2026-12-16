//! NARUTO X BORUTO Ultimate Ninja STORM CONNECTIONS (0100D2D0190A4000): `MATCH_STUBS` of `dm/games/0100D2D0190A4000/patches.py`: native 60 fps (the startup rate setter
//! gets 60), the boot logo's clock kept in half ticks (its duration and skip delay compared in half ticks), and the Scaleform stage selector, which can ignore every button
//! with a 60 Hz update, run at the original 30 fps until confirm or cancel. Two implementations (base 1.0.0, update 1.7.1), each a lambda of `enable_60_fps` with its own
//! logo clock and transition offsets.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, bl, ldrx};

pub static PORT: GamePort = GamePort {
    profile: "0100D2D0190A4000",
    digest: "96345ce4f76ef3d3",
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
                stub: enable_60_fps_171,
                find: None,
                locate: None,
            },
        ],
    )],
};

/// Base game (1.0.0): `lambda ctx: enable_60_fps(ctx, 0x144, 0xd8)`
fn enable_60_fps_base(ctx: &mut StubCtx) -> Res<()> {
    enable_60_fps(ctx, 0x144, 0xd8)
}

/// Update 1.7.1 (v720896): `lambda ctx: enable_60_fps(ctx, 0x164, 0x120)`
fn enable_60_fps_171(ctx: &mut StubCtx) -> Res<()> {
    enable_60_fps(ctx, 0x164, 0x120)
}

fn enable_60_fps(ctx: &mut StubCtx, logo_clock: i64, transition_offset: i64) -> Res<()> {
    let (Some(startup), Some(logo), Some(stage_update), Some(setter)) = (
        ctx.other("startup"),
        ctx.other("boot logo"),
        ctx.other("stage update"),
        ctx.other("rate setter"),
    ) else {
        return Ok(());
    };

    // The splash scene rounds each elapsed half tick to zero at 60 fps. Keep half ticks in its counter and scale both the logo duration and the skip delay to match.
    let clock = logo + logo_clock;
    let cuts: [(i64, &str, u32, &str); 4] = [
        (
            startup + 0x108,
            "810e40b9",
            0x52800781,
            "Pass 60 fps to the startup rate setter",
        ),
        (
            clock,
            "0a00381e",
            0x1e18fc0a,
            "Accumulate logo time in half ticks",
        ),
        (
            clock + 0x10,
            "5f01096b",
            0x6b09055f,
            "Compare the logo duration in half ticks",
        ),
        (
            clock + 0x44,
            "1f01096b",
            0x6b09051f,
            "Compare the logo skip delay in half ticks",
        ),
    ];
    let enter = ctx.base;
    let leave = stage_update + transition_offset;
    ctx.site(enter, "fe0f1ef8")?; // str x30, [sp, #-0x20]!
    ctx.site(leave, "e0030091")?; // mov x0, sp, after submitting confirm or cancel
    for (off, old, _, _) in cuts {
        ctx.site(off, old)?;
    }

    // The shipped Scaleform stage selector can ignore every button with a 60 Hz update. Use the original 30 fps mode for that screen, then restore 60 on confirm or cancel.
    let app = ctx.address(startup + 0x20, None)?;

    let set_rate = |ctx: &mut StubCtx, fps: u32| -> Res<()> {
        ctx.emit(asm::stp_pre(0, 30, 31, -16));
        let w = asm::adrp(0, ctx.here(), app)?;
        ctx.emit(w);
        ctx.emit(ldrx(0, 0, ((app & 0xfff) / 8) as u32));
        ctx.emit(ldrx(0, 0, 0));
        ctx.emit(0x52800001 | (fps << 5)); // mov w1, #fps
        let w = bl(ctx.here(), setter)?;
        ctx.emit(w);
        ctx.emit(asm::ldp_post(0, 30, 31, 16));
        Ok(())
    };

    let entry = ctx.here();
    set_rate(ctx, 30)?;
    ctx.emit(0xf81e0ffe); // original entry stack adjustment and LR spill
    let w = b(ctx.here(), enter + 4)?;
    ctx.emit(w);

    let resume = ctx.here();
    set_rate(ctx, 60)?;
    ctx.emit(asm::addi(0, 31, 0, 0)); // original mov x0, sp
    ctx.emit(0xd65f03c0); // ret to the stage update

    for (off, _, word, why) in cuts {
        ctx.put(off, &[word], why);
    }
    let w = b(enter, entry)?;
    ctx.put(enter, &[w], "Use 30 fps while selecting a battle stage");
    let w = bl(leave, resume)?;
    ctx.put(
        leave,
        &[w],
        "Restore 60 fps after confirming or cancelling stage selection",
    );
    Ok(())
}
