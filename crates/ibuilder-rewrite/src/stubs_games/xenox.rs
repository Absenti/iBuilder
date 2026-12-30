//! Xenoblade Chronicles X: Definitive Edition (0100453019AA8000): `MATCH_STUBS` of `dm/games/0100453019AA8000/patches.py`: the orbit camera integrates its configured angular
//! speed once per update; the stub multiplies the loaded gain by the game's own 30 Hz elapsed-time ratio. (Its `CUTS` / `MATCH_CUTS` are data, in `tables.rs`.)
//! The rule has `fps_required`: native engine frame targets stay off unless the stub installs every correction (`ctx.fps_ready`).

use crate::detect::monolith::locate_interval_setter;
use crate::matching::{Image, MatchError, adrp_of, scan_words};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, ldrx};
use ibuilder_a64::bits::{rd32, sx};

pub static PORT: GamePort = GamePort {
    profile: "0100453019AA8000",
    digest: "b1c0416faff50b21",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: camera_step,
            find: None,
            locate: Some(locate_camera_step),
        }],
    )],
};

fn bl_target(w: u32, pc: i64) -> Option<i64> {
    if (w & 0xfc00_0000) != 0x9400_0000 {
        return None;
    }
    Some(pc + (sx(w & 0x03ff_ffff, 26) << 2))
}

fn adrp_add(img: &[u8], pc: i64) -> Option<i64> {
    if pc < 0 || (pc as usize) + 8 > img.len() {
        return None;
    }
    let w0 = rd32(img, pc as usize);
    let w1 = rd32(img, pc as usize + 4);
    let (rd0, page) = adrp_of(w0, pc)?;
    if (w1 & 0xffc0_0000) != 0x9100_0000 {
        return None;
    }
    let rn1 = (w1 >> 5) & 0x1f;
    let rd1 = w1 & 0x1f;
    if rn1 != rd0 || rd1 != rd0 {
        return None;
    }
    Some(page + ((w1 >> 10) & 0xfff) as i64)
}

fn locate_camera_step(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;

    // 1. clamped task step: unique 60 / interval -> scvtf -> fdiv s9 -> bl elapsed_sec -> fadd s1, s9, s9 -> fmov s2, #30.
    let cs_sig = [
        0x5280_0789,
        0x1ac8_0d28,
        0x1e22_0108,
        0xb900_0fe8,
        0x1e28_1809,
        0xbd00_13e9,
    ];
    let cs_hits = scan_words(img, module.text_end, &cs_sig);
    let Some((cs_s, _)) = (cs_hits.len() == 1)
        .then(|| module.fn_of(cs_hits[0]))
        .flatten()
    else {
        return Err(MatchError(format!(
            "expected 1 XCX clamped task step anchor, found {}",
            cs_hits.len()
        )));
    };
    let mark = cs_hits[0];

    // Locate elapsed_sec call immediately after str s9, [sp, #0x10].
    let es_s = bl_target(rd32(img, (mark + 24) as usize), mark + 24);
    let Some(es_s) = es_s.filter(|&s| module.functions.get(&s) == Some(&(s + 32))) else {
        return Err(MatchError(
            "clamped task step does not call 32-byte elapsed seconds getter".into(),
        ));
    };
    if (
        rd32(img, (es_s + 8) as usize),
        rd32(img, (es_s + 24) as usize),
        rd32(img, (es_s + 28) as usize),
    ) != (0xf940_0108, 0x2f00_e400, 0xd65f_03c0)
    {
        return Err(MatchError("unexpected elapsed seconds body".into()));
    }
    let es_ldr = rd32(img, (es_s + 16) as usize);
    if (es_ldr & 0xffc0_03ff) != 0xbd40_0100 {
        return Err(MatchError(
            "elapsed seconds getter does not load float from [x8, #off]".into(),
        ));
    }

    // Locate interval getter call just before cmp w0, #0; mov w8, #2 in clamped task step.
    let mut getters = Vec::new();
    let mut p = cs_s.max(mark - 0x20);
    while p < mark {
        if let Some(t) = bl_target(rd32(img, p as usize), p)
            && rd32(img, (p + 4) as usize) == 0x7100_001f
            && rd32(img, (p + 8) as usize) == 0x5280_0048
        {
            getters.push(t);
        }
        p += 4;
    }
    let Some(&g_s) = (getters.len() == 1)
        .then(|| getters.first())
        .flatten()
        .filter(|&&g| module.functions.get(&g) == Some(&(g + 16)))
    else {
        return Err(MatchError(format!(
            "expected 1 16-byte interval getter call, found {}",
            getters.len()
        )));
    };
    let Some(interval_addr) = adrp_add(img, g_s).filter(|_| {
        rd32(img, (g_s + 8) as usize) == 0xb940_0100
            && rd32(img, (g_s + 12) as usize) == 0xd65f_03c0
    }) else {
        return Err(MatchError("unexpected interval getter body".into()));
    };

    // 2. interval setter: unique 32-byte function writing w0 to GOT[0] (== interval_addr) and previous to GOT[1].
    let setter_s = locate_interval_setter(module, Some(interval_addr))?;

    // 3. orbit controller: unique ldr s8, [x21, #0xb4]; mov w8, #0x37bd; movk w8, #0x3586, lsl #16 (1e-6f).
    let orb_hits = scan_words(
        img,
        module.text_end,
        &[0xbd40_b6a8, 0x5286_f7a8, 0x72a6_b0c8],
    );
    let Some((orb_s, _)) = (orb_hits.len() == 1)
        .then(|| module.fn_of(orb_hits[0]))
        .flatten()
    else {
        return Err(MatchError(format!(
            "expected 1 camera orbit controller site, found {}",
            orb_hits.len()
        )));
    };
    let site = orb_hits[0];

    Ok((
        orb_s,
        Found {
            values: vec![
                ("site_delta", vec![site - orb_s]),
                ("gain_orig", vec![rd32(img, site as usize) as i64]),
                ("elapsed_ldr_s2", vec![((es_ldr & 0xffff_ffe0) | 2) as i64]),
            ],
            others: vec![
                ("interval setter", setter_s),
                ("elapsed seconds", es_s),
                ("clamped task step", cs_s),
            ],
        },
    ))
}

