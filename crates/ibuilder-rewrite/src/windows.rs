//! Exclusive windows (`ldxr ... stxr` sequences that use x18): finding them, checking their branches, and the patch
//! copies `site_window` / `site_retry_window` (`patch_nso.py` "Exclusive windows").

use crate::ins::{
    dis, has18, is_cond_branch_or_b, last_imm, num, op_reg_name, pick, regs_in, subst,
};
use crate::rewriter::{KEY_K18, Rw};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, NOP};
use ibuilder_a64::cs::Ins;
use std::collections::{HashMap, HashSet};

pub const EXCL_LD: [&str; 8] = [
    "ldxr", "ldaxr", "ldxp", "ldaxp", "ldxrb", "ldaxrb", "ldxrh", "ldaxrh",
];
pub const EXCL_ST: [&str; 8] = [
    "stxr", "stlxr", "stxp", "stlxp", "stxrb", "stlxrb", "stxrh", "stlxrh",
];

pub fn is_ld(m: &str) -> bool {
    EXCL_LD.contains(&m)
}
pub fn is_st(m: &str) -> bool {
    EXCL_ST.contains(&m)
}

fn excl_kind(m: &str) -> String {
    m.replace("ldax", "ldx").replace("stlx", "stx")[2..].to_string()
}

pub type SplitParts = (Vec<Ins>, Option<i64>, Vec<Ins>);

enum SplitWindow {
    Found(SplitParts),
    RetryOfEarlier,
    None,
}

/// An exclusive load that reaches a non-adjacent store-exclusive with no fall-through before the tail:
/// 1) through an unconditional `b` over an unrelated block (Plants vs. Zombies: Battle for Neighborville);
/// 2) store-first compare-exchange (Super Mario Party 1.0.0), where the unequal fall-through clears the
///    reservation via `clrex` or `b clrex`.
fn split_window(
    insl: &[Ins],
    i: usize,
    by_addr: &HashMap<i64, usize>,
    out_stores: &HashSet<i64>,
) -> SplitWindow {
    let load = &insl[i];
    let mut k = i + 1;
    let mut branched = false;
    while k < insl.len() && k - i < 16 {
        if insl[k].address != insl[k - 1].address + 4 {
            return SplitWindow::None;
        }
        let m = insl[k].mn();
        if m == "b.eq"
            && !branched
            && k - i <= 8
            && let Some(&pos) = by_addr.get(&last_imm(&insl[k]))
            && pos + 1 < i
        {
            let (st, status) = (&insl[pos], &insl[pos + 1]);
            if status.address == st.address + 4
                && is_st(st.mn())
                && excl_kind(load.mn()) == excl_kind(st.mn())
                && load.ops.last().map(|o| o.base) == st.ops.last().map(|o| o.base)
                && op_reg_name(load, 0).as_bytes().first() == op_reg_name(st, 1).as_bytes().first()
                && status.mn() == "cbnz"
                && status.ops.first().map(|o| o.reg) == st.ops.first().map(|o| o.reg)
                && last_imm(status) == load.address
                && k + 1 < insl.len()
                && insl[k + 1].address == insl[k].address + 4
            {
                let end = {
                    let e = &insl[k + 1];
                    if e.mn() == "b" {
                        by_addr.get(&last_imm(e)).map(|&q| &insl[q])
                    } else {
                        Some(e)
                    }
                };
                if end.is_some_and(|e| e.mn() == "clrex") {
                    if out_stores.contains(&st.address) {
                        return SplitWindow::RetryOfEarlier;
                    }
                    if pos > 0
                        && insl[pos - 1].address + 4 == st.address
                        && matches!(
                            insl[pos - 1].mn(),
                            "b" | "ret" | "br" | "udf" | "brk" | "hlt"
                        )
                    {
                        return SplitWindow::Found((
                            insl[i..=k].to_vec(),
                            Some(insl[k].address + 4),
                            vec![st.clone(), status.clone()],
                        ));
                    }
                    return SplitWindow::None;
                }
            }
        }
        if m == "b" {
            let tgt = last_imm(&insl[k]);
            let Some(&pos) = by_addr.get(&tgt) else {
                return SplitWindow::None;
            };
            if pos == 0 || pos == k + 1 || (i <= pos && pos <= k) {
                return SplitWindow::None;
            }
            if insl[pos - 1].address + 4 != insl[pos].address
                || !matches!(
                    insl[pos - 1].mn(),
                    "b" | "ret" | "br" | "udf" | "brk" | "hlt"
                )
            {
                return SplitWindow::None;
            }
            let mut j = pos;
            while j < insl.len() && (k - i + 1) + (j - pos) < 16 {
                if j > pos && insl[j].address != insl[j - 1].address + 4 {
                    return SplitWindow::None;
                }
                let mj = insl[j].mn();
                if is_st(mj) {
                    if j + 1 < insl.len()
                        && insl[j + 1].address == insl[j].address + 4
                        && matches!(insl[j + 1].mn(), "cbz" | "cbnz")
                    {
                        j += 1;
                    }
                    let seg1 = &insl[i..=k];
                    let seg2 = &insl[pos..=j];
                    if seg1
                        .iter()
                        .any(|a| seg2.iter().any(|b| a.address == b.address))
                    {
                        return SplitWindow::None;
                    }
                    return SplitWindow::Found((seg1.to_vec(), None, seg2.to_vec()));
                }
                if is_ld(mj)
                    || matches!(
                        mj,
                        "clrex" | "b" | "ret" | "bl" | "br" | "blr" | "udf" | "brk" | "hlt" | "svc"
                    )
                {
                    return SplitWindow::None;
                }
                j += 1;
            }
            return SplitWindow::None;
        }
        if is_st(m)
            || is_ld(m)
            || matches!(
                m,
                "clrex" | "ret" | "bl" | "br" | "blr" | "udf" | "brk" | "hlt" | "svc"
            )
        {
            return SplitWindow::None;
        }
        if matches!(m, "cbz" | "cbnz" | "tbz" | "tbnz") || m.starts_with("b.") {
            branched = true;
        }
        k += 1;
    }
    SplitWindow::None
}

