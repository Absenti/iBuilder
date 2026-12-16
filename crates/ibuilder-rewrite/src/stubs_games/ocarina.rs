//! The Legend of Zelda: Ocarina of Time (Switch 2, 0400486024DEC000): `MATCH_FRAME_STEP` of `dm/games/0400486024DEC000/patches.py` (engine v1.5.3): the frame ratio from the
//! host's step in ticks of 1/120 s (`FRAME_STEP_120`), the dynamic resolution, the render scale of the 3D view-size update and the screen shape stubs (`SCREEN_ASPECT`:
//! taller render targets, Vert+ projections, Layout2 panes and the HUD / menu bars of `shape_anchor.c`, a 16:9 movie viewport), found by their functions' fingerprints;
//! two implementations: v131072 (the division at +0xe4, with render scale and screen shape) and v0 (1.0.0, at +0x108, the frame ratio and the dynamic resolution only).
//! The build-ID `FRAME_STEP` of v131072 (and its `_camera_aspect` stubs) is gone upstream: v131072 takes the first rule.

use crate::Res;
use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, bl};

pub static PORT: GamePort = GamePort {
    profile: "0400486024DEC000",
    digest: "25df54c82aed114b",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[
            RulePort {
                stub: frame_step,
                find: None,
                locate: None,
            },
            RulePort {
                stub: frame_step_v0,
                find: None,
                locate: None,
            },
        ],
    )],
    match_stubs: &[],
};

/// `frame_ratio`: after the ADRP of the state page into x16; the ADRP into x17 after the first 7 words (the add has read x17 then), a B back to the site + 4 after words
/// 14 and 15. The ratio is step x base / unit, the unit the ticks a second the host counts the step in (state +0x38: 120, written by the loader for this stub; 0 divides by 60),
/// and the units stepped are counted at +0x30. Until the host has decided a step, and at fps_target 0, the division runs
const FRAME_RATIO: [u32; 15] = [
    0xb9400211, // ldr w17,[x16]          target fps (0 = off)
    0x340001f1, // cbz w17,orig (+15)
    0xb9402211, // ldr w17,[x16,#0x20]    step
    0x340001b1, // cbz w17,orig (+13)     not decided yet
    0x1e230220, // ucvtf s0,w17
    0xf9401a10, // ldr x16,[x16,#0x30]
    0x8b110210, // add x16,x16,x17
    0xf9001a30, // str x16,[x17,#0x30]    units stepped
    0x1e210808, // fmul s8,s0,s1          step x base rate
    0xb9403a30, // ldr w16,[x17,#0x38]    the step's ticks a second (0 = 60)
    0x35000050, // cbnz w16,+2
    0x52800790, // mov w16,#60
    0x1e230200, // ucvtf s0,w16
    0x1e201908, // fdiv s8,s8,s0          / the unit
    0x1e201828, // orig: fdiv s8,s1,s0
];

/// `frame_step_at`: the frame ratio at `base + at` (fdiv s8,s1,s0), then the dynamic resolution, the render scale and the screen shape
fn frame_step_at(ctx: &mut StubCtx, at: i64) -> Res<()> {
    let (st, base) = (ctx.state, ctx.base);
    let site = base + at;
    ctx.site(site, "2818201e")?; // fdiv s8,s1,s0
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    for &w in &FRAME_RATIO[..7] {
        ctx.emit(w);
    }
    let w = asm::adrp(17, ctx.here(), st)?;
    ctx.emit(w);
    for &w in &FRAME_RATIO[7..14] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    ctx.emit(FRAME_RATIO[14]); // orig: fdiv s8,s1,s0; back
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], "frame ratio: the host's step \u{d7} base rate / its unit (state +0x38: 120 = ticks of 1/120 s, else 60) instead of base rate / the game's frame rate (state page target fps; 0 = the game's ratio)");
    // takes its step in ticks of 1/120 s: the loader writes 120 at +0x38, and 40 fps (3 ticks) is offered
    ctx.add_capability("FRAME_STEP_120");
    dynamic_resolution(ctx)?;
    render_scale(ctx)?;
    screen_shape(ctx)
}

/// v131072: the division at +0xe4
pub fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    frame_step_at(ctx, 0xe4)
}

/// v0 (1.0.0, main+0x6b5900, 0x9a8 bytes): the division at +0x108 (three more globals loaded into x21, x23 and x24 before it; the same free registers)
pub fn frame_step_v0(ctx: &mut StubCtx) -> Res<()> {
    frame_step_at(ctx, 0x108)
}

/// the level function of the game's dynamic resolution, held at full resolution (state +0x40 = 0) or climbing on the load measured at each level (DM_DYNAMIC_RESOLUTION).
/// c12000da: the threshold (+0x10) is the game's at 60 fps; under a host target below 60 (state +0, a float: DM_FPS_TARGET 30) it is scaled by 60 / target (83 -> 166)
const DRS_CONTROLLER: [u32; 68] = [
    0xb9404211, 0x35000071, 0x2a1f03e0, 0xd65f03c0, // off (state +0x40 0): level 0
    0xbd401001, 0xbd400202, 0x1e202048, 0x540000ed, 0x52a84e0a, 0x1e270140, 0x1e202040, 0x5400006a,
    0x1e200821, 0x1e221821, // threshold x 60 / the target fps under 60
    0xbd400800, 0xb9417402, 0xb941a003, 0x7100005f, 0x1a9fa042, 0x528001e9, 0x6b09005f, 0x1a89d042,
    0xb9420204, 0x11000484, 0xb9020204, 0xb9420605, 0xb9420a06, 0x6b0200bf, 0x1a8617e6, 0xb9020602,
    0xb9020a06, 0x35000046, 0xb9020e1f, 0x91084207, 0x91094208, 0x710020df, 0x540003cb, 0x1e212000,
    0x540001ad, 0xb9420e0b, 0x1100056b, 0xb9020e0b, 0x7100217f, 0x540002eb, 0xbc2258e0, 0xb8225904,
    0x51000469, 0x1100044a, 0x6b09015f, 0x1a89d140, 0xd65f03c0, 0xb9020e1f, 0xbc2258e0, 0xb8225904,
    0x34000182, 0x51000449, 0xb869590a, 0x340000ea, 0x4b0a008a, 0x7109615f, 0x54000088, 0xbc6958e2,
    0x1e212040, 0x5400006a, 0x2a0903e0, 0xd65f03c0, 0x2a0203e0, 0xd65f03c0,
];

/// b3d287fe: under a host render scale below 1.0 (state +0x10, float bits in 1..0x3f7fffff) level 0, so DM_DYNAMIC_RESOLUTION=1 does not fight DM_RENDER_SCALE;
/// emitted before the controller only when the render scale function was found
const DRS_RENDER_SCALE_GUARD: [u32; 7] = [
    0xb9401211, // ldr w17,[x16,#0x10]   the host render scale's bits
    0x340000d1, // cbz w17,+6            unset: the controller
    0x52a7f002, // mov w2,#0x3f800000    1.0
    0x6b02023f, // cmp w17,w2
    0x54000062, // b.hs +3               1.0 or more, negative or NaN: the controller
    0x2a1f03e0, // mov w0,wzr            level 0
    0xd65f03c0, // ret
];

