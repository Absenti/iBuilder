//! Tetris Effect: Connected main (0100DE501433A000): `STUBS` of `dm/games/0100DE501433A000/patches.py`.

use crate::Res;
use crate::stubs::StubCtx;
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0100DE501433A000",
    digest: "1f9c1e7bc71cfc3a",
    frame_step: &[],
    stubs: &[(
        "02e64f62153c1f009b699806197e82db",
        skip_missing_eos_delegate,
    )],
    match_frame_step: &[],
    match_stubs: &[],
};

/// The game mode looks up RedpointEOS while starting offline. Its delegate registration dereferences the result even when the subsystem is absent.
/// Leave through the original epilogue before allocating the delegate.
fn skip_missing_eos_delegate(ctx: &mut StubCtx) -> Res<()> {
    let site = 0x9E4464;
    let leave = 0x9E451C;
    ctx.site(site, "f40300aa")?; // mov x20, x0: keep the subsystem pointer
    ctx.site(leave, "fd7b43a9f50b40f9f44f42a9ff030191c0035fd6")?;

    let guard = ctx.here();
    ctx.emit(0xB5000040); // cbnz x0, .+8: keep the original registration path
    let w = b(ctx.here(), leave)?;
    ctx.emit(w);
    ctx.emit(asm::movx(20, 0));
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, guard)?;
    ctx.put(
        site,
        &[w],
        "offline startup: skip delegate registration when RedpointEOS is absent",
    );
    Ok(())
}
