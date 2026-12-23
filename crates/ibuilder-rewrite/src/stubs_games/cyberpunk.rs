//! Cyberpunk 2077 main (0400DDB020648000): `MATCH_STUBS` of `dm/games/0400DDB020648000/patches.py` (image-anchored `locate` rule).

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{NOP, b, cbnzw};
use ibuilder_a64::cs;
use std::collections::{HashMap, HashSet};

pub static PORT: GamePort = GamePort {
    profile: "0400DDB020648000",
    digest: "fc435cbd7ab48156",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: publish_shader_after_initialization,
            find: None,
            locate: Some(locate_shader_cache_loader),
        }],
    )],
};

const RET_WORDS: [u32; 3] = [0xd65f03c0, 0xd65f0bff, 0xd65f0fff]; // ret, retaa, retab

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

fn enclosing_fn(starts: &[i64], functions: &HashMap<i64, i64>, addr: i64) -> Option<i64> {
    let idx = starts.partition_point(|&s| s <= addr);
    if idx == 0 {
        return None;
    }
    let start = starts[idx - 1];
    (start <= addr && addr < functions[&start]).then_some(start)
}

fn branch_target(pc: i64, word: u32) -> Option<i64> {
    if (word & 0xfc000000) == 0x94000000 {
        return None;
    }
    relative(word).map(|(_, disp)| pc + disp)
}

fn reg_written(ins: &cs::Ins, reg: u32) -> bool {
    let Some((_, writes)) = &ins.regs else {
        return false;
    };
    let (xn, wn) = (format!("x{reg}"), format!("w{reg}"));
    writes.iter().any(|&r| {
        let n = cs::reg_name(r);
        n == xn || n == wn
    })
}

fn reg_read(ins: &cs::Ins, reg: u32) -> bool {
    let Some((reads, _)) = &ins.regs else {
        return false;
    };
    let (xn, wn) = (format!("x{reg}"), format!("w{reg}"));
    reads.iter().any(|&r| {
        let n = cs::reg_name(r);
        n == xn || n == wn
    })
}

fn dead_after_reserve(ws: &[u32], decoded: &[cs::Ins], idx: usize, rt: u32) -> bool {
    if rt == 31 {
        return true;
    }
    if rt >= 19 {
        return false;
    }
    for j in (idx + 1)..decoded.len() {
        let ins = &decoded[j];
        let w = ws[j];
        if (w & 0xfc000000) == 0x94000000 || ins.mn() == "blr" {
            return (8..=18).contains(&rt);
        }
        if branch_target(ins.address, w).is_some()
            || matches!(ins.mn(), "br" | "ret" | "retaa" | "retab")
        {
            return false;
        }
        if reg_read(ins, rt) {
            return false;
        }
        if reg_written(ins, rt) {
            return true;
        }
    }
    false
}

fn find_mov_imm_before(
    ws: &[u32],
    decoded: &[cs::Ins],
    idx: usize,
    rs: u32,
    mov_word: u32,
) -> bool {
    let lo = idx.saturating_sub(3);
    for k in (lo..idx).rev() {
        if ws[k] == mov_word {
            return true;
        }
        if branch_target(decoded[k].address, ws[k]).is_some() || (ws[k] & 0xfc000000) == 0x94000000
        {
            return false;
        }
        if reg_written(&decoded[k], rs) {
            return false;
        }
    }
    false
}

