//! Mario Kart World (0400C3F00006E000): `MATCH_FRAME_STEP` of `dm/games/0400C3F00006E000/patches.py`: the framework's frame interval comes from the host's step, at most 2 (the
//! game's own intervals); the game's 30 fps mode stays its own and is published as a step the game fixes (state +0x24). Located structurally via `nn::vi::QueryDisplayHdrStatus`.

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0400C3F00006E000",
    digest: "5e119d2e1a7b47d9",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: frame_step,
            find: None,
            locate: Some(locate_mkw_frame_interval),
        }],
    )],
    match_stubs: &[],
};

const HDR_STATUS_SYM: &str =
    "_ZN2nn2vi21QueryDisplayHdrStatusEPbPNS0_15HdrOutputFormatEPtPKNS0_7DisplayE";

fn signed(n: i64, bits: u32) -> i64 {
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn relative_disp(w: u32) -> Option<i64> {
    if w & 0x7c000000 == 0x14000000 {
        return Some(signed((w & 0x3ffffff) as i64, 26) * 4);
    }
    if w & 0xff000010 == 0x54000000 || w & 0x7e000000 == 0x34000000 {
        return Some(signed(((w >> 5) & 0x7ffff) as i64, 19) * 4);
    }
    if w & 0x7e000000 == 0x36000000 {
        return Some(signed(((w >> 5) & 0x3fff) as i64, 14) * 4);
    }
    None
}

fn rd_u32(img: &[u8], off: i64) -> u32 {
    let o = off as usize;
    u32::from_le_bytes(img[o..o + 4].try_into().unwrap())
}

fn locate_mkw_frame_interval(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let mut callers = module.callers(HDR_STATUS_SYM);
    if callers.is_empty() {
        return Err(MatchError(format!("MKW: no caller of {HDR_STATUS_SYM}")));
    }
    callers.sort_by_key(|(s, _)| *s);
    let img = module.image;
    let ldr_mode: [u8; 4] = [0x68, 0x12, 0x42, 0xb9]; // ldr w8, [x19, #0x210]
    let str_interval: [u8; 4] = [0x68, 0x16, 0x02, 0xb9]; // str w8, [x19, #0x214]
    let mov_w8_1: [u8; 4] = [0x28, 0x00, 0x80, 0x52]; // mov w8, #1
    let fixed_check: [u8; 8] = [0x09, 0x05, 0x00, 0x51, 0x3f, 0x09, 0x00, 0x71]; // sub w9, w8, #1; cmp w9, #2
    let mut matches: Vec<(i64, i64, i64)> = Vec::new();

    for (fn_start, calls) in callers {
        let fn_end = module.functions[&fn_start];
        let func = module.function(fn_start, calls);
        let targets = func.branch_targets();
        let mut site = fn_start;
        while site < fn_end - 8 {
            let s = site as usize;
            if img[s..s + 4] != ldr_mode {
                site += 4;
                continue;
            }
            let w_cbnz = rd_u32(img, site + 4);
            if (w_cbnz & 0xff00001f) != 0x35000008 {
                site += 4;
                continue; // cbnz w8, fixed_mode
            }
            let Some(disp_cbnz) = relative_disp(w_cbnz) else {
                site += 4;
                continue;
            };
            let fixed = site + 4 + disp_cbnz;
            if !(fn_start <= fixed
                && fixed <= fn_end - 12
                && img[fixed as usize..fixed as usize + 8] == fixed_check)
            {
                site += 4;
                continue;
            }
            let w_blo = rd_u32(img, fixed + 8);
            let Some(disp_blo) = relative_disp(w_blo) else {
                site += 4;
                continue;
            };
            if (w_blo & 0xff00001f) != 0x54000003 {
                site += 4;
                continue; // b.lo
            }
            let interval = fixed + 8 + disp_blo;
            if !(site < interval
                && interval <= fn_end - 4
                && img[(interval - 4) as usize..interval as usize] == mov_w8_1
                && img[interval as usize..(interval + 4) as usize] == str_interval)
            {
                site += 4;
                continue;
            }
            if targets.contains(&(site + 4)) {
                return Err(MatchError(format!(
                    "MKW: unexpected branch into site+4 at {:#x}",
                    site + 4
                )));
            }
            if !func.uses(&["x16", "x17"])?.is_empty() {
                return Err(MatchError(
                    "MKW: x16 or x17 is no longer free in frame-interval function".into(),
                ));
            }
            matches.push((fn_start, site - fn_start, interval - fn_start));
            site += 4;
        }
    }

    if matches.len() != 1 {
        return Err(MatchError(format!(
            "MKW: expected 1 frame-interval selector, found {}",
            matches.len()
        )));
    }
    let (fn_start, at, interval) = matches[0];
    Ok((
        fn_start,
        Found {
            values: vec![("at", vec![at]), ("interval", vec![interval])],
            others: Vec::new(),
        },
    ))
}

fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + ctx.found_get("at")?[0];
    let interval = ctx.base + ctx.found_get("interval")?[0];
    ctx.step_max = 2; // the stub caps the step at the game's own intervals: the host holds frames at most 2 vsyncs, or hold 3 played at 2/3 speed and the debt it paid back was lost
    ctx.site(site, "681242b9")?; // ldr w8,[x19,#0x210]
    ctx.site(interval, "681602b9")?; // str w8,[x19,#0x214]: the interval, then the frame goes on
    let start = ctx.here();
    let st = ctx.state;
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    for w in [
        0xb9400211u32, // ldr w17,[x16]          target fps (0 = off)
        0x34000211,    // cbz w17,orig (+16)
        0xb9421268,    // ldr w8,[x19,#0x210]    the game's frame mode
        0x7100091f,    // cmp w8,#2
        0x54000100,    // b.eq fixed (+8)        its 30 fps mode
        0xb900261f,    // str wzr,[x16,#0x24]    no step the game fixes
        0xb9402211,    // ldr w17,[x16,#0x20]    step in vsyncs
        0x34000151,    // cbz w17,orig (+10)     not decided yet
        0x52800048,    // mov w8,#2
        0x71000a3f,    // cmp w17,#2
        0x1a889228,    // csel w8,w17,w8,ls      at most 2
        0x14000002,    // b count (+2)
        0xb9002608,    // fixed: str w8,[x16,#0x24]   the host holds 2 vsyncs
        0xf9401a11,    // count: ldr x17,[x16,#0x30]
        0x8b284231,    // add x17,x17,w8,uxtw
        0xf9001a11,    // str x17,[x16,#0x30]    vsyncs stepped
    ] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), interval)?;
    ctx.emit(w);
    ctx.emit(0xb9421268);
    let w = b(ctx.here(), site + 4)?; // orig: ldr w8,[x19,#0x210]; back
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(site, &[w], "frame interval: the host's step, at most 2, unless the game's 30 fps mode is set (state page target fps; 0 = the game's choice by CPU time)");
    Ok(())
}
