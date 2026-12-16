//! The Elder Scrolls V: Skyrim (01000A10041EA000): `MATCH_STUBS` of `dm/games/01000A10041EA000/patches.py`: Havok's BSThread listener ignores the two startup
//! singletons' threads (file I/O and input), which can enter BSThread before the listener is installed and would leave no router for the SaveLoad thread. Two
//! implementations (v0 1.0.12.517175 and update 1.1.404.0, `functools.partial` of one stub with their frame size and offsets).

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, addi, b, cmpr, ldrx, subi};

pub static PORT: GamePort = GamePort {
    profile: "01000A10041EA000",
    digest: "4c08cd0417c9fe78",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: havok_startup_threads_v0,
                find: None,
                locate: None,
            },
            RulePort {
                stub: havok_startup_threads_1_1_404,
                find: None,
                locate: None,
            },
        ],
    )],
};

const DESCRIPTION: &str = "keep startup input and file I/O outside the Havok router table";

/// v0 (1.0.12.517175): `partial(havok_startup_threads, frame_size=0x50, file_io_ref=0x84, input_member=0x498)`
fn havok_startup_threads_v0(ctx: &mut StubCtx) -> Res<()> {
    havok_startup_threads(ctx, 0x50, 0x84, 0x498)
}

/// update 1.1.404.0: `partial(havok_startup_threads, frame_size=0x60, file_io_ref=0x88, input_member=0x490)`
fn havok_startup_threads_1_1_404(ctx: &mut StubCtx) -> Res<()> {
    havok_startup_threads(ctx, 0x60, 0x88, 0x490)
}

/// Both startup singletons normally enter BSThread before its Havok listener is installed. If both reach it late, they leave no router for the SaveLoad thread.
/// Ignore these objects in Havok's listener for both entry and exit events.
fn havok_startup_threads(
    ctx: &mut StubCtx,
    frame_size: u32,
    file_io_ref: i64,
    input_member: i64,
) -> Res<()> {
    let (Some(startup), Some(input_init)) = (
        ctx.other("game startup"),
        ctx.other("input singleton initializer"),
    ) else {
        return Ok(());
    };
    let file_io_slot = ctx.address(startup + file_io_ref, None)?;
    let input_thread = ctx.address(input_init + 0x10, None)? + input_member;
    let listener = ctx.base;
    let prologue = subi(31, 31, frame_size, 0);
    ctx.site(listener, &crate::matching::hex(&prologue.to_le_bytes()))?;
    let start = ctx.here();
    let skip = start + 4 * 13;
    ctx.emit(ldrx(8, 1, 0)); // event.thread
    let w = asm::adrp(9, ctx.here(), file_io_slot)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((file_io_slot & 0xfff) / 8) as u32)); // GOT -> file I/O singleton
    ctx.emit(addi(9, 9, 1, 1));
    ctx.emit(addi(9, 9, 0x310, 0)); // AsyncFileIOThread member at +0x1310
    ctx.emit(cmpr(8, 9));
    let w = asm::beq(ctx.here(), skip)?;
    ctx.emit(w);
    let w = asm::adrp(9, ctx.here(), input_thread)?;
    ctx.emit(w);
    ctx.emit(addi(9, 9, (input_thread & 0xfff) as u32, 0));
    ctx.emit(cmpr(8, 9));
    let w = asm::beq(ctx.here(), skip)?;
    ctx.emit(w);
    ctx.emit(prologue);
    let w = b(ctx.here(), listener + 4)?;
    ctx.emit(w);
    if ctx.here() != skip {
        return Err(crate::Fail::new("AssertionError"));
    }
    ctx.emit(0x2a1f03e0); // mov w0, wzr (continue to other listeners)
    ctx.emit(0xd65f03c0); // ret
    let w = b(listener, start)?;
    ctx.put(listener, &[w], DESCRIPTION);
    Ok(())
}