/// the exclusive windows of a function: an exclusive load to the next exclusive store within 16 instructions that
/// names x18 somewhere, plus split windows (non-adjacent store-exclusive via `b` or store-first `b.eq`)
pub fn find_windows(insl: &[Ins]) -> (Vec<Vec<Ins>>, Vec<SplitParts>) {
    let mut out = Vec::new();
    let mut splits = Vec::new();
    let mut by_addr: Option<HashMap<i64, usize>> = None;
    let mut out_stores: HashSet<i64> = HashSet::new();
    for i in 0..insl.len() {
        if !is_ld(insl[i].mn()) {
            continue;
        }
        let by = by_addr.get_or_insert_with(|| {
            insl.iter()
                .enumerate()
                .map(|(idx, x)| (x.address, idx))
                .collect()
        });
        match split_window(insl, i, by, &out_stores) {
            SplitWindow::Found(sp) => {
                if sp.0.iter().chain(sp.2.iter()).any(has18) {
                    splits.push(sp);
                }
                continue;
            }
            SplitWindow::RetryOfEarlier => continue,
            SplitWindow::None => {}
        }
        let mut j = i;
        while j < insl.len() && !is_st(insl[j].mn()) {
            j += 1;
        }
        if j >= insl.len() || j - i >= 16 {
            continue;
        }
        // Another exclusive load before the store: this one has no store of its own (a retry block)
        if insl[i + 1..j].iter().any(|x| is_ld(x.mn())) {
            continue;
        }
        let st_addr = insl[j].address;
        if j + 1 < insl.len() && matches!(insl[j + 1].mn(), "cbz" | "cbnz") {
            j += 1;
        }
        let seg = &insl[i..=j];
        if seg.iter().any(has18) {
            out.push(seg.to_vec());
            out_stores.insert(st_addr);
        }
    }
    (out, splits)
}

/// An adrp inside a window, copied to pc: the same page from the copy's address (x18 as its stand-in S)
fn window_adrp(x: &Ins, s: u32, pc: i64) -> Res<u32> {
    let rd = num(op_reg_name(x, 0));
    Ok(asm::adrp(
        if rd == Some(18) {
            s
        } else {
            rd.ok_or_else(|| Fail::new("adrp register"))?
        },
        pc,
        x.ops[1].imm,
    )?)
}

