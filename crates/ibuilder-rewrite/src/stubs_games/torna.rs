//! Xenoblade Chronicles 2: Torna ~ The Golden Country (0100C9F009F7A000): `MATCH_STUBS` of `dm/games/0100C9F009F7A000/patches.py`: the player camera's orbit routine
//! (matched through its one direct caller, `called_by`) adds its stick turn once per update with a time argument that stays at 1/30 s; in the native one-vsync mode the
//! stub halves yaw and pitch. Its `others` function is the Monolith 2 interval setter of `monolith_fps.REVIEWED`. The rule has `fps_required`: native engine frame targets stay
//! off unless the stub installs the correction (`ctx.fps_ready`).

use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, ldrx};
use ibuilder_a64::bits::rd32;
use std::collections::BTreeSet;

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[RulePort {
        stub: camera_step,
        find: None,
        locate: Some(locate_bf2_camera_step),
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

/// `_locate_bf2_camera_step` (engine_patches.py): locate BF2's player camera orbit routine and Monolith interval setter structurally.
fn locate_bf2_camera_step(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();
    let ends: Vec<i64> = starts.iter().map(|s| module.functions[s]).collect();
    let fn_of = |addr: i64| -> Option<(i64, i64)> {
        let i = starts.partition_point(|&s| s <= addr);
        if i > 0 && starts[i - 1] <= addr && addr < ends[i - 1] {
            Some((starts[i - 1], ends[i - 1]))
        } else {
            None
        }
    };

    let needle: [u8; 8] = [0x09, 0x5c, 0x8a, 0x52, 0x00, 0x69, 0x69, 0xbc];
    let mut hits: Vec<(i64, i64)> = Vec::new();
    let mut pos = crate::detect::find(img, &needle, 0, text_end);
    while let Some(p) = pos {
        let pi = p as i64;
        if pi % 4 == 0
            && pi + 40 <= text_end
            && rd32(img, p + 20) == 0x1e20_0929
            && rd32(img, p + 24) == 0xbd40_ba60
            && rd32(img, p + 28) == 0x1e20_2900
            && rd32(img, p + 32) == 0xbd00_be60
            && rd32(img, p + 36) == 0x1e21_2000
            && let Some((fs, _)) = fn_of(pi)
        {
            hits.push((fs, pi + 20));
        }
        pos = crate::detect::find(img, &needle, pi + 1, text_end);
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 BF2 camera orbit step, found {}",
            hits.len()
        )));
    }
    let (orbit_s, step_at) = hits[0];

    let mut callers: BTreeSet<i64> = BTreeSet::new();
    let n_words = (text_end / 4) as usize;
    for i in 0..n_words {
        let w = rd32(img, i * 4);
        if (w & 0xfc00_0000) == 0x9400_0000 {
            let mut imm = (w & 0x03ff_ffff) as i64;
            if imm & (1 << 25) != 0 {
                imm -= 1 << 26;
            }
            let pc = (i as i64) * 4;
            if pc + (imm << 2) == orbit_s
                && let Some((cfn_s, _)) = fn_of(pc)
            {
                callers.insert(cfn_s);
            }
        }
    }
    if callers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 direct caller of BF2 camera orbit, found {}",
            callers.len()
        )));
    }

    let setter_s = crate::detect::monolith::locate_interval_setter(module, None)?;
    Ok((
        orbit_s,
        Found {
            values: vec![("step_delta", vec![step_at - orbit_s])],
            others: vec![("Monolith interval setter", setter_s)],
        },
    ))
}

/// Keep the 30 Hz stick sensitivity at the native 60 Hz interval.
fn camera_step(ctx: &mut StubCtx) -> Res<()> {
    let Some(setter) = ctx.other("Monolith interval setter") else {
        return Ok(());
    };
    let interval = ctx.address(setter, None)?; // GOT slot for the live interval
    if interval % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    let step_delta = ctx
        .found
        .as_ref()
        .and_then(|f| f.get("step_delta"))
        .map(|v| v[0])
        .unwrap_or(0x8b4);
    let angular_step = ctx.base + step_delta;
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