fn match_shader_cache_fn(module: &Image, start: i64) -> Option<Found> {
    let fn_obj = module.function(start, Vec::new());
    let ws = &fn_obj.words;
    let n = ws.len();
    if !(32..=0x400).contains(&n) {
        return None;
    }
    let decoded = fn_obj.decoded().ok()?;

    // 1. Locate the unique reserve (mov #1; swpal; stlrb unlock) and rollback (mov #-1; swpal) on one callee-saved ref_reg.
    let mut reserves = Vec::new();
    let mut rollbacks = Vec::new();
    for (i, &w) in ws.iter().enumerate() {
        if (w & 0xffe0fc00) != 0xb8e08000 {
            continue;
        }
        let rs = (w >> 16) & 31;
        let rn = (w >> 5) & 31;
        let rt = w & 31;
        if rs == 31 || !(19..=28).contains(&rn) {
            continue;
        }
        if find_mov_imm_before(ws, &decoded, i, rs, 0x52800020 | rs) {
            if ((i + 1)..n.min(i + 4)).any(|j| (ws[j] & 0xfffffc1f) == 0x089ffc1f) {
                reserves.push((i, rn, rt));
            }
        } else if find_mov_imm_before(ws, &decoded, i, rs, 0x12800000 | rs) {
            rollbacks.push((i, rn));
        }
    }
    if reserves.len() != 1 || rollbacks.len() != 1 {
        return None;
    }
    let (res_i, ref_reg, res_rt) = reserves[0];
    let (rb_i, rb_reg) = rollbacks[0];
    if ref_reg != rb_reg || res_i >= rb_i {
        return None;
    }

    // 2. Verify the lookup loop before reserve acquire-loads the refcount, skips nonpositive entries, and increments via casal.
    let mut has_lookup = false;
    let mut has_casal = false;
    for i in 0..res_i {
        let w = ws[i];
        if (w & 0xffe0fc00) == 0x88e0fc00 {
            has_casal = true;
        }
        if i + 2 < res_i && (w & 0xfffffc00) == 0xb8bfc000 {
            let rl = w & 31;
            if ws[i + 1] == (0x7100041f | (rl << 5)) && (ws[i + 2] & 0xff00001f) == 0x5400000b {
                has_lookup = true;
            }
        }
    }
    if !(has_lookup && has_casal) {
        return None;
    }

    // 3. Locate the unique mode dispatch (cmp wM, #2; b.eq compute; cbnz wM, return_handle) between reserve and rollback.
    let mut dispatches = Vec::new();
    for i in (res_i + 1)..rb_i.saturating_sub(2) {
        let (w0, w1, w2) = (ws[i], ws[i + 1], ws[i + 2]);
        if (w0 & 0xfffffc1f) != 0x7100081f {
            continue;
        }
        let mode_reg = (w0 >> 5) & 31;
        if mode_reg == 31 || mode_reg == ref_reg {
            continue;
        }
        if (w1 & 0xff00001f) != 0x54000000 {
            continue;
        }
        if (w2 & 0xff00001f) != (0x35000000 | mode_reg) {
            continue;
        }
        let comp_addr = start + 4 * (i + 1) as i64 + signed(((w1 >> 5) & 0x7ffff) as i64, 19) * 4;
        let ret_addr = start + 4 * (i + 2) as i64 + signed(((w2 >> 5) & 0x7ffff) as i64, 19) * 4;
        if start <= comp_addr
            && comp_addr < fn_obj.end
            && start <= ret_addr
            && ret_addr < fn_obj.end
        {
            dispatches.push((
                i + 2,
                mode_reg,
                ((comp_addr - start) / 4) as usize,
                ((ret_addr - start) / 4) as usize,
            ));
        }
    }
    if dispatches.len() != 1 {
        return None;
    }
    let (typed_i, mode_reg, comp_i, ret_i) = dispatches[0];
    if !(res_i < typed_i && typed_i < rb_i && rb_i < ret_i && ret_i < comp_i && comp_i < n) {
        return None;
    }

    // 4. Locate finish_regular: sole unconditional b return_handle between finish_typed and rollback.
    let ret_addr = start + 4 * ret_i as i64;
    let reg_exits: Vec<usize> = ((typed_i + 1)..rb_i)
        .filter(|&i| {
            (ws[i] & 0xfc000000) == 0x14000000
                && branch_target(start + 4 * i as i64, ws[i]) == Some(ret_addr)
        })
        .collect();
    if reg_exits.len() != 1 {
        return None;
    }
    let reg_i = reg_exits[0];

    // 5. Locate finish_compute at the end of the straight-line compute block.
    let comp_end_i = n - 1;
    if (ws[comp_end_i] & 0xfc000000) != 0x14000000
        || branch_target(start + 4 * comp_end_i as i64, ws[comp_end_i]) != Some(ret_addr)
    {
        return None;
    }
    for i in comp_i..comp_end_i {
        if branch_target(start + 4 * i as i64, ws[i]).is_some()
            || matches!(decoded[i].mn(), "br" | "ret" | "retaa" | "retab")
        {
            return None;
        }
    }

    // 6. Verify branch targets and control-flow isolation across reserve, typed, regular, compute, and rollback.
    let targets = fn_obj.branch_targets();
    if targets.contains(&(start + 4 * res_i as i64))
        || targets.contains(&(start + 4 * typed_i as i64))
    {
        return None;
    }
    let comp_addr = start + 4 * comp_i as i64;
    for (i, &w) in ws.iter().enumerate() {
        if i == typed_i - 1 {
            continue;
        }
        if let Some(tgt) = branch_target(start + 4 * i as i64, w)
            && comp_addr <= tgt
            && tgt < fn_obj.end
        {
            return None;
        }
    }
    if !dead_after_reserve(ws, &decoded, res_i, res_rt) {
        return None;
    }

    for (lo, hi) in [(res_i + 1, rb_i), (comp_i, comp_end_i)] {
        for i in lo..hi {
            if reg_written(&decoded[i], ref_reg) {
                return None;
            }
            if matches!(decoded[i].mn(), "br" | "ret" | "retaa" | "retab") {
                return None;
            }
            if i != typed_i
                && i != reg_i
                && branch_target(start + 4 * i as i64, ws[i]) == Some(ret_addr)
            {
                return None;
            }
        }
    }
    let rb_addr = start + 4 * rb_i as i64;
    for i in rb_i..ret_i {
        if matches!(decoded[i].mn(), "br" | "ret" | "retaa" | "retab") {
            return None;
        }
        if let Some(tgt) = branch_target(start + 4 * i as i64, ws[i])
            && !(rb_addr <= tgt && tgt <= ret_addr)
        {
            return None;
        }
    }

    // 7. Verify straight-line epilogue at return_handle..compute_block and pick a dead caller-saved scratch register.
    if !RET_WORDS.contains(&ws[comp_i - 1]) {
        return None;
    }
    for i in ret_i..(comp_i - 1) {
        if branch_target(start + 4 * i as i64, ws[i]).is_some()
            || matches!(decoded[i].mn(), "br" | "blr" | "ret" | "retaa" | "retab")
        {
            return None;
        }
    }
    let scratch_reg =
        (8u32..16).find(|&cand| !(ret_i..(comp_i - 1)).any(|i| reg_read(&decoded[i], cand)))?;

    Some(Found {
        values: vec![
            ("reserve_off", vec![4 * res_i as i64]),
            ("reserve_orig", vec![ws[res_i] as i64]),
            ("finish_typed_off", vec![4 * typed_i as i64]),
            ("finish_typed_orig", vec![ws[typed_i] as i64]),
            ("finish_regular_off", vec![4 * reg_i as i64]),
            ("finish_regular_orig", vec![ws[reg_i] as i64]),
            ("finish_compute_off", vec![4 * comp_end_i as i64]),
            ("finish_compute_orig", vec![ws[comp_end_i] as i64]),
            ("return_handle_off", vec![4 * ret_i as i64]),
            ("ref_reg", vec![ref_reg as i64]),
            ("mode_reg", vec![mode_reg as i64]),
            ("scratch_reg", vec![scratch_reg as i64]),
        ],
        others: Vec::new(),
    })
}

