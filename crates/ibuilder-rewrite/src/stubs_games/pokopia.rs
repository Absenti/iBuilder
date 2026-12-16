//! Pokemon Pokopia (0400A3A01EE4C000) v655360 (2.0.1) main: `FRAME_STEP` of `dm/games/0400A3A01EE4C000/patches.py`, the host's render scale (DM_RENDER_SCALE, state +0x10) at
//! KTGL's dynamic-resolution index store. The game steps by the time that passed, so the page holds settings only: no frame step (`ctx.no_step`, fixups NO_FRAME_STEP).
//!
//! KTGL's dynamic resolution sizes the 3D views from a ladder of 31 sizes, 960x540 to 1920x1080 in steps of 32x18; its controller (main+0x22cd20, every frame) picks an index
//! and stores it at main+0x22cf68 (`strb w0, [x19, #0x2a]`). The stub there replaces w0 by the ladder step of the host's scale, round((2 x scale - 1) x 30), held to the game's
//! own index, so the scale only lowers the size the operation mode picks; 1.0 (the default), unset or over runs the game's own index. x16, x17, q16, q17 are saved.

use crate::Res;
use crate::stubs::StubCtx;
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0400A3A01EE4C000",
    digest: "acdb884974c84dd1",
    frame_step: &[("76a489f3bd3642fa5e18bd83d32c98ba", render_scale)], // v655360 (2.0.1) main
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[],
};

const INDEX_STORE: i64 = 0x22cf68; // strb w0, [x19, #0x2a]

/// the stub's words; None is `adrp x16, state page`
const WORDS: [Option<u32>; 26] = [
    Some(0xa9bd47f0), // stp x16, x17, [sp, #-0x30]!
    Some(0xad00c7f0), // stp q16, q17, [sp, #0x10]
    None,             // adrp x16, state page
    Some(0xb9401211), // ldr w17, [x16, #0x10]     the host scale's bits
    Some(0x34000271), // cbz w17, keep            unset (engine-patches-next/0577: +0x4c, keep)
    Some(0x52a7f010), // mov w16, #0x3f800000     1.0
    Some(0x6b10023f), // cmp w17, w16
    Some(0x54000202), // b.hs keep               1.0 or over: the game's own index
    Some(0x1e270230), // fmov s16, w17
    Some(0x1e302a10), // fadd s16, s16, s16        2 x scale
    Some(0x1e2e1011), // fmov s17, #1.0
    Some(0x1e313a10), // fsub s16, s16, s17        - 1
    Some(0x1e27d011), // fmov s17, #30.0
    Some(0x1e310a10), // fmul s16, s16, s17        x 30
    Some(0x1e200211), // fcvtns w17, s16          to the nearest step
    Some(0x7100023f), // cmp w17, #0
    Some(0x1a91b3f1), // csel w17, wzr, w17, lt     clamp < 0.5 scales (0.33 / 0.4) to 0 instead of wrapping unsigned lo to 30 (0565)
    Some(0x528003d0), // mov w16, #30
    Some(0x6b10023f), // cmp w17, w16
    Some(0x1a903231), // csel w17, w17, w16, lo     at most 30 (1920x1080)
    Some(0x6b00023f), // cmp w17, w0
    Some(0x1a803231), // csel w17, w17, w0, lo      at most the game's own index: the scale only lowers the mode's size
    Some(0x2a1103e0), // mov w0, w17              the index the game stores and sizes from
    Some(0xad40c7f0), // keep: ldp q16, q17, [sp, #0x10]
    Some(0xa8c347f0), // ldp x16, x17, [sp], #0x30
    Some(0x3900aa60), // strb w0, [x19, #0x2a]     the original
];

fn render_scale(ctx: &mut StubCtx) -> Res<()> {
    ctx.site(INDEX_STORE, "60aa0039")?;
    let s = ctx.here();
    for w in WORDS {
        let w = match w {
            Some(w) => w,
            None => asm::adrp(16, ctx.here(), ctx.state)?,
        };
        ctx.emit(w);
    }
    let w = b(ctx.here(), INDEX_STORE + 4)?;
    ctx.emit(w);
    let w = b(INDEX_STORE, s)?;
    ctx.put(
        INDEX_STORE,
        &[w],
        "dynamic resolution index: the step of the host render scale below 1.0 (else the game's own)",
    );
    ctx.render_scale = 1; // it only lowers the game's size: the loader holds DM_RENDER_SCALE to 1.0 and the launcher offers the row (patch_nso.py RENDER_SCALE)
    ctx.no_step = true; // settings only: the host keeps its own pacing (display mode, the player's Frame rate)
    Ok(())
}
