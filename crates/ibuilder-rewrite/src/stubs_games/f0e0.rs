//! 0100F0E0136BE000: `MATCH_STUBS` of `dm/games/0100F0E0136BE000/patches.py`.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::b;

pub static PORT: GamePort = GamePort {
    profile: "0100F0E0136BE000",
    digest: "f4d62d38666348ef",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: frame_timing,
            find: None,
            locate: None,
        }],
    )],
};

fn frame_timing(ctx: &mut StubCtx) -> Res<()> {
    ctx.site(ctx.base + 0x74, "1f810071")?; // cmp w8, #32
    ctx.put(
        ctx.base + 0x74,
        &[0x71003d1f],
        "compare elapsed time against 15 ms",
    );
    ctx.site(ctx.base + 0x7c, "29048052")?; // mov w9, #33
    ctx.put(
        ctx.base + 0x7c,
        &[0x52800209],
        "sleep only to the 16 ms threshold",
    );

    let site = ctx.base + 0x98;
    ctx.site(site, "08850011")?; // add w8, w8, #33
    let start = ctx.here();
    for word in [
        0x52800069u32, // mov w9, #3
        0x1ac9090a,    // udiv w10, w8, w9
        0x1b09a14a,    // msub w10, w10, w9, w8
        0x7100015f,    // cmp w10, #0
        0x1a880508,    // cinc w8, w8, ne
        0x11004108,    // add w8, w8, #16
    ] {
        ctx.emit(word);
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "advance the game clock by 33 ms per two updates",
    );
    Ok(())
}
