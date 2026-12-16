//! Shin Megami Tensei V / J5 (0100183010F12000): `MATCH_STUBS` of `dm/games/0100183010F12000/patches.py` (image-anchored `locate` rule).

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, orig_word};
use ibuilder_a64::asm::{self, b, ldrx};

pub static PORT: GamePort = GamePort {
    profile: "0100183010F12000",
    digest: "653d128160586e6c",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: battle_substeps,
            find: None,
            locate: Some(locate_battle_update),
        }],
    )],
};

const SYSTEM_STEP: &str = "_ZN19J5IFSystemInterface10SystemStepEf";
const ADD_SUBSTEP: &str = "4a158a1a"; // cinc w10, w10, eq

const MODE_PREFIX: [u8; 8] = [0xea, 0x03, 0x00, 0x32, 0xe8, 0x00, 0x00, 0x35];
const MODE_SUFFIX: [u8; 23] = [
    0x46, 0x4f, 0x39, 0x09, 0x05, 0x00, 0x51, 0x29, 0x1d, 0x00, 0x12, 0x3f, 0x05, 0x00, 0x71, 0x04,
    0x99, 0x42, 0x7a, 0x4a, 0x15, 0x8a, 0x1a,
];
const COUNT_CHECK_0: [u8; 44] = [
    0x00, 0xe4, 0x00, 0x2f, 0xff, 0x2b, 0x38, 0xf9, 0xff, 0x63, 0x36, 0xf9, 0xf5, 0x07, 0x00, 0xf9,
    0x5f, 0x09, 0x00, 0x71, 0xe0, 0x2f, 0x38, 0xfd, 0xe0, 0x67, 0x36, 0xfd, 0xa8, 0x82, 0x50, 0x39,
    0xe8, 0x2b, 0x00, 0x29, 0xbf, 0x82, 0x10, 0x39, 0x23, 0x0a, 0x00, 0x54,
];
const COUNT_CHECK_1: [u8; 52] = [
    0x00, 0xe4, 0x00, 0x6f, 0xff, 0x2b, 0x38, 0xf9, 0xe0, 0x2f, 0x38, 0xfd, 0xff, 0x63, 0x36, 0xf9,
    0xe0, 0x67, 0x36, 0xfd, 0xc8, 0x82, 0x50, 0x39, 0x5b, 0x05, 0x00, 0x51, 0x7f, 0x07, 0x00, 0x71,
    0xe8, 0x0b, 0x00, 0xb9, 0xb6, 0x83, 0x19, 0xf8, 0xdf, 0x82, 0x10, 0x39, 0xea, 0x0f, 0x00, 0xb9,
    0xab, 0x09, 0x00, 0x54,
];

fn branch_target(word: u32, pc: i64) -> i64 {
    let mut imm = (word & 0x03ff_ffff) as i64;
    if imm & (1 << 25) != 0 {
        imm -= 1 << 26;
    }
    pc + imm * 4
}

fn locate_battle_update(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let image = module.image;
    let defs = crate::fde::defined(image);
    let Some(&(step_addr, _)) = defs.get(SYSTEM_STEP) else {
        return Err(MatchError("J5 SystemStep(float) export missing".into()));
    };
    let te = (module.text_end.max(0) as usize).min(image.len());
    let pat_len = MODE_PREFIX.len() + 1 + MODE_SUFFIX.len();
    let mut sites = Vec::new();
    let mut pos = 0usize;
    while pos + pat_len <= te {
        let Some(rel) = image[pos..te - (pat_len - MODE_PREFIX.len())]
            .windows(MODE_PREFIX.len())
            .position(|w| w == MODE_PREFIX)
        else {
            break;
        };
        let at = pos + rel;
        let mid = image[at + MODE_PREFIX.len()];
        if (mid == 0xa8 || mid == 0xc8)
            && image[at + MODE_PREFIX.len() + 1..at + pat_len] == MODE_SUFFIX
        {
            let site = (at + pat_len - 4) as i64;
            if site % 4 == 0 {
                let after = (site + 4) as usize;
                let has_count = image
                    .get(after..after + COUNT_CHECK_0.len())
                    .is_some_and(|s| s == COUNT_CHECK_0)
                    || image
                        .get(after..after + COUNT_CHECK_1.len())
                        .is_some_and(|s| s == COUNT_CHECK_1);
                if has_count {
                    let mut calls = 0usize;
                    let end = (site + 0x1a0).min(module.text_end);
                    let mut pc = site + 4;
                    while pc + 4 <= end {
                        let w = u32::from_le_bytes(
                            image[pc as usize..pc as usize + 4].try_into().unwrap(),
                        );
                        if w & 0xfc000000 == 0x94000000 && branch_target(w, pc) == step_addr {
                            calls += 1;
                        }
                        pc += 4;
                    }
                    if calls == 2 {
                        sites.push(site);
                    }
                }
            }
            pos = at + pat_len;
        } else {
            pos = at + 1;
        }
    }
    if sites.len() != 1 {
        return Err(MatchError(format!(
            "{} J5 battle substep selectors (need exactly one)",
            sites.len()
        )));
    }
    Ok((sites[0], Found::default()))
}

fn battle_substeps(ctx: &mut StubCtx) -> Res<()> {
    let Some(max_fps) = ctx.ue_cvar("t.MaxFPS") else {
        return Ok(());
    };
    let site = ctx.base;
    ctx.site(site, ADD_SUBSTEP)?;
    let start = ctx.here();
    let value_slot = max_fps + 0x10;
    ctx.emit(orig_word(ADD_SUBSTEP));
    ctx.emit(0x7100095f); // cmp w10, #2
    ctx.emit(0x54000121); // b.ne return
    let w = asm::adrp(8, ctx.here(), value_slot)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((value_slot & 0xfff) / 8) as u32));
    ctx.emit(0xb40000c8); // cbz x8, return
    ctx.emit(0xb9400108); // ldr w8, [x8]
    ctx.emit(0x52a84e09); // mov w9, #0x42700000 (60.0f)
    ctx.emit(0x6b09011f); // cmp w8, w9
    ctx.emit(0x52800029); // mov w9, #1
    ctx.emit(0x1a8a012a); // csel w10, w9, w10, eq
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "J5 battle update: one native 1/60 s step when Unreal runs at 60 FPS",
    );
    ctx.fps_ready = true;
    Ok(())
}
