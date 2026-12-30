//! Tears of the Kingdom's `MATCH_STUBS` rule (`_locate_screen_pick_finalization` / `stub_screen_pick_finalization` of `dm/games/0100F2C0115B6000/patches.py`): Ultrahand and
//! Recall read a freed pointer (upstream issues #2155 and #4232). The screen picker reads the picked model's pointer back from the GPU two to three frames late, while the game
//! frees a dying model after one. The seven sites, all or none: `ModelComponent::tryFinalize`, `ModelUnit::isRenderFinished` and `InstancedModel::isRenderFinished` wait three more
//! frames; `ScreenPicker::read` clears the slot it read; `ScreenPicker::registerCallback` skips three frames instead of two; `GameModelController::tryFinalize` and
//! `PreActorModelHandle::freeWrapper` take the pointer they free out of screen picker 0 (its active callbacks and its readback slots).
//!
//! Every offset the stubs use is read from the build's own code, through data flow chains checked instruction by instruction: a build with another layout is left alone.

#![allow(clippy::needless_range_loop)] // an index into the words is also an address

use super::totk::regs_of;
use crate::Res;
use crate::matching::{
    Image, MatchError, adrp_add_target, adrp_of, ldr64_of, scan_words, text_words_vec,
};
use crate::stubs::{Found, StubCtx};
use crate::stubs_games::word_hex;
use ibuilder_a64::asm::{
    NOP, addi, adrp, b, bl, blr, cmpr, ldp, ldp_post, ldrx, movx, stp, stp_pre, strx,
};
use ibuilder_a64::bits::{rd64, sx};
use ibuilder_a64::cs;

type Located<T> = Result<T, MatchError>;

const RET: u32 = 0xd65f03c0;

fn rd(w: u32) -> u32 {
    w & 31
}
fn rn(w: u32) -> u32 {
    (w >> 5) & 31
}
fn rm(w: u32) -> u32 {
    (w >> 16) & 31
}
fn imm12(w: u32) -> i64 {
    ((w >> 10) & 0xfff) as i64
}
/// ldr wT, [xN, #imm]: (T, N, imm)
fn ldr_w(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffc00000 == 0xb9400000).then(|| (rd(w), rn(w), imm12(w) * 4))
}
/// ldrsw xT, [xN, #imm]
fn ldrsw(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffc00000 == 0xb9800000).then(|| (rd(w), rn(w), imm12(w) * 4))
}
/// ldr xT, [xN, #imm]!
fn ldr_x_pre(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffe00c00 == 0xf8400c00).then(|| (rd(w), rn(w), sx((w >> 12) & 0x1ff, 9)))
}
/// ldr wT, [xN, #imm]!
fn ldr_w_pre(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffe00c00 == 0xb8400c00).then(|| (rd(w), rn(w), sx((w >> 12) & 0x1ff, 9)))
}
/// add xD, xN, #imm
fn add_x_imm(w: u32) -> Option<(u32, u32, i64)> {
    let shift = if w & (1 << 22) != 0 { 12 } else { 0 };
    (w & 0xff800000 == 0x91000000).then(|| (rd(w), rn(w), imm12(w) << shift))
}
/// mov xD, xM: (D, M)
fn mov_x(w: u32) -> Option<(u32, u32)> {
    (w & 0xffe0ffe0 == 0xaa0003e0 && rd(w) != 31).then(|| (rd(w), rm(w)))
}
/// mov wD, wM
fn mov_w(w: u32) -> Option<(u32, u32)> {
    (w & 0xffe0ffe0 == 0x2a0003e0).then(|| (rd(w), rm(w)))
}
/// smaddl xD, wN, wM, xA: (D, N, M, A)
fn smaddl(w: u32) -> Option<(u32, u32, u32, u32)> {
    (w & 0xffe08000 == 0x9b200000).then(|| (rd(w), rn(w), rm(w), (w >> 10) & 31))
}
/// umaddl xD, wN, wM, xA
fn umaddl(w: u32) -> Option<(u32, u32, u32, u32)> {
    (w & 0xffe08000 == 0x9ba00000).then(|| (rd(w), rn(w), rm(w), (w >> 10) & 31))
}
fn is_bl(w: u32) -> bool {
    w & 0xfc000000 == 0x94000000
}
fn is_b(w: u32) -> bool {
    w & 0xfc000000 == 0x14000000
}
fn is_blr(w: u32) -> bool {
    w & 0xfffffc1f == 0xd63f0000
}
fn is_b_cond(w: u32) -> bool {
    w & 0xff000010 == 0x54000000
}
fn is_cbz(w: u32) -> bool {
    w & 0x7e000000 == 0x34000000 // cbz / cbnz
}
fn is_tbz(w: u32) -> bool {
    w & 0x7e000000 == 0x36000000 // tbz / tbnz
}
fn is_br(w: u32) -> bool {
    w & 0xfffffc1f == 0xd61f0000
}
fn is_ret(w: u32) -> bool {
    w & 0xfffffc1f == 0xd65f0000
}
/// the displacement of a b.cond / cbz / cbnz, in instructions
fn disp19(w: u32) -> i64 {
    sx((w >> 5) & 0x7ffff, 19)
}
/// the displacement of a b / bl, in instructions
fn disp26(w: u32) -> i64 {
    sx(w & 0x3ffffff, 26)
}
/// the displacement of a tbz / tbnz, in instructions
fn disp14(w: u32) -> i64 {
    sx((w >> 5) & 0x3fff, 14)
}
/// a field offset the stubs can encode, of a field `size` bytes wide
fn field(off: i64, size: i64) -> bool {
    0 < off && off < 0x1000 && off % size == 0
}
fn is_branch_or_call(w: u32) -> bool {
    is_b(w)
        || is_bl(w)
        || is_b_cond(w)
        || is_cbz(w)
        || is_tbz(w)
        || is_blr(w)
        || is_br(w)
        || is_ret(w)
}

/// A function's words and the general registers each one writes (bit n: xn; a call writes x0..x18 and x30)
struct Code {
    start: i64,
    words: Vec<u32>,
    written: Vec<u32>,
}

impl Code {
    /// `_fn_written_regs`
    fn read(module: &Image, start: i64) -> Located<Code> {
        let f = module.function(start, Vec::new());
        let ins = cs::disasm(&module.image[start as usize..f.end as usize], start);
        if ins.len() != f.words.len() {
            return Err(MatchError(format!(
                "undecodable instruction in function at {start:#x}"
            )));
        }
        let mut written = Vec::with_capacity(ins.len());
        for op in &ins {
            let mut out = if matches!(op.mn(), "bl" | "blr") {
                0x4007_ffff
            } else {
                0
            };
            for name in regs_of(op)?.1 {
                let n = match name {
                    "fp" => Some(29),
                    "lr" => Some(30),
                    _ => name
                        .strip_prefix(['x', 'w'])
                        .and_then(|n| n.parse::<u32>().ok())
                        .filter(|n| *n <= 30),
                };
                out |= n.map_or(0, |n| 1 << n);
            }
            written.push(out);
        }
        Ok(Code {
            start,
            words: f.words,
            written,
        })
    }

    fn writes(&self, k: usize, reg: u32) -> bool {
        self.written[k] >> reg & 1 != 0
    }

    /// no instruction of lo..hi writes reg
    fn preserved(&self, lo: usize, hi: usize, reg: u32) -> bool {
        (lo..hi).all(|k| !self.writes(k, reg))
    }

    /// the last instruction before `before` that writes reg
    fn last_write(&self, before: usize, reg: u32) -> Option<usize> {
        (0..before).rev().find(|&k| self.writes(k, reg))
    }

    /// the same, with no branch or call between the two
    fn last_write_straight(&self, before: usize, reg: u32) -> Option<usize> {
        (0..before)
            .rev()
            .find(|&k| self.writes(k, reg) || is_branch_or_call(self.words[k]))
            .filter(|&k| self.writes(k, reg))
    }

