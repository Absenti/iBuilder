//! Romancing SaGa 3 (0100D0400D27A000): `MATCH_STUBS` of `dm/games/0100D0400D27A000/patches.py`: under the Unity 60 fps target, scripts, sprites and field movement keep
//! counting 30 Hz game ticks and fades a 60 Hz counter. A leaf (`timing_steps`) reads the live vSyncCount through Unity's QualitySettings (`ctx.unity_qs`, found by
//! `unity_fps.py`) and GS.m_framecount, and returns the transition step in w16 and the script tick in w17; the timers' sites add those instead of their constants. The rule
//! has `fps_required`: native engine frame targets stay off unless every correction is installed (`ctx.fps_ready`), which needs all 13 other functions and the QualitySettings.

use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::{GamePort, orig_word, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, bl, cbnzw, ldrx};

pub static PORT: GamePort = GamePort {
    profile: "0100D0400D27A000",
    digest: "1f36eb73298f49c8",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: correct_timers,
            find: None,
            locate: None,
        }],
    )],
};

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
    let gs_slot = ctx.address(function(ctx, "GS.SwapBuffer")? + 0xc4, None)?;
    let steps = timing_steps(ctx, gs_slot)?;

    let intro = function(ctx, "Openning.Update")?;
    let movie = function(ctx, "EventUtil.UpdateSSMovie")?;
    let script = ctx.base;
    advance(
        ctx,
        steps,
        intro + 0x2ac,
        "28050011",
        17,
        "opening logo timer advances on game ticks",
    )?;
    advance(
        ctx,
        steps,
        intro + 0x418,
        "09050011",
        17,
        "second opening logo timer advances on game ticks",
    )?;
    advance(
        ctx,
        steps,
        movie + 0x1c8,
        "08050011",
        17,
        "sprite movie opacity timer advances on game ticks",
    )?;
    advance(
        ctx,
        steps,
        script + 0x1f0,
        "08050091",
        17,
        "script virtual frame counts game ticks",
    )?;
    let scroll = function(ctx, "Field.UpdateEventScroll")?;
    advance(
        ctx,
        steps,
        scroll + 0x48,
        "29050011",
        17,
        "scripted camera scroll advances on game ticks",
    )?;

    for (offset, after) in [(0x15c, 0x174), (0x2a4, 0x324)] {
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
        ("EventUtil.UpdateFade", 0x64, "21090011"),
        ("GS.UpdateFade", 0xe0, "21090011"),
        ("GS.TransitionUpdate", 0xa0, "21090011"),
        ("GS.FlashUpdate", 0x64, "21090011"),
        ("GS.SwapBuffer", 0x128, "21090011"),
        ("BattleFader.Fader", 0x5c, "01090011"),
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
        (0x178, "ScriptDrive.Process1Step"),
        (0x1b0, "ActionVM.Process1Action"),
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
            "f50f1df8",
            "sprite animation frame indices advance on game ticks",
        ),
        (
            "Field.CharaUpdate",
            "f85fbca9",
            "character position advances on game ticks",
        ),
    ] {
        let site = function(ctx, name)?;
        ctx.site(site, prologue)?;
        let start = start_stub(ctx, steps)?;
        let w = cbnzw(17, ctx.here(), ctx.here() + 16)?;
        ctx.emit(w);
        restore(ctx);
        ctx.emit(0xd65f03c0); // ret
        restore(ctx);
        ctx.emit(orig_word(prologue));
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(site, &[w], reason);
    }
    ctx.fps_ready = true;
    Ok(())
}
