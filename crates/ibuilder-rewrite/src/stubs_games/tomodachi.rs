//! Tomodachi Life: Living the Dream (010051F0207B2000): `MATCH_FRAME_STEP` of `dm/games/010051F0207B2000/patches.py`: the game's own frame interval controller takes
//! the host's step (its interval store feeds the update clock and the rest of the NVN present path).

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, ldrx, strx};

pub static PORT: GamePort = GamePort {
    profile: "010051F0207B2000",
    digest: "b250d64f34d2243f",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: frame_step,
            find: None,
            locate: None,
        }],
    )],
    match_stubs: &[],
};

/// The controller measures CPU time before present. Give its interval store the host's step instead. The same store feeds the game's update clock and the rest of the
/// NVN present path. x16 is written before its first read in the function, and x17 is unused.
fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + 0x2c;
    let apply_interval = ctx.base + 0xa0;
    ctx.site(site, "0001229e")?; // scvtf s0, x8
    ctx.site(apply_interval, "88078052")?; // mov w8, #60, followed by the interval store

    let start = ctx.here();
    let w = asm::adrp(16, start, ctx.state)?;
    ctx.emit(w);
    for word in [
        0xb9400211u32, // ldr w17, [x16]          target fps
        0x340000f1,    // cbz w17, native        target is off
        0xb9402214,    // ldr w20, [x16, #0x20]   host step in 1/60 s units
        0x340000b4,    // cbz w20, native        no host step yet
        ldrx(17, 16, 0x30 / 8),
        0x8b344231,             // add x17, x17, w20, uxtw
        strx(17, 16, 0x30 / 8), // vsyncs stepped, for game-time diagnostics
    ] {
        ctx.emit(word);
    }
    let w = b(ctx.here(), apply_interval)?;
    ctx.emit(w);
    ctx.emit(0x9e220100); // native: scvtf s0, x8
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "frame interval: take the host step when active, otherwise use the native controller",
    );
    Ok(())
}
