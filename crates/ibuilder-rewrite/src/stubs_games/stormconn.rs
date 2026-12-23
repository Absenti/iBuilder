//! NARUTO X BORUTO Ultimate Ninja STORM CONNECTIONS (0100D2D0190A4000): `MATCH_STUBS` of `dm/games/0100D2D0190A4000/patches.py`: native 60 fps (the startup rate setter
//! gets 60), the boot logo's clock kept in half ticks (its duration and skip delay compared in half ticks), and the Scaleform stage selector, which can ignore every button
//! with a 60 Hz update, run at the original 30 fps until confirm or cancel. Structurally located across updates.

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, bl, ldrx};
use std::collections::BTreeSet;

pub static PORT: GamePort = GamePort {
    profile: "0100D2D0190A4000",
    digest: "69cdb89314417906",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: enable_60_fps,
            find: None,
            locate: Some(locate_storm_connections_60fps),
        }],
    )],
};

fn u32_at(img: &[u8], off: i64) -> Option<u32> {
    let o = usize::try_from(off).ok()?;
    let bytes: [u8; 4] = img.get(o..o.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn u64_at(img: &[u8], off: i64) -> Option<u64> {
    let o = usize::try_from(off).ok()?;
    let bytes: [u8; 8] = img.get(o..o.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn signed(n: i64, bits: u32) -> i64 {
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    let w0 = u32_at(img, at)?;
    let w1 = u32_at(img, at + 4)?;
    if (w0 & 0x9f000000) != 0x90000000 || (w1 & 0xff800000) != 0x91000000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0x1f) != rd || ((w1 >> 5) & 0x1f) != rd {
        return None;
    }
    let imm = (((w0 >> 5) & 0x7ffff) << 2) | ((w0 >> 29) & 3);
    let page = (at & !0xfff) + (signed(imm as i64, 21) << 12);
    let mut off = ((w1 >> 10) & 0xfff) as i64;
    if (w1 >> 22) & 1 != 0 {
        off <<= 12;
    }
    Some(page + off)
}

fn bl_target(img: &[u8], pc: i64) -> Option<i64> {
    let w = u32_at(img, pc)?;
    let op = w & 0xfc000000;
    if op != 0x94000000 && op != 0x14000000 {
        return None;
    }
    Some(pc + signed((w & 0x3ffffff) as i64, 26) * 4)
}

fn locate_storm_connections_60fps(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();

    let fn_of = |addr: i64| -> Option<i64> {
        let i = starts.partition_point(|&s| s <= addr);
        if i == 0 {
            return None;
        }
        let s = starts[i - 1];
        (addr < module.functions[&s]).then_some(s)
    };

    let fns_with_string = |needle: &[u8]| -> Vec<i64> {
        let mut hits = BTreeSet::new();
        let mut off = 0i64;
        while off < text_end - 4 {
            if let Some(t) = adrp_add_target(img, off)
                && t != 0
                && text_end <= t
                && t < img.len() as i64 - 4
            {
                let start = t as usize;
                let lim = img.len().min(start.saturating_add(256));
                if let Some(rel) = img[start..lim].iter().position(|&b| b == 0)
                    && rel > 0
                    && img[start..start + rel]
                        .windows(needle.len())
                        .any(|w| w == needle)
                    && let Some(fn_start) = fn_of(off)
                {
                    hits.insert(fn_start);
                }
            }
            off += 4;
        }
        hits.into_iter().collect()
    };

    // 1. Stage-select enter (`base`) and vtable companion `stage update`.
    let stage_fns = fns_with_string(b"ccSceneBattleStageSelect.cpp");
    if stage_fns.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ccSceneBattleStageSelect.cpp function, found {}",
            stage_fns.len()
        )));
    }
    let enter = stage_fns[0];
    if u32_at(img, enter) != Some(0xf81e0ffe) {
        return Err(MatchError(
            "Storm Connections stage enter prologue mismatch".into(),
        ));
    }

    let ptr = (enter as u64).to_le_bytes();
    let mut vt_hits = Vec::new();
    let mut p = text_end;
    while p < img.len() as i64 - 32 {
        let pu = p as usize;
        if img.get(pu..pu + 8) == Some(&ptr[..]) {
            vt_hits.push(p);
        }
        p += 8;
    }
    if vt_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 vtable slot for stage enter, found {}",
            vt_hits.len()
        )));
    }
    let stage_update = u64_at(img, vt_hits[0] + 24)
        .ok_or_else(|| MatchError("Storm Connections stage update vtable target missing".into()))?
        as i64;
    let Some(&su_end) = module.functions.get(&stage_update) else {
        return Err(MatchError(
            "Storm Connections stage update vtable target missing".into(),
        ));
    };
    let mut tail = Vec::new();
    let mut p = (stage_update + 8).max(su_end - 48);
    while p < su_end - 20 {
        if let (Some(w_prev), Some(w0), Some(w1), Some(w2), Some(w3), Some(w4), Some(w5)) = (
            u32_at(img, p - 4),
            u32_at(img, p),
            u32_at(img, p + 4),
            u32_at(img, p + 8),
            u32_at(img, p + 12),
            u32_at(img, p + 16),
            u32_at(img, p + 20),
        ) && w0 == 0x910003e0
            && w2 == 0xa9454ff4
            && w3 == 0xf94023fe
            && w4 == 0x910183ff
            && w5 == 0xd65f03c0
            && (w_prev & 0xfc000000) == 0x94000000
            && (w1 & 0xfc000000) == 0x94000000
        {
            tail.push(p);
        }
        p += 4;
    }
    if tail.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 stage update epilogue leave site, found {}",
            tail.len()
        )));
    }
    let transition_off = tail[0] - stage_update;

    // 2. Startup rate setter call in ccFramework.cpp (`ldr w1, [x20, #0xc]; bl wrap -> setter`).
    let fw_fns: Vec<i64> = fns_with_string(b"ccFramework.cpp")
        .into_iter()
        .filter(|&s| {
            let end = module.functions[&s];
            let mut p = s;
            while p < end - 4 {
                if u32_at(img, p) == Some(0xb9400e81) {
                    return true;
                }
                p += 4;
            }
            false
        })
        .collect();
    if fw_fns.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ccFramework startup rate setter caller, found {}",
            fw_fns.len()
        )));
    }
    let startup = fw_fns[0];
    let startup_end = module.functions[&startup];
    let mut fps_offs = Vec::new();
    let mut p = startup;
    while p < startup_end - 4 {
        if u32_at(img, p) == Some(0xb9400e81) {
            fps_offs.push(p);
        }
        p += 4;
    }
    if fps_offs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 startup fps load in {startup:#x}, found {}",
            fps_offs.len()
        )));
    }
    let startup_fps_off = fps_offs[0] - startup;
    if u32_at(img, startup + 0x14) != Some(0x52800020)
        || u32_at(img, startup + 0x18) != Some(0xaa0103f4)
    {
        return Err(MatchError(
            "Storm Connections startup preamble mismatch".into(),
        ));
    }
    let mut app_hits = Vec::new();
    let mut p = startup + 0x18;
    while p < startup + 0x40 {
        if let Some(w) = u32_at(img, p)
            && (w & 0x9f00001f) == 0x90000017
        {
            app_hits.push(p);
        }
        p += 4;
    }
    if app_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Storm Connections startup app adrp, found {}",
            app_hits.len()
        )));
    }
    let app_off = app_hits[0] - startup;
    let Some(wrap) = bl_target(img, fps_offs[0] + 4) else {
        return Err(MatchError(
            "Storm Connections startup rate wrapper mismatch".into(),
        ));
    };
    if !module.functions.contains_key(&wrap) || u32_at(img, wrap) != Some(0x12001c21) {
        return Err(MatchError(
            "Storm Connections startup rate wrapper mismatch".into(),
        ));
    }
    let Some(setter) = bl_target(img, wrap + 4) else {
        return Err(MatchError("Storm Connections rate setter mismatch".into()));
    };
    let Some(&setter_end) = module.functions.get(&setter) else {
        return Err(MatchError("Storm Connections rate setter mismatch".into()));
    };
    if u32_at(img, setter) != Some(0x7100f03f) {
        return Err(MatchError("Storm Connections rate setter mismatch".into()));
    }
    let mut has_flag_store = false;
    let mut p = setter;
    while p < setter_end {
        if u32_at(img, p) == Some(0x39280801) {
            has_flag_store = true;
            break;
        }
        p += 4;
    }
    if !has_flag_store {
        return Err(MatchError(
            "Storm Connections rate setter missing +0xa02 flag store".into(),
        ));
    }

    // 3. Boot logo half-tick accumulator: unique `ldr b1, [x10, #0xa02]; ucvtf s1, s1; fdiv s0, s0, s1; fcvtzs w10, s0`.
    const PAT_LOGO: [u8; 16] = [
        0x41, 0x09, 0x68, 0x3d, 0x21, 0xd8, 0x21, 0x7e, 0x00, 0x18, 0x21, 0x1e, 0x0a, 0x00, 0x38,
        0x1e,
    ];
    let te = (text_end.max(0) as usize).min(img.len());
    let mut logo_hits = Vec::new();
    let mut pos = 0usize;
    while pos + PAT_LOGO.len() <= te {
        let Some(rel) = img[pos..te]
            .windows(PAT_LOGO.len())
            .position(|w| w == PAT_LOGO)
        else {
            break;
        };
        let idx = pos + rel;
        logo_hits.push(idx as i64);
        pos = idx + 4;
    }
    if logo_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 boot logo clock site, found {}",
            logo_hits.len()
        )));
    }
    let clock = logo_hits[0] + 12;
    let Some(logo) = fn_of(clock) else {
        return Err(MatchError(
            "boot logo clock site outside unwind function".into(),
        ));
    };
    if clock + 0x48 > module.functions[&logo] {
        return Err(MatchError(
            "boot logo clock site outside unwind function".into(),
        ));
    }
    if u32_at(img, clock + 0x10) != Some(0x6b09015f)
        || u32_at(img, clock + 0x44) != Some(0x6b09011f)
    {
        return Err(MatchError(
            "boot logo duration/skip compare mismatch".into(),
        ));
    }
    let logo_clock = clock - logo;

    Ok((
        enter,
        Found {
            values: vec![
                ("startup_fps_off", vec![startup_fps_off]),
                ("app_off", vec![app_off]),
                ("logo_clock", vec![logo_clock]),
                ("transition_off", vec![transition_off]),
            ],
            others: vec![
                ("startup", startup),
                ("boot logo", logo),
                ("stage update", stage_update),
                ("rate setter", setter),
            ],
        },
    ))
}