fn dynamic_resolution(ctx: &mut StubCtx) -> Res<()> {
    let st = ctx.state;
    // not both found in this build (a red line from the locator): the game's own dynamic resolution
    let (Some(site), Some(_)) = (
        ctx.other("dynamic resolution"),
        ctx.other("dynamic resolution update"),
    ) else {
        return Ok(());
    };
    ctx.site(site, "017c40bd")?; // ldr s1,[x0,#0x7c]
    let has_render_scale = ctx.other("render scale").is_some();
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    if has_render_scale {
        for w in DRS_RENDER_SCALE_GUARD {
            ctx.emit(w);
        }
    }
    for w in DRS_CONTROLLER {
        ctx.emit(w);
    }
    let w = b(site, start)?;
    let why = if has_render_scale {
        "dynamic resolution level: 0 (full resolution) also under a render scale below 1.0, or with state +0x40 (DM_DYNAMIC_RESOLUTION) a climb on the load measured at each level"
    } else {
        "dynamic resolution level: 0 (full resolution), or with state +0x40 (DM_DYNAMIC_RESOLUTION) a climb on the load measured at each level"
    };
    ctx.put(site, &[w], why);
    ctx.add_capability("DYNAMIC_RESOLUTION");
    Ok(())
}

// ---- the render scale stubs (b3d287fe): DM_RENDER_SCALE (state +0x10) on the 3D view-size update (v131072 main+0x31d3200) ----

/// `_bcond` / `_cbz_w` of the render scale stubs (offsets inside a stub body, in bytes)
fn rs_bcond(frm: i64, to: i64, cond: u32) -> u32 {
    0x54000000 | ((((to - frm) >> 2) & 0x7ffff) as u32) << 5 | cond
}
fn rs_cbz_w(frm: i64, to: i64, rt: u32) -> u32 {
    0x34000000 | ((((to - frm) >> 2) & 0x7ffff) as u32) << 5 | rt
}

/// `render_scale_status_body`: 19 words, `state_adrp` is word 4 (ADRP x16 to the state page). At the update's answer (+0xce4, ubfx of its status byte) a host scale in
/// (0.0, 1.0) whose last stored value (state +0x290) does not match [x20+0xe5c] turns any status but 1 into 0, so that frame recomputes the 3D sizes
pub fn render_scale_status_body(state_adrp: u32) -> [u32; 19] {
    let at = |k: i64| 4 * k;
    [
        0xd3609c08, // ubfx x8,x0,#32,#8      the original
        0xa9be47f0, // stp x16,x17,[sp,#-32]!
        0xd53b4210, // mrs x16,nzcv
        0xf9000bf0, // str x16,[sp,#16]
        state_adrp, // x16 = state page
        0xb9401211, // ldr w17,[x16,#0x10]    the host scale's bits
        rs_cbz_w(at(6), at(16), 17),
        0x53177e31,                    // lsr w17,w17,#23        sign + exponent
        0x7101fe3f,                    // cmp w17,#0x7f
        rs_bcond(at(9), at(16), 0x2),  // b.hs done
        0xb9429210,                    // ldr w16,[x16,#0x290]   last scaled value stored
        0xb94e5e91,                    // ldr w17,[x20,#0xe5c]   current view scale
        0x6b11021f,                    // cmp w16,w17
        rs_bcond(at(13), at(16), 0x0), // b.eq done
        0x7100051f,                    // cmp w8,#1
        0x1a9f0108,                    // csel w8,w8,wzr,eq      keep status 1; any other -> 0
        0xf9400bf0,                    // done: ldr x16,[sp,#16]
        0xd51b4210,                    // msr nzcv,x16
        0xa8c247f0,                    // ldp x16,x17,[sp],#32
    ]
}

/// `render_scale_store_body`: 16 words, `state_adrp` is word 2. At the store (+0xd48, str s0,[x20,#0xe5c]) the game's scale times the host's below 1.0, recorded at state +0x290
pub fn render_scale_store_body(state_adrp: u32) -> [u32; 16] {
    let at = |k: i64| 4 * k;
    [
        0xadbf7ffe,                   // stp q30,q31,[sp,#-32]!
        0xa9bf47f0,                   // stp x16,x17,[sp,#-16]!
        state_adrp,                   // x16 = state page
        0xd53b4211,                   // mrs x17,nzcv
        0xbd40121e,                   // ldr s30,[x16,#0x10]    the host scale
        0x1e2023c8,                   // fcmp s30,#0.0
        rs_bcond(at(6), at(12), 0xd), // b.le original
        0x1e2e101f,                   // fmov s31,#1.0
        0x1e3f23c0,                   // fcmp s30,s31
        rs_bcond(at(9), at(12), 0xa), // b.ge original
        0x1e3e0800,                   // fmul s0,s0,s30
        0xbd029200,                   // str s0,[x16,#0x290]
        0xbd0e5e80,                   // original: str s0,[x20,#0xe5c]
        0xd51b4211,                   // msr nzcv,x17
        0xa8c147f0,                   // ldp x16,x17,[sp],#16
        0xacc17ffe,                   // ldp q30,q31,[sp],#32
    ]
}

fn render_scale(ctx: &mut StubCtx) -> Res<()> {
    // not found in this build (a red line from the locator): the game's own sizes
    let Some(f) = ctx.other("render scale") else {
        return Ok(());
    };
    let (status, store) = (f + 0xce4, f + 0xd48);
    ctx.site(status, "089c60d3")?; // ubfx x8,x0,#32,#8
    let s = ctx.here();
    for w in render_scale_status_body(asm::adrp(16, s + 4 * 4, ctx.state)?) {
        ctx.emit(w);
    }
    let w = b(ctx.here(), status + 4)?;
    ctx.emit(w);
    let w = b(status, s)?;
    ctx.put(
        status,
        &[w],
        "dynamic-resolution status: a host render scale not yet stored asks for new 3D sizes (state +0x10)",
    );
    ctx.site(store, "805e0ebd")?; // str s0,[x20,#0xe5c]
    let s = ctx.here();
    for w in render_scale_store_body(asm::adrp(16, s + 4 * 2, ctx.state)?) {
        ctx.emit(w);
    }
    let w = b(ctx.here(), store + 4)?;
    ctx.emit(w);
    let w = b(store, s)?;
    ctx.put(
        store,
        &[w],
        "final 3D view scale x the host render scale below 1.0 (1.0 = the game's own)",
    );
    ctx.render_scale = 1;
    Ok(())
}

// ---- the screen shape stubs (`screen_shape`) ----

/// `screen_shape_functions`: the other functions of the v131072 rule the screen shape needs, every one of them, or none of the stubs goes in
const SCREEN_SHAPE_FUNCTIONS: [&str; 18] = [
    "graphics init",
    "scene app init",
    "base scene defaults",
    "display mgr defaults",
    "base res read",
    "display target a",
    "display target b",
    "display target c",
    "layout ortho",
    "layout view ortho",
    "perspective proj",
    "camera update",
    "device proj",
    "layout calc matrix",
    "pane global matrix",
    "layout pane array",
    "pane constructor",
    "movie draw",
];