/// For windows with a B, reject exits that carry a reservation through a stub's store.
fn check_window_branches(seg: &[Ins]) -> Res<()> {
    if !seg.iter().any(|x| x.mn() == "b") {
        return Ok(());
    }
    if !seg.windows(2).all(|p| p[1].address == p[0].address + 4) {
        return Err(Fail::new(format!(
            "noncontiguous window {:x}",
            seg[0].address
        )));
    }
    let by_addr: HashMap<i64, &Ins> = seg.iter().map(|x| (x.address, x)).collect();
    let mut pending: Vec<(i64, bool)> = vec![(seg[0].address, false)];
    let mut seen: HashSet<(i64, bool)> = HashSet::new();
    while let Some((addr, mut live)) = pending.pop() {
        let Some(x) = by_addr.get(&addr) else {
            if live {
                // Python's `{addr:x}` of a target before the module's start is `-bfc`, not two's complement
                let a = if addr < 0 {
                    format!("-{:x}", -addr)
                } else {
                    format!("{addr:x}")
                };
                return Err(Fail::new(format!(
                    "branch leaves window with live reservation {a}"
                )));
            }
            continue;
        };
        if !seen.insert((addr, live)) {
            continue;
        }
        let m = x.mn();
        if is_ld(m) {
            live = true;
        } else if is_st(m) || m == "clrex" {
            live = false;
        }
        if m == "b" {
            pending.push((last_imm(x), live));
        } else if matches!(m, "cbz" | "cbnz" | "tbz" | "tbnz") || m.starts_with("b.") {
            pending.push((last_imm(x), live));
            pending.push((addr + 4, live));
        } else {
            pending.push((addr + 4, live));
        }
    }
    Ok(())
}

fn rewrite_branch(w: u32, m: &str, off: i64) -> u32 {
    let off = off as u32;
    if matches!(m, "tbz" | "tbnz") {
        (w & 0xFFF8001F) | ((off & 0x3FFF) << 5)
    } else {
        (w & 0xFF00001F) | ((off & 0x7FFFF) << 5)
    }
}

/// Emit the patch copy of an exclusive window; returns (start, lo, hi)
pub fn site_window(rw: &mut Rw, seg: &[Ins]) -> Res<(i64, i64, i64)> {
    check_window_branches(seg)?;
    let mut used = std::collections::BTreeSet::new();
    for x in seg {
        used.extend(regs_in(x));
    }
    let st = pick(&used, 2)?;
    let (s, t) = (st[0], st[1]);
    let (lo, hi) = (seg[0].address, seg.last().unwrap().address + 4);
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, -16));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?;
    rw.emit(asm::ldrx(s, t, 0));
    let copy0 = rw.here();
    let n = seg.len() as i64;
    // Exit stubs: the first stub right after the window must be the fall-through one; targets of branches leaving the window come after it.
    let exits = copy0 + 4 * n + 16;
    let mut ex_targets: Vec<i64> = Vec::new();
    let mut words: Vec<u32> = Vec::new();
    for (k, x) in seg.iter().enumerate() {
        let mut w = x.word;
        if has18(x) {
            w = subst(x, s)?;
        }
        let m = x.mn();
        if is_cond_branch_or_b(m) && m != "bl" {
            let tgt = last_imm(x);
            let newt = if lo <= tgt && tgt < hi {
                copy0 + (tgt - lo)
            } else {
                ex_targets.push(tgt);
                exits + 16 * (ex_targets.len() as i64 - 1)
            };
            let pc = copy0 + 4 * k as i64;
            let off = (newt - pc) >> 2;
            w = if m == "b" {
                asm::b(pc, newt)?
            } else {
                rewrite_branch(w, m, off)
            };
            let dd = dis(w, pc)?;
            if !(last_imm(&dd) == newt && dd.mn() == m) {
                return Err(Fail::new(
                    "assert dd.operands[-1].imm == newt and dd.mnemonic == m",
                ));
            }
        } else if m == "adrp" {
            w = window_adrp(x, s, copy0 + 4 * k as i64)?;
        } else if matches!(m, "adr" | "adrp" | "b" | "bl" | "br" | "blr" | "ret")
            || (m == "ldr" && !x.op_str.contains('['))
        {
            return Err(Fail::new(format!("{:#x}", x.address)));
        }
        words.push(w);
    }
    for w in words {
        rw.emit(w);
    }
    let mut targets = vec![hi];
    targets.extend(&ex_targets); // fall-through first
    for t_ in targets {
        rw.emit(asm::strx(s, t, 0));
        rw.emit(asm::ldp(s, t, 31, -16));
        rw.emit_bx(t_)?;
        rw.emit(NOP);
    }
    Ok((start, lo, hi))
}

