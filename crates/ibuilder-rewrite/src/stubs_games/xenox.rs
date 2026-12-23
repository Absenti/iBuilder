//! Xenoblade Chronicles X: Definitive Edition (0100453019AA8000): `MATCH_STUBS` of `dm/games/0100453019AA8000/patches.py`: the orbit camera integrates its configured angular
//! speed once per update; the stub multiplies the loaded gain by the game's own 30 Hz elapsed-time ratio. (Its `CUTS` / `MATCH_CUTS` are data, in `tables.rs`.)
//! The rule has `fps_required`: native engine frame targets stay off unless the stub installs every correction (`ctx.fps_ready`).

use crate::fde::{Rel, try_got_values};
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, ldrx};
use ibuilder_a64::bits::{adrp_page, rd32, sx};
use std::collections::HashMap;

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

const RET: u32 = 0xd65f03c0;

fn bl_target(w: u32, pc: i64) -> Option<i64> {
    if (w & 0xfc00_0000) != 0x9400_0000 {
        return None;
    }
    Some(pc + (sx(w & 0x03ff_ffff, 26) << 2))
}

fn adrp(w: u32, pc: i64) -> Option<(u32, i64)> {
    if (w & 0x9f00_0000) != 0x9000_0000 {
        None
    } else {
        Some((w & 31, adrp_page(w, pc)))
    }
}

fn ldr64(w: u32) -> Option<(u32, u32, i64)> {
    if (w & 0xffc0_0000) == 0xf940_0000 {
        Some((w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) * 8) as i64))
    } else {
        None
    }
}

fn adrp_add(img: &[u8], pc: i64) -> Option<i64> {
    if pc < 0 || (pc as usize) + 8 > img.len() {
        return None;
    }
    let w0 = rd32(img, pc as usize);
    let w1 = rd32(img, pc as usize + 4);
    let (rd0, page) = adrp(w0, pc)?;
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

#[derive(Clone, PartialEq)]
enum Val {
    Page(i64),
    Address(i64),
    Read(i64),
    Input,
}

fn setter_fields(module: &Image, start: i64, relocations: &Rel) -> Result<(i64, i64), MatchError> {
    let mut values: HashMap<u32, Val> = HashMap::new();
    let mut writes: Vec<(i64, Option<Val>)> = Vec::new();
    let end = module.functions[&start];
    let mut at = start;
    while at < end {
        let word = rd32(module.image, at as usize);
        let here = at;
        at += 4;
        if let Some((d, p)) = adrp(word, here) {
            values.insert(d, Val::Page(p));
            continue;
        }
        if let Some((d, n, imm)) = ldr64(word) {
            match values.get(&n) {
                Some(Val::Page(p)) => {
                    let Some(t) = relocations.get(p + imm) else {
                        return Err(MatchError(
                            "setter GOT slot has no relative relocation".into(),
                        ));
                    };
                    values.insert(d, Val::Address(t));
                }
                _ => return Err(MatchError("setter has no GOT address".into())),
            }
            continue;
        }
        if (word & 0xffc0_0000) == 0xb940_0000 {
            match values.get(&((word >> 5) & 31)) {
                Some(Val::Address(a)) if ((word >> 10) & 0xfff) == 0 => {
                    let a = *a;
                    values.insert(word & 31, Val::Read(a));
                }
                _ => {
                    return Err(MatchError(
                        "setter does not read the interval directly".into(),
                    ));
                }
            }
            continue;
        }
        if (word & 0xffc0_0000) == 0xb900_0000 {
            let base = match values.get(&((word >> 5) & 31)) {
                Some(Val::Address(a)) if ((word >> 10) & 0xfff) == 0 => *a,
                _ => {
                    return Err(MatchError(
                        "setter does not write the interval directly".into(),
                    ));
                }
            };
            let source = if (word & 31) == 0 {
                Some(Val::Input)
            } else {
                values.get(&(word & 31)).cloned()
            };
            writes.push((base, source));
            continue;
        }
        if word == RET && here == end - 4 {
            continue;
        }
        return Err(MatchError("setter contains an unreviewed operation".into()));
    }
    if writes.len() != 2
        || writes[0].1 != Some(Val::Input)
        || writes[1].1 != Some(Val::Read(writes[0].0))
    {
        return Err(MatchError("setter does not save the old interval".into()));
    }
    let (current, previous) = (writes[0].0, writes[1].0);
    if previous != current + 4 {
        return Err(MatchError(
            "previous interval is not beside the current one".into(),
        ));
    }
    Ok((current, previous))
}

fn locate_interval_setter(
    module: &Image,
    expected_current: Option<i64>,
) -> Result<i64, MatchError> {
    let img = module.image;
    let mut fns: Vec<(i64, i64)> = module.function_list.clone();
    fns.sort_unstable_by_key(|&(s, _)| s);
    let mut cands = Vec::new();
    for (s, e) in fns {
        if e - s != 32 {
            continue;
        }
        let base = s as usize;
        if rd32(img, base + 28) == RET
            && (rd32(img, base + 16) & 0xffc0_0000) == 0xb940_0000
            && (rd32(img, base + 20) & 0xffc0_001f) == 0xb900_0000
            && (rd32(img, base + 24) & 0xffc0_0000) == 0xb900_0000
        {
            let mut adrps = 0;
            let mut ldrs = 0;
            for k in 0..4 {
                let w = rd32(img, base + k * 4);
                if adrp(w, s + (k * 4) as i64).is_some() {
                    adrps += 1;
                }
                if ldr64(w).is_some() {
                    ldrs += 1;
                }
            }
            if adrps == 2 && ldrs == 2 {
                cands.push(s);
            }
        }
    }
    let relocs = if cands.is_empty() {
        Rel::default()
    } else {
        try_got_values(img).map_err(MatchError)?
    };
    let mut hits = Vec::new();
    for s in cands {
        if let Ok((current, _)) = setter_fields(module, s, &relocs)
            && expected_current.is_none_or(|ec| current == ec)
        {
            hits.push(s);
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Monolith interval setter, found {}",
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn scan_words(img: &[u8], text_end: i64, pat: &[u32]) -> Vec<i64> {
    let mut needle = Vec::with_capacity(pat.len() * 4);
    for &w in pat {
        needle.extend_from_slice(&w.to_le_bytes());
    }
    let hi = (text_end as usize).min(img.len());
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + needle.len() <= hi {
        if let Some(rel) = img[pos..hi].windows(needle.len()).position(|w| w == needle) {
            let at = pos + rel;
            if at.is_multiple_of(4) {
                out.push(at as i64);
                pos = at + 4;
            } else {
                pos = at + (4 - (at % 4));
            }
        } else {
            break;
        }
    }
    out
}

fn locate_camera_step(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();
    let fn_of = |addr: i64| -> Option<(i64, i64)> {
        let i = starts.partition_point(|&s| s <= addr);
        if i == 0 {
            return None;
        }
        let s = starts[i - 1];
        let e = *module.functions.get(&s)?;
        (s <= addr && addr < e).then_some((s, e))
    };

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
    let Some((cs_s, _)) = (cs_hits.len() == 1).then(|| fn_of(cs_hits[0])).flatten() else {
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
    let Some((orb_s, _)) = (orb_hits.len() == 1).then(|| fn_of(orb_hits[0])).flatten() else {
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
