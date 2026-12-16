//! Xenoblade Chronicles 2: Torna ~ The Golden Country (0100C9F009F7A000): `MATCH_STUBS` of `dm/games/0100C9F009F7A000/patches.py`: the player camera's orbit routine
//! (matched through its one direct caller, `called_by`) adds its stick turn once per update with a time argument that stays at 1/30 s; in the native one-vsync mode the
//! stub halves yaw and pitch. Its `others` function is the Monolith 2 interval setter of `monolith_fps.REVIEWED`. The rule has `fps_required`: native engine frame targets stay
//! off unless the stub installs the correction (`ctx.fps_ready`).

use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, ldrx};

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[RulePort {
        stub: camera_step,
        find: None,
        locate: None,
    }],
)];

pub static PORT: GamePort = GamePort {
    profile: "0100C9F009F7A000",
    digest: "7b058683143c9d9c",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

/// Xenoblade Chronicles 2 (`0100E95004038000`) imports the same shared `bf2_camera_step` rule from `engine_patches.py`.
pub static PORT_XC2: GamePort = GamePort {
    profile: "0100E95004038000",
    digest: "7b058683143c9d9c",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

/// Keep the 30 Hz stick sensitivity at the native 60 Hz interval.
fn camera_step(ctx: &mut StubCtx) -> Res<()> {
    let Some(setter) = ctx.other("Monolith interval setter") else {
        return Ok(());
    };
    let interval = ctx.address(setter, None)?; // GOT slot for the live interval
    if interval % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    let angular_step = ctx.base + 0x8b4;
    ctx.site(angular_step, "2909201e")?; // fmul s9, s9, s0

    // Both velocities have already passed through the stick response curve and the configured gain. The camera update's time argument stays at 1/30 s even at 60 Hz.
    // Only the native one-vsync mode halves the step. x9, s2 and the condition flags are dead here. x8 must keep its page.
    let step = ctx.here();
    ctx.emit(0x1e200929); // fmul s9, s9, s0
    let w = asm::adrp(9, ctx.here(), interval)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((interval & 0xfff) / 8) as u32));
    ctx.emit(0xb9400129); // ldr w9, [x9]
    ctx.emit(0x7100053f); // cmp w9, #1
    let w = beq(ctx.here(), ctx.here() + 16)? | 1; // b.ne to the return branch
    ctx.emit(w);
    ctx.emit(0x1e2c1002); // fmov s2, #0.5
    ctx.emit(0x1e220908); // fmul s8, s8, s2
    ctx.emit(0x1e220929); // fmul s9, s9, s2
    let w = b(ctx.here(), angular_step + 4)?;
    ctx.emit(w);
    let w = b(angular_step, step)?;
    ctx.put(
        angular_step,
        &[w],
        "player camera: scale yaw and pitch for a one-vsync interval",
    );
    ctx.fps_ready = true;
    Ok(())
}