/// The branch `insl[k]` lands in the middle of window `wseg`. Accepted only when it ends an out-of-line retry block that
/// re-enters the window at its store-exclusive. Returns (the retry block, the window from that store on), or None
pub fn retry_block(insl: &[Ins], k: usize, wseg: &[Ins]) -> Option<(Vec<Ins>, Vec<Ins>)> {
    let t = last_imm(&insl[k]);
    // from the target on in window order, as `patch_nso.py` (`wseg[idx:]`): a split window lists its head
    // before its tail even when the tail sits lower in memory (store-first), so an address filter is wrong there
    let tail: Vec<Ins> = match wseg.iter().position(|y| y.address == t) {
        Some(idx) => wseg[idx..].to_vec(),
        None => Vec::new(),
    };
    if tail.is_empty() || !is_st(tail[0].mn()) {
        return None;
    }
    let lo = (k as i64 - 8).max(-1);
    let mut p = k as i64 - 1;
    while p > lo {
        let q = &insl[p as usize];
        if is_ld(q.mn()) {
            return Some((insl[p as usize..=k].to_vec(), tail));
        }
        if matches!(
            q.mn(),
            "b" | "bl" | "br" | "blr" | "ret" | "cbz" | "cbnz" | "tbz" | "tbnz"
        ) || q.mn().starts_with("b.")
            || is_st(q.mn())
        {
            return None;
        }
        p -= 1;
    }
    None
}

