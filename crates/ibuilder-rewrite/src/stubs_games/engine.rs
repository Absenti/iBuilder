//! The engine-wide stubs of `dm/tools/engine_patches.py`: its `MATCH_STUBS` (applied to every game's module of the named kind, `SDK_MATCH_STUBS` of `patch_nso.py`,
//! located by `nso_match.locate_stubs` with a plain line where nothing matches), and the shared rules profiles import into their own `MATCH_STUBS`.
//!
//! * REDengine 3 (The Witcher 3: Wild Hunt) clears its 256-bin luminance histogram SSBO with a compute shader and dispatches the atomic fill into the same SSBO with no
//!   `nvnCommandBufferBarrier` between them; Metal 4's concurrent compute encoder can overlap the two (GitHub issue #3048). 4.04's ClearBuffer (a standalone helper)
//!   tail-calls the game's own Barrier(0x21) wrapper; 3.7's eye adaptation (ClearBuffer and the barrier inlined) calls nvnCommandBufferBarrier(cmd, 0x21) before the fill.
//! * METAL GEAR SOLID: Peace Walker (Master Collection, Western and Japanese Program 1 profiles import it): its render thread handshake (kick_render / wait_render on two
//!   manual-clear events) is made to keep "+0x480 == 1 iff RenderThread is idle", and the kick is deferred past set_resolve.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, bl};

pub static PORT: GamePort = GamePort {
    profile: "engine_patches.py",
    digest: "04d545b3336bb419",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: redengine_histogram_clear_barrier_404,
                find: None,
            },
            RulePort {
                stub: redengine_histogram_clear_barrier_37,
                find: None,
            },
        ],
    )],
};

/// 4.04: ClearBuffer's final `ret` (+0xb8) becomes `b Barrier0x21`, a 0-arg tail-call wrapper of nvnCommandBufferBarrier(cmd, 0x21)
fn redengine_histogram_clear_barrier_404(ctx: &mut StubCtx) -> Res<()> {
    let Some(barrier) = ctx.other("barrier") else {
        return Ok(());
    };
    ctx.site(ctx.base + 0xac, "f44f43a9fe5742a9ff030191c0035fd6")?;
    ctx.site(barrier + 0x0c, "2104805200010191")?;
    ctx.site(barrier + 0x1c, "020140f9fe0741f840001fd6")?;
    let ret_off = ctx.base + 0xb8;
    let w = b(ret_off, barrier)?;
    ctx.put(
        ret_off,
        &[w],
        "REDengine 3 ClearBuffer: tail-call nvnCommandBufferBarrier(0x21) after compute clear",
    );
    Ok(())
}

/// 3.7: the fill's call (+0x6f4) goes through a trampoline that calls nvnCommandBufferBarrier(cmd, 0x21) first, with the command-buffer lookup the game uses after
/// the fill (+0x798..+0x7cc), then makes the original call with its arguments and return address
fn redengine_histogram_clear_barrier_37(ctx: &mut StubCtx) -> Res<()> {
    let base = ctx.base;
    let fill_call = base + 0x6f4;
    ctx.site(
        base + 0x6dc,
        "00555af9080040f9083540f9e1031b2ae2030032e303003200013fd6",
    )?;
    ctx.site(
        base + 0x798,
        "09e386522900a0720a5e8452096969b8290500512821aa9b096c9e52c90ea072086969f800010191",
    )?;
    ctx.site(base + 0x7c8, "2104805200013fd6")?;
    let device_state = ctx.address(base + 0x708, None)?;
    let barrier = ctx.address(base + 0x7c0, None)?;
    let start = ctx.here();

    ctx.emit(asm::stp_pre(0, 1, 31, -0x30));
    ctx.emit(asm::stp(2, 3, 31, 0x10));
    ctx.emit(asm::stp(8, 30, 31, 0x20));

    // The same current-command-buffer lookup the game uses after the fill.
    let w = asm::adrp(8, ctx.here(), device_state)?;
    ctx.emit(w);
    ctx.emit(asm::ldrx(8, 8, ((device_state & 0xFFF) / 8) as u32));
    for word in [
        0x5286E309u32, // mov w9, #0x3718
        0x72A00029,    // movk w9, #1, lsl #16
        0x52845E0A,    // mov w10, #0x22f0
        0xB8696909,    // ldr w9, [x8, x9]
        0x51000529,    // sub w9, w9, #1
        0x9BAA2128,    // umaddl x8, w9, w10, x8
        0x529E6C09,    // mov w9, #0xf360
        0x72A00EC9,    // movk w9, #0x76, lsl #16
        0xF8696908,    // ldr x8, [x8, x9]
    ] {
        ctx.emit(word);
    }
    ctx.emit(asm::addi(0, 8, 0x40, 0));
    let w = asm::adrp(8, ctx.here(), barrier)?;
    ctx.emit(w);
    ctx.emit(asm::ldrx(8, 8, ((barrier & 0xFFF) / 8) as u32));
    ctx.emit(0x52800421); // mov w1, #0x21
    ctx.emit(asm::blr(8));

    ctx.emit(asm::ldp(8, 30, 31, 0x20));
    ctx.emit(asm::ldp(2, 3, 31, 0x10));
    ctx.emit(asm::ldp_post(0, 1, 31, 0x30));
    ctx.emit(asm::br(8)); // Original fill call with its arguments and return address.
    let w = bl(fill_call, start)?;
    ctx.put(
        fill_call,
        &[w],
        "REDengine 3 histogram: wait for luminance histogram clear before dispatching fill",
    );
    Ok(())
}

