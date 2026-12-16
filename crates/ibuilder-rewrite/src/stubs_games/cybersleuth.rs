//! Digimon Story Cyber Sleuth: Complete Edition (010014E00DB56000): `MATCH_STUBS` of `dm/games/010014E00DB56000/patches.py`.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::b;

pub static PORT: GamePort = GamePort {
    profile: "010014E00DB56000",
    digest: "b9d8da07a269aab2",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: script_rate,
            find: None,
            locate: None,
        }],
    )],
};

fn script_rate(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + 0x1c;
    ctx.site(site, "e103132a")?; // mov w1, w19
    let start = ctx.here();
    ctx.emit(0x71007a7f); // cmp w19, #30
    ctx.emit(0x52800781); // mov w1, #60
    ctx.emit(0x1a930021); // csel w1, w1, w19, eq
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], "SetFPS: select 60 for a script request of 30");
    Ok(())
}