/// `patch_height` kinds
#[derive(Clone, Copy)]
enum Height {
    Hi32By4Over3,
    Hi32,
    W10,
    F32W8,
}

/// the little-endian word of a site's original bytes (`int.from_bytes(bytes.fromhex(orig_hex), 'little')`)
fn le_word(hex: &str) -> u32 {
    let v = u32::from_str_radix(hex, 16).expect("a site's original word");
    v.swap_bytes()
}

fn patch_height(
    ctx: &mut StubCtx,
    site: i64,
    orig_hex: &str,
    state_off: u32,
    kind: Height,
    why: &str,
) -> Res<()> {
    ctx.site(site, orig_hex)?;
    let start = ctx.here();
    ctx.emit(le_word(orig_hex));
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    ctx.emit(0xb9400210 | ((state_off / 4) << 10)); // ldr w16, [x16, #state_off]
    let body: &[u32] = match kind {
        Height::Hi32By4Over3 => &[
            0x340000b0, // cbz w16, +20
            0x531e7610, // lsl w16, w16, #2
            0x52800071, // mov w17, #3
            0x1ad10a10, // udiv w16, w16, w17
            0xb3607e08, // bfi x8, x16, #32, #32
        ],
        Height::Hi32 => &[
            0x34000050, // cbz w16, +8
            0xb3607e08, // bfi x8, x16, #32, #32
        ],
        Height::W10 => &[
            0x34000050, // cbz w16, +8
            0x2a1003ea, // mov w10, w16
        ],
        Height::F32W8 => &[
            0x34000070, // cbz w16, +12
            0x1e230200, // ucvtf s0, w16 (s0 overwritten at site+4)
            0x1e260008, // fmov w8, s0
        ],
    };
    for &w in body {
        ctx.emit(w);
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], why);
    Ok(())
}

/// the other function's start (screen_shape has checked they are all there)
fn other_of(ctx: &StubCtx, name: &str) -> i64 {
    ctx.other(name)
        .expect("screen_shape checked every function")
}

/// a stub of words after the site's original instruction: the original, ADRP x16 to the state page, the words, a B back to the site + 4
fn emit_after(
    ctx: &mut StubCtx,
    site: i64,
    orig_hex: &str,
    first: u32,
    words: &[u32],
    why: &str,
) -> Res<()> {
    ctx.site(site, orig_hex)?;
    let start = ctx.here();
    ctx.emit(first);
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    for &w in words {
        ctx.emit(w);
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], why);
    Ok(())
}

