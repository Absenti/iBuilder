//! Final Fantasy VII (0100A5B00BDC6000): `MATCH_STUBS` of `dm/games/0100A5B00BDC6000/patches.py`.

use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, addi, b, beq, bl, cbnzw, movx};

pub static PORT: GamePort = GamePort {
    profile: "0100A5B00BDC6000",
    digest: "8a6252480498a1b0",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: preserve_path_case,
            find: None,
            locate: None,
        }],
    )],
};

const NAME: &str = "Preserve the three mixed-case RomFS paths in BaseEngine file opens";
const MIXED_CASE_PATHS: [&[u8]; 3] = [
    b"rom://ff7/font/TBGoPro_Regular.fnt\0",
    b"rom://ff7/font/TBGoPro_Regular_0.png\0",
    b"rom://ff7/workingdir/data/png/doingSomethingIcon.png\0",
];

fn preserve_path_case(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + 0x84;
    let epilogue = ctx.base + 0xdc;
    ctx.site(site, "f5031faa")?; // mov x21, xzr
    let start = ctx.here();
    let matched = start + (4 * MIXED_CASE_PATHS.len() as i64 + 2) * 4;
    let compare = matched + 4;
    let mut literal = compare + 7 * 4;
    for path in MIXED_CASE_PATHS {
        let w = asm::adrp(10, ctx.here(), literal)?;
        ctx.emit(w);
        ctx.emit(addi(10, 10, (literal & 0xfff) as u32, 0));
        let w = bl(ctx.here(), compare)?;
        ctx.emit(w);
        let w = beq(ctx.here(), matched)?;
        ctx.emit(w);
        literal += path.len() as i64;
    }
    ctx.emit(movx(21, 31));
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    if ctx.here() != matched {
        return Err(Fail::new("AssertionError"));
    }
    let w = b(ctx.here(), epilogue)?;
    ctx.emit(w);

    if ctx.here() != compare {
        return Err(Fail::new("AssertionError"));
    }
    ctx.emit(movx(9, 19));
    let loop_pc = ctx.here();
    ctx.emit(0x3840152b); // ldrb w11, [x9], #1
    ctx.emit(0x3840154c); // ldrb w12, [x10], #1
    ctx.emit(0x6b0c017f); // cmp w11, w12
    let w = beq(ctx.here(), ctx.here() + 8)? | 1; // b.ne ret
    ctx.emit(w);
    let w = cbnzw(11, ctx.here(), loop_pc)?;
    ctx.emit(w);
    ctx.emit(0xd65f03c0); // ret

    let total_len: i64 = MIXED_CASE_PATHS.iter().map(|p| p.len() as i64).sum();
    if ctx.here() != literal - total_len {
        return Err(Fail::new("AssertionError"));
    }
    let mut strings = Vec::with_capacity(total_len as usize);
    for p in MIXED_CASE_PATHS {
        strings.extend_from_slice(p);
    }
    for chunk in strings.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        ctx.emit(u32::from_le_bytes(buf));
    }
    let w = b(site, start)?;
    ctx.put(site, &[w], NAME);
    Ok(())
}
