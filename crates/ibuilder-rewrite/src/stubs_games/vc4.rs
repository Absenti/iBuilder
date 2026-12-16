//! Valkyria Chronicles 4 (01005C600AC68000): `MATCH_FRAME_STEP` of `dm/games/01005C600AC68000/patches.py`.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, bl, ldrx};

pub static PORT: GamePort = GamePort {
    profile: "01005C600AC68000",
    digest: "448b890474f19743",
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
    let (Some(set_interval), Some(set_step), Some(write_interval)) = (
        ctx.other("interval setter"),
        ctx.other("step setter"),
        ctx.other("interval storage"),
    ) else {
        return Ok(());
    };
    let interval = ctx.address(write_interval + 0x18, Some(write_interval + 0x20))? + 0x34;
    let base_step_slot = ctx.address(set_step, Some(set_step + 8))?;
    let end = ctx.base + 0x158;
    ctx.site(end, "c0035fd6")?; // ret
    ctx.step_max = 2;

    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    for word in [0xb9402211u32, 0x35000051, 0xd65f03c0] {
        ctx.emit(word);
    }
    let w = asm::adrp(8, ctx.here(), interval)?;
    ctx.emit(w);
    for word in [
        0xb9400108u32 | ((((interval & 0xfff) / 4) as u32) << 10),
        0x51000509,
        0x7100053f,
        0x54000049,
        0xd65f03c0,
        0xf9401a09,
        0x8b314129,
        0xf9001a09,
        0x6b11011f,
        0x54000041,
        0xd65f03c0,
    ] {
        ctx.emit(word);
    }
    let w = asm::adrp(9, ctx.here(), base_step_slot)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((base_step_slot & 0xfff) / 8) as u32));
    for word in [
        0xbd400120u32,
        0x1e230221,
        0x1e230102,
        0x1e221821,
        0x1e210800,
        0xa9be7bfd,
        0x910003fd,
        0xbd0013e0,
        0x2a1103e0,
    ] {
        ctx.emit(word);
    }
    let w = bl(ctx.here(), set_interval)?;
    ctx.emit(w);
    ctx.emit(0xbd4013e0);
    let w = bl(ctx.here(), set_step)?;
    ctx.emit(w);
    for word in [0xa8c27bfdu32, 0x2a1f03e0, 0xd65f03c0] {
        ctx.emit(word);
    }
    let w = b(end, start)?;
    ctx.put(
        end,
        &[w],
        "Fenrir frame step: apply the next hold through its timing setters after presenting",
    );
    Ok(())
}