/// Integrate stick-driven camera rotation with the game's elapsed frame time. The orbit controller curves each stick axis, then multiplies both angles by its configured
/// common gain. That gain was applied once per update at the original 30 fps. Scale the loaded gain, keeping the input curve, saved sensitivities and parameter table
/// unchanged. The task's own timing routine clamps elapsed seconds to [1/fps, 2/fps], with fps = 60/(interval or 2).
pub fn camera_step(ctx: &mut StubCtx) -> Res<()> {
    let (Some(setter), Some(elapsed_fn), Some(_)) = (
        ctx.other("interval setter"),
        ctx.other("elapsed seconds"),
        ctx.other("clamped task step"),
    ) else {
        return Ok(());
    };
    // the setter interleaves two ADRPs with their two loads; its first pair addresses the GOT slot pointing to the live interval, not a fixed global
    let interval = ctx.address(setter, Some(setter + 8))?;
    let elapsed = ctx.address(elapsed_fn, None)?;
    if !(interval % 8 == 0 && elapsed % 8 == 0) {
        return Err(Fail::new("AssertionError"));
    }
    let site_delta = ctx.found_get("site_delta")?[0];
    let gain_orig = ctx.found_get("gain_orig")?[0] as u32;
    let elapsed_ldr_s2 = ctx.found_get("elapsed_ldr_s2")?[0] as u32;
    let site = ctx.base + site_delta;
    ctx.site(site, &word_hex(gain_orig))?; // ldr s8,[x21,#0xb4]: common angular gain
    let start = ctx.here();
    ctx.emit(gain_orig); // the original gain load
    let w = asm::adrp(8, ctx.here(), interval)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((interval & 0xfff) / 8) as u32)); // GOT -> interval pointer
    for word in [
        0xb9400108u32, // ldr w8,[x8]
        0x7100011f,    // cmp w8,#0
        0x52800049,    // mov w9,#2
        0x1a880128,    // csel w8,w9,w8,eq
        0x52800789,    // mov w9,#60
        0x1ac80d28,    // sdiv w8,w9,w8: fps
        0x1e220101,    // scvtf s1,w8
        0x1e2e1002,    // fmov s2,#1
        0x1e211841,    // fdiv s1,s2,s1: nominal seconds
    ] {
        ctx.emit(word);
    }
    let w = asm::adrp(8, ctx.here(), elapsed)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((elapsed & 0xfff) / 8) as u32)); // frame object pointer
    for word in [
        0x1e204022u32,  // fmov s2,s1: absent frame object clamps to nominal
        0xb4000048,     // cbz x8,+8
        elapsed_ldr_s2, // ldr s2,[x8,#elapsed_off]: elapsed seconds
        0x1e212825,     // fadd s5,s1,s1: upper bound
        0x1e252040,     // fcmp s2,s5
        0x1e22cca5,     // fcsel s5,s5,s2,gt
        0x1e212040,     // fcmp s2,s1
        0x1e254c22,     // fcsel s2,s1,s5,mi
        0x1e27d001,     // fmov s1,#30
        0x1e210842,     // fmul s2,s2,s1: 30 Hz frame ratio
        0x1e220908,     // fmul s8,s8,s2: integrate angular speed
    ] {
        ctx.emit(word);
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    // x8/x9 and s1/s2/s5 are overwritten before use after this site in both reviewed bodies; the next FCMP replaces flags before a conditional use
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "camera angular integration: use the game's clamped elapsed frame time",
    );
    ctx.fps_ready = true;
    Ok(())
}