/// `screen_shape`: render sizes, projections, panes and movies agree on the output shape (state +0x48 the output height, +0x58 the aspect, +0x5c k = (16/9) / aspect,
/// +0x60 the Vert+ tolerance)
fn screen_shape(ctx: &mut StubCtx) -> Res<()> {
    if SCREEN_SHAPE_FUNCTIONS
        .iter()
        .any(|n| ctx.other(n).is_none())
    {
        return Ok(());
    }
    // All 1920x1080, 2560x1440, 1280x720, and 1080.0f height sites across InitializeGraphicsSystem, scene defaults, and display manager.
    use Height::*;
    let sites: [(&str, i64, &str, u32, Height, &str); 11] = [
        (
            "graphics init",
            0x204,
            "08b4c0f2",
            0x48,
            Hi32By4Over3,
            "swapchain height = host oh * 4 / 3",
        ),
        (
            "graphics init",
            0x3c0,
            "8886e8f2",
            0x50,
            Hi32,
            "virtual screen height = host layout height",
        ),
        (
            "scene app init",
            0x168,
            "08b4c0f2",
            0x48,
            Hi32By4Over3,
            "scene app RT height (2560x1440 -> 2560 x oh*4/3)",
        ),
        (
            "scene app init",
            0x174,
            "0887c0f2",
            0x48,
            Hi32,
            "scene app RT height (1920x1080 -> 1920 x oh)",
        ),
        (
            "base scene defaults",
            0x38c,
            "0887c0f2",
            0x48,
            Hi32,
            "base scene full height (1920x1080 -> 1920 x oh)",
        ),
        (
            "base scene defaults",
            0x39c,
            "085ac0f2",
            0x4c,
            Hi32,
            "base scene layout height (1280x720 -> 1280 x lh)",
        ),
        (
            "display mgr defaults",
            0x00c,
            "0a878052",
            0x48,
            W10,
            "display mgr table height (1080 -> oh)",
        ),
        (
            "base res read",
            0x114,
            "e890a852",
            0x48,
            F32W8,
            "base res reference height (1080.0f -> (float)oh)",
        ),
        (
            "display target a",
            0x044,
            "0887c0f2",
            0x48,
            Hi32,
            "display target height a (1920x1080 -> 1920 x oh)",
        ),
        (
            "display target b",
            0x110,
            "0887c0f2",
            0x48,
            Hi32,
            "display target height b (1920x1080 -> 1920 x oh)",
        ),
        (
            "display target c",
            0x130,
            "0887c0f2",
            0x48,
            Hi32,
            "display target height c (1920x1080 -> 1920 x oh)",
        ),
    ];
    for (key, off, orig_hex, state_off, kind, why) in sites {
        let site = other_of(ctx, key) + off;
        patch_height(ctx, site, orig_hex, state_off, kind, why)?;
    }

    // Layout2 ortho projection builder: scales the 16:9 canvas height (>= 1000 wide) by state +0x5c so UI widgets keep 1:1 pixel aspect. At +0x208 (orig ldr q6, [sp, #0xa0]),
    // x16/x17, v0..v3 and nzcv are free; stores the updated {W, H'} back to [sp, #0xa0] for both ortho blocks
    let ortho_site = other_of(ctx, "layout ortho") + 0x208;
    #[rustfmt::skip]
    let ortho: [u32; 21] = [0xb9404a11, 0x34000291, 0x52a88f51, 0x1e270222, 0x5e0404c0, 0x1e222000, 0x540001eb,
        0x5e0c04c1, 0x1e245002, 0x1e261003, 0x1e220800, 0x1e230822, 0x1e223800, 0x1e20c000,
        0x1e221002, 0x1e222000, 0x540000aa, 0xbd405e02, 0x1e220821, 0x6e0c0426, 0x3d802be6];
    emit_after(
        ctx,
        ortho_site,
        "e62bc03d",
        0x3dc02be6,
        &ortho,
        "Layout2 ortho canvas height scaled by (16/9) / aspect when screen aspect is active",
    )?; // ldr q6, [sp, #0xa0]

    // Layout view draw: the screen-space OrthoProjection at +0x398 (orig ldp s0, s1, [x0]); the 16:9 viewport height s1 (W >= 1000) scaled by state +0x5c
    let vo_site = other_of(ctx, "layout view ortho") + 0x398;
    #[rustfmt::skip]
    let vo: [u32; 17] = [0xb9404a11, 0x34000211, 0x52a88f51, 0x1e270222, 0x1e222000, 0x5400018b,
        0x1e245002, 0x1e261003, 0x1e220804, 0x1e230822, 0x1e223884, 0x1e20c084,
        0x1e221002, 0x1e222080, 0x5400006a, 0xbd405e02, 0x1e220821];
    emit_after(
        ctx,
        vo_site,
        "0004402d",
        0x2d400400,
        &vo,
        "Layout view ortho height scaled by (16/9) / aspect when screen aspect is active",
    )?; // ldp s0, s1, [x0]

    // The 3D projections (sead::PerspectiveProjection: fovy +0xa0, sin/cos/tan of fovy/2 at +0xa4..+0xac, aspect +0xb0): on a taller screen a ~16:9 projection updates the
    // object itself before the matrix is built (aspect = state +0x58; Vert+ when state +0x60 > 0: tan * k, cos, sin, 2 * atan), with a 64-entry ring of widened fovy bit
    // patterns (+0x2fc cursor, +0x300..+0x3fc) against double widening. The shared leaf helper, called by the three sites
    let proj_apply = ctx.here();
    for w in PROJ_APPLY {
        ctx.emit(w);
    }
    for (key, off, orig_hex, base, what) in [
        (
            "perspective proj",
            0x000i64,
            "0084552d",
            0u32,
            "sead::PerspectiveProjection::doUpdateMatrixImpl_ (ldp s0, s1, [x0, #0xac])",
        ),
        (
            "camera update",
            0xf6c,
            "4084552d",
            2,
            "camera update inlined projection update (main+0x33b82c, ldp s0, s1, [x2, #0xac])",
        ),
        (
            "device proj",
            0x098,
            "008c552d",
            0,
            "device projection inlined update (main+0x23b9a8, ldp s0, s3, [x0, #0xac])",
        ),
    ] {
        let site = other_of(ctx, key) + off;
        ctx.site(site, orig_hex)?;
        let start = ctx.here();
        let w = asm::adrp(16, ctx.here(), ctx.state)?;
        ctx.emit(w);
        for w in [
            0xb9404a11,
            0x340002d1,               // ldr w17, [x16, #0x48]; cbz w17, orig
            0xbd40b000 | (base << 5), // ldr s0, [P, #0xb0]
            0xbd405a01,
            0x1e212000,
            0x54000140, // ldr s1, [x16, #0x58]; fcmp s0, s1; b.eq helper
            0x5291c731,
            0x72a7fc71,
            0x1e270221, // s1 = 16/9
            0x7ea1d401, // fabd s1, s0, s1
            0x529ae151,
            0x72a78471,
            0x1e270222, // s2 = 0.01
            0x1e222020,
            0x54000128, // fcmp s1, s2; b.hi orig (also skips NaN)
            0xa9bd27e8,
            0xa9012fea,
            0xa9027bec, // stp x8,x9,[sp,#-0x30]!; stp x10,x11,[sp,#0x10]; stp x12,x30,[sp,#0x20]
            0xaa0003e8 | (base << 16), // mov x8, P
        ] {
            ctx.emit(w);
        }
        let w = bl(ctx.here(), proj_apply)?;
        ctx.emit(w);
        for w in [0xa9427bec, 0xa9412fea, 0xa8c327e8] {
            // ldp x12,x30,[sp,#0x20]; ldp x10,x11,[sp,#0x10]; ldp x8,x9,[sp],#0x30
            ctx.emit(w);
        }
        ctx.emit(le_word(orig_hex)); // orig: reload the updated tan and aspect from the object
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(site, &[w], &format!("{what}: a ~16:9 projection updates aspect and Vert+ fovy/sin/cos/tan in the object (Hor- if DM_SCREEN_FOV=off)"));
    }

    // The movie's draw: its sead::Viewport at x29 - 0x28; at +0x64 a rect taller than 16:9 becomes 16:9 about its centre (x16 / x17 and s0-s7 free)
    let movie_site = other_of(ctx, "movie draw") + 0x64;
    let movie = [
        0xb9404a11, // ldr w17, [x16, #0x48]   oh (0 = 16:9)
        0x34000271, // cbz w17, out
        0xd100a3b1, // sub x17, x29, #0x28     the viewport
        0x2d410620, // ldp s0, s1, [x17, #0x8]
        0x2d420e22, // ldp s2, s3, [x17, #0x10]
        0x1e203844, // fsub s4, s2, s0         width
        0x1e213865, // fsub s5, s3, s1         height
        0x52a7e210, // mov w16, #0x3f100000    9 / 16
        0x1e270206, // fmov s6, w16
        0x1e260886, // fmul s6, s4, s6         the 16:9 height
        0x1e2620a0, // fcmp s5, s6
        0x5400012d, // b.le out                not taller
        0x1e2638a7, // fsub s7, s5, s6
        0x52a7e010, // mov w16, #0x3f000000    0.5
        0x1e270204, // fmov s4, w16
        0x1e2408e7, // fmul s7, s7, s4         half the extra height
        0x1e272821, // fadd s1, s1, s7
        0x1e273863, // fsub s3, s3, s7
        0xbd000e21, // str s1, [x17, #0xc]
        0xbd001623, // str s3, [x17, #0x14]
    ];
    emit_after(
        ctx,
        movie_site,
        "69a241a9",
        0xa941a269,
        &movie,
        "Movie draw viewport kept 16:9 about its centre on a taller screen when screen aspect is active",
    )?; // ldp x9, x8, [x19, #0x18]

    // Layout2 pane matrix: fullscreen PicturePanes (width >= 1000, height >= 700, ~16:9) get their Y row scaled by state +0x5c
    let calc_site = other_of(ctx, "layout calc matrix") + 0x19c;
    ctx.site(calc_site, "6042883c")?; // stur q0, [x19, #0x84]
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    #[rustfmt::skip]
    let calc: [u32; 28] = [0xb9404a11, 0x34000351, 0xb940aab1, 0x53166631, 0x7100063f, 0x540002c1, 0x2d4b0ea2,
        0x52a88f51, 0x1e270224, 0x1e242040, 0x54000224, 0x52a885f1, 0x1e270224, 0x1e242060,
        0x540001a4, 0x1e245004, 0x1e261005, 0x1e240844, 0x1e250865, 0x1e253884, 0x1e20c084,
        0x52a86911, 0x1e270225, 0x1e252080, 0x5400006a, 0xbd405e02, 0x4f829000, 0x3c884260];
    for w in calc {
        ctx.emit(w);
    }
    let w = b(ctx.here(), calc_site + 4)?;
    ctx.emit(w);
    let w = b(calc_site, start)?;
    ctx.put(
        calc_site,
        &[w],
        "Layout2 fullscreen picture panes scaled by (16/9) / aspect when screen aspect is active",
    );

    // The HUD and the menu bars at the taller screen's edges (shape_anchor.c): the pane global matrix function has the new matrix in v0-v3 at +0x3b0 on both paths. At 16:9
    // skip the stack and call; otherwise save v0-v3, call shape_calc, reload v0-v3 and run the original instruction
    let site = other_of(ctx, "pane global matrix") + 0x3b0;
    ctx.site(site, "68c20091")?; // add x8,x19,#0x30
    let start = ctx.here();
    let original = start + 13 * 4;
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    ctx.emit(0xb9404a11); // ldr w17, [x16, #0x48]
    let w = 0x34000011 | ((((original - ctx.here()) / 4) as u32) << 5); // cbz w17, original
    ctx.emit(w);
    for w in [
        0xd10103ff, // sub sp,sp,#0x40
        0xad0007e0, // stp q0,q1,[sp]
        0xad010fe2, // stp q2,q3,[sp,#0x20]
        0xaa1303e0, // mov x0,x19            the pane
        0x910003e1, // mov x1,sp             its matrix (q0-q3)
        0xaa1003e2, // mov x2,x16            the state page
    ] {
        ctx.emit(w);
    }
    let w = bl(ctx.here(), original + 8)?; // shape_calc follows the original instruction and its return branch
    ctx.emit(w);
    for w in [
        0xad4007e0, // ldp q0,q1,[sp]
        0xad410fe2, // ldp q2,q3,[sp,#0x20]
        0x910103ff, // add sp,sp,#0x40
    ] {
        ctx.emit(w);
    }
    if ctx.here() != original {
        return Err(crate::Fail::new("AssertionError"));
    }
    ctx.emit(0x9100c268); // add x8,x19,#0x30      (the original)
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    for w in SHAPE_ANCHOR {
        ctx.emit(w);
    }
    let w = b(site, start)?;
    ctx.put(site, &[w], "Layout2 pane global matrix: HUD panes past the 16:9 edge region and the menu bars moved to the taller screen's edges with their subtrees (shape_anchor.c)");
    ctx.add_capability("SCREEN_ASPECT");
    Ok(())
}

