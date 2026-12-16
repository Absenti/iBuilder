//! Library Of Ruina (0100E7A019246000): `MATCH_STUBS` of `dm/games/0100E7A019246000/patches.py`.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{addi, bl, ldp_post, ldrx, movx, stp_pre};

pub static PORT: GamePort = GamePort {
    profile: "0100E7A019246000",
    digest: "8b64de058f4687a8",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: load_title_options,
            find: None,
            locate: None,
        }],
    )],
};

const TITLE_OPTIONS: &str =
    "Use initialized game options when the title controller runs before the splash ends";

fn load_title_options(ctx: &mut StubCtx) -> Res<()> {
    let (Some(manager), Some(_)) = (
        ctx.other("GlobalGameManager.get_Instance"),
        ctx.other("GlobalGameManager.SetOption"),
    ) else {
        return Ok(());
    };
    let site = ctx.base + 0xdc;
    ctx.site(site, "681240f9")?; // ldr x8,[x19,#0x20]
    let start = ctx.here();
    ctx.emit(ldrx(8, 19, 4));
    ctx.emit(0xb5000128); // cbnz x8,+0x24
    ctx.emit(stp_pre(29, 30, 31, -16));
    ctx.emit(addi(29, 31, 0, 0));
    ctx.emit(movx(0, 31));
    let w = bl(ctx.here(), manager)?;
    ctx.emit(w);
    ctx.emit(movx(8, 31));
    ctx.emit(0xb4000040); // cbz x0,+8
    ctx.emit(ldrx(8, 0, 4));
    ctx.emit(ldp_post(29, 30, 31, 16));
    ctx.emit(0xd65f03c0); // ret
    let w = bl(site, start)?;
    ctx.put(site, &[w], TITLE_OPTIONS);
    Ok(())
}
