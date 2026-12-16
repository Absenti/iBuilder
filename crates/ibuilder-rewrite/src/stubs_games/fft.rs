//! FINAL FANTASY TACTICS - The Ivalice Chronicles (010038B015560000): `MATCH_STUBS` of `dm/games/010038B015560000/patches.py`: the job pool's signal wrapper sets the
//! wait wrapper's pending word before it signals the pool's single auto-clear event, so a wake-up that reached the wrong worker is passed on (a lost wake-up of the
//! game's own job pool). The 8-byte wrapper is byte-identical to an adjacent one: the rule finds it through its submit caller (`called_by`).

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{b, ldrx, strx};

pub static PORT: GamePort = GamePort {
    profile: "010038B015560000",
    digest: "f2d23bb80226f369",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: job_pool_wake,
            find: None,
            locate: None,
        }],
    )],
};

/// The signal wrapper's first instruction (ldr x0, [x0]) becomes a trampoline that stores x0 (nonzero) to [x0, #8], runs the original load, and returns to site + 4
/// (the build's own `b SignalEvent`)
fn job_pool_wake(ctx: &mut StubCtx) -> Res<()> {
    if ctx.other("wait wrapper").is_none() {
        return Ok(());
    }
    let site = ctx.base;
    ctx.site(site, "000040f9")?; // ldr x0, [x0]
    let start = ctx.here();
    ctx.emit(strx(0, 0, 1)); // str x0, [x0, #8] (pending = nonzero: the woken worker signals once more)
    ctx.emit(ldrx(0, 0, 0)); // ldr x0, [x0] (original instruction)
    let w = b(ctx.here(), site + 4)?; // back to the build's own `b SignalEvent`
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "job pool wake: set pending = nonzero before SignalEvent",
    );
    Ok(())
}
