//! Luigi's Mansion 3 (0100DCA0064A6000): `MATCH_STUBS` of `dm/games/0100DCA0064A6000/patches.py`, the Ghost Gallery / billboard skeleton lookup crash (GitHub issue #672).
//!
//! Inside RenderManager::RenderFrame, the pass over ECS component list 0x3cd (screen-space glow/halo billboards) looks up each entity's skeleton by handle without
//! validating the handle's generation or the slot pointer (unlike 113 other skeleton handle lookups in main), and a skeleton with no bone pairs or a missing bone hash
//! falls into the matrix read with index -1. The stub validates x0 != 0, handle generation != 0 and matching table + 0xffff8 + slot * 2, slot pointer != 0 and even,
//! and bone count != 0 before resuming the binary search at `ldr w11, [x9, #0xc]`; anything invalid branches to a clean component-skip exit.
//! Both complete RenderFrame functions (1.4.0 and 1.0.0) are matched, with the handle-free function (asserting the same handle-table base).

use crate::stubs::{RulePort, StubCtx};
use crate::stubs_games::GamePort;
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b};

pub static PORT: GamePort = GamePort {
    profile: "0100DCA0064A6000",
    digest: "d2e07f5c2c96efa9",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: skeleton_guard_140,
                find: None,
                locate: None,
            },
            RulePort {
                stub: skeleton_guard_100,
                find: None,
                locate: None,
            },
        ],
    )],
};

fn bare_assert(ok: bool) -> Res<()> {
    if ok {
        Ok(())
    } else {
        Err(Fail::new("AssertionError"))
    }
}

fn cbz(is64: bool, reg: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    bare_assert((-(1 << 20)..(1 << 20)).contains(&off) && off % 4 == 0)?;
    Ok((if is64 { 0xB4000000u32 } else { 0x34000000 })
        | ((((off >> 2) & 0x7FFFF) as u32) << 5)
        | reg)
}

fn bne(frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    bare_assert((-(1 << 20)..(1 << 20)).contains(&off) && off % 4 == 0)?;
    Ok(0x54000001 | ((((off >> 2) & 0x7FFFF) as u32) << 5))
}

fn tbnz_w(reg: u32, bit: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    bare_assert((-(1 << 15)..(1 << 15)).contains(&off) && off % 4 == 0)?;
    Ok(0x37000000 | ((bit & 0x1F) << 19) | ((((off >> 2) & 0x3FFF) as u32) << 5) | reg)
}

/// Update 1.4.0 (v327680): main+0x464920..+0x478dc0 (lookup +0xda34, skip target +0xe790, index x16 at [sp, #0xf0])
fn skeleton_guard_140(ctx: &mut StubCtx) -> Res<()> {
    skeleton_guard(ctx, 0xDA34, 0xDACC, 0xDADC, "1c008012", 0xE790, 16, 0xF0)
}

/// Base 1.0.0 (v0): main+0x41a4b0..+0x42b7bc (lookup +0xc758, skip target +0xd4b0, index x23 at [sp, #0xe8])
fn skeleton_guard_100(ctx: &mut StubCtx) -> Res<()> {
    skeleton_guard(ctx, 0xC758, 0xC7F0, 0xC800, "1b008012", 0xD4B0, 23, 0xE8)
}

/// `_make_skeleton_guard(...)`'s stub
#[allow(clippy::too_many_arguments)]
fn skeleton_guard(
    ctx: &mut StubCtx,
    lookup_off: i64,
    bne_off: i64,
    not_found_off: i64,
    not_found_orig: &str,
    skip_target_off: i64,
    idx_reg: u32,
    idx_sp_off: u32,
) -> Res<()> {
    let Some(other) = ctx.other("handle free") else {
        return Ok(());
    };
    let lookup = ctx.base + lookup_off;
    let bne_site = ctx.base + bne_off;
    let not_found = ctx.base + not_found_off;
    let skip_target = ctx.base + skip_target_off;
    let table = ctx.address(lookup + 8, None)?;
    if table != ctx.address(other + 0x24, None)? {
        return Err(Fail::new(
            "handle table address disagrees with handle free routine",
        ));
    }

    ctx.site(lookup, "080040b9")?; // ldr w8, [x0]
    ctx.site(bne_site, "a1000054")?; // b.ne +0x14 (falls into matrix read with index -1)
    ctx.site(not_found, not_found_orig)?; // mov w28/w27, #-1

    let start = ctx.here();
    let skip = start + 18 * 4;
    let w = cbz(true, 0, ctx.here(), skip)?; // cbz x0, skip
    ctx.emit(w);
    ctx.emit(0xB9400008); // ldr w8, [x0]
    ctx.emit(0xD3517D0A); // ubfx x10, x8, #17, #15 (handle generation)
    let w = cbz(false, 10, ctx.here(), skip)?; // cbz w10, skip
    ctx.emit(w);
    ctx.emit(0x92404108); // and x8, x8, #0x1ffff (slot index)
    let w = asm::adrp(9, ctx.here(), table)?; // adrp x9, table
    ctx.emit(w);
    ctx.emit(asm::addi(9, 9, (table & 0xFFF) as u32, 0)); // add x9, x9, #(table & 0xfff)
    ctx.emit(0x8B08052B); // add x11, x9, x8, lsl #1
    ctx.emit(0x321D43EC); // mov w12, #0xffff8 (generation table offset)
    ctx.emit(0x786C696B); // ldrh w11, [x11, x12]
    ctx.emit(0x6B0B015F); // cmp w10, w11
    let w = bne(ctx.here(), skip)?; // b.ne skip (stale or reallocated slot)
    ctx.emit(w);
    ctx.emit(0xF8687929); // ldr x9, [x9, x8, lsl #3]
    let w = cbz(true, 9, ctx.here(), skip)?; // cbz x9, skip (null slot)
    ctx.emit(w);
    let w = tbnz_w(9, 0, ctx.here(), skip)?; // tbnz w9, #0, skip (free-list pointer)
    ctx.emit(w);
    ctx.emit(0xB940152A); // ldr w10, [x9, #0x14] (bone pair count)
    let w = cbz(false, 10, ctx.here(), skip)?; // cbz w10, skip (empty skeleton)
    ctx.emit(w);
    let w = b(ctx.here(), lookup + 0x1C)?; // resume at `ldr w11, [x9, #0xc]`
    ctx.emit(w);
    bare_assert(ctx.here() == skip)?;
    ctx.emit(asm::ldrx(idx_reg, 31, idx_sp_off / 8)); // restore component loop index clobbered in bone loop
    ctx.emit(0xD2C00036); // movz x22, #1, lsl #32 (0x100000000)
    let w = b(ctx.here(), skip_target)?; // skip component cleanly without submitting a quad
    ctx.emit(w);

    let w = b(lookup, start)?;
    ctx.put(
        lookup,
        &[w],
        "billboard skeleton lookup (#672): check handle generation, pointer and bone count",
    );
    ctx.put(
        bne_site,
        &[0x54000081],
        "billboard skeleton lookup (#672): b.ne to missing-bone skip instead of index -1",
    );
    let w = b(not_found, skip)?;
    ctx.put(
        not_found,
        &[w],
        "billboard skeleton lookup (#672): skip component cleanly when bone hash is not found",
    );
    Ok(())
}