    /// `_entry_x0_regs`: the registers (bits) that hold the function's first argument before each instruction, on every path to it
    fn entry_x0(&self) -> Vec<u32> {
        let n = self.words.len();
        let mut before: Vec<Option<u32>> = vec![None; n];
        before[0] = Some(1);
        let mut work = vec![0];
        let mut jump_table = false;
        loop {
            while let Some(k) = work.pop() {
                let (w, cur) = (self.words[k], before[k].unwrap());
                let out = match mov_x(w) {
                    Some((d, m)) if cur >> m & 1 != 0 => cur | 1 << d,
                    _ => cur & !self.written[k],
                };
                let next = k as i64 + 1;
                let to = |disp: i64| k as i64 + disp;
                let succ = if is_b(w) {
                    [to(disp26(w)), -1]
                } else if is_br(w) {
                    jump_table = true;
                    [-1, -1]
                } else if is_ret(w) || w & 0xffe0001f == 0xd4200000 {
                    [-1, -1] // ret / brk
                } else if is_b_cond(w) || is_cbz(w) {
                    [next, to(disp19(w))]
                } else if is_tbz(w) {
                    [next, to(disp14(w))]
                } else {
                    [next, -1]
                };
                for s in succ {
                    if !(0 <= s && s < n as i64) {
                        continue;
                    }
                    let s = s as usize;
                    let merged = before[s].map_or(out, |prev| prev & out);
                    if before[s] != Some(merged) {
                        before[s] = Some(merged);
                        work.push(s);
                    }
                }
            }
            if !std::mem::take(&mut jump_table) {
                break;
            }
            // any block not reached yet could be a jump table's target: nothing is known there
            for (k, state) in before.iter_mut().enumerate() {
                if state.is_none() {
                    *state = Some(0);
                    work.push(k);
                }
            }
            if work.is_empty() {
                break;
            }
        }
        before.into_iter().map(|s| s.unwrap_or(0)).collect()
    }

    /// the view stride of `smaddl xView, wIndex, wStride, xViews` at si: the one factor that a mov of a constant sets just before
    fn stride_factor(&self, si: usize, factors: (u32, u32)) -> Option<i64> {
        let mut found = None;
        for reg in [factors.0, factors.1] {
            let Some(mi) = self.last_write_straight(si, reg).filter(|mi| si - mi <= 8) else {
                continue;
            };
            let w = self.words[mi];
            let value = ((w >> 5) & 0xffff) as i64;
            if w & 0xffe00000 == 0x52800000 && rd(w) == reg && 0 < value && value < 0x1000 {
                if found.is_some() {
                    return None;
                }
                found = Some(value);
            }
        }
        found
    }

    /// xView of the smaddl that defines it for `before`: (its index, the view stride, xViews)
    fn trace_view(&self, view: u32, before: usize) -> Option<(usize, i64, u32)> {
        let si = self.last_write(before, view)?;
        let (d, n, m, views) = smaddl(self.words[si])?;
        if d != view {
            return None;
        }
        Some((si, self.stride_factor(si, (n, m))?, views))
    }

    /// `match_vcall`: the blr at `at` calls a virtual function of the object in obj: its offset in the vtable
    fn virtual_call(&self, at: usize, obj: u32) -> Option<i64> {
        let w = self.words[at];
        if !is_blr(w) {
            return None;
        }
        let window = at.saturating_sub(8)..at;
        let this = (obj == 0 && self.preserved(window.start, at, 0))
            || window
                .rev()
                .find_map(|k| {
                    let copies = mov_x(self.words[k]) == Some((0, obj))
                        && self.preserved(k + 1, at, 0)
                        && self.preserved(k + 1, at, obj);
                    (copies || is_branch_or_call(self.words[k])).then_some(copies)
                })
                .unwrap_or(false);
        if !this {
            return None;
        }
        let near = |before: usize, reg: u32| {
            let k = self.last_write_straight(before, reg)?;
            let (d, base, off) = ldr64_of(self.words[k])?;
            (before - k <= 4 && d == reg).then_some((k, base, off))
        };
        let (slot, vtable, off) = near(at, rn(w))?;
        if vtable == 31 || !field(off, 8) {
            return None;
        }
        let (_, base, zero) = near(slot, vtable)?;
        (base == obj && zero == 0).then_some(off)
    }

    /// `find_align_def`: the virtual call on obj whose result reg holds at `at` (directly or through one mov): its vtable offset
    fn call_result(&self, at: usize, reg: u32, obj: u32) -> Option<i64> {
        let (mut at, mut reg) = (at, reg);
        for _ in 0..2 {
            let def = self.last_write(at, reg)?;
            if is_blr(self.words[def]) && reg == 0 {
                return self.virtual_call(def, obj);
            }
            let (_, m) = mov_w(self.words[def]).filter(|&(d, m)| d == reg && m != 31)?;
            (at, reg) = (def, m);
        }
        None
    }
}

/// What `ScreenPicker::read` says of the layout: offsets in ScreenPicker, in its views and in a view's uniform block
struct ReadLayout {
    view_stride: i64,
    view_count: i64,
    views: i64,
    readback: i64,
    block: i64,
    stride: i64,
    align_slot: i64,
    table: i64,
    field0: i64,
}

