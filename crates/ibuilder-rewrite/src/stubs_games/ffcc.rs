//! Final Fantasy Crystal Chronicles Remastered Edition (0100CE4010AAC000): `MATCH_STUBS` of `dm/games/0100CE4010AAC000/patches.py`.

use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, addi, b, beq, bl, cbnzw, ldp, ldp_post, stp, stp_pre};

pub static PORT: GamePort = GamePort {
    profile: "0100CE4010AAC000",
    digest: "36ab0a48eb093914",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: correct_timing,
            find: None,
            locate: None,
        }],
    )],
};

const RET: u32 = 0xd65f03c0;

fn load_target(ctx: &mut StubCtx, target: i64) -> Res<()> {
    let w = asm::adrp(16, ctx.here(), target)?;
    ctx.emit(w);
    ctx.emit(0xb9400210 | ((((target & 0xfff) / 4) as u32) << 10)); // ldr w16,[x16,#lo]
    ctx.emit(0x7100f21f); // cmp w16,#60
    Ok(())
}

fn correct_timing(ctx: &mut StubCtx) -> Res<()> {
    if ctx.others.iter().any(|(_, o)| o.is_none()) {
        return Ok(());
    }
    let Some(target) = ctx.unity_target else {
        return Ok(());
    };
    let clock = ctx
        .other("Unity TimeManager frame update")
        .ok_or_else(|| Fail::new("KeyError: 'Unity TimeManager frame update'"))?
        + 0x50;
    let update = ctx.base;
    let late_update = ctx
        .other("CFlatEngine.LateUpdate")
        .ok_or_else(|| Fail::new("KeyError: 'CFlatEngine.LateUpdate'"))?;
    let get_tm = ctx
        .other("Unity GetTimeManager")
        .ok_or_else(|| Fail::new("KeyError: 'Unity GetTimeManager'"))?;

    ctx.site(clock, "68d240b9")?;
    ctx.site(update, "f44fbea9")?;
    ctx.site(update + 0xac, "602a40f9")?;
    ctx.site(late_update, "f657bda9")?;

    let capture = ctx.here();
    ctx.emit(0xb940d268);
    load_target(ctx, target)?;
    ctx.emit(0x1a8803e8);
    let w = b(ctx.here(), clock + 4)?;
    ctx.emit(w);
    let w = b(clock, capture)?;
    ctx.put(clock, &[w], "Use elapsed time in Unity at 60 fps");

    let tick = ctx.here();
    ctx.emit(stp_pre(29, 30, 31, -16));
    ctx.emit(addi(29, 31, 0, 0));
    let w = bl(ctx.here(), get_tm)?;
    ctx.emit(w);
    for word in [
        0xfd403800u32,
        0xbd407c01,
        0x1e22c021,
        0x1e613801,
        0x1e67d002,
        0x1e620800,
        0x1e620821,
        0x9e700008,
        0x9e700029,
        0xeb09011f,
        0x1a9fd7e0,
        ldp_post(29, 30, 31, 16),
        RET,
    ] {
        ctx.emit(word);
    }

    let clear_pad_edges = ctx.here();
    for word in [
        0xf9402810u32,
        0xb40000f0,
        0xf9401210,
        0xb40000b0,
        0xb900161f,
        0xf900121f,
        0xb9002a1f,
        0xf9001a1f,
        RET,
    ] {
        ctx.emit(word);
    }

    for (site, prologue, name) in [
        (update, stp_pre(20, 19, 31, -32), "CFlatEngine.Update"),
        (
            late_update,
            stp_pre(22, 21, 31, -48),
            "CFlatEngine.LateUpdate",
        ),
    ] {
        let start = ctx.here();
        load_target(ctx, target)?;
        let branch = ctx.here();
        let run = branch + 10 * 4;
        let w = beq(branch, run)? ^ 1;
        ctx.emit(w);
        ctx.emit(stp_pre(0, 1, 31, -32));
        ctx.emit(stp(29, 30, 31, 16));
        ctx.emit(addi(29, 31, 16, 0));
        let w = bl(ctx.here(), tick)?;
        ctx.emit(w);
        ctx.emit(0x2a0003f0);
        ctx.emit(ldp(29, 30, 31, 16));
        ctx.emit(ldp_post(0, 1, 31, 32));
        let w = cbnzw(16, ctx.here(), run)?;
        ctx.emit(w);
        if site == update {
            let w = b(ctx.here(), clear_pad_edges)?;
            ctx.emit(w);
        } else {
            ctx.emit(RET);
        }
        if ctx.here() != run {
            return Err(Fail::new("AssertionError"));
        }
        ctx.emit(prologue);
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            &format!("{name}: run at 30 Hz while Unity renders at 60 fps"),
        );
    }
    ctx.fps_ready = true;
    Ok(())
}
