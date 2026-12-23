//! Tomodachi Life: Living the Dream (010051F0207B2000): `MATCH_FRAME_STEP` of `dm/games/010051F0207B2000/patches.py`: the game's own frame interval controller takes
//! the host's step (its interval store feeds the update clock and the rest of the NVN present path).

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, ldrx, strx};
use ibuilder_a64::cs;

pub static PORT: GamePort = GamePort {
    profile: "010051F0207B2000",
    digest: "8e0a0f71f77a961e",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: frame_step,
            find: None,
            locate: Some(locate_interval_controller),
        }],
    )],
    match_stubs: &[],
};

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn branch_target(pc: i64, word: u32) -> Option<i64> {
    if (word & 0xff000010) != 0x54000000 {
        return None;
    }
    let mut imm = ((word >> 5) & 0x7ffff) as i64;
    if imm & (1 << 18) != 0 {
        imm -= 1 << 19;
    }
    Some(pc + imm * 4)
}

fn locate_interval_controller(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let mut matches: Vec<(i64, i64, i64)> = Vec::new();
    let entry_seq: Vec<u8> = [
        0x39416009u32,
        0xaa0103f3,
        0x7100013f,
        0xf9408c28,
        0xfa400904,
    ]
    .iter()
    .flat_map(|w| w.to_le_bytes())
    .collect();
    let apply_seq: Vec<u8> = [0x52800788u32, 0xb9402409, 0xb9004014, 0x1ad40d0a]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let tail_seq: Vec<u8> = [0xf940aa68u32, 0x3942a109, 0x6b34013f]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let scale_bytes = 0x52a84e08u32.to_le_bytes(); // mov w8, #0x42700000 (60.0f)

    for &(start, end) in &module.function_list {
        if end > text_end || end - start > 0x1000 {
            continue;
        }
        let body = &img[start as usize..end as usize];
        let Some(e_off) = find_bytes(body, &entry_seq) else {
            continue;
        };
        if e_off % 4 != 0
            || body
                .get(e_off + 4..)
                .is_some_and(|rest| find_bytes(rest, &entry_seq).is_some())
        {
            continue;
        }
        let site_off = e_off + 24;
        if site_off + 4 > body.len() {
            continue;
        }
        let b_le = rd_u32(body, e_off + 20);
        let scvtf = rd_u32(body, e_off + 24);
        if (b_le & 0xff00001f) != 0x5400000d || scvtf != 0x9e220100 {
            continue; // b.le <exit>; scvtf s0, x8
        }
        if find_bytes(
            &body[site_off..(site_off + 0x20).min(body.len())],
            &scale_bytes,
        )
        .is_none()
        {
            continue;
        }
        let Some(a_rel) = find_bytes(&body[site_off..], &apply_seq) else {
            continue;
        };
        let a_off = site_off + a_rel;
        if a_off % 4 != 0
            || body
                .get(a_off + 4..)
                .is_some_and(|rest| find_bytes(rest, &apply_seq).is_some())
        {
            continue;
        }
        let Some(t_rel) = find_bytes(&body[a_off..], &tail_seq) else {
            continue;
        };
        let t_off = a_off + t_rel;
        if t_off % 4 != 0 || t_off + 20 > body.len() {
            continue;
        }
        let b_ne = rd_u32(body, t_off + 12);
        let str_fw = rd_u32(body, t_off + 16);
        if (b_ne & 0xff00001f) != 0x54000001 || str_fw != 0xb9008a74 {
            continue; // b.ne <set_present>; str w20, [x19, #0x88]
        }
        let Some(set_target) = branch_target(start + (t_off + 12) as i64, b_ne) else {
            continue;
        };
        if !(start <= set_target && set_target <= end - 36) {
            continue;
        }
        let set_off = (set_target - start) as usize;
        let s0 = rd_u32(body, set_off);
        let s1 = rd_u32(body, set_off + 4);
        let s2 = rd_u32(body, set_off + 8);
        if s0 != 0xf9403900 || s1 != 0x3902a114 || (s2 & 0xff00001f) != 0xb4000000 {
            continue; // ldr x0, [x8, #0x70]; strb w20, [x8, #0xa8]; cbz x0, ...
        }
        let set_words = [
            rd_u32(body, set_off + 12),
            rd_u32(body, set_off + 16),
            rd_u32(body, set_off + 20),
            rd_u32(body, set_off + 24),
            rd_u32(body, set_off + 28),
            rd_u32(body, set_off + 32),
        ];
        if !set_words.contains(&0x12001e81) || !set_words.contains(&0xd63f0100) {
            continue; // and w1, w20, #0xff; blr x8
        }
        // Verify scratch registers x16/x17 are untouched between function entry and site_off.
        let insns = cs::disasm(&body[..site_off], start);
        if insns.iter().any(|insn| {
            insn.regs.as_ref().is_some_and(|(r, w)| {
                r.iter()
                    .chain(w.iter())
                    .any(|&reg| matches!(cs::reg_name(reg), "x16" | "x17" | "w16" | "w17"))
            })
        }) {
            continue;
        }
        matches.push((start, site_off as i64, a_off as i64));
    }

    if matches.len() != 1 {
        return Err(MatchError(format!(
            "{} matching interval-controller functions (need exactly one)",
            matches.len()
        )));
    }
    let (start, site_off, a_off) = matches[0];
    Ok((
        start,
        Found {
            values: vec![("site", vec![site_off]), ("apply_interval", vec![a_off])],
            others: Vec::new(),
        },
    ))
}

/// The controller measures CPU time before present. Give its interval store the host's step instead. The same store feeds the game's update clock and the rest of the
/// NVN present path. x16 and x17 are unused at site_off (verified by `locate_interval_controller`).
fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + ctx.found_get("site")?[0];
    let apply_interval = ctx.base + ctx.found_get("apply_interval")?[0];
    ctx.site(site, "0001229e")?; // scvtf s0, x8
    ctx.site(apply_interval, "88078052")?; // mov w8, #60, followed by the interval store

    let start = ctx.here();
    let w = asm::adrp(16, start, ctx.state)?;
    ctx.emit(w);
    for word in [
        0xb9400211u32, // ldr w17, [x16]          target fps
        0x340000f1,    // cbz w17, native        target is off
        0xb9402214,    // ldr w20, [x16, #0x20]   host step in 1/60 s units
        0x340000b4,    // cbz w20, native        no host step yet
        ldrx(17, 16, 0x30 / 8),
        0x8b344231,             // add x17, x17, w20, uxtw
        strx(17, 16, 0x30 / 8), // vsyncs stepped, for game-time diagnostics
    ] {
        ctx.emit(word);
    }
    let w = b(ctx.here(), apply_interval)?;
    ctx.emit(w);
    ctx.emit(0x9e220100); // native: scvtf s0, x8
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "frame interval: take the host step when active, otherwise use the native controller",
    );
    Ok(())
}
