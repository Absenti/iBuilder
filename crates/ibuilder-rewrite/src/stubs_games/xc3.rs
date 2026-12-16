//! Xenoblade Chronicles 3 (010074F013262000): `MATCH_STUBS` of `dm/games/010074F013262000/patches.py`.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::{GamePort, orig_word};
use ibuilder_a64::asm::{self, b, beq, ldrx};

pub static PORT: GamePort = GamePort {
    profile: "010074F013262000",
    digest: "c65eb8177cde2d42",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: event_completion_step,
            find: None,
            locate: None,
        }],
    )],
};

fn event_completion_step(ctx: &mut StubCtx) -> Res<()> {
    let (Some(track), Some(setter)) = (
        ctx.other("blocking event tracks"),
        ctx.other("Monolith interval setter"),
    ) else {
        return Ok(());
    };
    let interval_slot = ctx.address(setter, None)?;
    for (site, original) in [(track + 0x210, "a102271e"), (ctx.base + 0x34, "0101271e")] {
        ctx.site(site, original)?;
        let stub = ctx.here();
        ctx.emit(orig_word(original));
        let w = asm::adrp(8, ctx.here(), interval_slot)?;
        ctx.emit(w);
        ctx.emit(ldrx(8, 8, ((interval_slot & 0xfff) / 8) as u32));
        ctx.emit(0xb9400108); // ldr w8, [x8]
        ctx.emit(0x7100051f); // cmp w8, #1
        let w = beq(ctx.here(), ctx.here() + 12)? | 1; // b.ne
        ctx.emit(w);
        ctx.emit(0x1e2c1002); // fmov s2, #0.5
        ctx.emit(0x1e220821); // fmul s1, s1, s2
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, stub)?;
        ctx.put(
            site,
            &[w],
            "event completion margin follows the native frame interval",
        );
    }
    ctx.fps_ready = true;
    Ok(())
}