/// `_verify_screen_picker_read`: `ScreenPicker::read`'s chain from the view to the slot the callback's pointer is read from (`[xS, #0x10]`):
/// slot = readback_buf + index * ((stride + align - 1) & -align) + the offset of member 0. `dispatch` is the pointer callback's first instruction, s and c its registers
fn read_layout(code: &Code, dispatch: usize, s: u32, c: u32) -> Located<ReadLayout> {
    let words = &code.words;
    let bad = |why: &str| MatchError(format!("ScreenPicker::read at {:#x}: {why}", code.start));

    // 1. The one `ldrb wF, [xC, #8]; tbnz wF, #1` to the pointer callback's dispatch.
    let tests: Vec<usize> = (1..words.len())
        .filter(|&k| {
            let w = words[k];
            w & 0xfff80000 == 0x37080000
                && k as i64 + disp14(w) == dispatch as i64
                && words[k - 1] == 0x39402000 | c << 5 | rd(w)
        })
        .collect();
    let [test] = tests[..] else {
        return Err(bad(&format!(
            "expected 1 flag branch to pointer callback, got {}",
            tests.len()
        )));
    };

    // 2. The member table chain right before it: ldr xT1, [xUb, #tbl]; ldr xT2, [xT1]; ldr wT3, [xT2, #field0]; add xS, xT3, xRb.
    let add = code
        .last_write_straight(test - 1, s)
        .filter(|&k| test - 1 - k <= 4 && words[k] & 0xffe0fc00 == 0x8b000000 && rd(words[k]) == s)
        .ok_or_else(|| bad("missing add xS, xField0, xRb feeding pointer callback"))?;
    let (an, am) = (rn(words[add]), rm(words[add]));
    if an == 31 || am == 31 || an == am {
        return Err(bad("invalid slot-address add operands"));
    }
    let mut loads = Vec::new();
    for (t3, base) in [(an, am), (am, an)] {
        let Some(k) = code.last_write_straight(add, t3).filter(|k| add - k <= 6) else {
            continue;
        };
        if let Some((d, t2, off)) = ldr_w(words[k])
            && d == t3
            && code.preserved(k, add, base)
        {
            loads.push((k, base, t2, off));
        }
    }
    let (f0, rb, t2, field0) = match loads[..] {
        [one] => one,
        [] => return Err(bad("missing field0 offset load before slot add")),
        _ => return Err(bad("ambiguous field0 offset load")),
    };
    if t2 == 31 || field0 >= 0x1000 {
        return Err(bad(&format!("invalid field0 offset {field0:#x}")));
    }
    let deref = code
        .last_write_straight(f0, t2)
        .filter(|k| f0 - k <= 6)
        .ok_or_else(|| bad("missing member-table entry load"))?;
    let t1 = match ldr64_of(words[deref]) {
        Some((d, t1, 0)) if d == t2 && t1 != 31 => t1,
        _ => return Err(bad("unexpected member-table entry load")),
    };
    let tbl = code
        .last_write_straight(deref, t1)
        .filter(|&k| deref - k <= 6 && k < dispatch)
        .ok_or_else(|| bad("missing member-table pointer load"))?;
    let (ub, table) = match ldr64_of(words[tbl]) {
        Some((d, ub, off)) if d == t1 && ub != 31 => (ub, off),
        _ => return Err(bad("unexpected member-table pointer load")),
    };
    if !field(table, 8) {
        return Err(bad(&format!("invalid member-table offset {table:#x}")));
    }

    // 3. The stride and index chain of xRb: aligned = (stride + align - 1) & -align; xRb = readback_buf + index * aligned.
    let um = code
        .last_write(add, rb)
        .ok_or_else(|| bad("missing umaddl feeding readback slot"))?;
    // an optional hook detour that branches out between the two and comes back before the add keeps xRb and xUb
    for k in um + 1..=tbl {
        if !is_b_cond(words[k]) {
            continue;
        }
        let to = k as i64 + disp19(words[k]);
        if !(0 <= to && to < words.len() as i64) {
            continue;
        }
        for j in to as usize..words.len().min(to as usize + 16) {
            if code.writes(j, rb) || code.writes(j, ub) {
                return Err(bad("detour clobbers readback or ub register"));
            }
            if is_b(words[j]) {
                break;
            }
        }
    }
    let (un, uw, buf) = match umaddl(words[um]) {
        Some((d, n, m, buf)) if d == rb && buf != 31 => (n, m, buf),
        _ => return Err(bad("readback slot is not computed by umaddl")),
    };
    let masks: Vec<usize> = [un, uw]
        .into_iter()
        .filter_map(|reg| {
            code.last_write_straight(um, reg).filter(|&k| {
                um - k <= 6 && words[k] & 0xffe0fc00 == 0x0a000000 && rd(words[k]) == reg
            })
        })
        .collect();
    let mask = match masks[..] {
        [one] => one,
        [] => return Err(bad("missing aligned-stride mask (and)")),
        _ => return Err(bad("ambiguous aligned-stride and")),
    };
    let (mn, mm) = (rn(words[mask]), rm(words[mask]));
    let mut pairs = Vec::new();
    for (neg, sub) in [(mn, mm), (mm, mn)] {
        let Some(ni) = code.last_write_straight(mask, neg).filter(|&k| {
            mask - k <= 6 && words[k] & 0xffe0ffe0 == 0x4b0003e0 && rd(words[k]) == neg
        }) else {
            continue;
        };
        if let Some(si) = code.last_write(mask, sub)
            && mask - si <= 14
            && words[si] & 0xfffffc00 == 0x51000400
            && rd(words[si]) == sub
        {
            pairs.push((ni, rm(words[ni]), si, rn(words[si])));
        }
    }
    let (neg, align2, sub, sum) = match pairs[..] {
        [one] => one,
        [] => return Err(bad("missing (stride + align - 1) & -align sequence")),
        _ => return Err(bad("ambiguous stride alignment operands")),
    };
    let sum = code
        .last_write_straight(sub, sum)
        .filter(|&k| sub - k <= 6 && words[k] & 0xffe0fc00 == 0x0b000000 && rd(words[k]) == sum)
        .ok_or_else(|| bad("missing stride + align add"))?;
    let (sn, sm) = (rn(words[sum]), rm(words[sum]));
    let align_slot = code
        .call_result(neg, align2, ub)
        .ok_or_else(|| bad("align for neg does not come from ub vtable call"))?;
    let strides: Vec<u32> = [(sn, sm), (sm, sn)]
        .into_iter()
        .filter(|&(align, _)| code.call_result(sum, align, ub) == Some(align_slot))
        .map(|(_, stride)| stride)
        .collect();
    let stride_reg = match strides[..] {
        [one] => one,
        [] => {
            return Err(bad(&format!(
                "align for add does not match ub vtable+{align_slot:#x}"
            )));
        }
        _ => return Err(bad("ambiguous stride/align add operands")),
    };

    // 4. xUb, xView, readback_buf and the stride, back to the ScreenPicker* (x0) and the view stride.
    let ub_def = code
        .last_write(tbl, ub)
        .ok_or_else(|| bad("cannot trace ub base register"))?;
    let (view, block, view_use) =
        if let Some((_, _, off)) = ldr_x_pre(words[ub_def]).filter(|&(_, base, _)| base == ub) {
            let copy = code
                .last_write_straight(ub_def, ub)
                .and_then(|k| mov_x(words[k]).map(|(d, m)| (k, d, m)))
                .filter(|&(_, d, m)| d == ub && m != 31);
            let Some((k, _, view)) = copy else {
                return Err(bad("ub pre-index not initialized from view"));
            };
            (view, off, k)
        } else if let Some((_, view, off)) =
            add_x_imm(words[ub_def]).filter(|&(d, view, _)| d == ub && view != 31)
        {
            (view, off, ub_def)
        } else {
            return Err(bad("unexpected ub base setup"));
        };
    if !field(block, 8) {
        return Err(bad(&format!("invalid ub offset {block:#x}")));
    }
    let (view_def, view_stride, views_reg) = code
        .trace_view(view, view_use)
        .ok_or_else(|| bad("view pointer not computed by smaddl"))?;
    let picker = code.entry_x0();
    let is_picker = |k: usize, reg: u32| picker[k] >> reg & 1 != 0;
    let views = code
        .last_write_straight(view_def, views_reg)
        .and_then(|k| {
            ldr64_of(words[k]).filter(|&(d, base, _)| d == views_reg && is_picker(k, base))
        })
        .map(|(_, _, off)| off)
        .ok_or_else(|| bad("views array not loaded from ScreenPicker*"))?;
    if !field(views, 8) {
        return Err(bad(&format!("invalid views offset {views:#x}")));
    }
    let counts = view_counts(code, 0..view_def, views, &picker);
    let [view_count] = counts[..] else {
        return Err(bad(&format!(
            "expected 1 view_count load from ScreenPicker*, got {}",
            counts.len()
        )));
    };
    let (rb_load, rb_view, readback) = code
        .last_write(um, buf)
        .and_then(|k| ldr64_of(words[k]).map(|(d, base, off)| (k, d, base, off)))
        .filter(|&(_, d, _, _)| d == buf)
        .map(|(k, _, base, off)| (k, base, off))
        .ok_or_else(|| bad("readback_buf not loaded by ldr x"))?;
    if !field(readback, 8) {
        return Err(bad(&format!("invalid readback_buf offset {readback:#x}")));
    }
    // the readback buffer's base is the view, or a second computation of it
    let mut view2_def = None;
    if rb_view != view || !code.preserved(view_def + 1, rb_load, view) {
        view2_def = code
            .trace_view(rb_view, rb_load)
            .filter(|&(_, stride, _)| stride == view_stride)
            .map(|(k, ..)| k);
        if view2_def.is_none() {
            return Err(bad("readback_buf base is not a view pointer"));
        }
    }
    let (st_load, st_base, st_imm) = code
        .last_write(sum, stride_reg)
        .and_then(|k| ldr_w(words[k]).map(|(d, base, off)| (k, d, base, off)))
        .filter(|&(_, d, _, _)| d == stride_reg)
        .map(|(k, _, base, off)| (k, base, off))
        .ok_or_else(|| bad("stride not loaded by ldr w"))?;
    let stride = if st_imm == 0 {
        let def = code
            .last_write(st_load, st_base)
            .ok_or_else(|| bad("cannot trace stride base register"))?;
        if let Some((_, _, off)) = ldr_w_pre(words[def]).filter(|&(_, base, _)| base == st_base) {
            code.last_write_straight(def, st_base)
                .filter(|&k| {
                    mov_x(words[k]) == Some((st_base, view))
                        && code.preserved(view_def + 1, k, view)
                })
                .ok_or_else(|| bad("stride pre-index not initialized from view"))?;
            off
        } else if let Some((_, _, off)) = add_x_imm(words[def]).filter(|&(d, base, _)| {
            d == st_base && base == view && code.preserved(view_def + 1, def, view)
        }) {
            off
        } else {
            return Err(bad("unexpected stride base setup"));
        }
    } else {
        let first = st_base == view && code.preserved(view_def + 1, st_load, view);
        let second = view2_def.is_some_and(|k| {
            st_base == rb_view && st_load > k && code.preserved(k + 1, st_load, rb_view)
        });
        if !first && !second {
            return Err(bad("stride base is not a view pointer"));
        }
        st_imm
    };
    if !field(stride, 4) {
        return Err(bad(&format!("invalid stride offset {stride:#x}")));
    }
    let member_table = block + table;
    if member_table >= 0x1000 || !distinct(&[block, member_table, readback, stride]) {
        return Err(bad(&format!(
            "conflicting view offsets ({block:#x}, {member_table:#x}, {readback:#x}, {stride:#x})"
        )));
    }
    Ok(ReadLayout {
        view_stride,
        view_count,
        views,
        readback,
        block,
        stride,
        align_slot,
        table,
        field0,
    })
}

fn distinct(offs: &[i64]) -> bool {
    (1..offs.len()).all(|i| !offs[..i].contains(&offs[i]))
}

/// the offsets, other than the views array's, that `range` loads a word from in the ScreenPicker, each once
fn view_counts(code: &Code, range: std::ops::Range<usize>, views: i64, picker: &[u32]) -> Vec<i64> {
    let mut out = Vec::new();
    for k in range {
        if let Some((_, base, off)) = ldr_w(code.words[k])
            && picker[k] >> base & 1 != 0
            && 0 < off
            && off < 0x1000
            && off != views
            && !out.contains(&off)
        {
            out.push(off);
        }
    }
    out
}

/// What `ScreenPicker::update` says of the layout: its mutex and the functions that lock and unlock it, its views and their intrusive list of callbacks
struct UpdateLayout {
    lock: i64,
    unlock: i64,
    mutex: i64,
    /// view stride, view count, views array
    view: (i64, i64, i64),
    list: i64,
    head: i64,
    node: i64,
}