/// `peace_walker_render_thread_sync_stub` (engine_patches.py), imported by both METAL GEAR SOLID: Peace Walker - Master Collection Version Program 1 profiles
/// (010099801C4FA001, 0100C6F01C4F8001) into their `MATCH_STUBS`: ctx.base is kick_render.
pub fn peace_walker_render_thread_sync_stub(ctx: &mut StubCtx) -> Res<()> {
    let wait_fn = ctx.other("wait_render");
    let render_fn = ctx.other("render_thread");
    let sig_ev = ctx.other("nn_signal_event");
    let wait_ev = ctx.other("nn_wait_event");
    let clr_ev = ctx.other("nn_clear_event");
    let (Some(wait_fn), Some(_render_fn), Some(sig_ev), Some(wait_ev), Some(clr_ev)) =
        (wait_fn, render_fn, sig_ev, wait_ev, clr_ev)
    else {
        return Ok(());
    };
    let kick = ctx.base;
    ctx.site(kick + 0x18, "01501139")?; // strb w1, [x0, #0x454]
    ctx.site(kick + 0x190, "f44f43a9")?; // ldp x20, x19, [sp, #0x30]
    ctx.site(wait_fn + 0x60, "e00313aaf44f41a9fd7bc2a8")?; // mov x0, x19; ldp x20, x19, [sp, #0x10]; ldp x29, x30, [sp], #0x20

    let begin = ctx.here();
    ctx.emit(asm::movx(20, 1)); // save do_render flag (x20 is callee-saved, dead until kick + 0x2c)
    ctx.emit(asm::ldrx(0, 19, 0x480 / 8)); // ldr x0, [x19, #0x480] (done EventType*)
    let w = bl(ctx.here(), wait_ev)?; // wait until RenderThread is idle (+0x480 == 1)
    ctx.emit(w);
    ctx.emit(asm::ldrx(0, 19, 0x480 / 8)); // ldr x0, [x19, #0x480]
    let w = bl(ctx.here(), clr_ev)?; // mark RenderThread busy (+0x480 = 0)
    ctx.emit(w);
    ctx.emit(0x39115274); // strb w20, [x19, #0x454] (original instruction while RenderThread is idle)
    let w = b(ctx.here(), kick + 0x24)?; // skip original add x0, x0, #0x470; bl SignalEvent
    ctx.emit(w);

    let end = ctx.here();
    ctx.emit(asm::ldrx(0, 23, 0x2f0 / 8)); // ldr x0, [x23, #0x2f0] (x23 == mgr + 0x180 -> kick EventType* at +0x470)
    let w = bl(ctx.here(), sig_ev)?; // wake RenderThread after set_resolve has published resolve target
    ctx.emit(w);
    ctx.emit(asm::ldp(20, 19, 31, 0x30)); // ldp x20, x19, [sp, #0x30] (original instruction)
    let w = b(ctx.here(), kick + 0x194)?;
    ctx.emit(w);

    let w = b(kick + 0x18, begin)?;
    ctx.put(
        kick + 0x18,
        &[w],
        "kick_render: wait+clear done event (+0x480) before writing frame state, defer kick (+0x470)",
    );
    let w = b(kick + 0x190, end)?;
    ctx.put(
        kick + 0x190,
        &[w],
        "kick_render: signal RenderThread (+0x470) after set_resolve",
    );
    ctx.put(
        wait_fn + 0x60,
        &[
            asm::ldp(20, 19, 31, 0x10),
            asm::ldp_post(29, 30, 31, 0x20),
            0xD65F03C0,
        ],
        "wait_render: keep done event (+0x480) signaled while RenderThread is idle",
    );
    Ok(())
}
