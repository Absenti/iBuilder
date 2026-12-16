//! Nintendo Switch Sports (0100D2F00D5C0000): `MATCH_FRAME_STEP` and `MATCH_STUBS` of `dm/games/0100D2F00D5C0000/patches.py` (its `MATCH_CUTS`, the font glyph cache
//! height, is data, in `tables.rs`): IntervalController::update takes the host's frame step (at most 2, `ctx.step_max`) and keeps the App's fixed-interval state in step;
//! BowlingSequence::update syncs its cached step rate from the framework's frame step (1.5.0: a float at +0x360; v0: an int at +0x320).

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, addi, b, ldrx, movx, strx};

pub static PORT: GamePort = GamePort {
    profile: "0100D2F00D5C0000",
    digest: "c69e9b483a8f8341",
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
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: bowling_step_sync_1_5_0,
                find: None,
                locate: None,
            },
            RulePort {
                stub: bowling_step_sync_v0,
                find: None,
                locate: None,
            },
        ],
    )],
};

/// The stub substitutes the host's frame step (state +0x20), capped at 2 (the game's own intervals; ctx.step_max = 2), counts vsyncs stepped (state +0x30), keeps
/// App->flags_4e0 bit 0 set and App->interval_4e4 equal to the chosen step (App** through AISeqSetFrameworkIntervalFrame), and jumps into the original store +
/// nvnWindowSetPresentInterval tail at +0x100. At fps_target 0 or before the host decides a step, the original controller runs unchanged.
fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let Some(app_fn) = ctx.other("app_interval") else {
        return Ok(());
    };
    let base = ctx.base;
    let site = base + 0x0c;
    let store = base + 0x100;
    let app_got = ctx.address(app_fn + 0x1c, None)?;
    ctx.step_max = 2;
    ctx.site(site, "288c40f9")?; // ldr x8, [x1, #0x118]
    ctx.site(store, "141400b9")?; // str w20, [x0, #0x14]

    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    for word in [
        0xb9400211u32, // ldr w17, [x16]           target fps (0 = off)
        0x34000271,    // cbz w17, orig (+19)
        0xb9402211,    // ldr w17, [x16, #0x20]    host step in vsyncs
        0x34000231,    // cbz w17, orig (+17)      not decided yet
        movx(19, 1),   // mov x19, x1              GameFrameworkNx*
        0x52800054,    // mov w20, #2
        0x71000a3f,    // cmp w17, #2
        0x1a949234,    // csel w20, w17, w20, ls   at most 2 (the game's own intervals)
        ldrx(17, 16, 0x30 / 8),
        0x8b344231,             // add x17, x17, w20, uxtw
        strx(17, 16, 0x30 / 8), // vsyncs stepped (host game-time diagnostics)
    ] {
        ctx.emit(word);
    }
    let w = asm::adrp(8, ctx.here(), app_got)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((app_got & 0xfff) / 8) as u32));
    ctx.emit(ldrx(8, 8, 0)); // App*
    for word in [
        0xb40000a8u32,        // cbz x8, apply (+5)
        addi(9, 8, 0x4e0, 0), // &App->flags_4e0
        0x5280002a,           // mov w10, #1
        0xb82a313f, // stset w10, [x9]          App->flags_4e0 |= 1 (atomic, no exclusive pair)
        0x39139114, // strb w20, [x8, #0x4e4]   App->interval_4e4 = step
    ] {
        ctx.emit(word);
    }
    let w = b(ctx.here(), store)?; // apply: store cur_interval, set present interval, store [fw+0x88]
    ctx.emit(w);
    ctx.emit(0xf9408c28); // orig: ldr x8, [x1, #0x118]
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "frame interval: take the host step (at most 2) and sync App interval state (state page target fps; 0 = native)",
    );
    Ok(())
}

/// 1.5.0 (v589824): BowlingSequence::update at main+0xa8b1ec (float step at +0x360)
fn bowling_step_sync_1_5_0(ctx: &mut StubCtx) -> Res<()> {
    bowling_step_sync(ctx, 0x360, "68ba43b9", true)
}

/// 1.0.0 (v0): BowlingSequence::update at main+0x925498 (int step at +0x320)
fn bowling_step_sync_v0(ctx: &mut StubCtx) -> Res<()> {
    bowling_step_sync(ctx, 0x320, "687a43b9", false)
}

/// Bowling's 4-player / Survival / Replay state-entry handlers cache a step rate in BowlingSequence, which its timers and sampling loops read directly: sync it from
/// the framework's float step (*g_frame_step, written every frame by GameFrameworkNx::procFrame) right after Sequence::update()
fn bowling_step_sync(ctx: &mut StubCtx, field_off: u32, orig_hex: &str, is_float: bool) -> Res<()> {
    let Some(proc_frame) = ctx.other("proc_frame") else {
        return Ok(());
    };
    let site = ctx.base + 0x28;
    let step_got = ctx.address(proc_frame + 0x20, Some(proc_frame + 0x2c))?;
    ctx.site(site, orig_hex)?;
    let ob = crate::matching::unhex(orig_hex);
    let orig_word = u32::from_le_bytes([ob[0], ob[1], ob[2], ob[3]]);

    let start = ctx.here();
    let w = asm::adrp(8, ctx.here(), step_got)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((step_got & 0xfff) / 8) as u32));
    ctx.emit(0xbd400100); // ldr s0, [x8]             *g_frame_step (1.0f or 2.0f)
    ctx.emit(0x1e202008); // fcmp s0, #0.0
    if is_float {
        ctx.emit(0x5400004d); // b.le skip (+2)
        ctx.emit(0xbd000260 | ((field_off / 4) << 10)); // str s0, [x19, #field_off]
    } else {
        ctx.emit(0x5400006d); // b.le skip (+3)
        ctx.emit(0x1e380008); // fcvtzs w8, s0
        ctx.emit(0xb9000268 | ((field_off / 4) << 10)); // str w8, [x19, #field_off]
    }
    ctx.emit(orig_word); // skip: original ldr w8, [x19, #0x3b8/#0x378]
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        &format!(
            "BowlingSequence::update: sync cached step at +{field_off:#x} from framework frame step"
        ),
    );
    Ok(())
}