/// `proj_apply`: the projection helper of the three projection sites (x8 the projection object, x16 the state page)
#[rustfmt::skip]
const PROJ_APPLY: [u32; 127] = [
    0x910ff20a, 0x5280002c, 0x885ffd49, 0x35000069, 0x8809fd4c, 0x34000069, 0xd503203f, 0x17fffffb,
    0xbd40b105, 0xbd405a00, 0xbd00b100, 0xbd406200, 0x1e202008, 0x54000ded, 0xbd40a103, 0xbd40ad04,
    0x1e202088, 0x54000d6d, 0x9110020a, 0x9120020c, 0xaa0a03eb, 0xf9400169, 0xeb08013f, 0x54000140,
    0xb40000a9, 0x9100416b, 0xeb0c017f, 0x54ffff41, 0xd100418b, 0xbd405a01, 0x1e2120a0, 0x54000ba0,
    0x1400000f, 0x2d410961, 0x1e232020, 0x54000060, 0x1e242040, 0x54000141, 0xeb0a017f, 0x54000aa0,
    0xa9ff4569, 0xa9014569, 0xeb0a017f, 0x54ffffa1, 0xf9000148, 0x2d010941, 0x1400004e, 0xeb0a017f,
    0x540000a0, 0xa9ff4569, 0xa9014569, 0xeb0a017f, 0x54ffffa1, 0xf9000148, 0x9100414b, 0xeb0c017f,
    0x54000140, 0xf9400169, 0xb4000109, 0x2d410961, 0x1e232020, 0x540007c0, 0x1e242040, 0x54000780,
    0x9100416b, 0x17fffff6, 0xbd405e01, 0x1e210880, 0xbd00ad00, 0x1e2e1001, 0x1f000402, 0x1e21c042,
    0x1e221821, 0x1e210802, 0x2d148502, 0x52904f51, 0x72a80351, 0x1e270221, 0x1e212000, 0x5400010c,
    0x528279b1, 0x72a7da91, 0x1e270221, 0x1e212000, 0x5400012c, 0x1e2703e2, 0x1400000e, 0x5281fb71,
    0x72a7f931, 0x1e270222, 0x1e3e1001, 0x1e201820, 0x14000008, 0x5281fb71, 0x72a7e931, 0x1e270222,
    0x1e2e1003, 0x1e233801, 0x1e232803, 0x1e231820, 0x1e200801, 0x529e1a31, 0x72a7b491, 0x1e270223,
    0x528370b1, 0x72b7c1d1, 0x1e270224, 0x1f011063, 0x52924bf1, 0x72a7c991, 0x1e270224, 0x1f011063,
    0x52954551, 0x72b7d551, 0x1e270224, 0x1f011063, 0x1e210863, 0x1f000063, 0x1e232842, 0x1e222842,
    0xbd00a102, 0xbd40a103, 0xbd40ad04, 0x2d011143, 0x910ff20a, 0x889ffd5f, 0xd65f03c0,
];