/// `_verify_screen_picker_update`
fn update_layout(code: &Code) -> Located<UpdateLayout> {
    let words = &code.words;
    let n = words.len();
    let picker = code.entry_x0();
    let is_picker = |k: usize, reg: u32| picker[k] >> reg & 1 != 0;
    let bad = |why: &str| MatchError(format!("ScreenPicker::update at {:#x}: {why}", code.start));
    let end = code.start + 4 * n as i64;

    // 1. The mutex: add xM, xSp, #mutex feeds bl lock and the tail call b unlock.
    let is_mutex = |k: usize, reg: u32| {
        add_x_imm(words[k])
            .filter(|&(d, base, off)| d == reg && is_picker(k, base) && 0 < off && off < 0x1000)
            .map(|(_, _, off)| off)
    };
    let mut locked = None;
    let mut unlock = None;
    for (k, &w) in words.iter().enumerate() {
        let target = code.start + 4 * (k as i64 + disp26(w));
        if locked.is_none() && is_bl(w) {
            let Some(arg) = code.last_write_straight(k, 0) else {
                continue;
            };
            locked = match mov_x(words[arg]) {
                Some((0, m)) if m != 31 => code
                    .last_write_straight(arg, m)
                    .and_then(|def| is_mutex(def, m))
                    .map(|off| (k, m, off, target)),
                _ => is_mutex(arg, 0).map(|off| (k, 0, off, target)),
            };
        } else if let Some((lock_at, reg, off, _)) = locked
            && unlock.is_none()
            && is_b(w)
            && !(code.start <= target && target < end)
            && let Some(arg) = code.last_write_straight(k, 0)
            && (mov_x(words[arg]) == Some((0, reg))
                && reg != 0
                && code.preserved(lock_at + 1, arg, reg)
                || add_x_imm(words[arg])
                    .is_some_and(|(d, base, o)| d == 0 && is_picker(arg, base) && o == off))
        {
            unlock = Some(target);
        }
    }
    let (Some((lock_at, _, mutex, lock)), Some(unlock)) = (locked, unlock) else {
        return Err(bad("missing mutex lock/unlock chain"));
    };

    // 2. The view lookup on ScreenPicker*, and the view's intrusive list: its sentinel, head, node offset and node->next.
    let mut hits = Vec::new();
    for k in lock_at + 1..n {
        let Some((view, sn, sm, views_reg)) = smaddl(words[k]) else {
            continue;
        };
        let Some(views) = code
            .last_write_straight(k, views_reg)
            .and_then(|v| {
                ldr64_of(words[v]).filter(|&(d, base, _)| d == views_reg && is_picker(v, base))
            })
            .map(|(_, _, off)| off)
            .filter(|&off| field(off, 8))
        else {
            continue;
        };
        let Some(view_stride) = code.stride_factor(k, (sn, sm)) else {
            continue;
        };
        let counts = view_counts(code, lock_at + 1..k, views, &picker);
        let [view_count] = counts[..] else {
            continue;
        };
        let (mut heads, mut sentinels, mut node) = (Vec::new(), Vec::new(), None);
        for j in k + 1..n.min(k + 28) {
            if code.writes(j, view) {
                break;
            }
            let of_view = |l: Option<(u32, u32, i64)>, size: i64| {
                l.filter(|&(_, base, off)| base == view && field(off, size))
                    .map(|(d, _, off)| (j, d, off))
            };
            heads.extend(of_view(ldr64_of(words[j]), 8));
            sentinels.extend(of_view(add_x_imm(words[j]), 8));
            node = node.or(of_view(ldrsw(words[j]), 4));
        }
        let Some((node_at, node_reg, node_off)) = node else {
            continue;
        };
        let mut lists = Vec::new();
        for &(h, head_reg, head) in &heads {
            for &(s, sentinel, list) in &sentinels {
                let from = h.max(s) + 1;
                if list + 8 == head
                    && node_off > head
                    && (from..n.min(from + 4)).any(|j| {
                        let w = words[j];
                        w & 0xffe0fc1f == 0xeb00001f
                            && ((rn(w), rm(w)) == (head_reg, sentinel)
                                || (rn(w), rm(w)) == (sentinel, head_reg))
                    })
                {
                    lists.push((head_reg, head, list));
                }
            }
        }
        let [(head_reg, head, list)] = lists[..] else {
            continue;
        };
        // sub xCb, xHead, xNode, and node->next at +8
        let Some(sub) = (node_at + 1..n.min(node_at + 10)).find(|&j| {
            let w = words[j];
            w & 0xffe0fc00 == 0xcb000000 && (rn(w), rm(w)) == (head_reg, node_reg)
        }) else {
            continue;
        };
        let cb = rd(words[sub]);
        let mut nodes = 1u32 << head_reg;
        let has_next = (sub + 1..n.min(sub + 10)).any(|j| {
            let w = words[j];
            if w & 0xffe0fc00 == 0x8b000000
                && ((rn(w), rm(w)) == (cb, node_reg) || (rn(w), rm(w)) == (node_reg, cb))
            {
                nodes |= 1 << rd(w);
            }
            ldr64_of(w).is_some_and(|(_, base, off)| nodes >> base & 1 != 0 && off == 8)
        });
        if has_next {
            hits.push(UpdateLayout {
                lock,
                unlock,
                mutex,
                view: (view_stride, view_count, views),
                list,
                head,
                node: node_off,
            });
        }
    }
    if hits.len() != 1 {
        return Err(bad(&format!(
            "expected 1 intrusive-list view chain, got {}",
            hits.len()
        )));
    }
    Ok(hits.remove(0))
}

/// The one site of a kind, or the refusal that counts them
fn one<T>(mut hits: Vec<T>, what: &str) -> Located<T> {
    if hits.len() != 1 {
        return Err(MatchError(format!("{} {what} (need one)", hits.len())));
    }
    Ok(hits.remove(0))
}

/// The slot count offset of the `ldr wCap, [xSp, #off]; udiv wQ, wN, wCap; msub wS1, wQ, wCap, wN; strb wS1` that ends at s1 (`ScreenPicker::registerCallback`)
fn slot_count_offset(module: &Image, code: &Code, s1: usize) -> Option<i64> {
    let words = &code.words;
    let slot = rd(words[s1]);
    if slot == 31 {
        return None;
    }
    let picker = code.entry_x0();
    let targets = module.function(code.start, Vec::new()).branch_targets();
    let straight = |lo: usize, hi: usize, regs: u32| {
        (lo..hi).all(|k| code.written[k] & regs == 0 && !is_branch_or_call(words[k]))
    };
    for mi in (s1.saturating_sub(5)..s1).rev() {
        let w = words[mi];
        if w & 0xffe08000 != 0x1b008000 || rd(w) != slot || !straight(mi + 1, s1, 1 << slot) {
            continue;
        }
        let (q, cap, num) = (rn(w), rm(w), (w >> 10) & 31);
        if cap == 31 {
            continue;
        }
        for ui in (mi.saturating_sub(3)..mi).rev() {
            let w = words[ui];
            if w & 0xffe0fc00 != 0x1ac00800
                || (rd(w), rn(w), rm(w)) != (q, num, cap)
                || !straight(ui + 1, mi, 1 << q | 1 << cap | 1 << num)
            {
                continue;
            }
            for ci in (ui.saturating_sub(5)..ui).rev() {
                if is_branch_or_call(words[ci]) {
                    break;
                }
                if let Some((d, base, off)) = ldr_w(words[ci])
                    && d == cap
                    && picker[ci] >> base & 1 != 0
                    && 0 < off
                    && off < 0x1000
                {
                    if !(ci + 1..=s1).any(|k| targets.contains(&(code.start + 4 * k as i64))) {
                        return Some(off);
                    }
                    break;
                }
                if code.writes(ci, cap) {
                    break;
                }
            }
        }
    }
    None
}

/// `_adrp_global_target`: adrp xF, page at k, followed within three instructions by its add or its load of a GOT slot: (F, the address, the instruction after)
fn global_target(img: &[u8], text: &[u32], k: usize, end: usize) -> Option<(u32, i64, usize)> {
    let (f, page) = adrp_of(text[k], 4 * k as i64).filter(|&(f, _)| f != 31)?;
    for j in k + 1..end.min(k + 4) {
        if let Some((d, base, off)) = add_x_imm(text[j])
            && (d, base) == (f, f)
        {
            return Some((f, page + off, j + 1));
        }
        if let Some((d, base, off)) = ldr64_of(text[j])
            && (d, base) == (f, f)
            && 0 <= page + off
            && page + off <= img.len() as i64 - 8
        {
            return Some((f, rd64(img, (page + off) as usize) as i64, j + 1));
        }
    }
    None
}

