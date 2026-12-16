//! DARK SOULS: REMASTERED (01004AB00A260000): `MATCH_STUBS` of `dm/games/01004AB00A260000/patches.py`: the FXR repeating-emitter state machine (1.0.3 main+0xaa0244,
//! 1.0.0 main+0xaa9ae4) compares its timer with the authored interval, which 30 fps content sets to half a 30 fps frame (1/60 s) or 0: at the 60 fps of its `CUTS` every
//! such emitter fires twice as often (the model-cluster renderer's 384 slots overflow during Ornstein & Smough). The four interval comparisons are floored to 1/32 s / 32 ms.
//! (Its `CUTS` are data, in `tables.rs`.)

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::b;

pub static PORT: GamePort = GamePort {
    profile: "01004AB00A260000",
    digest: "6f17f333a317fbc8",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: fxr_emitter_rate,
            find: None,
            locate: None,
        }],
    )],
};

/// Floor the four repeating-emitter interval comparisons to 1/32 s (float) or 32 ms (integer): a no-op at 30 fps, exact 30 Hz emission at 60. w9 and s2 are dead at all four
/// sites (each branches straight to the epilogue)
fn fxr_emitter_rate(ctx: &mut StubCtx) -> Res<()> {
    let em = ctx.base;
    // Float interval sites (+0xfc: node types 0x7e4/0x7e8; +0x324: node type 0x7e7): max(s1, 0.03125f); fcmp s0, s1
    for (off, label) in [(0xfc, "0x7e4/0x7e8"), (0x324, "0x7e7")] {
        let site = em + off;
        ctx.site(site, "0020211e")?; // fcmp s0, s1
        let start = ctx.here();
        ctx.emit(0x52A7A009); // mov   w9, #0x3d000000 (0.03125f = 1/32 s)
        ctx.emit(0x1E270122); // fmov  s2, w9
        ctx.emit(0x1E222020); // fcmp  s1, s2
        ctx.emit(0x1E21BC41); // fcsel s1, s2, s1, lt (preserves NaN)
        ctx.emit(0x1E212000); // fcmp  s0, s1
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            &format!(
                "FXR emitter ({label}): floor repeat interval to 1/32 s (30 Hz max at 60 fps)"
            ),
        );
    }

    // Integer ms interval sites (+0x284: 0x7f0/0x7f2 cmp w8, w21; +0x480: 0x7ef/0x7f3 cmp w8, w22): cmp w8, max(wReg, 32)
    for (off, orig_hex, cmp_imm, csel_w, label) in [
        (
            0x284,
            "1f01156b",
            0x710082BFu32,
            0x1A95B129u32,
            "0x7f0/0x7f2",
        ),
        (0x480, "1f01166b", 0x710082DF, 0x1A96B129, "0x7ef/0x7f3"),
    ] {
        let site = em + off;
        ctx.site(site, orig_hex)?; // cmp w8, w21 / w22
        let start = ctx.here();
        ctx.emit(0x52800409); // mov  w9, #32
        ctx.emit(cmp_imm); // cmp  w21/w22, #32
        ctx.emit(csel_w); // csel w9, w9, w21/w22, lt
        ctx.emit(0x6B09011F); // cmp  w8, w9
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            &format!("FXR emitter ({label}): floor repeat interval to 32 ms (30 Hz max at 60 fps)"),
        );
    }
    Ok(())
}