/// `_shape_anchor`: shape_anchor.c built with the command in its header comment (__text words)
#[rustfmt::skip]
const SHAPE_ANCHOR: [u32; 914] = [
    0xb9404848, 0x34006528, 0xbd405c40, 0x1e3e1001, 0x1e212800, 0x52a890e8, 0x1e270101, 0x1e210801,
    0x1e202028, 0x5400642d, 0xbd403822, 0x52b89008, 0x1e270100, 0x1e200840, 0x1e209003, 0x1e232000,
    0x1e23d003, 0x1e23a402, 0x54000a89, 0x52800009, 0x4ea21c40, 0xf9400c0a, 0xb400628a, 0xf940094b,
    0xb400624b, 0xb9400168, 0x51531108, 0x7125551f, 0x540061c1, 0xf9400d6c, 0xb40001ac, 0xd280000d,
    0x5293b8a8, 0x72b02388, 0x5280326e, 0x72a0200e, 0x386d698f, 0x340000ef, 0x4a0f0108, 0x1b0e7d08,
    0x910005ad, 0xf100c1bf, 0x54ffff41, 0x52800008, 0xf940814d, 0x7942794a, 0x12003d4c, 0xd10005ae,
    0x92403d4a, 0x5280160f, 0x9baf7d4a, 0xd2917470, 0xf2b745d0, 0xf2d45d10, 0xf2e5d170, 0xcb0d000d,
    0xeb0a01bf, 0x9bd07daa, 0xd345fd4a, 0x9b0fb54d, 0xfa4031c2, 0xfa4039a0, 0x1a8c014a, 0x5287a3ad,
    0x72baa0cd, 0x6b0d011f, 0x5400070d, 0x5286db8d, 0x72bb9b8d, 0x6b0d011f, 0x54000c6d, 0x5286dbad,
    0x72bb9b8d, 0x6b0d011f, 0x540010c0, 0x528c392d, 0x72bc2a2d, 0x6b0d011f, 0x54001360, 0x528efced,
    0x72afe6ed, 0x6b0d011f, 0x54002561, 0x6f00e403, 0x7100295f, 0x540017cd, 0x7100315f, 0x540020cd,
    0x7100355f, 0x540029a0, 0x7100395f, 0x54002c60, 0x7100515f, 0x54002401, 0x5280000e, 0x529e2d6f,
    0x72b246af, 0x5280002d, 0x52a88910, 0x1e270204, 0x52800030, 0x1400018d, 0x1e2c1003, 0x1e232803,
    0x1e380068, 0x5ea1b863, 0x5e21d863, 0x1e232000, 0x1a8813e9, 0x6f00e400, 0x1e201c40, 0x121e7928,
    0x7100151f, 0x54005720, 0x7100193f, 0x54fff441, 0xbd403422, 0x1e3c1003, 0x1f030821, 0xbd003421,
    0x52b77c08, 0x140002ae, 0x52929acd, 0x72b5636d, 0x6b0d011f, 0x5400028c, 0x528bfeed, 0x72b2f00d,
    0x6b0d011f, 0x54000780, 0x529cdc8d, 0x72b37e2d, 0x6b0d011f, 0x54001f01, 0x12003d4d, 0x71000dbf,
    0x54001860, 0x7100615f, 0x54001760, 0x7100195f, 0x54001e21, 0x5280000e, 0x528c6c8f, 0x72ac20af,
    0x140000fd, 0x52929aed, 0x72b5636d, 0x6b0d011f, 0x540005e0, 0x529d2e6d, 0x72b66c6d, 0x6b0d011f,
    0x54001ca1, 0x6f00e403, 0x7101455f, 0x54000d6d, 0x7101715f, 0x5400138c, 0x7101495f, 0x540028c0,
    0x7101595f, 0x54002680, 0x7101695f, 0x54001b41, 0x5280000e, 0x52800010, 0x528e48af, 0x72a993ef,
    0x140000d3, 0x5287a3cd, 0x72baa0cd, 0x6b0d011f, 0x540005c0, 0x5296f5ad, 0x72baefed, 0x6b0d011f,
    0x540019a1, 0x71003d5f, 0x54000d6d, 0x7100415f, 0x54001a00, 0x71004d5f, 0x54001a80, 0x7100515f,
    0x540018a1, 0x5280000e, 0x5291432f, 0x72b9172f, 0x140000d1, 0x6f00e403, 0x7100155f, 0x54000820,
    0x71007d5f, 0x54000720, 0x140000bb, 0x7100055f, 0x54000c20, 0x7100155f, 0x540016e1, 0x5280000e,
    0x5297940f, 0x72a31f6f, 0x528000d0, 0x5280004d, 0x52a86911, 0x1e270223, 0x4ea31c64, 0x14000123,
    0x7100155f, 0x54001581, 0x5280000e, 0x5281af0f, 0x72a28a4f, 0x528000f0, 0x528000ad, 0x6f00e403,
    0x52a89f11, 0x14000118, 0x7100115f, 0x54000a60, 0x7100155f, 0x54001401, 0x5280000e, 0x52814fef,
    0x72a33ccf, 0x5280002d, 0x52880010, 0x72a8b390, 0x1e270204, 0x52a8a190, 0x1e270203, 0x52800030,
    0x1400010a, 0x6f00e403, 0x71000d5f, 0x5400016c, 0x7100095f, 0x54000fe0, 0x71000d5f, 0x540011c1,
    0x5280000e, 0x528ed9af, 0x72af32af, 0x52800030, 0x5280004d, 0x1400008d, 0x7100115f, 0x54000120,
    0x71001d5f, 0x54001081, 0x5280000e, 0x52800010, 0x5280004d, 0x5288fecf, 0x72bca48f, 0x14000083,
    0x5280000e, 0x52800010, 0x5280002d, 0x52939c8f, 0x72aa560f, 0x1400007d, 0x7100415f, 0x54000d8d,
    0x7100455f, 0x54001ac0, 0x7101015f, 0x54001880, 0x7101455f, 0x54000e01, 0x5280000e, 0x52800010,
    0x5281488f, 0x72a14f6f, 0x14000069, 0x7100115f, 0x5400082c, 0x7100095f, 0x54001080, 0x71000d5f,
    0x54000ca1, 0x5280000e, 0x52838d0f, 0x72bb636f, 0x14000081, 0x71000d5f, 0x54000ec0, 0x7100155f,
    0x54000ba1, 0x5280000e, 0x52929d6f, 0x72a2708f, 0x14000069, 0x5280000e, 0x52856a8f, 0x72a1d00f,
    0x5280004d, 0x52880010, 0x72a89550, 0x1e270204, 0x52a8ae10, 0x14000009, 0x5280000e, 0x5285f50f,
    0x72bfd74f, 0x5280014d, 0x52a8a0f0, 0x1e270204, 0x52900010, 0x72a8a130, 0x1e270203, 0xaa0a03f0,
    0x140000ba, 0x7101755f, 0x54001620, 0x7101795f, 0x540013e0, 0x71017d5f, 0x540007e1, 0x5280000e,
    0x52800030, 0x5280010d, 0x5294f2af, 0x72b8b6af, 0x140000ac, 0x5280000e, 0x52800030, 0x5280006d,
    0x5294f2af, 0x72b8b6af, 0x14000045, 0x5280000e, 0x529640cf, 0x72a9034f, 0x52800030, 0x52a8a0ed,
    0x1e2701a4, 0x52a8afed, 0x1e2701a3, 0xaa0a03ed, 0x1400009e, 0x7100155f, 0x54000920, 0x7100195f,
    0x540004a1, 0x5280000e, 0x529dfcaf, 0x72bd73cf, 0x14000046, 0x71002d5f, 0x54000a80, 0x7100315f,
    0x540003a1, 0x5280000e, 0x5281c96f, 0x72ae532f, 0x52800030, 0x528000cd, 0x52900011, 0x72a89251,
    0x1e270224, 0x52a89911, 0x1e270223, 0x14000087, 0x5280000e, 0x5283aa6f, 0x72b2910f, 0x5280002d,
    0x6f00e404, 0x52800030, 0x14000080, 0x71002d5f, 0x54000aa0, 0x7100415f, 0x540000e1, 0x5280000e,
    0x52800010, 0x52862acf, 0x72aea62f, 0x528000ed, 0x14000006, 0x5280000d, 0x52800010, 0x5280000f,
    0x5280002e, 0x6f00e403, 0x6f00e404, 0x1400006f, 0x5280000e, 0x52800030, 0x5280006d, 0x529640cf,
    0x72a9034f, 0x14000006, 0x5280000e, 0x529110cf, 0x72b8f72f, 0x52800030, 0x5280006d, 0x52a8a0f1,
    0x1e270224, 0x52a8aff1, 0x1e270223, 0x1400005f, 0x5280000e, 0x5292f8ef, 0x72a9c82f, 0x52800030,
    0x5280016d, 0x17fffff6, 0x5280000e, 0x5283bf6f, 0x72bb836f, 0x528000b0, 0x14000005, 0x5280000e,
    0x529d658f, 0x72bd13cf, 0x52800030, 0x5280006d, 0x52a89f51, 0x1400004c, 0x5280000e, 0x5281fbcf,
    0x72ae732f, 0x52800030, 0x528000cd, 0x52900011, 0x72a89251, 0x1e270224, 0x52980011, 0x72a89b31,
    0x1e270223, 0x14000041, 0x5280000e, 0x5281970f, 0x72ae332f, 0x52800030, 0x528000cd, 0x52900011,
    0x72a89251, 0x1e270224, 0x52880011, 0x72a89a51, 0x1e270223, 0x14000035, 0x5280000e, 0x52822e2f,
    0x72ae932f, 0x52800030, 0x5280004d, 0x52900011, 0x72a89251, 0x1e270224, 0x52a872d1, 0x1e270223,
    0x1400002a, 0x5280000e, 0x5282e66f, 0x72be228f, 0x52800030, 0x5280006d, 0x14000022, 0x5280000e,
    0x52800010, 0x529b3f0f, 0x72b17dcf, 0x5280012d, 0x17ffffae, 0x5280000e, 0x52800010, 0x52906d2f,
    0x72ada5cf, 0x5280012d, 0x17ffffa8, 0x5280000e, 0x528e1e0f, 0x72b3022f, 0x14000010, 0x5280000e,
    0x52800030, 0x5280006d, 0x529640cf, 0x72a9034f, 0x1400000c, 0x5280000e, 0x52800010, 0x529581cf,
    0x72b5c00f, 0x5280012d, 0x17ffff98, 0x5280000e, 0x5290af4f, 0x72a5b8cf, 0x52800030, 0x5280008d,
    0x52a8a0f1, 0x1e270224, 0x6b0c015f, 0x1a9f31b1, 0x34000851, 0xb9403962, 0x6b0c005f, 0x1a9f05cc,
    0x3700264c, 0xb940a80c, 0x5316658c, 0x6b10019f, 0x540025c1, 0xf940116c, 0xb400258c, 0xf940156b,
    0xb400254b, 0xf86a598e, 0xb40001ae, 0xd2800002, 0x5293b8ac, 0x72b0238c, 0x52803263, 0x72a02003,
    0x386269c4, 0x340000e4, 0x4a04018c, 0x1b037d8c, 0x91000442, 0xf100c05f, 0x54ffff41, 0x5280000c,
    0x6b0f019f, 0x54002321, 0xf86a596b, 0xb40022eb, 0xb940396c, 0x5307298c, 0x6b10019f, 0x54002261,
    0x1e202088, 0x54000080, 0xbd403165, 0x1e2420a0, 0x540021c1, 0x1e202068, 0x54000080, 0xbd402d65,
    0x1e2320a0, 0x54002121, 0x7100123f, 0x540023ed, 0x7100163f, 0x54002480, 0x71001a3f, 0x54002600,
    0x71002a3f, 0x540029c1, 0xbd405802, 0x1e232040, 0x54000101, 0xbd405c03, 0x1e201002, 0x1f021022,
    0x1e242060, 0x54002b80, 0x1e222060, 0x54002b40, 0x52800151, 0x14000050, 0x6b0c015f, 0x540009a2,
    0xb940396d, 0x6b0c01bf, 0x54000941, 0xb940a80c, 0x120a0d8c, 0x52a0280d, 0x6b0d019f, 0x540008a1,
    0xf940156b, 0xb400086b, 0xf86a596a, 0xb400082a, 0xb940394b, 0x12190d6b, 0x710a017f, 0x540007a1,
    0xbd402d43, 0x52a8ae0b, 0x1e270164, 0x1e242060, 0x54000701, 0xbd403143, 0x52a8a0ea, 0x1e270144,
    0x1e242060, 0x54000661, 0x5280000a, 0x5280000b, 0x5280006d, 0xbd400023, 0x1e214065, 0x1e202068,
    0x1e234ca5, 0xbd401423, 0x1e214066, 0x1e202068, 0x1e234cc6, 0x1e2518c6, 0x52824dec, 0x72a7506c,
    0x1e270187, 0x1e2720a0, 0x6f00e405, 0x1e25ccc5, 0x1e2720a0, 0x54001b6d, 0x1e201006, 0x1f061027,
    0x52a8a0ec, 0x1e270190, 0x1f064026, 0x7100017f, 0x1e261ce6, 0x1e2418c6, 0x1e2518c6, 0xbd401030,
    0xbd401825, 0x1e3008d1, 0x1e260867, 0x2d021c31, 0x1e2508c6, 0xbd001826, 0x3400194a, 0x1e2c1012,
    0x1e320884, 0x1e303a30, 0x2d464831, 0x1f04c610, 0x1e2338e3, 0x1f04c863, 0x2d060c30, 0x1e2538c3,
    0x1f048862, 0xbd003822, 0xaa0d03f1, 0x14000002, 0x52800011, 0x71000d3f, 0x54001400, 0x7100113f,
    0x54001360, 0x528a11a9, 0x72bc75e9, 0x6b09011f, 0x5400028d, 0x528ff289, 0x72a699a9, 0x6b09011f,
    0x5400064d, 0x529e5a69, 0x72abf909, 0x6b09011f, 0x540007ac, 0x52831669, 0x72a85c89, 0x6b09011f,
    0x54000f8c, 0x528ff2a9, 0x72a699a9, 0x6b09011f, 0x54001140, 0x52896449, 0x72a6e4e9, 0x14000082,
    0x529d2e49, 0x72b66c69, 0x6b09011f, 0x5400020c, 0x528bfec9, 0x72b2f009, 0x6b09011f, 0x540006ad,
    0x529cdc69, 0x72b37e29, 0x6b09011f, 0x54000a4c, 0x528bfee9, 0x72b2f009, 0x6b09011f, 0x54000ee0,
    0x5289d609, 0x72b31489, 0x1400006f, 0x5287a3a9, 0x72baa0c9, 0x6b09011f, 0x5400062d, 0x52891429,
    0x72bbbce9, 0x6b09011f, 0x5400094c, 0x5287a3c9, 0x72baa0c9, 0x6b09011f, 0x54000d00, 0x5296f5a9,
    0x72baefe9, 0x14000049, 0x529d2909, 0x72a264c9, 0x6b09011f, 0x540005ad, 0x529e60a9, 0x72a5fb49,
    0x6b09011f, 0x5400088c, 0x529d2929, 0x72a264c9, 0x6b09011f, 0x54000ac0, 0x5288b709, 0x72a56109,
    0x14000051, 0x5284c149, 0x72adfc49, 0x6b09011f, 0x540008ec, 0x529e5a89, 0x72abf909, 0x6b09011f,
    0x54000960, 0x52977b89, 0x72adc6e9, 0x14000046, 0x5285d2c9, 0x72b019a9, 0x6b09011f, 0x540008e0,
    0x529c3629, 0x72b05b69, 0x6b09011f, 0x54000800, 0x529b17c9, 0x72b2e0a9, 0x1400003b, 0x529d2e69,
    0x72b66c69, 0x6b09011f, 0x54000720, 0x5298f469, 0x72b9d1e9, 0x6b09011f, 0x54000700, 0x52808ec9,
    0x72b9ec29, 0x14000030, 0x528a11c9, 0x72bc75e9, 0x6b09011f, 0x54000620, 0x52947ec9, 0x72be2d29,
    0x6b09011f, 0x54000540, 0x529a3a69, 0x72bf4109, 0x14000025, 0x529cdc89, 0x72b37e29, 0x6b09011f,
    0x540004c0, 0x5294afe9, 0x72b65fa9, 0x1400001e, 0x52891449, 0x72bbbce9, 0x6b09011f, 0x54000380,
    0x528c3929, 0x72bc2a29, 0x6b09011f, 0x54000360, 0x1400001e, 0x529e60c9, 0x72a5fb49, 0x6b09011f,
    0x54000260, 0x529cd7c9, 0x72a655c9, 0x1400000e, 0x52831689, 0x72a85c89, 0x6b09011f, 0x54000180,
    0x5286e129, 0x72aa6969, 0x14000007, 0x528efce9, 0x72afe6e9, 0x6b09011f, 0x54000100, 0x5284c169,
    0x72adfc49, 0x6b09011f, 0x54000101, 0x51001e28, 0x7100051f, 0x540000c8, 0x52b76808, 0x1e270101,
    0x1e212800, 0xbd003820, 0xd65f03c0, 0xbd403422, 0x52900008, 0x72a88448, 0x1e270103, 0x1e232040,
    0x5400012a, 0x1e221003, 0x52900008, 0x72b88448, 0x1e270104, 0x1e242040, 0x540000c8, 0x1e213841,
    0x14000002, 0x1e222821, 0xbd003421, 0x1e229003, 0x52b75008, 0x1e270101, 0x1f010060, 0x17ffffea,
    0xaa0d03f1, 0x17ffff44, 0x7100063f, 0x54000600, 0x71000a3f, 0x54000641, 0xbd403422, 0x1e213842,
    0x1400002d, 0xbd405c03, 0x1e242822, 0x1e242060, 0x54000061, 0xbd005c02, 0x4ea21c43, 0x1e222060,
    0x54fffb41, 0xbd403422, 0x1e3c1003, 0x1f030821, 0xbd003421, 0x52b77808, 0x17ffffd1, 0x7100315f,
    0x5290000b, 0x72b8912b, 0x1e270162, 0x52a8578b, 0x1e270164, 0x1e220c82, 0x71002d5f, 0x529c000a,
    0x72a890ca, 0x1e270144, 0x1e220c82, 0x52a8ae0a, 0x1e270144, 0x1e231883, 0x1e214024, 0x2d461825,
    0xfd400027, 0x1f071445, 0x5fa71044, 0x1e2428c2, 0x2d060825, 0x0f8390e2, 0xfd000022, 0xbd400822,
    0x1e220862, 0xbd000822, 0x17ffff13, 0xbd403422, 0x1e222822, 0xbd003422, 0x17ffff0f, 0x7100123f,
    0x1a9f17eb, 0x71002e3f, 0x1a9f17ea, 0x54ffe148, 0x5280002c, 0x1ad1218c, 0x5281230e, 0x6a0e019f,
    0x54ffdaa1, 0x7100263f, 0x54ffe061, 0xbd403022, 0x52a88f4a, 0x1e270143, 0x1e232040, 0x5400012d,
    0xbd403422, 0x1e213841, 0xbd003421, 0x52b77408, 0x17ffff9b, 0xbd005c02, 0x52800151, 0x17fffef6,
    0x52800131, 0x17fffef4,
];