fn enable_60_fps(ctx: &mut StubCtx) -> Res<()> {
    let (Some(startup), Some(logo), Some(stage_update), Some(setter)) = (
        ctx.other("startup"),
        ctx.other("boot logo"),
        ctx.other("stage update"),
        ctx.other("rate setter"),
    ) else {
        return Ok(());
    };
    let startup_fps_off = ctx.found_get("startup_fps_off")?[0];
    let app_off = ctx.found_get("app_off")?[0];
    let logo_clock = ctx.found_get("logo_clock")?[0];
    let transition_offset = ctx.found_get("transition_off")?[0];
    let startup_fps = startup + startup_fps_off;

    // The splash scene rounds each elapsed half tick to zero at 60 fps. Keep half ticks in its counter and scale both the logo duration and the skip delay to match.
    let clock = logo + logo_clock;
    let cuts: [(i64, &str, u32, &str); 4] = [
        (
            startup_fps,
            "810e40b9",
            0x52800781,
            "Pass 60 fps to the startup rate setter",
        ),
        (
            clock,
            "0a00381e",
            0x1e18fc0a,
            "Accumulate logo time in half ticks",
        ),
        (
            clock + 0x10,
            "5f01096b",
            0x6b09055f,
            "Compare the logo duration in half ticks",
        ),
        (
            clock + 0x44,
            "1f01096b",
            0x6b09051f,
            "Compare the logo skip delay in half ticks",
        ),
    ];
    let enter = ctx.base;
    let leave = stage_update + transition_offset;
    ctx.site(enter, "fe0f1ef8")?; // str x30, [sp, #-0x20]!
    ctx.site(leave, "e0030091")?; // mov x0, sp, after submitting confirm or cancel
    for (off, old, _, _) in cuts {
        ctx.site(off, old)?;
    }

    // The shipped Scaleform stage selector can ignore every button with a 60 Hz update. Use the original 30 fps mode for that screen, then restore 60 on confirm or cancel.
    let app = ctx.address(startup + app_off, None)?;

    let set_rate = |ctx: &mut StubCtx, fps: u32| -> Res<()> {
        ctx.emit(asm::stp_pre(0, 30, 31, -16));
        let w = asm::adrp(0, ctx.here(), app)?;
        ctx.emit(w);
        ctx.emit(ldrx(0, 0, ((app & 0xfff) / 8) as u32));
        ctx.emit(ldrx(0, 0, 0));
        ctx.emit(0x52800001 | (fps << 5)); // mov w1, #fps
        let w = bl(ctx.here(), setter)?;
        ctx.emit(w);
        ctx.emit(asm::ldp_post(0, 30, 31, 16));
        Ok(())
    };

    let entry = ctx.here();
    set_rate(ctx, 30)?;
    ctx.emit(0xf81e0ffe); // original entry stack adjustment and LR spill
    let w = b(ctx.here(), enter + 4)?;
    ctx.emit(w);

    let resume = ctx.here();
    set_rate(ctx, 60)?;
    ctx.emit(asm::addi(0, 31, 0, 0)); // original mov x0, sp
    ctx.emit(0xd65f03c0); // ret to the stage update

    for (off, _, word, why) in cuts {
        ctx.put(off, &[word], why);
    }
    let w = b(enter, entry)?;
    ctx.put(enter, &[w], "Use 30 fps while selecting a battle stage");
    let w = bl(leave, resume)?;
    ctx.put(
        leave,
        &[w],
        "Restore 60 fps after confirming or cancelling stage selection",
    );
    Ok(())
}
