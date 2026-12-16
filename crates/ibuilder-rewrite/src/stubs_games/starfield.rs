//! 04008C6024BB4000: `MATCH_STUBS` of `dm/games/04008C6024BB4000/patches.py` (fingerprinted rule with `find`).

use crate::Res;
use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::b;

pub static PORT: GamePort = GamePort {
    profile: "04008C6024BB4000",
    digest: "71fe2f3a8edd7513",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: performance_default,
            find: Some(find_default_stores),
            locate: None,
        }],
    )],
};

const DEFAULT_STORES: [i64; 2] = [0x6cc, 0x760];
const SETTING: &[u8] = b"uVisualFidelity:Display\0";

fn adrp_page(w: u32, pc: i64) -> Option<i64> {
    if w & 0x9f000000 != 0x90000000 {
        return None;
    }
    let mut imm = (((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) as i64) << 12;
    if imm & (1 << 32) != 0 {
        imm -= 1 << 33;
    }
    Some((pc & !0xfff) + imm)
}

fn addimm_low(w: u32) -> Option<i64> {
    if w & 0xff800000 != 0x91000000 {
        return None;
    }
    let sh = 12 * ((w >> 22) & 1);
    Some((((w >> 10) & 0xfff) as i64) << sh)
}

fn find_default_stores(module: &mut Image, f: &Function) -> Result<Found, MatchError> {
    for offset in DEFAULT_STORES {
        let page_off = offset - 24;
        let idx = (page_off / 4) as usize;
        let (Some(&w0), Some(&w1)) = (f.words.get(idx), f.words.get(idx + 1)) else {
            return Err(MatchError(
                "the initializer does not name uVisualFidelity:Display".into(),
            ));
        };
        let (Some(page), Some(low)) = (adrp_page(w0, f.start + page_off), addimm_low(w1)) else {
            return Err(MatchError(
                "the initializer does not name uVisualFidelity:Display".into(),
            ));
        };
        let addr = page + low;
        let ok = usize::try_from(addr)
            .ok()
            .and_then(|a| module.image.get(a..a.checked_add(SETTING.len())?))
            == Some(SETTING);
        if !ok {
            return Err(MatchError(
                "the initializer does not name uVisualFidelity:Display".into(),
            ));
        }
    }
    Ok(Found::tuple(&DEFAULT_STORES))
}

fn performance_default(ctx: &mut StubCtx) -> Res<()> {
    let offsets = ctx.found_tuple()?.to_vec();
    for offset in offsets {
        let site = ctx.base + offset;
        ctx.site(site, "1f0900b9")?; // str wzr, [x8, #8]
        let start = ctx.here();
        ctx.emit(0x5280002a); // mov w10, #1
        ctx.emit(0xb900090a); // str w10, [x8, #8]
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(site, &[w], "uVisualFidelity: default to Performance");
    }
    Ok(())
}