#[cfg(test)]
mod tests {
    use super::*;

    // the words of dm/games/0400486024DEC000/patches.py (engine v1.5.3; unchanged since nxnative c12000da + b3d287fe), printed by the Python with an ADRP word of
    // 0x90000010; upstream's test_ocarina_drs.py runs them natively
    #[rustfmt::skip]
    const PY_STATUS: [u32; 19] = [0xd3609c08, 0xa9be47f0, 0xd53b4210, 0xf9000bf0, 0x90000010, 0xb9401211, 0x34000151, 0x53177e31, 0x7101fe3f, 0x540000e2,
        0xb9429210, 0xb94e5e91, 0x6b11021f, 0x54000060, 0x7100051f, 0x1a9f0108, 0xf9400bf0, 0xd51b4210, 0xa8c247f0];
    #[rustfmt::skip]
    const PY_STORE: [u32; 16] = [0xadbf7ffe, 0xa9bf47f0, 0x90000010, 0xd53b4211, 0xbd40121e, 0x1e2023c8, 0x540000cd, 0x1e2e101f, 0x1e3f23c0, 0x5400006a,
        0x1e3e0800, 0xbd029200, 0xbd0e5e80, 0xd51b4211, 0xa8c147f0, 0xacc17ffe];
    #[rustfmt::skip]
    const PY_GUARD: [u32; 7] = [0xb9401211, 0x340000d1, 0x52a7f002, 0x6b02023f, 0x54000062, 0x2a1f03e0, 0xd65f03c0];