/// `_locate_screen_pick_finalization`: the seven sites, by their code
pub(super) fn locate(module: &mut Image) -> Located<(i64, Found)> {
    let module = &*module;
    let img = module.image;
    let text = text_words_vec(img, module.text_end);
    let targets_of = |start: i64| module.function(start, Vec::new()).branch_targets();
    let at = |i: usize| 4 * i as i64;
    let callers = |to: i64| {
        text.iter()
            .enumerate()
            .filter(move |&(i, &w)| is_bl(w) && 4 * (i as i64 + disp26(w)) == to)
            .map(|(i, _)| i)
    };

    // ModelComponent::tryFinalize and ModelUnit::isRenderFinished: the loop of max(model->last_drawn_frame), as (first word, word it leaves to), closed by b.ne -24, or on
    // 1.5.0 by b.eq out; b -28.
    let mut loops: Vec<(i64, i64)> = scan_words(img, module.text_end, &[0x54ffff41])
        .into_iter()
        .map(|at| (at / 4 - 6, at / 4 + 1))
        .collect();
    for at in scan_words(img, module.text_end, &[0x17fffff9]) {
        let j = at / 4 - 1;
        if j >= 0 && text[j as usize] & 0xff00001f == 0x54000000 {
            loops.push((j - 6, j + disp19(text[j as usize])));
        }
    }
    let (mut mc_hits, mut mu_hits) = (Vec::new(), Vec::new());
    for (i, mut k) in loops {
        if i < 0 {
            continue;
        }
        let w = &text[i as usize..i as usize + 6];
        let (a, m, count) = (rd(w[0]), rn(w[3]), rd(w[5]));
        if w[0] & 0xfffffc00 != 0xf8408400 // ldr xA, [xB], #8
            || a == 31
            || w[1] != 0xf9400000 | a << 5 | a // ldr xA, [xA]
            || w[2] != 0xb9401800 | a << 5 | a // ldr wA, [xA, #0x18] (last_drawn_frame)
            || w[3] & 0xfffffc1f != 0x6b00001f | a << 16 // cmp wM, wA
            || m == 31
            || m == a
            || w[4] != 0x1a808000 | a << 16 | m << 5 | m // csel wM, wM, wA, hi
            || w[5] != 0xf1002000 | count << 5 | count
        // subs xC, xC, #8
        {
            continue;
        }
        let Some((start, end)) = module.fn_of(4 * i) else {
            continue;
        };
        let inside = |k: i64| start <= 4 * k && 4 * k < end;
        // the load of the frame counter where the loop leaves to (after one optional `b`)
        if !inside(k) {
            continue;
        }
        if is_b(text[k as usize]) {
            k += disp26(text[k as usize]);
            if !inside(k) {
                continue;
            }
        }
        if 4 * (k + 7) > end {
            continue;
        }
        let Some(global) = adrp_add_target(img, 4 * k) else {
            continue;
        };
        let w = &text[k as usize..k as usize + 7];
        let f = rd(w[0]);
        if f == 31
            || f == m
            || w[2] != 0xf9400000 | f << 5 | f // ldr xF, [xF]
            || w[3] != 0xb9400c00 | f << 5 | f // ldr wF, [xF, #0xc] (current_frame)
            || w[4] != 0x6b00001f | f << 16 | m << 5
        // cmp wM, wF
        {
            continue;
        }
        let site = 4 * (k + 4) - start;
        let targets = targets_of(start);
        let regs = [m as i64, f as i64, w[4] as i64, w[5] as i64];
        if w[5] & 0xff00001f == 0x54000002 && w[6] == 0x52800020 {
            // b.hs wait; mov w0, #1
            let wait = k + 5 + disp19(w[5]);
            if inside(wait)
                && matches!(text[wait as usize], 0x2a1f03e0 | 0x52800000) // mov w0, wzr
                && !targets.contains(&(4 * (k + 5)))
            {
                mc_hits.push((
                    start,
                    global,
                    [&[site, 4 * wait - start], &regs[..]].concat(),
                ));
            }
        } else if w[5] == 0x1a9f27e0
            && w[6] == RET
            && !targets.contains(&(4 * (k + 5)))
            && !targets.contains(&(4 * (k + 6)))
        {
            // cset w0, lo; ret
            mu_hits.push((start, global, [&[site], &regs[..]].concat()));
        }
    }
    let (mc_start, frame_counter, mc) = one(mc_hits, "ModelComponent::tryFinalize sites in main")?;
    let (mu_start, mu_global, mu) = one(mu_hits, "ModelUnit::isRenderFinished sites in main")?;
    if frame_counter != mu_global {
        return Err(MatchError(format!(
            "gsys frame counter global mismatch ({frame_counter:#x} vs {mu_global:#x})"
        )));
    }

    // GameModelController::tryFinalize, by its guard of the Camera / Compendium picker:
    //   ldr xA,[xG,#8]; cbz xA,skip; ldr xA,[xA]; tst xA,#1; ldr xB,[xS,#0x18]; csel xA,xA,xzr,eq; cmp xB,xA; b.ne skip; mov w0,wzr; strb wzr,[xG]
    let mut gmc_hits = Vec::new();
    for i in 5..text.len().saturating_sub(5) {
        if text[i] >> 16 != 0x9a9f {
            continue;
        }
        let w = &text[i - 5..i + 5];
        let (a, g, s, b_reg) = (rd(w[5]), rn(w[0]), rn(w[4]), rd(w[4]));
        if a == 31
            || w[5] != 0x9a9f0000 | a << 5 | a // csel xA, xA, xzr, eq
            || w[3] != 0xf240001f | a << 5 // tst xA, #1
            || w[2] != 0xf9400000 | a << 5 | a // ldr xA, [xA]
            || w[1] & 0xff00001f != 0xb4000000 | a // cbz xA, skip
            || w[0] & 0xfffffc1f != 0xf9400400 | a // ldr xA, [xG, #8]
            || g == 31
            || g == a
            || w[4] & 0xfffffc00 != 0xf9400c00 // ldr xB, [xS, #0x18]
            || matches!(s, 11 | 12 | 30 | 31)
            || b_reg == 31
            || b_reg == a
            || !(w[6] == 0xeb00001f | a << 16 | b_reg << 5
                || w[6] == 0xeb00001f | b_reg << 16 | a << 5) // cmp xB, xA
            || w[7] & 0xff00001f != 0x54000001 // b.ne skip
            || !matches!(w[8], 0x2a1f03e0 | 0x52800000) // mov w0, wzr
            || w[9] != 0x3900001f | g << 5
        // strb wzr, [xG]
        {
            continue;
        }
        let skip = i as i64 + 2 + disp19(w[7]);
        if i as i64 - 4 + disp19(w[1]) != skip {
            continue;
        }
        let Some((start, end)) = module.fn_of(at(i)) else {
            continue;
        };
        if !(start + 20 <= 4 * skip && 4 * skip < end - 4) {
            continue;
        }
        let si = skip as usize;
        let site = text[si];
        let d = rd(site);
        if site & 0xffffffe0 != 0xf9400c00 | s << 5 || d == 31 || d == s {
            continue; // ldr xD, [xS, #0x18]
        }
        // the dispatch right before it: ldr xG, [xMgr]; ldr xG, [xG, #ren_off]; cbz xG, skip; ldr xG, [xG, #cam_off]; cbnz xG, guard
        let w = &text[si - 5..si];
        let mgr = rn(w[0]);
        let renderer = imm12(w[1]) * 8;
        if w[0] & 0xfffffc00 != 0xf9400000
            || rd(w[0]) != g
            || matches!(mgr, 11 | 12 | 30 | 31)
            || mgr == s
            || w[1] & 0xffc003ff != 0xf9400000 | g << 5 | g
            || renderer == 0
            || w[2] & 0xff00001f != 0xb4000000 | g
            || skip - 3 + disp19(w[2]) != skip
            || w[3] & 0xffc003ff != 0xf9400000 | g << 5 | g
            || w[4] & 0xff00001f != 0xb5000000 | g
            || !(i as i64 - 7..=i as i64 - 5).contains(&(skip - 1 + disp19(w[4])))
        {
            continue;
        }
        // the SceneMgr global (or its GOT slot) loaded into xMgr earlier in the function, for the shared scrub helper
        let manager = ((start / 4) as usize..si - 5).rev().find_map(|k| {
            let (_, page) = adrp_of(text[k], at(k)).filter(|&(d, _)| d == mgr)?;
            (k + 1..(si - 5).min(k + 4)).find_map(|j| {
                let same = |&(d, base, _): &(u32, u32, i64)| (d, base) == (mgr, mgr);
                ldr64_of(text[j])
                    .filter(same)
                    .map(|(_, _, off)| (page + off, true))
                    .or_else(|| {
                        add_x_imm(text[j])
                            .filter(same)
                            .map(|(_, _, off)| (page + off, false))
                    })
            })
        });
        let Some((mgr_addr, mgr_is_got)) = manager else {
            continue;
        };
        gmc_hits.push((
            start,
            end,
            vec![
                4 * skip - start,
                s as i64,
                d as i64,
                mgr_addr,
                mgr_is_got as i64,
                renderer,
                site as i64,
            ],
        ));
    }
    let (gmc_start, gmc_end, mut gmc) =
        one(gmc_hits, "GameModelController::tryFinalize sites in main")?;

    // InstancedModel::isRenderFinished: the direct callee of that function that compares last_drawn_frame with the same frame counter
    let mut im_hits = Vec::new();
    let mut seen = Vec::new();
    for ci in (gmc_start / 4) as usize..(gmc_end / 4) as usize {
        let callee = 4 * (ci as i64 + disp26(text[ci]));
        if !is_bl(text[ci]) || seen.contains(&callee) {
            continue;
        }
        let Some(&end) = module.functions.get(&callee) else {
            continue;
        };
        seen.push(callee);
        let (lo, hi) = ((callee / 4) as usize, (end / 4) as usize);
        for k in lo..hi.saturating_sub(5) {
            let Some((f, global, next)) = global_target(img, &text, k, hi) else {
                continue;
            };
            if global != frame_counter || next + 3 >= hi {
                continue;
            }
            let w = &text[next..next + 4];
            let (m, r) = (rn(w[2]), rd(w[3]));
            if w[0] == 0xf9400000 | f << 5 | f // ldr xF, [xF]
                && w[1] == 0xb9400c00 | f << 5 | f // ldr wF, [xF, #0xc]
                && w[2] & 0xfffffc1f == 0x6b00001f | f << 16 // cmp wM, wF
                && m != 31
                && m != f
                && w[3] & 0xffffffe0 == 0x1a9f27e0 // cset wR, lo
                && r != 31
                && !targets_of(callee).contains(&at(next + 3))
            {
                let site = at(next + 2) - callee;
                im_hits.push((
                    callee,
                    vec![site, m as i64, f as i64, r as i64, w[2] as i64, w[3] as i64],
                ));
            }
        }
    }
    let (im_start, im) = one(
        im_hits,
        "InstancedModel::isRenderFinished sites called from GameModelController::tryFinalize",
    )?;

    // ScreenPicker::read's pointer callback: ldr xA, [xC]; mov x0, xC; ldr x1, [xS, #0x10]; ldr xA, [xA, #0x18]; blr xA; ldrb wB, [xC, #8]; b ...
    let mut spr_hits = Vec::new();
    for i in 2..text.len().saturating_sub(5) {
        if text[i] & 0xfffffc1f != 0xf9400801 {
            continue;
        }
        let w = &text[i - 2..i + 5];
        let (s, c, a) = (rn(w[2]), rm(w[1]), rd(w[0]));
        if !matches!(s, 0 | 1 | 31)
            && w[1] & 0xffe0ffff == 0xaa0003e0
            && !matches!(c, 0 | 1 | 31)
            && c != s
            && w[0] & 0xffffffe0 == 0xf9400000 | c << 5
            && !matches!(a, 0 | 1 | 31)
            && a != c
            && a != s
            && w[3] == 0xf9400c00 | a << 5 | a
            && w[4] == 0xd63f0000 | a << 5
            && w[5] & 0xffffffe0 == 0x39402000 | c << 5
            && is_b(w[6])
            && let Some((start, _)) = module.fn_of(at(i))
        {
            spr_hits.push((start, i, s, c));
        }
    }
    let (spr_start, spr_at, s, c) = one(
        spr_hits,
        "ScreenPicker::read pointer-callback sites in main",
    )?;
    let read = read_layout(
        &Code::read(module, spr_start)?,
        spr_at - 2 - (spr_start / 4) as usize,
        s,
        c,
    )?;

    // ScreenPicker::registerCallback: mov wR, #2; strb wR, [xC, #0x37] (cb->skip_frames) after slot[0] ([xC, #0x35]) and slot[1] ([xC, #0x36], modulo the slot count)
    let mut reg_hits = Vec::new();
    for i in 16..text.len().saturating_sub(1) {
        let (w, next) = (text[i], text[i + 1]);
        let (r, c) = (rd(w), rn(next));
        if w & 0xffffffe0 != 0x52800040 || r == 31 || next & 0xfffffc1f != 0x3900dc00 | r || c == 31
        {
            continue;
        }
        let Some((start, _)) = module.fn_of(at(i)) else {
            continue;
        };
        let first = (start / 4) as usize;
        let window = register_callback_window(first, i);
        let stores = |off: u32| {
            window
                .clone()
                .rev()
                .find(|&k| text[k] & 0xffffffe0 == 0x39000000 | off << 10 | c << 5)
        };
        if let (Some(_), Some(slot1)) = (stores(0x35), stores(0x36))
            && let Some(slots) =
                slot_count_offset(module, &Code::read(module, start)?, slot1 - first)
        {
            reg_hits.push((start, vec![at(i) - start, r as i64, w as i64], slots));
        }
    }
    let (reg_start, reg, slots) = one(
        reg_hits,
        "ScreenPicker::registerCallback skip_frames sites in main",
    )?;

    // PreActorModelHandle::freeWrapper: mov x0, xW; bl free; str xzr, [xH, #8] right after destroying wrapper->0x30 and wrapper->8
    let mut fw_hits = Vec::new();
    for i in 10..text.len() {
        if text[i] & 0xfffffc1f != 0xf900041f {
            continue;
        }
        let w = &text[i - 10..i];
        let (h, wrapper) = (rn(text[i]), rm(w[8]));
        if h != 31
            && is_bl(w[9])
            && w[8] & 0xffe0ffff == 0xaa0003e0
            && !matches!(wrapper, 0 | 30 | 31)
            && wrapper != h
            && is_bl(w[7])
            && w[6] == 0x91002000 | wrapper << 5 // add x0, xW, #8
            && is_bl(w[5])
            && w[4] == 0xaa1f03e1 // mov x1, xzr
            && w[3] == 0x9100c000 | wrapper << 5 // add x0, xW, #0x30
            && w[..3].contains(&(0xf9400400 | h << 5 | wrapper)) // ldr xW, [xH, #8]
            && let Some((start, _)) = module.fn_of(at(i))
            && !targets_of(start).contains(&at(i - 2))
        {
            fw_hits.push((start, vec![at(i - 2) - start, wrapper as i64, w[8] as i64]));
        }
    }
    let (fw_start, fw) = one(fw_hits, "PreActorModelHandle::freeWrapper sites in main")?;

    // ScreenPicker::update, the one function that calls ScreenPicker::read: the same view layout, the mutex and the callbacks' list
    let mut updates: Vec<i64> = callers(spr_start)
        .filter_map(|i| module.fn_of(at(i)))
        .map(|(start, _)| start)
        .collect();
    updates.dedup();
    let update_start = one(
        updates,
        "ScreenPicker::update callers of ScreenPicker::read",
    )?;
    let update = update_layout(&Code::read(module, update_start)?)?;
    let view = (read.view_stride, read.view_count, read.views);
    if view != update.view {
        let (a, u) = (view, update.view);
        return Err(MatchError(format!(
            "ScreenPicker::read/update view layout mismatch ({:#x}/{:#x}/{:#x} vs {:#x}/{:#x}/{:#x})",
            a.0, a.1, a.2, u.0, u.1, u.2
        )));
    }
    if !distinct(&[read.view_count, read.views, slots, update.mutex]) {
        return Err(MatchError(format!(
            "ScreenPicker field offset collision ({:#x}, {:#x}, {slots:#x}, {:#x})",
            read.view_count, read.views, update.mutex
        )));
    }
    if !distinct(&[
        read.block,
        read.block + read.table,
        read.readback,
        read.stride,
        update.list,
        update.head,
        update.node,
    ]) {
        return Err(MatchError(
            "ScreenPicker::View field offset collision".into(),
        ));
    }

    // ScreenPickerMgr::update passes [x0, #8] (picker 0) to it, and its caller loads the manager from [SceneRenderer, #off].
    let mut managers: Vec<i64> = callers(update_start)
        .filter(|&i| i >= 2 && text[i - 2..i].iter().any(|u| u & 0xfffffc1f == 0xf9400400))
        .filter_map(|i| module.fn_of(at(i)))
        .map(|(start, _)| start)
        .collect();
    managers.dedup();
    let manager_update = one(
        managers,
        "ScreenPickerMgr::update callers of ScreenPicker::update",
    )?;
    let mut offsets: Vec<i64> = callers(manager_update)
        .flat_map(|i| &text[i.saturating_sub(3)..i])
        .filter(|&&u| u & 0xffc0001f == 0xf9400000)
        .map(|&u| imm12(u) * 8)
        .filter(|&off| off > 0)
        .collect();
    offsets.sort_unstable();
    offsets.dedup();
    gmc.push(one(offsets, "ScreenPickerMgr offsets on SceneRenderer")?);
    gmc.extend([update.lock, update.unlock]);

    Ok((
        mc_start,
        Found {
            values: vec![
                ("mc", mc),
                ("mu", mu),
                ("im", im),
                (
                    "spr",
                    vec![at(spr_at) - spr_start, s as i64, text[spr_at] as i64],
                ),
                ("reg", reg),
                ("gmc", gmc),
                ("fw", fw),
                (
                    "layout",
                    vec![
                        read.view_stride,
                        update.mutex,
                        read.view_count,
                        read.views,
                        update.list,
                        update.head,
                        update.node,
                        slots,
                        read.readback,
                        read.block,
                        read.stride,
                        read.align_slot,
                        read.table,
                        read.field0,
                    ],
                ),
            ],
            others: vec![
                ("model unit render finished", mu_start),
                ("instanced model render finished", im_start),
                ("screen picker read", spr_start),
                ("screen picker register callback", reg_start),
                ("game model controller try finalize", gmc_start),
                ("pre actor model free wrapper", fw_start),
            ],
        },
    ))
}

