//! GRIME II 1.3.19000 (v0) main (010003402954C000): `STUBS` of `dm/games/010003402954C000/patches.py`.
//!
//! The first-run license prefab loads through Unity's async queue. Bootstrap starts an inactive menu scene first, which blocks the queue if it reaches the activation
//! gate before the license request completes.

use crate::stubs::StubCtx;
use crate::stubs_games::GamePort;
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, bl, cbnzw};

pub static PORT: GamePort = GamePort {
    profile: "010003402954C000",
    digest: "dea1677f856d1f88",
    frame_step: &[],
    stubs: &[("84f418985659f64a9a056a212ca8d5ed", order_first_run_loads)],
    match_frame_step: &[],
    match_stubs: &[],
};

/// Bootstrap.<Preload>.MoveNext sets preloadFinished before requesting the scene. Keep that store so the splash can show the license. Use the game's
/// saved-acceptance check to keep parallel scene loading on repeat boots.
fn order_first_run_loads(ctx: &mut StubCtx) -> Res<()> {
    let load_site = 0x2d31dd8;
    let resume_site = 0x2d31128;
    ctx.site(load_site, "a8d903d0")?; // adrp x8, the Addressables type slot
    ctx.site(resume_site, "1f150071")?; // cmp w8, #5
    let slot = ctx.address(load_site, None)?;
    let start = ctx.here();
    let wait = start + 3 * 4;
    let load = wait + 5 * 4;
    ctx.emit(asm::movx(0, 31));
    let w = bl(ctx.here(), 0x2b0e760)?; // GUI_EulaHandler.get_Accepted
    ctx.emit(w);
    let w = cbnzw(0, ctx.here(), load)?;
    ctx.emit(w);
    if ctx.here() != wait {
        return Err(Fail::new("AssertionError"));
    }
    ctx.emit(0x394122c8); // ldrb w8, [x22, #0x48] (splashFinished)
    let w = cbnzw(8, ctx.here(), load)?;
    ctx.emit(w);
    ctx.emit(asm::strx(31, 19, 3)); // yield null (clear the current object)
    ctx.emit(0x528000c8); // mov w8, #6 (new coroutine state)
    let w = b(ctx.here(), 0x2d31f54)?; // store state, return true
    ctx.emit(w);
    if ctx.here() != load {
        return Err(Fail::new("AssertionError"));
    }
    let w = asm::adrp(8, ctx.here(), slot)?;
    ctx.emit(w);
    let w = b(ctx.here(), load_site + 4)?; // original scene load with activateOnLoad=false
    ctx.emit(w);

    let resume = ctx.here();
    ctx.emit(0x7100191f); // cmp w8, #6
    let w = beq(ctx.here(), resume + 4 * 4)?;
    ctx.emit(w);
    ctx.emit(0x7100151f); // cmp w8, #5 (original state dispatch)
    let w = b(ctx.here(), resume_site + 4)?;
    ctx.emit(w);
    ctx.emit(asm::movx(22, 20)); // dispatch has the Bootstrap instance in x20
    let w = b(ctx.here(), wait)?;
    ctx.emit(w);

    let w = b(load_site, start)?;
    ctx.put(
        load_site,
        &[w],
        "finish the first-run license before queuing the inactive menu scene",
    );
    let w = b(resume_site, resume)?;
    ctx.put(
        resume_site,
        &[w],
        "resume first-run preload after its license wait",
    );
    Ok(())
}
