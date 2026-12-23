//! Paper Mario: The Thousand-Year Door (0100ECD018EBE000): `MATCH_FRAME_STEP` of `dm/games/0100ECD018EBE000/patches.py`.

use crate::Res;
use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0100ECD018EBE000",
    digest: "0a1224844dc62186",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: frame_step,
            find: Some(find_frame_step),
            locate: None,
        }],
    )],
    match_stubs: &[],
};

fn find_frame_step(_module: &mut Image, func: &Function) -> Result<Found, MatchError> {
    let ws = &func.words;
    let mut hits = Vec::new();
    for i in 1..ws.len().saturating_sub(2) {
        if ws[i - 1] == 0x91008260 // add x0, x19, #0x20
            && ws[i] == 0xbd004660 // str s0, [x19, #0x44]
            && (ws[i + 1] & 0xfc000000) == 0x94000000
            && ws[i + 2] == 0x91016260
        // add x0, x19, #0x58
        {
            hits.push((i * 4) as i64);
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Paper Mario base clock step store, found {}",
            hits.len()
        )));
    }
    Ok(Found {
        values: vec![("step_delta", vec![hits[0]]), ("orig", vec![0xbd004660])],
        others: Vec::new(),
    })
}

/// the base clock steps by the host's vsyncs
fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let st = ctx.state;
    let site = ctx.base + ctx.found_get("step_delta")?[0];
    let orig = word_hex(ctx.found_get("orig")?[0] as u32);
    ctx.site(site, &orig)?;
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    for w in [
        0xb9400211u32, // ldr w17,[x16]          target fps (float bits; 0 = off)
        0x34000111,    // cbz w17,orig (+8)
        0xb9402211,    // ldr w17,[x16,#0x20]    step in vsyncs
        0x340000d1,    // cbz w17,orig (+6)      not decided yet
        0x1e230220,    // ucvtf s0,w17           the base clock's step
        0xf9401a10,    // ldr x16,[x16,#0x30]
    ] {
        ctx.emit(w);
    }
    ctx.emit(0x8b110210); // add x16,x16,x17
    let w = asm::adrp(17, ctx.here(), st)?;
    ctx.emit(w);
    ctx.emit(0xf9001a30); // str x16,[x17,#0x30]    vsyncs stepped
    ctx.emit(0xbd004660); // orig: str s0,[x19,#0x44]; back
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "frame step: the base clock steps by the host's vsyncs (state page target fps; 0 = the game's measured step)",
    );
    Ok(())
}