    #[test]
    fn render_scale_stub_bodies_are_the_pythons() {
        assert_eq!(render_scale_status_body(0x90000010), PY_STATUS);
        assert_eq!(render_scale_store_body(0x90000010), PY_STORE);
        assert_eq!(DRS_RENDER_SCALE_GUARD, PY_GUARD);
    }

    #[test]
    fn drs_controller_keeps_its_off_prefix_and_scales_the_threshold() {
        // the off check first (state +0x40 0: level 0), then the threshold load, the target fps (state +0, a float) and the 60.0 constant of c12000da
        assert_eq!(
            DRS_CONTROLLER[..4],
            [0xb9404211, 0x35000071, 0x2a1f03e0, 0xd65f03c0]
        );
        assert_eq!(
            DRS_CONTROLLER[4..9],
            [0xbd401001, 0xbd400202, 0x1e202048, 0x540000ed, 0x52a84e0a]
        );
        assert_eq!(DRS_CONTROLLER.len(), 68);
    }

    #[test]
    fn frame_ratio_takes_its_unit_from_the_state_page() {
        // the v1.5.3 ratio: step x base / (state +0x38, else 60), the original division last
        assert_eq!(FRAME_RATIO.len(), 15);
        assert_eq!(FRAME_RATIO[9], 0xb9403a30); // ldr w16,[x17,#0x38]
        assert_eq!(FRAME_RATIO[11], 0x52800790); // mov w16,#60
        assert_eq!(FRAME_RATIO[14], 0x1e201828); // orig: fdiv s8,s1,s0
    }

    #[test]
    fn screen_shape_helpers() {
        assert_eq!(le_word("68c20091"), 0x9100c268);
        assert_eq!(SHAPE_ANCHOR.len(), 914);
        assert_eq!(SHAPE_ANCHOR[0], 0xb9404848);
        assert_eq!(PROJ_APPLY.len(), 127);
        assert_eq!(PROJ_APPLY.last(), Some(&0xd65f03c0));
    }
}
