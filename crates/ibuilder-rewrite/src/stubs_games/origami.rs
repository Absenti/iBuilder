//! Paper Mario: The Origami King (0100A3900C3E2000): `MATCH_FRAME_STEP` of `dm/games/0100A3900C3E2000/patches.py`.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, addr, b, ldrx, strx};

pub static PORT: GamePort = GamePort {
    profile: "0100A3900C3E2000",
    digest: "da005ed4d2ef6322",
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

fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + 0xd4;
    ctx.site(site, "604600bd")?; // str s0,[x19,#0x44]
    let entry = ctx.here();
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    ctx.emit(0xb9400211); // ldr w17,[x16]
    ctx.emit(0x34000111); // cbz w17,original (+8)
    ctx.emit(0xb9402211); // ldr w17,[x16,#0x20]
    ctx.emit(0x340000d1); // cbz w17,original (+6)
    ctx.emit(0x1e230220); // ucvtf s0,w17
    ctx.emit(ldrx(16, 16, 0x30 / 8));
    ctx.emit(addr(17, 16, 17));
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    ctx.emit(strx(17, 16, 0x30 / 8));
    ctx.emit(0xbd004660); // original: str s0,[x19,#0x44]
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, entry)?;
    ctx.put(
        site,
        &[w],
        "frame step: advance the base clock by the host's vsyncs",
    );
    Ok(())
}