/// A retry block or split window gets a patch copy of its own: parts = [(part, optional fall-through), ...]
/// are copied one after the other under one prologue, each followed by its fall-through stub when present
pub fn site_retry_window(rw: &mut Rw, parts: &[(Vec<Ins>, Option<i64>)]) -> Res<i64> {
    let mut used = std::collections::BTreeSet::new();
    for (seg, _) in parts {
        for x in seg {
            used.extend(regs_in(x));
        }
    }
    let st = pick(&used, 2)?;
    let (s, t) = (st[0], st[1]);
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, -16));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?;
    rw.emit(asm::ldrx(s, t, 0));
    let mut pos: HashMap<i64, i64> = HashMap::new();
    let mut at = rw.here();
    for (seg, ft) in parts {
        for x in seg {
            pos.insert(x.address, at);
            at += 4;
        }
        if ft.is_some() {
            at += 16;
        }
    }
    let exits = at;
    let mut ex_targets: Vec<i64> = Vec::new();
    for (seg, ft) in parts {
        for x in seg {
            let mut w = x.word;
            if has18(x) {
                w = subst(x, s)?;
            }
            let (m, pc) = (x.mn(), rw.here());
            if is_cond_branch_or_b(m) && m != "bl" {
                let tgt = last_imm(x);
                if m == "b" && !pos.contains_key(&tgt) {
                    return Err(Fail::new(format!(
                        "branch leaves split window {:x}",
                        x.address
                    )));
                }
                if !pos.contains_key(&tgt) && !ex_targets.contains(&tgt) {
                    ex_targets.push(tgt);
                }
                let newt = match pos.get(&tgt) {
                    Some(&p) => p,
                    None => exits + 16 * ex_targets.iter().position(|&e| e == tgt).unwrap() as i64,
                };
                let off = (newt - pc) >> 2;
                w = if m == "b" {
                    asm::b(pc, newt)?
                } else {
                    rewrite_branch(w, m, off)
                };
                let dd = dis(w, pc)?;
                if !(last_imm(&dd) == newt && dd.mn() == m) {
                    return Err(Fail::new(
                        "assert dd.operands[-1].imm == newt and dd.mnemonic == m",
                    ));
                }
            } else if m == "adrp" {
                w = window_adrp(x, s, pc)?;
            } else if matches!(m, "adr" | "adrp" | "b" | "bl" | "br" | "blr" | "ret")
                || (m == "ldr" && !x.op_str.contains('['))
            {
                return Err(Fail::new(format!("{:#x}", x.address)));
            }
            rw.emit(w);
        }
        if let Some(ft) = *ft {
            rw.emit(asm::strx(s, t, 0));
            rw.emit(asm::ldp(s, t, 31, -16));
            rw.emit_bx(ft)?;
            rw.emit(NOP);
        }
    }
    for tg in ex_targets {
        rw.emit(asm::strx(s, t, 0));
        rw.emit(asm::ldp(s, t, 31, -16));
        rw.emit_bx(tg)?;
        rw.emit(NOP);
    }
    Ok(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dis_seq(base: i64, words: &[u32]) -> Vec<Ins> {
        words
            .iter()
            .enumerate()
            .map(|(i, &w)| dis(w, base + 4 * i as i64).expect("valid a64 word"))
            .collect()
    }

    #[test]
    fn split_window_unconditional_branch_over_unrelated_block() {
        // PvZ Neighborville pattern:
        // 0x100: ldxp x18, x17, [x12]
        // 0x104: cmp x18, x0
        // 0x108: b.ne 0x110
        // 0x10c: b 0x118
        // 0x110: mov x0, #0        (unrelated loop-exit block)
        // 0x114: ret
        // 0x118: add x18, x18, #1  (tail)
        // 0x11c: stxp w9, x18, x17, [x12]
        // 0x120: cbnz w9, 0x100
        let insl = dis_seq(
            0x100,
            &[
                0xC87F4592, // ldxp x18, x17, [x12]
                0xEB00025F, // cmp x18, x0
                0x54000041, // b.ne 0x110
                0x14000003, // b 0x118
                0xD2800000, // mov x0, #0
                0xD65F03C0, // ret
                0x91000652, // add x18, x18, #1
                0xC8294592, // stxp w9, x18, x17, [x12]
                0x35FFFF09, // cbnz w9, 0x100
            ],
        );
        let (out, splits) = find_windows(&insl);
        assert!(out.is_empty(), "must not swallow intervening block");
        assert_eq!(splits.len(), 1);
        let (seg1, ft1, seg2) = &splits[0];
        assert!(ft1.is_none());
        assert_eq!(seg1.first().unwrap().address, 0x100);
        assert_eq!(seg1.last().unwrap().address, 0x10c);
        assert_eq!(seg2.first().unwrap().address, 0x118);
        assert_eq!(seg2.last().unwrap().address, 0x120);
    }

    #[test]
    fn split_window_store_first_compare_exchange() {
        // Super Mario Party 1.0.0 pattern:
        // 0x200: ret
        // 0x204: stlxr w9, x18, [x12]
        // 0x208: cbnz w9, 0x210
        // 0x20c: ret
        // 0x210: ldaxr x18, [x12]
        // 0x214: cmp x18, x0
        // 0x218: b.eq 0x204
        // 0x21c: clrex
        let insl = dis_seq(
            0x200,
            &[
                0xD65F03C0, // ret
                0xC809FD92, // stlxr w9, x18, [x12]
                0x35000049, // cbnz w9, 0x210
                0xD65F03C0, // ret
                0xC85FFD92, // ldaxr x18, [x12]
                0xEB00025F, // cmp x18, x0
                0x54FFFF60, // b.eq 0x204
                0xD5033F5F, // clrex
            ],
        );
        let (out, splits) = find_windows(&insl);
        assert!(out.is_empty());
        assert_eq!(splits.len(), 1);
        let (seg1, ft1, seg2) = &splits[0];
        assert_eq!(*ft1, Some(0x21c));
        assert_eq!(seg1.first().unwrap().address, 0x210);
        assert_eq!(seg1.last().unwrap().address, 0x218);
        assert_eq!(seg2.first().unwrap().address, 0x204);
        assert_eq!(seg2.last().unwrap().address, 0x208);
    }

    #[test]
    fn split_window_rejects_fallthrough_into_tail() {
        // Same as unconditional-b test, but 0x114 is NOP instead of RET (fall-through into 0x118).
        let insl = dis_seq(
            0x100,
            &[
                0xC87F4592, // ldxp x18, x17, [x12]
                0xEB00025F, // cmp x18, x0
                0x54000041, // b.ne 0x110
                0x14000003, // b 0x118
                0xD2800000, // mov x0, #0
                0xD503201F, // nop (falls through into 0x118!)
                0x91000652, // add x18, x18, #1
                0xC8294592, // stxp w9, x18, x17, [x12]
                0x35FFFF09, // cbnz w9, 0x100
            ],
        );
        let (_out, splits) = find_windows(&insl);
        assert!(splits.is_empty(), "tail with fall-through must be rejected");
    }
}