fn locate_shader_cache_loader(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();
    let te = (module.text_end.max(0) as usize).min(module.image.len());
    let raw = &module.image[..te];
    const PAT: [u8; 3] = [0x00, 0x80, 0x52];
    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    let mut pos = 0usize;
    while pos + PAT.len() <= te {
        let Some(rel) = raw[pos..te].windows(PAT.len()).position(|w| w == PAT) else {
            break;
        };
        let idx = pos + rel;
        pos = idx + 1;
        if idx == 0 {
            continue;
        }
        let off = (idx - 1) as i64;
        if off & 3 != 0 || off + 8 > module.text_end {
            continue;
        }
        let Some(w0) = u32_at(raw, off) else {
            continue;
        };
        if (w0 & 0xffffffe0) != 0x52800020 || (w0 & 31) == 31 {
            continue;
        }
        let rs = w0 & 31;
        let has_swpal = [4i64, 8, 12].into_iter().any(|delta| {
            off + delta + 4 <= module.text_end
                && u32_at(raw, off + delta)
                    .is_some_and(|w| (w & 0xffe0fc00) == 0xb8e08000 && ((w >> 16) & 31) == rs)
        });
        if !has_swpal {
            continue;
        }
        let Some(fn_start) = enclosing_fn(&starts, &module.functions, off) else {
            continue;
        };
        if !seen.insert(fn_start) {
            continue;
        }
        if let Some(got) = match_shader_cache_fn(module, fn_start) {
            matches.push((fn_start, got));
        }
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "{} shader-cache loaders match (need exactly one)",
            matches.len()
        )));
    }
    Ok(matches.pop().unwrap())
}

