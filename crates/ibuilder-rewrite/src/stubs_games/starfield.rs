//! The Elder Scrolls V: Skyrim Anniversary Edition (04008C6024BB4000): `MATCH_STUBS` of `dm/games/04008C6024BB4000/patches.py` (image-anchored `locate` rule).

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::b;
use ibuilder_a64::cs;
use std::collections::{HashMap, HashSet};

pub static PORT: GamePort = GamePort {
    profile: "04008C6024BB4000",
    digest: "21e0c3e5fd5e9b38",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: performance_default,
            find: None,
            locate: Some(locate_performance_default),
        }],
    )],
};

const SETTING: &[u8] = b"uVisualFidelity:Display\0";

fn u32_at(img: &[u8], off: i64) -> Option<u32> {
    let o = usize::try_from(off).ok()?;
    let bytes: [u8; 4] = img.get(o..o.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn signed(n: i64, bits: u32) -> i64 {
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn relative(w: u32) -> Option<(u32, i64)> {
    if w & 0x7c000000 == 0x14000000 {
        return Some((0x03ffffff, signed((w & 0x3ffffff) as i64, 26) * 4));
    }
    if w & 0xff000010 == 0x54000000 || w & 0x7e000000 == 0x34000000 {
        return Some((0x00ffffe0, signed(((w >> 5) & 0x7ffff) as i64, 19) * 4));
    }
    if w & 0x7e000000 == 0x36000000 {
        return Some((0x0007ffe0, signed(((w >> 5) & 0x3fff) as i64, 14) * 4));
    }
    None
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

fn x10_dead_from(
    ins_list: &[cs::Ins],
    words: &[u32],
    addr_to_idx: &HashMap<i64, usize>,
    start_idx: usize,
) -> Result<bool, MatchError> {
    let mut seen = HashSet::new();
    let mut stack = vec![start_idx];
    while let Some(mut idx) = stack.pop() {
        while idx < ins_list.len() {
            if !seen.insert(idx) {
                break;
            }
            let op = &ins_list[idx];
            let Some((read, written)) = &op.regs else {
                return Err(MatchError(format!(
                    "Skyrim: cannot inspect registers at {:#x}",
                    op.address
                )));
            };
            if read
                .iter()
                .any(|&r| matches!(cs::reg_name(r), "x10" | "w10"))
            {
                return Ok(false);
            }
            if matches!(op.mn(), "bl" | "blr" | "ret" | "retaa" | "retab" | "br") {
                break;
            }
            if written
                .iter()
                .any(|&r| matches!(cs::reg_name(r), "x10" | "w10"))
            {
                break;
            }
            let w = words[idx];
            if let Some((_, disp)) = relative(w) {
                let Some(&tgt) = addr_to_idx.get(&(op.address + disp)) else {
                    return Ok(false);
                };
                if (w & 0xfc000000) == 0x14000000 {
                    idx = tgt;
                    continue;
                }
                stack.push(tgt);
            }
            idx += 1;
            if idx == ins_list.len() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn locate_performance_default(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();

    let mut str_offs = Vec::new();
    let mut pos = (text_end.max(0) as usize).min(img.len());
    while pos + SETTING.len() <= img.len() {
        let Some(rel) = img[pos..].windows(SETTING.len()).position(|w| w == SETTING) else {
            break;
        };
        let idx = pos + rel;
        str_offs.push(idx as i64);
        pos = idx + 1;
    }
    if str_offs.len() != 1 {
        return Err(MatchError(format!(
            "Skyrim: expected 1 uVisualFidelity:Display string, found {}",
            str_offs.len()
        )));
    }
    let str_off = str_offs[0];

    let mut refs = Vec::new();
    let mut pc = 0i64;
    while pc < text_end - 4 {
        if adrp_add_target(img, pc) == Some(str_off) {
            refs.push(pc);
        }
        pc += 4;
    }
    if refs.len() != 2 {
        return Err(MatchError(format!(
            "Skyrim: expected 2 references to uVisualFidelity:Display, found {}",
            refs.len()
        )));
    }

    let mut fn_start = None;
    for &pc in &refs {
        let fi = starts.partition_point(|&s| s <= pc);
        if fi == 0 || pc + 8 > module.functions[&starts[fi - 1]] {
            return Err(MatchError(format!(
                "Skyrim: uVisualFidelity:Display reference at {pc:#x} is outside unwind functions"
            )));
        }
        let s = starts[fi - 1];
        match fn_start {
            None => fn_start = Some(s),
            Some(prev) if prev != s => {
                return Err(MatchError(
                    "Skyrim: uVisualFidelity:Display references span distinct functions".into(),
                ));
            }
            Some(_) => {}
        }
    }
    let fn_start = fn_start.unwrap();
    let fn_end = module.functions[&fn_start];
    let fn_obj = module.function(fn_start, Vec::new());
    let ins_list = fn_obj.decoded()?;
    let addr_to_idx: HashMap<i64, usize> = ins_list
        .iter()
        .enumerate()
        .map(|(i, op)| (op.address, i))
        .collect();

    let mut stores = Vec::new();
    for &pc in &refs {
        let reg = u32_at(img, pc + 4).unwrap_or(0) & 0x1f;
        let mut store_pc = None;
        let lim = (fn_end - 4).min(pc + 36);
        let mut q = pc + 8;
        while q < lim {
            if u32_at(img, q) == Some(0xb900091f) {
                let str_name = 0xf9000900 | reg;
                let mut k = pc + 8;
                let mut found_name = false;
                while k < q {
                    if u32_at(img, k) == Some(str_name) {
                        found_name = true;
                        break;
                    }
                    k += 4;
                }
                if found_name {
                    store_pc = Some(q);
                    break;
                }
            }
            q += 4;
        }
        let Some(store_pc) = store_pc else {
            return Err(MatchError(format!(
                "Skyrim: missing str wzr, [x8, #8] after uVisualFidelity:Display at {pc:#x}"
            )));
        };
        let Some(&s_idx) = addr_to_idx.get(&store_pc) else {
            return Err(MatchError(format!(
                "Skyrim: scratch w10 may be live after store at {store_pc:#x}"
            )));
        };
        if !x10_dead_from(&ins_list, &fn_obj.words, &addr_to_idx, s_idx + 1)? {
            return Err(MatchError(format!(
                "Skyrim: scratch w10 may be live after store at {store_pc:#x}"
            )));
        }
        stores.push(store_pc - fn_start);
    }

    Ok((fn_start, Found::tuple(&stores)))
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
