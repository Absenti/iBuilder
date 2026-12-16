//! NARUTO SHIPPUDEN: Ultimate Ninja STORM 4 (01003F800CF5C000, and its European release 01006CF00CF60000): `MATCH_STUBS` of `dm/games/01003F800CF5C000/patches.py`: the display waits one vertical blank instead
//! of two (the content rate stays in the game object), and Scaleform's 30 fps timeline advances a full tick on a pad event.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, bl, ldrx};

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[RulePort {
        stub: enable_60_fps,
        find: None,
        locate: None,
    }],
)];

pub static PORT: GamePort = GamePort {
    profile: "01003F800CF5C000",
    digest: "fca64489cbc1d927",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

/// The European release (`01006CF00CF60000`, base 1.0.0): its `dm/games/01006CF00CF60000/patches.py` (engine-patches-next/0600) is the same file, matched by the same fingerprints.
pub static PORT_EU: GamePort = GamePort {
    profile: "01006CF00CF60000",
    digest: "fca64489cbc1d927",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

fn enable_60_fps(ctx: &mut StubCtx) -> Res<()> {
    if ctx.others.iter().any(|(_, o)| o.is_none()) {
        return Ok(()); // The matcher reports the missing function. Keep the original cadence.
    }
    let other = |ctx: &StubCtx, label: &str| {
        ctx.other(label)
            .ok_or_else(|| crate::Fail::new(format!("KeyError: '{label}'")))
    };
    let display_init = other(ctx, "display initialization")? + 0x118;
    let rate_setter = other(ctx, "rate setter")? + 0x28;
    let movie_advance = ctx.base + 0x20c;
    let pad_slot = ctx.address(other(ctx, "pad state")?, None)?;

    ctx.site(display_init, "2809c81a")?; // udiv w8, w9, w8
    ctx.site(rate_setter, "2409c81a")?; // udiv w4, w9, w8
    ctx.site(movie_advance, "000140f9")?; // ldr x0, [x8]

    // At 60 fps a 30 fps Scaleform timeline can skip the poll for a one-tick pad event. Give it one full timeline tick on input; idle updates use the elapsed time
    // supplied by the game.
    let advance = ctx.here();
    let w = asm::adrp(10, ctx.here(), pad_slot)?;
    ctx.emit(w);
    ctx.emit(ldrx(10, 10, ((pad_slot & 0xfff) / 8) as u32));
    ctx.emit(ldrx(10, 10, 0));
    ctx.emit(0xb400022a); // cbz x10, load_movie
    ctx.emit(ldrx(9, 10, 0x60 / 8)); // player 1 press and release
    ctx.emit(0xb940714b); // ldr w11, [x10, #0x70] (repeat)
    ctx.emit(0xaa0b0129); // orr x9, x9, x11
    for pad in [0xb0u32, 0x160] {
        ctx.emit(ldrx(11, 10, (pad + 0x60) / 8));
        ctx.emit(0xaa0b0129); // orr x9, x9, x11
        ctx.emit(0xb940014b | ((pad + 0x70) / 4) << 10); // ldr w11, [x10, #repeat]
        ctx.emit(0xaa0b0129); // orr x9, x9, x11
    }
    ctx.emit(0xb40000a9); // cbz x9, load_movie
    ctx.emit(0x52911129); // mov w9, #0x8889
    ctx.emit(0x72a7a109); // movk w9, #0x3d08, lsl #16 (1/30 s as a float)
    ctx.emit(0x1e270121); // fmov s1, w9
    ctx.emit(0x1e216800); // fmaxnm s0, s0, s1
    ctx.emit(ldrx(0, 8, 0)); // load_movie: original ldr x0, [x8]
    ctx.emit(0xd65f03c0); // ret

    // Keep the content rate in the game object. Only the wait for two vertical blanks becomes one, including before the wait thread starts.
    ctx.put(
        display_init,
        &[0x52800028],
        "Initialize the display wait to one vertical blank",
    );
    ctx.put(
        rate_setter,
        &[0x52800024],
        "Keep a one-blank wait when applying the content rate",
    );
    let w = bl(movie_advance, advance)?;
    ctx.put(
        movie_advance,
        &[w],
        "Advance Scaleform a full tick on a pad event",
    );
    Ok(())
}