/// An instruction of the scrub helper: a word, one whose operand depends on where it stands, or a label
#[derive(Clone, Copy)]
enum Op {
    W(u32),
    /// a cbz / b.cond (its word without the displacement) to a label
    To(u32, &'static str),
    /// a tbz to a label
    Tbz(u32, &'static str),
    Adrp(u32, i64),
    Bl(i64),
    Label(&'static str),
}

fn emit_ops(ctx: &mut StubCtx, ops: &[Op]) -> Res<()> {
    let mut labels = Vec::new();
    let mut pc = ctx.here();
    for op in ops {
        match op {
            Op::Label(name) => labels.push((*name, pc)),
            _ => pc += 4,
        }
    }
    for op in ops {
        let here = ctx.here();
        let disp = |name: &str| {
            let to = labels.iter().find(|(n, _)| *n == name).unwrap().1;
            ((to - here) >> 2) as u32
        };
        let w = match *op {
            Op::Label(_) => continue,
            Op::W(w) => w,
            Op::To(w, name) => w | (disp(name) & 0x7ffff) << 5,
            Op::Tbz(w, name) => w | (disp(name) & 0x3fff) << 5,
            Op::Adrp(reg, to) => adrp(reg, here, to)?,
            Op::Bl(to) => bl(here, to)?,
        };
        ctx.emit(w);
    }
    Ok(())
}

/// `stub_screen_pick_finalization`
pub(super) fn stub(ctx: &mut StubCtx) -> Res<()> {
    use Op::*;
    fn found<const N: usize>(ctx: &StubCtx, key: &str) -> Res<[i64; N]> {
        <[i64; N]>::try_from(ctx.found_get(key)?)
            .map_err(|_| crate::Fail::new("ValueError: wrong number of values to unpack"))
    }
    /// the start of the stub: `[b stub, nop]` over the two words of a site (or `[b stub]` over one)
    fn detour(ctx: &mut StubCtx, site: i64, entry: i64, words: usize, why: &str) -> Res<()> {
        let w = [b(site, entry)?, NOP];
        ctx.put(site, &w[..words], why);
        Ok(())
    }
    let other = |ctx: &StubCtx, label: &str| {
        ctx.other(label)
            .ok_or_else(|| crate::Fail::new(format!("KeyError: {label:?}")))
    };
    let two = |a: i64, b: i64| word_hex(a as u32) + &word_hex(b as u32);
    let back = |ctx: &mut StubCtx, to: i64| -> Res<()> {
        let w = b(ctx.here(), to)?;
        ctx.emit(w);
        Ok(())
    };

    // 1. ModelComponent::tryFinalize: max_drawn_frame + 3 < current_frame when max_drawn_frame != 0.
    let [off, wait, m, f, cmp, bhs] = found::<6>(ctx, "mc")?;
    let (site, m, f) = (ctx.base + off, m as u32, f as u32);
    ctx.site(site, &two(cmp, bhs))?;
    let entry = ctx.here();
    for w in [
        0x34000060 | m,                // cbz wM, +12 (never drawn: compare 0 with wF)
        0x31000c00 | m << 5 | m,       // adds wM, wM, #3
        0x54000062,                    // b.hs +12 (overflow: wait)
        0x6b00001f | f << 16 | m << 5, // cmp wM, wF
        0x54000043,                    // b.lo +8 (allow)
    ] {
        ctx.emit(w);
    }
    back(ctx, ctx.base + wait)?;
    back(ctx, site + 8)?;
    detour(
        ctx,
        site,
        entry,
        2,
        "wait 3 extra frames for ScreenPicker readback before freeing model/actor",
    )?;

    // 2. ModelUnit::isRenderFinished: the same three frames for CrowdModel / ReplaceModel / SpecialFigure / Terrain.
    let [off, m, f, cmp, cset] = found::<5>(ctx, "mu")?;
    let (site, m, f) = (
        other(ctx, "model unit render finished")? + off,
        m as u32,
        f as u32,
    );
    ctx.site(site, &two(cmp, cset))?;
    let entry = ctx.here();
    for w in [
        0x340000a0 | m,          // cbz wM, +20 (never drawn: compare 0 with wF)
        0x31000c00 | m << 5 | m, // adds wM, wM, #3
        0x54000063,              // b.lo +12 (no overflow: compare)
        0x2a1f03e0,              // mov w0, wzr
        RET,
        0x6b00001f | f << 16 | m << 5, // cmp wM, wF
        0x1a9f27e0,                    // cset w0, lo
        RET,
    ] {
        ctx.emit(w);
    }
    detour(
        ctx,
        site,
        entry,
        2,
        "wait 3 extra frames for ScreenPicker readback in ModelUnit::isRenderFinished",
    )?;

    // 3. InstancedModel::isRenderFinished (the bit 8 path of GameModelController): the same three frames.
    let [off, m, f, r, cmp, cset] = found::<6>(ctx, "im")?;
    let site = other(ctx, "instanced model render finished")? + off;
    let (m, f, r) = (m as u32, f as u32, r as u32);
    ctx.site(site, &two(cmp, cset))?;
    let entry = ctx.here();
    for w in [
        0x340000a0 | m,          // cbz wM, +20
        0x31000c00 | m << 5 | m, // adds wM, wM, #3
        0x54000063,              // b.lo +12
        0x2a1f03e0 | r,          // mov wR, wzr
    ] {
        ctx.emit(w);
    }
    back(ctx, site + 8)?;
    ctx.emit(0x6b00001f | f << 16 | m << 5); // cmp wM, wF
    ctx.emit(0x1a9f27e0 | r); // cset wR, lo
    back(ctx, site + 8)?;
    detour(
        ctx,
        site,
        entry,
        2,
        "wait 3 extra frames for ScreenPicker readback in InstancedModel::isRenderFinished",
    )?;

    // 4. ScreenPicker::read: the slot's pointer is read once, so a skipped Analyze pass or a late GPU write never replays it.
    let [off, s, word] = found::<3>(ctx, "spr")?;
    let site = other(ctx, "screen picker read")? + off;
    ctx.site(site, &word_hex(word as u32))?;
    let entry = ctx.here();
    ctx.emit(ldrx(1, s as u32, 2)); // ldr x1, [xS, #0x10] (original)
    ctx.emit(strx(31, s as u32, 2));
    back(ctx, site + 4)?;
    detour(
        ctx,
        site,
        entry,
        1,
        "zero ScreenPicker readback pointer slot after reading so stale pointers cannot replay",
    )?;

    // 5. ScreenPicker::registerCallback: skip_frames 3, so update(F1) does not read the ring's slot that draw(F1) has not written yet.
    let [off, r, word] = found::<3>(ctx, "reg")?;
    let site = other(ctx, "screen picker register callback")? + off;
    ctx.site(site, &word_hex(word as u32))?;
    ctx.put(
        site,
        &[0x52800060 | r as u32],
        "initialize ScreenPicker callback skip_frames to 3 so unwritten ping-pong slot is not read on frame F1",
    );

    // The helper of the last two, scrub(x0 = P): zero *P and, under screen picker 0's mutex, clear every active callback and every readback slot that holds P.
    let [
        gmc_off,
        gmc_s,
        gmc_d,
        manager,
        manager_is_got,
        renderer,
        gmc_word,
        pickers,
        lock,
        unlock,
    ] = found::<10>(ctx, "gmc")?;
    let [
        view_stride,
        mutex,
        view_count,
        views,
        list,
        head,
        node,
        slots,
        readback,
        block,
        stride,
        align_slot,
        table,
        field0,
    ] = found::<14>(ctx, "layout")?;
    let ldr = |t: u32, n: u32, off: i64| W(ldrx(t, n, off as u32 / 8));
    let ldr32 = |t: u32, n: u32, off: i64| W(0xb9400000 | (off as u32 / 4) << 10 | n << 5 | t);
    let add = |d: u32, n: u32, imm: i64| W(addi(d, n, imm as u32, 0));
    let cbz = |t: u32, label: &'static str| To(0xb4000000 | t, label);
    let cbzw = |t: u32, label: &'static str| To(0x34000000 | t, label);
    let (eq, ne, le) = (0x54000000, 0x54000001, 0x5400000d);
    let low = (manager & 0xfff) as u32;
    let scrub = ctx.here();
    emit_ops(
        ctx,
        &[
            cbz(0, "ret"),
            W(strx(31, 0, 0)), // *P = 0
            Adrp(12, manager),
            W(if manager_is_got != 0 {
                ldrx(12, 12, low / 8)
            } else {
                addi(12, 12, low, 0)
            }),
            cbz(12, "ret"),
            ldr(12, 12, 0), // SceneMgr
            cbz(12, "ret"),
            ldr(12, 12, renderer), // SceneRenderer
            cbz(12, "ret"),
            ldr(12, 12, pickers), // ScreenPickerMgr
            cbz(12, "ret"),
            ldr(12, 12, 8), // screen picker 0
            cbz(12, "ret"),
            W(stp_pre(27, 30, 31, -80)),
            W(stp(19, 20, 31, 16)),
            W(stp(21, 22, 31, 32)),
            W(stp(23, 24, 31, 48)),
            W(stp(25, 26, 31, 64)),
            W(movx(20, 0)),  // x20 = P
            W(movx(21, 12)), // x21 = screen picker 0
            add(0, 21, mutex),
            Bl(lock),
            ldr32(27, 21, view_count),
            W(0x7100001f | 27 << 5), // cmp w27, #0
            To(le, "unlock"),
            ldr(26, 21, views),
            cbz(26, "unlock"),
            Label("view"),
            // the active callbacks of view->list
            add(22, 26, list), // the sentinel
            ldr(23, 26, head), // node
            cbz(23, "slots"),
            W(cmpr(23, 22)),
            To(eq, "slots"),
            W(0xb9800000 | (node as u32 / 4) << 10 | 26 << 5 | 24), // ldrsw x24, [x26, #node]
            Label("callback"),
            W(0xcb000000 | 24 << 16 | 23 << 5 | 25), // sub x25, x23, x24: cb = node - node_off
            ldr(23, 23, 8),                          // node->next
            W(0x39402000 | 25 << 5 | 8),             // ldrb w8, [x25, #8]: cb->flags
            Tbz(0x36080008, "next callback"),        // tbz w8, #1
            W(movx(0, 25)),
            ldr(8, 25, 0),
            ldr(8, 8, 0x10), // cb->getPtr()
            W(blr(8)),
            W(cmpr(0, 20)),
            To(ne, "next callback"),
            W(movx(0, 25)),
            W(movx(1, 31)),
            ldr(8, 25, 0),
            ldr(8, 8, 0x18), // cb->setPtr(NULL)
            W(blr(8)),
            Label("next callback"),
            cbz(23, "slots"),
            W(cmpr(23, 22)),
            To(ne, "callback"),
            // the slots of view->readback_buf, by the block's getAlign() and member table as ScreenPicker::read finds them
            Label("slots"),
            ldr32(22, 21, slots),
            W(0x7100001f | 22 << 5), // cmp w22, #0
            To(le, "next view"),
            ldr(23, 26, readback),
            cbz(23, "next view"),
            ldr32(24, 26, stride),
            add(25, 26, block),
            ldr(8, 25, 0),
            cbz(8, "next view"),
            ldr(8, 8, align_slot),
            cbz(8, "next view"),
            W(movx(0, 25)),
            W(blr(8)), // w0 = align
            cbzw(0, "next view"),
            W(0x0b000000 | 24 << 5 | 10),            // add w10, w24, w0
            W(0x51000400 | 10 << 5 | 10),            // sub w10, w10, #1
            W(0x4b0003e0 | 11),                      // neg w11, w0
            W(0x0a000000 | 11 << 16 | 10 << 5 | 10), // and w10, w10, w11: the aligned stride
            cbzw(10, "next view"),
            ldr(11, 25, table),
            cbz(11, "next view"),
            ldr(11, 11, 0),
            cbz(11, "next view"),
            ldr32(11, 11, field0),
            W(0x8b000000 | 11 << 16 | 23 << 5 | 23), // add x23, x23, x11
            Label("slot"),
            ldr(12, 23, 0x10), // slot->ptr
            W(cmpr(12, 20)),
            To(ne, "next slot"),
            W(strx(31, 23, 2)),
            Label("next slot"),
            W(0x8b000000 | 10 << 16 | 23 << 5 | 23), // add x23, x23, x10
            W(0x71000400 | 22 << 5 | 22),            // subs w22, w22, #1
            To(ne, "slot"),
            Label("next view"),
            add(26, 26, view_stride),
            W(0x71000400 | 27 << 5 | 27), // subs w27, w27, #1
            To(ne, "view"),
            Label("unlock"),
            add(0, 21, mutex),
            Bl(unlock),
            W(ldp(25, 26, 31, 64)),
            W(ldp(23, 24, 31, 48)),
            W(ldp(21, 22, 31, 32)),
            W(ldp(19, 20, 31, 16)),
            W(ldp_post(27, 30, 31, 80)),
            Label("ret"),
            W(RET),
        ],
    )?;

    // 6. GameModelController::tryFinalize: this->0x20 out of screen picker 0.
    let site = other(ctx, "game model controller try finalize")? + gmc_off;
    let s = gmc_s as u32;
    ctx.site(site, &word_hex(gmc_word as u32))?;
    let entry = ctx.here();
    ctx.emit(ldrx(11, s, 4)); // ldr x11, [xS, #0x20]
    ctx.emit(0xb40000a0 | 11); // cbz x11, +20 (skip the call)
    ctx.emit(stp_pre(s, 30, 31, -16));
    ctx.emit(movx(0, 11));
    let w = bl(ctx.here(), scrub)?;
    ctx.emit(w);
    ctx.emit(ldp_post(s, 30, 31, 16));
    ctx.emit(ldrx(gmc_d as u32, s, 3)); // ldr xD, [xS, #0x18] (original)
    back(ctx, site + 4)?;
    detour(
        ctx,
        site,
        entry,
        1,
        "clear *GameModelController->0x20 and scrub ScreenPicker #0 callbacks and readback_buf on tryFinalize",
    )?;

    // 7. PreActorModelHandle::freeWrapper: &wrapper->0x40 out of screen picker 0 before the wrapper is freed.
    let [off, wrapper, word] = found::<3>(ctx, "fw")?;
    let site = other(ctx, "pre actor model free wrapper")? + off;
    let wrapper = wrapper as u32;
    ctx.site(site, &word_hex(word as u32))?;
    let entry = ctx.here();
    ctx.emit(stp_pre(wrapper, 30, 31, -16));
    ctx.emit(addi(0, wrapper, 0x40, 0));
    let w = bl(ctx.here(), scrub)?;
    ctx.emit(w);
    ctx.emit(ldp_post(wrapper, 30, 31, 16));
    ctx.emit(movx(0, wrapper)); // (original)
    back(ctx, site + 4)?;
    detour(
        ctx,
        site,
        entry,
        1,
        "clear wrapper->0x40 and scrub ScreenPicker #0 callbacks and readback_buf before freeing PreActorModelWrapper",
    )
}

/// Backward search window for `ScreenPicker::registerCallback` slot stores (saturates safely for `i < 18`).
#[inline]
fn register_callback_window(first: usize, i: usize) -> std::ops::Range<usize> {
    first.max(i.saturating_sub(18))..i
}

#[cfg(test)]
mod tests {
    use super::register_callback_window;

    #[test]
    fn register_callback_window_does_not_underflow_at_low_indices() {
        assert_eq!(register_callback_window(0, 16), 0..16);
        assert_eq!(register_callback_window(0, 17), 0..17);
        assert_eq!(register_callback_window(10, 16), 10..16);
        assert_eq!(register_callback_window(0, 18), 0..18);
        assert_eq!(register_callback_window(0, 30), 12..30);
        assert_eq!(register_callback_window(20, 30), 20..30);
    }
}
