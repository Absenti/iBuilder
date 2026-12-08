//! Cyberpunk 2077 main (0400DDB020648000): `STUBS` of `dm/games/0400DDB020648000/patches.py`.

use crate::Res;
use crate::stubs::StubCtx;
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{NOP, b, cbnzw};

pub static PORT: GamePort = GamePort {
    profile: "0400DDB020648000",
    digest: "6ce65a945fb18411",
    frame_step: &[],
    stubs: &[(
        "afd670b6ba27b9e68d268e601bf91acd",
        publish_shader_after_initialization,
    )],
    match_frame_step: &[],
    match_stubs: &[],
};

/// REDengine takes a slot off the free list under its cache lock, then fills the shader record outside the lock. Keep its refcount nonpositive until that work is
/// complete. Cache lookups already skip nonpositive refcounts and acquire-load the count before reading the record.
fn publish_shader_after_initialization(ctx: &mut StubCtx) -> Res<()> {
    let reserve = 0x84DD30;
    let finish_typed = 0x84DED8;
    let finish_regular = 0x84DFE4;
    let finish_compute = 0x84E154;
    let return_handle = 0x84E088;
    for (site, original) in [
        (reserve, "6983e9b8"),
        (finish_typed, "8a0d0035"),
        (finish_regular, "29000014"),
        (finish_compute, "cdffff17"),
    ] {
        ctx.site(site, original)?;
    }

    let publish = ctx.here();
    ctx.emit(0x52800028); // mov w8, #1
    ctx.emit(0x889FFF68); // stlr w8, [x27], paired with the lookup's ldapr
    let w = b(ctx.here(), return_handle)?;
    ctx.emit(w);

    let typed = ctx.here();
    let w = cbnzw(10, typed, publish)?; // loader modes with no more setup
    ctx.emit(w);
    let w = b(ctx.here(), finish_typed + 4)?; // mode zero still has metadata to fill
    ctx.emit(w);

    // Cache hits and failures retain their original exits. Two misses for the same key can reserve separate entries, as in the original miss path.
    ctx.put(reserve, &[NOP], "shader cache: keep reserved entry private");
    let w = b(finish_typed, typed)?;
    ctx.put(finish_typed, &[w], "shader cache: publish after fast load");
    let w = b(finish_regular, publish)?;
    ctx.put(
        finish_regular,
        &[w],
        "shader cache: publish after metadata load",
    );
    let w = b(finish_compute, publish)?;
    ctx.put(
        finish_compute,
        &[w],
        "shader cache: publish after compute program initialization",
    );
    Ok(())
}