/// REDengine takes a slot off the free list under its cache lock, then fills the shader record outside the lock. Keep its refcount nonpositive until that work is
/// complete. Cache lookups already skip nonpositive refcounts and acquire-load the count before reading the record.
fn publish_shader_after_initialization(ctx: &mut StubCtx) -> Res<()> {
    let base = ctx.base;
    let reserve = base + ctx.found_get("reserve_off")?[0];
    let finish_typed = base + ctx.found_get("finish_typed_off")?[0];
    let finish_regular = base + ctx.found_get("finish_regular_off")?[0];
    let finish_compute = base + ctx.found_get("finish_compute_off")?[0];
    let return_handle = base + ctx.found_get("return_handle_off")?[0];
    let ref_reg = ctx.found_get("ref_reg")?[0] as u32;
    let mode_reg = ctx.found_get("mode_reg")?[0] as u32;
    let scratch_reg = ctx.found_get("scratch_reg")?[0] as u32;

    let reserve_orig = word_hex(ctx.found_get("reserve_orig")?[0] as u32);
    let finish_typed_orig = word_hex(ctx.found_get("finish_typed_orig")?[0] as u32);
    let finish_regular_orig = word_hex(ctx.found_get("finish_regular_orig")?[0] as u32);
    let finish_compute_orig = word_hex(ctx.found_get("finish_compute_orig")?[0] as u32);
    for (site, original) in [
        (reserve, reserve_orig.as_str()),
        (finish_typed, finish_typed_orig.as_str()),
        (finish_regular, finish_regular_orig.as_str()),
        (finish_compute, finish_compute_orig.as_str()),
    ] {
        ctx.site(site, original)?;
    }

    let publish = ctx.here();
    ctx.emit(0x52800020 | scratch_reg); // mov w<scratch>, #1
    ctx.emit(0x889ffc00 | (ref_reg << 5) | scratch_reg); // stlr w<scratch>, [x<ref>], paired with the lookup's ldapr
    let w = b(ctx.here(), return_handle)?;
    ctx.emit(w);

    let typed = ctx.here();
    let w = cbnzw(mode_reg, typed, publish)?; // loader modes with no more setup
    ctx.emit(w);
    let w = b(ctx.here(), finish_typed + 4)?; // mode zero still has metadata to fill
    ctx.emit(w);

    // Cache hits and failures retain their original exits. Two misses for the same key can reserve separate entries, as in the original miss path.
    ctx.put(reserve, &[NOP], "shader cache: keep reserved entry private");
    let w = b(finish_typed, typed)?;
    ctx.put(finish_typed, &[w], "shader cache: publish after fast load");
    let w = b(finish_regular, publish)?;
    ctx.put(
        finish_regular,
        &[w],
        "shader cache: publish after metadata load",
    );
    let w = b(finish_compute, publish)?;
    ctx.put(
        finish_compute,
        &[w],
        "shader cache: publish after compute program initialization",
    );
    Ok(())
}
