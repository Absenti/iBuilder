//! The analysis phases of `patch_nso.py` (function boundaries, exclusive-access ordering, odd stack frames, the linear
//! scan for rewrite points, windows and jump tables per function) and the driver that then emits every site, the
//! observation gates, the frame step / stubs and the spin waits.

use crate::ins::{is_cond_branch_or_b, last_imm, num};
use crate::jump_solver::{self, Callees, Pending, Solved};
use crate::jumps;
use crate::pyset::PySet;
use crate::rewriter::{KEY_K18, Kind, ObsRow, Rw};
use crate::windows;
use crate::{Fail, Res};
use ibuilder_a64::bits::rd32;
use ibuilder_a64::cs::{self, Ins, OP_MEM, OP_REG, REG_SP};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

pub const SPIN_WIN: i64 = 512;

// ---- Function boundaries (eh_frame_hdr / .eh_frame) ----
fn function_starts(img: &[u8], text_end: i64) -> Res<Vec<i64>> {
    let mut starts: Vec<i64> = crate::fde::fde_table(img)
        .map_err(Fail::new)?
        .into_iter()
        .map(|(a, _)| a)
        .filter(|&x| x < text_end)
        .collect();
    starts.sort();
    starts.dedup();
    Ok(starts)
}

// ---- Exclusive accesses without ordering ----
/// Offsets of the exclusive loads and stores without ordering: ldxr / ldxrb / ldxrh / ldxp and stxr / stxrb / stxrh /
/// stxp, any size (each with its fixed fields exact; not CAS or CASP). Setting bit 15 makes each the same instruction
/// with ordering.
fn exclusive_order_sites(img: &[u8], ranges: &[(i64, i64)]) -> Vec<i64> {
    let mut pcs: Vec<(i64, i64)> = Vec::new();
    for &(s, e) in ranges {
        let mut lo = s;
        while lo < e {
            pcs.push((lo, (lo + 0x100000).min(e)));
            lo += 0x100000;
        }
    }
    let mut out: Vec<i64> = pcs
        .par_iter()
        .flat_map(|&(s, e)| {
            let mut v = Vec::new();
            let mut o = s;
            while o + 4 <= e {
                let w = rd32(img, o as usize);
                if w & 0x3FFFFC00 == 0x085F7C00
                    || w & 0xBFFF8000 == 0x887F0000
                    || w & 0x3FE0FC00 == 0x08007C00
                    || w & 0xBFE08000 == 0x88200000
                {
                    v.push(o);
                }
                o += 4;
            }
            v
        })
        .collect();
    out.sort_unstable();
    out
}

/// `(offset, swpal, store, mov_zero)` of 4-instruction atomic-exchange loops with a frame-local stack spill
/// between `ldaxr*` and `stlxr*`:
///   L: `ldaxr[b|h] Rt, [Rn]`
///      `str/stur   Rt, [sp|x29, #imm]`   (non-writeback spill of `Rt`)
///      `stlxr[b|h] Ws, Rv, [Rn]`         (same width and `Rn`)
///      `cbnz       Ws/Xs, L`
/// Lowered in place to ARMv8.1-A LSE (`swpal[b|h]; <spill>; mov Ws, wzr; nop`).
/// Candidates whose interior words (`+4`, `+8`, `+12`) are targeted by a direct branch in `ranges` are left alone.
pub(crate) fn exclusive_swap_spill_sites(
    img: &[u8],
    ranges: &[(i64, i64)],
) -> Vec<(i64, u32, u32, u32)> {
    let mut cands: Vec<(i64, u32, u32, u32)> = Vec::new();
    for &(s, e) in ranges {
        let mut o = s;
        while o + 16 <= e {
            let w0 = rd32(img, o as usize);
            if w0 & 0x3FFFFC00 == 0x085FFC00 {
                let sz = (w0 >> 30) & 3;
                let rn = (w0 >> 5) & 31;
                let rt = w0 & 31;
                if rt != 31 && rt != rn {
                    let w1 = rd32(img, (o + 4) as usize);
                    if w1 & 0x3FC00000 == 0x39000000 || w1 & 0x3FE00C00 == 0x38000000 {
                        let rb = (w1 >> 5) & 31;
                        if (rb == 29 || rb == 31) && (w1 & 31) == rt {
                            let w2 = rd32(img, (o + 8) as usize);
                            if w2 & 0x3FE0FC00 == 0x0800FC00 && ((w2 >> 30) & 3) == sz {
                                let ws = (w2 >> 16) & 31;
                                let rn2 = (w2 >> 5) & 31;
                                let rv = w2 & 31;
                                if rn2 == rn
                                    && ws != 31
                                    && ws != rn
                                    && ws != rv
                                    && ws != rb
                                    && rv != rt
                                    && rn != 18
                                    && rt != 18
                                    && rv != 18
                                    && ws != 18
                                {
                                    let w3 = rd32(img, (o + 12) as usize);
                                    if (w3 & 0x7FFFFFFF) == (0x35FFFFA0 | ws) {
                                        let swpal =
                                            (sz << 30) | 0x38E08000 | (rv << 16) | (rn << 5) | rt;
                                        cands.push((o, swpal, w1, 0x2A1F03E0 | ws));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            o += 4;
        }
    }
    if cands.is_empty() {
        return Vec::new();
    }
    let mids: HashSet<i64> = cands
        .iter()
        .flat_map(|&(o, _, _, _)| [o + 4, o + 8, o + 12])
        .collect();
    let mut hit: HashSet<i64> = HashSet::new();
    for &(s, e) in ranges {
        let mut at = s;
        while at + 4 <= e {
            let w = rd32(img, at as usize);
            let t = w >> 24;
            let d: i64 = if (t == 0x54 && (w & 0x10) == 0) || (t & 0x7E) == 0x34 {
                let raw = ((w >> 5) & 0x7FFFF) as i64;
                raw - ((raw & 0x40000) << 1)
            } else if (t & 0x7E) == 0x36 {
                let raw = ((w >> 5) & 0x3FFF) as i64;
                raw - ((raw & 0x2000) << 1)
            } else if (t & 0x7C) == 0x14 {
                let raw = (w & 0x3FFFFFF) as i64;
                raw - ((raw & 0x2000000) << 1)
            } else {
                at += 4;
                continue;
            };
            let dest = at + 4 * d;
            if mids.contains(&dest) {
                hit.insert(dest);
            }
            at += 4;
        }
    }
    cands
        .into_iter()
        .filter(|&(o, _, _, _)| {
            !hit.contains(&(o + 4)) && !hit.contains(&(o + 8)) && !hit.contains(&(o + 12))
        })
        .collect()
}

/// (sub offset, add offset, size) of stack frames whose size is not a multiple of 16 (see `odd_sp_frames` in patch_nso.py)
fn odd_sp_frames(img: &[u8], ranges: &[(i64, i64)]) -> Vec<(i64, i64, u32)> {
    const WIN: i64 = 64;
    fn narrow(m: &str) -> Option<u32> {
        Some(match m {
            "ldrb" | "strb" | "ldrsb" | "ldurb" | "sturb" | "ldursb" => 1,
            "ldrh" | "strh" | "ldrsh" | "ldurh" | "sturh" | "ldursh" => 2,
            "ldrsw" | "ldursw" => 4,
            _ => return None,
        })
    }
    fn reg_bytes(c: char) -> Option<u32> {
        Some(match c {
            'x' => 8,
            'w' => 4,
            'q' => 16,
            'd' => 8,
            's' => 4,
            'h' => 2,
            'b' => 1,
            _ => return None,
        })
    }
    // True when the instruction leaves sp alone, or reads the frame within its first `size` bytes
    let inside = |ins: &Ins, size: u32| -> bool {
        if ins.group(cs::GRP_RET) || (ins.group(cs::GRP_JUMP) && !ins.group(cs::GRP_CALL)) {
            return false;
        }
        if ins.group(cs::GRP_CALL) || ins.group(cs::GRP_INT) {
            return true;
        }
        let (r, w): (&[u16], &[u16]) = match &ins.regs {
            Some((r, w)) => (r, w),
            None => (&[], &[]),
        };
        if !r.contains(&REG_SP) && !w.contains(&REG_SP) {
            return true;
        }
        let mems: Vec<&cs::Op> = ins.ops.iter().filter(|o| o.ty == OP_MEM).collect();
        let regs: Vec<&'static str> = ins
            .ops
            .iter()
            .filter(|o| o.ty == OP_REG)
            .map(|o| cs::reg_name(o.reg))
            .collect();
        if w.contains(&REG_SP)
            || ins.writeback
            || mems.len() != 1
            || mems[0].base != REG_SP
            || mems[0].index != 0
            || regs.is_empty()
            || regs.len() > 2
        {
            return false;
        }
        let width = narrow(ins.mn()).or_else(|| regs[0].chars().next().and_then(reg_bytes));
        match width {
            Some(width) => {
                0 <= mems[0].disp
                    && mems[0].disp as i64 + (width as i64) * regs.len() as i64 <= size as i64
            }
            None => false,
        }
    };
    let mut out = Vec::new();
    for &(s, e) in ranges {
        let mut o = s;
        while o + 4 <= e {
            let w = rd32(img, o as usize);
            if w & 0xFFC003FF == 0xD10003FF && (w >> 10) & 15 != 0 {
                // sub sp, sp, #imm (64-bit, no shift), imm not a multiple of 16
                let size = (w >> 10) & 0xFFF;
                let add = 0x910003FF | size << 10;
                let mut q = o + 4;
                let lim = e.min(o + 4 + 4 * WIN);
                while q < lim {
                    if rd32(img, q as usize) == add {
                        out.push((o, q, size));
                        break;
                    }
                    let Some(ins) = cs::decode(rd32(img, q as usize), q) else {
                        break;
                    };
                    if !inside(&ins, size) {
                        break;
                    }
                    q += 4;
                }
            }
            o += 4;
        }
    }
    out
}

/// `sub sp, sp, #n` (op 0xD10003FF) or `add sp, sp, #n` (0x910003FF); the immediate is 12 bits, optionally shifted by 12
fn sp_adjust(op: u32, n: u32) -> Res<u32> {
    if n <= 0xFFF {
        return Ok(op | n << 10);
    }
    if !(n & 0xFFF == 0 && n >> 12 <= 0xFFF) {
        return Err(Fail::new(format!("{n:#x}")));
    }
    Ok(op | 1 << 22 | (n >> 12) << 10)
}

/// Offsets of the completer of Trinity's per-frame rendezvous (see `trinity_completer_sites`)
fn trinity_completer_sites(img: &[u8], ranges: &[(i64, i64)]) -> Vec<i64> {
    let mut out = Vec::new();
    let needle: Vec<u8> = [0x88DFFD28u32, 0x7100091F]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect(); // ldar w8,[x9]; cmp w8,#2
    for &(s, e) in ranges {
        let mut from = s;
        while let Some(o) = crate::detect::find(img, &needle, from, e) {
            let o = o as i64;
            let f = o - 40;
            if o % 4 == 0 && f >= s && o + 12 <= e {
                let w: Vec<u32> = (0..13).map(|i| rd32(img, (f + 4 * i) as usize)).collect();
                if w[..3] == [0xA9BE7BFD, 0xA9014FF4, 0x910003FD]
                    && w[3] & 0xFFC003FF == 0xF9400008
                    && w[4] == 0x52800029
                    && w[5] & 0xFFC003FF == 0x39000109
                    && w[6] & 0xFFC003FF == 0x39400109
                    && (w[6] >> 10) & 0xFFF == ((w[5] >> 10) & 0xFFF) + 1
                    && w[7] & 0xFF00001F == 0x34000009
                    && w[8] & 0xFFC003FF == 0xF9400114
                    && w[9] & 0xFFC003FF == 0x91000289
                    && w[12] & 0xFF00001F == 0x54000001
                {
                    out.push(f);
                }
            }
            from = o + 4;
        }
    }
    out
}

// ---- the linear scan for rewrite points ----
const SPIN_TOPS: [u32; 11] = [
    0x16, 0x17, 0x54, 0x34, 0x35, 0xB4, 0xB5, 0x36, 0x37, 0xB6, 0xB7,
];

type ScanChunk = (Vec<(i64, Kind)>, Vec<(i64, i64)>);

/// One 1 MB piece of the scan: the rewrite points in it (in address order) and the spin wait candidates (head, back-edge)
fn scan_piece(img: &[u8], lo: i64, hi: i64) -> ScanChunk {
    let (mut kinds, mut spin) = (Vec::new(), Vec::new());
    let mut o = lo;
    while o < hi {
        let w = rd32(img, o as usize);
        let top = w >> 24;
        if top <= 0xB7 && SPIN_TOPS.contains(&top) {
            let t = top;
            let d: i64 = if t == 0x16 || t == 0x17 {
                (((w & 0x3FFFFFF) as i64) - (1 << 26)) * 4
            } else if t & 0x7E == 0x36 {
                if w & 0x40000 != 0 {
                    ((((w >> 5) & 0x3FFF) as i64) - (1 << 14)) * 4
                } else {
                    4
                }
            } else if t == 0x54 {
                if w & 0x800000 != 0 && w & 0x10 == 0 {
                    ((((w >> 5) & 0x7FFFF) as i64) - (1 << 19)) * 4
                } else {
                    4
                }
            } else if w & 0x800000 != 0 {
                ((((w >> 5) & 0x7FFFF) as i64) - (1 << 19)) * 4
            } else {
                4
            };
            if (-SPIN_WIN..=0).contains(&d) && o + d + img.len() as i64 >= 0 {
                spin.push((o + d, o));
            }
        }
        let k = if w & 0xFFE0001F == 0xD4000001 {
            Some(Kind::Svc((w >> 5) & 0xFFFF))
        } else if w & 0xFFFFFFE0 == 0xD53BD040 {
            Some(Kind::TpidrR)
        } else if w & 0xFFFFFFE0 == 0xD51BD040 {
            Some(Kind::TpidrW)
        } else if w & 0xFFFFFFE0 == 0xD53BD060 {
            Some(Kind::TpidrroR)
        } else if w & 0xFFFFFFE0 == 0xD53BE020 {
            Some(Kind::Cntpct(w & 31))
        } else if w & 0xFFFFFFE0 == 0xD53BE040 {
            Some(Kind::Cntvct(w & 31))
        } else if w & 0xFFFFFFE0 == 0xD53B0020 {
            // mrs xN, ctr_el0 (cache type): the Apple kernel does not expose it to user mode (SIGILL)
            Some(Kind::Ctr(w & 31))
        } else if w & 0xFFE0FFFF == 0xCB2063FF && !matches!((w >> 16) & 31, 18 | 31) {
            // sub sp, sp, xN (extended register, LSL #0): sp may end up misaligned (site_sp_align); with x18 it is an x18 site, and with xzr
            // it keeps sp (rounding "register 31" up would add to sp itself, then clear it)
            Some(Kind::SpAlign((w >> 16) & 31))
        } else if cs::may_name_x18(w) && cs::names_x18(w, o) == Some(true) {
            Some(Kind::X18)
        } else {
            None
        };
        if let Some(k) = k {
            kinds.push((o, k));
        }
        o += 4;
    }
    (kinds, spin)
}

// ---- function containing an address ----
fn func_of(rw: &Rw, a: i64) -> (i64, i64) {
    let i = rw.starts.partition_point(|&x| x <= a) as i64 - 1;
    if i >= 0 {
        let i = i as usize;
        return (
            rw.starts[i],
            if i + 1 < rw.starts.len() {
                rw.starts[i + 1]
            } else {
                rw.text_end
            },
        );
    }
    if let Some(&first) = rw.starts.first() {
        (
            rw.data_blocks
                .iter()
                .filter(|&&(_, e)| e <= a)
                .map(|&(_, e)| e)
                .max()
                .unwrap_or(0),
            first,
        )
    } else {
        (a, a + 4)
    }
}

pub(crate) const BIG_FN: i64 = 0x40000;
const PIECE: i64 = 0x40000;
const PIECE_B: i64 = 0x10000;

/// [(start, end)] covering [fa, fb), and the far b / bl in it as [(site, target)]
pub(crate) type Pairs = Vec<(i64, i64)>;

pub(crate) fn pieces(img: &[u8], fa: i64, fb: i64) -> (Pairs, Pairs) {
    let n = ((fb - fa) / 4) as usize;
    let w = |i: usize| rd32(img, fa as usize + 4 * i);
    let mut cross = vec![0i32; n + 2];
    let mut far = Vec::new();
    for i in 0..n {
        let x = w(i);
        let t = x >> 24;
        let d: i64;
        if (t == 0x54 && x & 0x10 == 0) || t & 0x7E == 0x34 {
            let v = ((x >> 5) & 0x7FFFF) as i64;
            d = v - ((v & 0x40000) << 1);
        } else if t & 0x7E == 0x36 {
            let v = ((x >> 5) & 0x3FFF) as i64;
            d = v - ((v & 0x2000) << 1);
        } else if t & 0x7C == 0x14 {
            let v = (x & 0x3FFFFFF) as i64;
            d = v - ((v & 0x2000000) << 1);
            if t & 0x80 != 0 || 4 * d.abs() > PIECE_B {
                far.push((fa + 4 * i as i64, fa + 4 * (i as i64 + d)));
                continue;
            }
        } else {
            continue;
        }
        let (i64_i, nn) = (i as i64, n as i64);
        let lo = (i64_i.min(i64_i + d)).max(-1);
        let hi = (i64_i.max(i64_i + d)).min(nn);
        cross[(lo + 1) as usize] += 1;
        cross[(hi + 1) as usize] -= 1;
    }
    let mut cand: Vec<i64> = Vec::new();
    let mut c = 0i32;
    #[allow(clippy::needless_range_loop)]
    // `k` is also the word index (`w(k - 1)`) and the candidate value
    for k in 0..n {
        c += cross[k];
        let x = if k > 0 { w(k - 1) } else { 0 };
        if k > 0 && c == 0 && (matches!(x & 0xFFFFFC1F, 0xD65F0000 | 0xD61F0000) || x >> 26 == 0x05)
        {
            cand.push(k as i64);
        }
    }
    let mut cuts: Vec<i64> = Vec::new();
    let mut s = 0i64;
    let nn = n as i64;
    while s + PIECE / 4 < nn {
        let mut j = cand.partition_point(|&x| x <= s + PIECE / 4) as i64 - 1;
        if j < 0 || cand[j as usize] <= s {
            j = cand.partition_point(|&x| x <= s + PIECE / 4) as i64;
        }
        if j >= cand.len() as i64 {
            break;
        }
        s = cand[j as usize];
        cuts.push(s);
    }
    let mut b = vec![0i64];
    b.extend(&cuts);
    b.push(nn);
    (
        b.windows(2)
            .map(|p| (fa + 4 * p[0], fa + 4 * p[1]))
            .collect(),
        far,
    )
}

/// Words of text decoded ahead per batch of the per-function loop when it runs on several workers: 16 Ki words, about
/// 4 MB of `Ins` (a function bigger than that is a batch of its own)
const DECODE_BATCH_WORDS: i64 = 1 << 14;

/// Words one worker decodes at a time of a function too big for one
const DECODE_SHARE_WORDS: i64 = 1 << 11;

/// A function's instructions: by one worker, or by all of them when it is a piece of tens of thousands of words (a word
/// decodes the same whatever comes before it)
pub(crate) fn disasm_fn(img: &[u8], fa: i64, fb: i64) -> Vec<Ins> {
    let workers = rayon::current_num_threads() as i64;
    if workers < 2 || fb - fa <= 8 * DECODE_SHARE_WORDS {
        return disasm_run(img, fa, fb);
    }
    let mut out: Vec<Ins> = Vec::with_capacity(((fb - fa) / 4) as usize);
    let mut a = fa;
    while a < fb {
        // a few shares each, then into place: the shares in flight stay a few megabytes
        let end = (a + 4 * DECODE_SHARE_WORDS * 4 * workers).min(fb);
        let shares: Vec<i64> = (a..end).step_by(4 * DECODE_SHARE_WORDS as usize).collect();
        let decoded: Vec<Vec<Ins>> = shares
            .into_par_iter()
            .map(|s| disasm_run(img, s, (s + 4 * DECODE_SHARE_WORDS).min(end)))
            .collect();
        decoded.into_iter().for_each(|d| out.extend(d));
        a = end;
    }
    out
}

/// Whether the function loop has anything to find in [fa, fb): a `br x18`, a conditional select of x18 (when `selects`: it
/// is only looked at where unwind entries describe the function) or an exclusive window that names x18. Everything else
/// the loop looks at depends on one of these, so the instructions of a range without any need not be decoded. Text
/// without unwind entries is analysed by pieces of 256 KB, of which one in ten holds something.
fn worth_decoding(img: &[u8], fa: i64, fb: i64, selects: bool) -> bool {
    img[fa as usize..fb as usize]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .any(|(i, w)| {
            let w = u32::from_le_bytes(*w);
            w == 0xD61F0240
                || (w & 0x3FC00000 == 0x08400000 && window_near(img, fa, fb, fa + 4 * i as i64))
                || (selects
                    && w & 0x7FE00C00 == 0x1A800000
                    && ((w >> 5) & 31 == 18 || (w >> 16) & 31 == 18))
        })
}

/// Whether [`windows::find_windows`] may make a window of the exclusive load at `at` that names x18: false only when it
/// does not. Its windows run to the store-exclusive at most 15 instructions further (and the branch after it), or go on at
/// the target of a `b` met on the way, or start with the store a `b.eq` goes back to; words that are not instructions do
/// not count.
fn window_near(img: &[u8], fa: i64, fb: i64, at: i64) -> bool {
    let named = |a: i64| {
        let w = rd32(img, a as usize);
        cs::may_name_x18(w) && cs::names_x18(w, a) == Some(true)
    };
    // whether one of the `n` instructions from `a` on names x18
    let near = |mut a: i64, mut n: u32| {
        while a < fb && n > 0 {
            if named(a) {
                return true;
            }
            n -= cs::decodes(rd32(img, a as usize), a) as u32;
            a += 4;
        }
        false
    };
    // stxr, stlxr, their byte and halfword forms; stxp, stlxp
    let store = |w: u32| w & 0x3FE00000 == 0x08000000 || w & 0xBFE00000 == 0x88200000;
    let (mut a, mut n, mut seen) = (at, 0, false);
    while a < fb && n < 17 {
        let w = rd32(img, a as usize);
        if !cs::decodes(w, a) {
            a += 4;
            continue;
        }
        seen |= named(a);
        if store(w) {
            return seen || near(a + 4, 1);
        }
        if w >> 26 == 0x05 {
            let t = a + (((w << 6) as i32) >> 4) as i64;
            if fa <= t && t < fb && (seen || near(t, 17)) {
                return true;
            }
        } else if w & 0xFF00001F == 0x54000000 {
            let t = a + ((((w << 8) as i32) >> 11) & !3) as i64;
            if fa <= t && t < fb && store(rd32(img, t as usize)) && (seen || near(t, 2)) {
                return true;
            }
        }
        a += 4;
        n += 1;
    }
    false
}

/// Capstone stops at the first word it cannot decode, so go on after it
fn disasm_run(img: &[u8], fa: i64, fb: i64) -> Vec<Ins> {
    // one vector for the whole function (at most one instruction per word), decoded in runs: a run of n instructions
    // from `a` ends at an undecodable word, and decoding goes on after it, at a + 4 n + 4
    let mut out: Vec<Ins> = Vec::with_capacity(((fb - fa).max(0) / 4) as usize);
    let mut a = fa;
    while a < fb {
        let n = cs::disasm_into(&mut out, &img[a as usize..fb as usize], a);
        a += 4 * n as i64 + 4;
    }
    out
}

/// `branch_entries`: direct branches (b, bl, b.cond, cbz / cbnz, tbz / tbnz) from anywhere in the module's code into each
/// range from outside it, as the Python's sets (built in the same order: b / bl over every code range, then the
/// conditional branches of the windows a 1 MB branch can reach the ranges from). Only the ranges `want` (indexes into
/// `ranges`, ascending) are kept: the Python builds the set of every range but reads only those of the ranges it
/// solves, and a range's set does not depend on the others' (which range holds a target is decided against all of
/// `ranges`; the windows of the wanted ranges cover every conditional branch that can reach them, and visit them in the
/// same ascending order)
pub(crate) fn branch_entries(
    img: &[u8],
    code_ranges: &[(i64, i64)],
    ranges: &[(i64, i64)],
    want: &[usize],
) -> HashMap<usize, PySet> {
    let mut out: HashMap<usize, PySet> = want.iter().map(|&k| (k, PySet::new())).collect();
    if ranges.is_empty() || want.is_empty() {
        return out;
    }
    let lo_: Vec<i64> = ranges.iter().map(|r| r.0).collect();
    let far = |t: u32| (0x14..0x18).contains(&t) || (0x94..0x98).contains(&t);
    let near = |t: u32| {
        matches!(
            t,
            0x54 | 0x34 | 0x35 | 0xB4 | 0xB5 | 0x36 | 0x37 | 0xB6 | 0xB7
        )
    };
    let scan =
        |start: i64, end: i64, mark: &dyn Fn(u32) -> bool, out: &mut HashMap<usize, PySet>| {
            let n = (end - start) / 4;
            for i in 0..n.max(0) {
                let at = start + 4 * i;
                let w = rd32(img, at as usize);
                let t = w >> 24;
                if !mark(t) {
                    continue;
                }
                let d: i64 = if t == 0x54 || t & 0x7E == 0x34 {
                    if t == 0x54 && w & 0x10 != 0 {
                        continue;
                    }
                    let v = ((w >> 5) & 0x7FFFF) as i64;
                    v - ((v & 0x40000) << 1)
                } else if t & 0x7E == 0x36 {
                    let v = ((w >> 5) & 0x3FFF) as i64;
                    v - ((v & 0x2000) << 1)
                } else {
                    let v = (w & 0x3FFFFFF) as i64;
                    v - ((v & 0x2000000) << 1)
                };
                let dest = at + 4 * d;
                let k = lo_.partition_point(|&x| x <= dest) as i64 - 1;
                if k >= 0 {
                    let (ra, rb) = ranges[k as usize];
                    if dest < rb
                        && !(ra <= at && at < rb)
                        && let Some(s) = out.get_mut(&(k as usize))
                    {
                        s.add(dest as u64);
                    }
                }
            }
        };
    let mut windows: Vec<(i64, i64)> = Vec::new();
    for &k in want {
        let (a, b) = ranges[k];
        let (a, b) = (((a - (1 << 20)).max(0)) & !3, b + (1 << 20));
        match windows.last_mut() {
            Some(w) if a <= w.1 => w.1 = w.1.max(b),
            _ => windows.push((a, b)),
        }
    }
    for &(start, end) in code_ranges {
        scan(start, end, &far, &mut out);
        for &(a, b) in &windows {
            if start.max(a) < end.min(b) {
                scan(start.max(a), end.min(b), &near, &mut out);
            }
        }
    }
    out
}

/// The jump solver's state over one module (`solve_fn`, `table_at`, `half_pads` of patch_nso.py): the functions solved
/// so far, and what the first solve computes for all of them (the direct entries of every range, the landing pads)
/// What the first solve computes for all: the direct entries of the ranges [`may_solve`] picks (by index in `funcs`), and
/// the module's landing pads
type SolverInit = (HashMap<usize, PySet>, crate::fde::LandingPads);

struct Solver {
    /// the ranges the function loop walks (`funcs`), sorted
    funcs: Vec<(i64, i64)>,
    fde_starts: HashSet<i64>,
    solved: HashMap<(i64, i64), Result<Solved, String>>,
    /// answers computed ahead, in parallel, for ranges the loop is likely to ask about (several workers only): taken
    /// into `solved` when the loop first asks, as the Python's lazy solve would have computed them then, once
    /// `Callees::commit` says they stand
    pre: HashMap<(i64, i64), Pending>,
    /// the module's `CalleeAnalyzer`, the same for every solve, asked in the order the Python solves
    callees: Callees,
    /// None until the first solve: (the direct entries of the ranges [`may_solve`] picks, by index in `funcs`, landing
    /// pads) or the error that stopped them
    init: Option<Result<SolverInit, String>>,
    /// the direct entries of a range the loop solves that [`may_solve`] did not pick (made when asked)
    late: HashMap<usize, PySet>,
}

/// What one solve reads besides the instructions: the range's direct entries, its landing pads, and whether an FDE
/// describes it
struct SolveArgs<'a> {
    entries: &'a PySet,
    landing: Vec<(i64, Vec<(i64, i64)>)>,
    unwound: bool,
}

/// Whether the function loop may solve [fa, fb): it holds a `br x18` that is not, as far as its words show, a byte table
/// of the 16-instruction form (adr x18 / ldrb or ldrsb / add x18, x18, xI, lsl #2), the one form the loop settles
/// without the solver. Only decides what is computed ahead: a range it misses is solved when the loop asks, one it
/// wrongly includes costs a solve nobody reads.
fn may_solve(img: &[u8], fa: i64, fb: i64) -> bool {
    let w = |a: i64| rd32(img, a as usize);
    let mut at = fa;
    while at + 4 <= fb {
        if w(at) == 0xD61F0240 {
            let lo = (at - 64).max(fa);
            let back = || (0..(at - lo) / 4).map(move |i| w(at - 4 - 4 * i));
            let add = back().find(|&x| x & 0xFFE0FFFF == 0x8B000A52);
            let adr = back().any(|x| x & 0x9F00001F == 0x10000012);
            let byte = add.is_some_and(|x| {
                let m = (x >> 16) & 31;
                back()
                    .find(|&q| {
                        q & 31 == m
                            && matches!(
                                q & 0xFFE00C00,
                                0x38600800
                                    | 0x38A00800
                                    | 0x38E00800
                                    | 0x78600800
                                    | 0x78A00800
                                    | 0x78E00800
                            )
                    })
                    .is_some_and(|q| q & 0xFF000000 == 0x38000000)
            });
            if !(adr && byte) {
                return true;
            }
        }
        at += 4;
    }
    false
}

impl Solver {
    fn prepare(&mut self, rw: &Rw) -> Res<()> {
        if self.init.is_none() {
            let img = &rw.img.b[..];
            let want: Vec<usize> = (0..self.funcs.len())
                .into_par_iter()
                .filter(|&k| may_solve(img, self.funcs[k].0, self.funcs[k].1))
                .collect();
            let entries = branch_entries(img, &rw.code_ranges, &self.funcs, &want);
            self.init = Some(crate::fde::landing_pads(img).map(|p| (entries, p)));
        }
        match self.init.as_ref().unwrap() {
            Ok(_) => Ok(()),
            Err(e) => Err(Fail::new(e.clone())),
        }
    }

    /// Make the direct entries of [fa, fb) when the first step did not (a range [`may_solve`] missed)
    fn need_entries(&mut self, rw: &Rw, fa: i64, fb: i64) {
        let Ok(k) = self.funcs.binary_search(&(fa, fb)) else {
            return;
        };
        let Some(Ok((entries, _))) = &self.init else {
            return;
        };
        if entries.contains_key(&k) || self.late.contains_key(&k) {
            return;
        }
        let e = branch_entries(&rw.img.b, &rw.code_ranges, &self.funcs, &[k]);
        self.late.extend(e);
    }

    /// The arguments of a solve of [fa, fb), once `prepare` (and `need_entries`) ran
    fn args(&self, rw: &Rw, fa: i64, fb: i64) -> SolveArgs<'_> {
        static EMPTY: std::sync::OnceLock<PySet> = std::sync::OnceLock::new();
        let Some(Ok((entries, pads))) = &self.init else {
            unreachable!("prepare() runs first")
        };
        let empty = EMPTY.get_or_init(PySet::new);
        SolveArgs {
            entries: match self.funcs.binary_search(&(fa, fb)) {
                Ok(i) => entries
                    .get(&i)
                    .or_else(|| self.late.get(&i))
                    .unwrap_or(empty),
                Err(_) => empty,
            },
            landing: {
                // `{a: pads_at[a] for a in pad_starts[i:j]}`: the pads in [fa, fb), each with its ranges
                let lo = pads.partition_point(|r| r.0 < fa);
                let hi = pads.partition_point(|r| r.0 < fb);
                let mut l: Vec<(i64, Vec<(i64, i64)>)> = Vec::new();
                for &(pad, r) in &pads[lo..hi] {
                    match l.last_mut() {
                        Some(e) if e.0 == pad => e.1.push(r),
                        _ => l.push((pad, vec![r])),
                    }
                }
                l
            },
            unwound: (fa, fb) == func_of(rw, fa) && self.fde_starts.contains(&fa),
        }
    }

    fn prepare_only(&mut self, rw: &Rw) {
        if rayon::current_num_threads() >= 2 {
            let _ = self.prepare(rw);
        }
    }

    fn presolve_batch(
        &mut self,
        rw: &Rw,
        start_idx: usize,
        batch_funcs: &[(i64, i64)],
        batch_ins: &[Vec<Ins>],
    ) {
        if rayon::current_num_threads() < 2 {
            return;
        }
        let Some(Ok((entries, _))) = &self.init else {
            return;
        };
        let mut cand: Vec<(usize, (i64, i64))> = Vec::new();
        for (bi, &ab) in batch_funcs.iter().enumerate() {
            if entries.contains_key(&(start_idx + bi)) {
                cand.push((bi, ab));
            }
        }
        if cand.is_empty() {
            return;
        }
        let img = &rw.img.b[..];
        let args: Vec<SolveArgs> = cand
            .iter()
            .map(|&(_, (fa, fb))| self.args(rw, fa, fb))
            .collect();
        let empty = PySet::new();
        let callees = &self.callees;
        let out: Vec<Pending> = cand
            .par_iter()
            .zip(args.par_iter())
            .map(|(&(bi, _), a)| {
                let insl = &batch_ins[bi];
                jump_solver::solve_ahead(
                    callees, insl, img, a.entries, &empty, &a.landing, a.unwound,
                )
            })
            .collect();
        drop(args);
        for ((_, ab), r) in cand.into_iter().zip(out) {
            self.pre.insert(ab, r);
        }
    }

    /// `solve_fn`: solve (fa, fb) with the targets `outside` of tables elsewhere, and keep the answer
    fn solve_fn(
        &mut self,
        rw: &Rw,
        fa: i64,
        fb: i64,
        insl: &[Ins],
        outside: &PySet,
    ) -> Res<&Solved> {
        self.prepare(rw)?;
        self.need_entries(rw, fa, fb);
        let img = &rw.img.b[..];
        let ahead = self
            .pre
            .remove(&(fa, fb))
            .filter(|_| outside.is_empty())
            .and_then(|p| self.callees.commit(img, p));
        // the callees are asked while the arguments, borrowed from `self`, are read
        let mut callees = std::mem::take(&mut self.callees);
        let r = ahead.unwrap_or_else(|| {
            let a = self.args(rw, fa, fb);
            jump_solver::solve(
                &mut callees,
                insl,
                img,
                a.entries,
                outside,
                &a.landing,
                a.unwound,
            )
        });
        self.callees = callees;
        self.solved.insert((fa, fb), r);
        match &self.solved[&(fa, fb)] {
            Ok(s) => Ok(s),
            Err(e) => Err(Fail::new(e.clone())),
        }
    }

    /// `table_at`: (targets, why) for the table the br at `at` reads
    fn table_at(
        &mut self,
        rw: &Rw,
        fa: i64,
        fb: i64,
        insl: &[Ins],
        at: i64,
    ) -> Res<(Option<Vec<i64>>, String)> {
        let s = match self.solved.get(&(fa, fb)) {
            Some(Ok(s)) => s,
            Some(Err(e)) => return Err(Fail::new(e.clone())),
            None => self.solve_fn(rw, fa, fb, insl, &PySet::new())?,
        };
        Ok((
            s.targets(at).cloned(),
            s.why(at).unwrap_or("not a dispatch").to_string(),
        ))
    }

    /// `half_pads`: the landing pads a halfword table needs (its largest entry + 1, from the table the solver read), or
    /// None (all 65,536)
    fn half_pads(
        &mut self,
        rw: &Rw,
        fa: i64,
        fb: i64,
        insl: &[Ins],
        at: i64,
        base: i64,
    ) -> Res<Option<i64>> {
        let (tgt, _) = self.table_at(rw, fa, fb, insl, at)?;
        let Some(tgt) = tgt.filter(|t| !t.is_empty()) else {
            return Ok(None);
        };
        if tgt.iter().any(|&t| t < base || (t - base) % 4 != 0) {
            return Ok(None);
        }
        Ok(Some(tgt.iter().map(|&t| t - base).max().unwrap() / 4 + 1))
    }
}

pub fn run(rw: &mut Rw) -> Res<()> {
    let name = rw.name.clone();
    let text_end = rw.text_end;
    rw.starts = function_starts(&rw.img.b, text_end)?;
    // Data blocks in the text are not code: words there that read as rewrite sites are left alone
    crate::mark("starts");
    rw.data_blocks = crate::fde::data_blocks(&rw.img.b, text_end).map_err(Fail::new)?;
    if !rw.exefs_data_ranges.is_empty() {
        rw.data_blocks = crate::exefs_mod::merge_data_blocks(
            std::mem::take(&mut rw.data_blocks),
            &rw.exefs_data_ranges,
        );
    }
    crate::mark("data_blocks");
    let mut cr = Vec::new();
    let mut prev = 0i64;
    for &(s, e) in &rw.data_blocks {
        cr.push((prev, s));
        prev = e;
    }
    cr.push((prev, text_end));
    rw.code_ranges = cr;

    // exclusive accesses: every one gets acquire or release ordering
    let ordered = exclusive_order_sites(&rw.img.b, &rw.code_ranges);
    for &o in &ordered {
        let w = rw.img.w(o) | 0x8000;
        rw.img.set(o, w);
    }
    if !ordered.is_empty() {
        rw.stats.push(("exclusive_ordered", ordered.len() as u64));
    }
    rw.ordered = ordered.into_iter().collect();
    // atomic-exchange loops with a frame-local stack spill between ldaxr* and stlxr* -> LSE swpal*
    for (o, swpal, st, clr) in exclusive_swap_spill_sites(&rw.img.b, &rw.code_ranges) {
        rw.img.set(o, swpal);
        rw.img.set(o + 4, st);
        rw.img.set(o + 8, clr);
        rw.img.set(o + 12, 0xD503201F);
        rw.stat("exclusive_swap_spill");
    }
    // opt-in: LL/SC loops (now all ordered) to LSE atomics, before anything reads the image
    rw.apple_silicon_turbo();
    // stack frames of a size that is not a multiple of 16
    for (s, a, size) in odd_sp_frames(&rw.img.b, &rw.code_ranges) {
        let r = (size + 15) & !15;
        let (ws, wa) = (sp_adjust(0xD10003FF, r)?, sp_adjust(0x910003FF, r)?);
        rw.img.set(s, ws);
        rw.img.set(a, wa);
        rw.stat("sp_frame");
    }
    crate::mark("exclusive+odd_sp");
    let trinity = trinity_completer_sites(&rw.img.b, &rw.code_ranges);
    if trinity.len() > 1 {
        let l: Vec<String> = trinity.iter().map(|o| format!("{o:#x}")).collect();
        rw.say(format!("[RED] {name}: {} functions have the shape of Trinity's rendezvous completer, so none gets its barrier: {}", trinity.len(), l.join(", ")));
    } else if let Some(&f) = trinity.first() {
        // the frame pointer's mov gives up its word: the ldr, the mov and the strb move up one and dmb ish follows the strb
        let (a, b, c) = (rw.img.w(f + 12), rw.img.w(f + 16), rw.img.w(f + 20));
        for (i, w) in [a, b, c, 0xD5033BBF].into_iter().enumerate() {
            rw.img.set(f + 8 + 4 * i as i64, w);
        }
        rw.stat("trinity_completer");
    }

    crate::mark("trinity");
    // linear scan: rewrite points and spin wait candidates, in 1 MB pieces over the code
    let mut pcs: Vec<(i64, i64)> = Vec::new();
    for &(start, end) in &rw.code_ranges {
        let mut lo = start;
        while lo < end {
            pcs.push((lo, (lo + 0x100000).min(end)));
            lo += 0x100000;
        }
    }
    let results: Vec<ScanChunk> = {
        let img = &rw.img.b[..];
        pcs.par_iter()
            .map(|&(lo, hi)| scan_piece(img, lo, hi))
            .collect()
    };
    let mut spin_cand: Vec<(i64, i64)> = Vec::new();
    for (k, s) in results {
        rw.kinds.extend(k);
        spin_cand.extend(s);
    }
    spin_cand.par_sort_unstable();

    crate::mark("linear scan");
    // Take the instruction table per function, find the windows and jump tables
    let mut funcs: Vec<(i64, i64)> = {
        let set: std::collections::BTreeSet<(i64, i64)> = rw
            .kinds
            .iter()
            .filter(|(_, k)| *k == Kind::X18)
            .map(|&(a, _)| func_of(rw, a))
            .collect();
        set.into_iter().collect()
    };
    let mut far_into: Vec<(i64, i64)> = Vec::new();
    if funcs.iter().any(|&(fa, fb)| fb - fa > BIG_FN) {
        let sites18: Vec<i64> = rw
            .kinds
            .iter()
            .filter(|(_, k)| *k == Kind::X18)
            .map(|x| x.0)
            .collect();
        let mut split: Vec<(i64, i64)> = Vec::new();
        for &(fa, fb) in &funcs {
            if fb - fa <= BIG_FN {
                split.push((fa, fb));
                continue;
            }
            let (ps, far) = pieces(&rw.img.b, fa, fb);
            far_into.extend(far);
            for &(p, q) in &ps {
                if sites18.partition_point(|&x| x < p) < sites18.partition_point(|&x| x < q) {
                    split.push((p, q));
                }
            }
            rw.say(format!(
                "function {fa:#x}..{fb:#x} ({:.2} MB, no unwind entries) analysed in {} pieces",
                (fb - fa) as f64 / 1048576.0,
                ps.len()
            ));
        }
        funcs = split;
    }
    let mut solver = Solver {
        funcs: funcs.clone(),
        fde_starts: rw.starts.iter().copied().collect(),
        solved: HashMap::new(),
        pre: HashMap::new(),
        callees: Callees::new(rw.code_ranges.clone()),
        init: None,
        late: HashMap::new(),
    };
    solver.prepare_only(rw);
    let mut newly_accepted: HashSet<i64> = HashSet::new();
    let mut rmid_all: HashSet<i64> = HashSet::new();
    let mut split_mid: HashSet<i64> = HashSet::new();
    // the unwind functions' ends, for the conditional selects with an x18 source that need a proof about the rest of their function (`function_ends`, engine patch 0409)
    let function_ends: HashMap<i64, i64> = crate::fde::fde_ranges(&rw.img.b)
        .map_err(Fail::new)?
        .into_iter()
        .collect();

    // Decoding is most of this loop's time and reads only the image, which nothing in the loop writes (it records
    // windows, selects and tables in `rw`, never a word of `rw.img`): with more than one worker the functions are
    // decoded in parallel, a batch of consecutive ones at a time (bounded memory), and analysed one by one in their
    // order as before. With one worker a batch is one function, as it was.
    let batch_words: i64 = if rayon::current_num_threads() > 1 {
        DECODE_BATCH_WORDS
    } else {
        0
    };
    let mut decoded: std::collections::VecDeque<Vec<Ins>> = std::collections::VecDeque::new();
    for (k, &(fa, fb)) in funcs.iter().enumerate() {
        if decoded.is_empty() {
            let (mut end, mut words) = (k + 1, (fb - fa) / 4);
            while end < funcs.len() && words + (funcs[end].1 - funcs[end].0) / 4 <= batch_words {
                words += (funcs[end].1 - funcs[end].0) / 4;
                end += 1;
            }
            let img = &rw.img.b[..];
            let decode = |&(a, b): &(i64, i64)| {
                let selects = function_ends.contains_key(&a);
                if worth_decoding(img, a, b, selects) {
                    disasm_fn(img, a, b)
                } else {
                    Vec::new()
                }
            };
            let batch_vec: Vec<Vec<Ins>> = if end - k == 1 {
                vec![decode(&(fa, fb))]
            } else {
                funcs[k..end].par_iter().map(decode).collect()
            };
            solver.presolve_batch(rw, k, &funcs[k..end], &batch_vec);
            decoded = batch_vec.into();
        }
        let insl = decoded
            .pop_front()
            .expect("one decoded function per entry of funcs");
        let mut by_address: Option<HashMap<i64, &Ins>> = None;
        let (mut ws, sps) = windows::find_windows(&insl);
        for wseg in &ws {
            rw.windows.push(wseg.clone());
            for x in wseg {
                rw.done.insert(x.address);
            }
            if wseg.iter().any(|x| x.mn() == "b") {
                newly_accepted.insert(wseg[0].address);
            }
        }
        for (seg1, ft1, seg2) in sps {
            let mut both = seg1.clone();
            both.extend(seg2.iter().cloned());
            if both.iter().any(|x| rw.done.contains(&x.address)) {
                return Err(Fail::new(format!(
                    "split window overlaps a window {:x}",
                    seg1[0].address
                )));
            }
            ws.push(both.clone());
            rw.split_windows.push((seg1.clone(), seg2.clone()));
            let ft2 = Some(seg2.last().unwrap().address + 4);
            rw.retries.push(vec![(seg1, ft1), (seg2, ft2)]);
            for x in &both {
                rw.done.insert(x.address);
            }
            for x in &both[1..] {
                split_mid.insert(x.address);
            }
        }
        for j in 0..insl.len() {
            let ins = &insl[j];
            if ins.mn() == "csel"
                && function_ends
                    .get(&fa)
                    .is_some_and(|&end| ins.address < end && end <= fb)
                && !rw.done.contains(&ins.address)
                && let Some(args) = crate::select::select_x18(ins)
            {
                let by =
                    by_address.get_or_insert_with(|| insl.iter().map(|p| (p.address, p)).collect());
                if let Some(temp) =
                    crate::select::select_scratch(ins.address, by, function_ends[&fa], args.0)?
                {
                    rw.selects.insert(ins.address, (args, temp));
                }
            }
            if !(ins.mn() == "br" && &*ins.op_str == "x18") {
                continue;
            }
            let (mut base, mut width): (Option<i64>, Option<i64>) = (None, None);
            // 16 instructions back, as for the offset-table form
            let ctx = &insl[j.saturating_sub(16)..j];
            for p in ctx.iter().rev() {
                if p.mn() == "adr" && p.op_str.starts_with("x18,") {
                    base = Some(p.ops[1].imm);
                    break;
                }
            }
            for p in ctx.iter().rev() {
                if p.mn() == "add"
                    && p.op_str.starts_with("x18, x18,")
                    && p.op_str.contains("lsl #2")
                {
                    // capstone names x30 'lr' (and x29 'fp')
                    let rn = cs::reg_name(p.ops[2].reg);
                    let idx: Option<u32> = match rn {
                        "lr" => Some(30),
                        "fp" => Some(29),
                        r => num(r),
                    };
                    for q in ctx.iter().rev() {
                        let q0 = num(cs::reg_name(q.ops.first().map(|o| o.reg).unwrap_or(0)));
                        if matches!(q.mn(), "ldrb" | "ldrsb") && q0 == idx {
                            width = Some(256);
                        }
                        if matches!(q.mn(), "ldrh" | "ldrsh") && q0 == idx {
                            // `(half_pads(...) if ldrh else None) or 65536 if base else 65536`
                            width = Some(match base.filter(|&b| b != 0) {
                                Some(b) if q.mn() == "ldrh" => solver
                                    .half_pads(rw, fa, fb, &insl, ins.address, b)?
                                    .filter(|&x| x != 0)
                                    .unwrap_or(65536),
                                _ => 65536,
                            });
                        }
                        if width.is_some_and(|w| w != 0) {
                            break;
                        }
                    }
                    break;
                }
            }
            if !(base.is_some_and(|b| b != 0) && width.is_some_and(|w| w != 0)) {
                // a byte or halfword table keeps its pads wherever its add is
                let at = ins.address;
                let far = jumps::jump_bytes_far(&insl, j, &mut |b| {
                    solver.half_pads(rw, fa, fb, &insl, at, b)
                })?;
                if let Some(far) = far {
                    rw.jumps.insert(at, far);
                    continue;
                }
                let (tgt, why) = solver.table_at(rw, fa, fb, &insl, at)?;
                let tgt = tgt.filter(|t| !t.is_empty());
                if tgt.is_none() && jumps::tail_call(&insl, j) {
                    rw.tailcalls.insert(at);
                    continue;
                }
                let Some(tgt) = tgt else {
                    return Err(Fail::new(format!("jump table {at:x}: {why}")));
                };
                rw.tabjumps.insert(at, tgt);
                continue;
            }
            rw.jumps
                .insert(ins.address, (base.unwrap(), width.unwrap()));
        }
        // No jump may land in the middle of a window, except a retry block's branch onto the window's store-exclusive
        let inwin: HashSet<i64> = ws
            .iter()
            .flat_map(|w| w.iter().map(|x| x.address))
            .collect();
        let heads: HashSet<i64> = ws.iter().map(|w| w[0].address).collect();
        let mut rmid: HashSet<i64> = HashSet::new();
        for k in 0..insl.len() {
            let x = &insl[k];
            if !is_cond_branch_or_b(x.mn()) {
                continue;
            }
            let t = last_imm(x);
            if inwin.contains(&t) && !heads.contains(&t) {
                let wseg = ws
                    .iter()
                    .find(|w| w.iter().any(|y| y.address == t))
                    .unwrap();
                if x.mn() != "bl" && wseg.iter().any(|y| y.address == x.address) {
                    newly_accepted.insert(wseg[0].address);
                    continue;
                }
                let rb = if !matches!(x.mn(), "b" | "bl") {
                    windows::retry_block(&insl, k, wseg)
                } else {
                    None
                };
                let Some(rb) = rb else {
                    return Err(Fail::new(format!("branch into window {:x}", x.address)));
                };
                if rb.0.iter().any(|y| rw.done.contains(&y.address)) {
                    return Err(Fail::new(format!(
                        "retry block overlaps a window {:x}",
                        rb.0[0].address
                    )));
                }
                let tail_addrs: HashSet<i64> = rb.1.iter().map(|y| y.address).collect();
                for y in &rb.1 {
                    if matches!(y.mn(), "cbz" | "cbnz" | "tbz" | "tbnz") || y.mn().starts_with("b.")
                    {
                        let dest = last_imm(y);
                        if !(!inwin.contains(&dest)
                            || heads.contains(&dest)
                            || tail_addrs.contains(&dest))
                        {
                            return Err(Fail::new(format!(
                                "retry copy branches into window {:x}",
                                y.address
                            )));
                        }
                    }
                }
                rw.retries.push(vec![
                    (rb.0.clone(), Some(x.address + 4)),
                    (rb.1.clone(), Some(wseg.last().unwrap().address + 4)),
                ]);
                for y in &rb.0 {
                    rw.done.insert(y.address);
                }
                for y in &rb.0[1..] {
                    rmid.insert(y.address);
                }
            }
        }
        for x in &insl {
            if is_cond_branch_or_b(x.mn()) && rmid.contains(&last_imm(x)) {
                return Err(Fail::new(format!(
                    "branch into retry block {:x}",
                    x.address
                )));
            }
        }
        for (a_, tgt) in rw.tabjumps.items.iter() {
            if fa <= *a_ && *a_ < fb && tgt.iter().any(|t| inwin.contains(t) && !heads.contains(t))
            {
                return Err(Fail::new(format!("jump table target into window {a_:x}")));
            }
        }
        rmid_all.extend(rmid);
    }
    if !far_into.is_empty() {
        // functions analysed in pieces: their far b / bl, and every jump table's targets, may not land inside a window or a retry block
        let mut win_mid: HashSet<i64> = rw
            .windows
            .iter()
            .flat_map(|w| w[1..].iter().map(|x| x.address))
            .collect();
        win_mid.extend(split_mid.iter().copied());
        for &(at, to) in &far_into {
            if win_mid.contains(&to) || rmid_all.contains(&to) {
                return Err(Fail::new(format!(
                    "far branch into a window or retry block {at:x}"
                )));
            }
        }
        for (at, tgt) in rw.tabjumps.items.iter() {
            if tgt
                .iter()
                .any(|t| win_mid.contains(t) || rmid_all.contains(t))
            {
                return Err(Fail::new(format!(
                    "jump table target into a window or retry block {at:x}"
                )));
            }
        }
    } else if !split_mid.is_empty() {
        for (at, tgt) in rw.tabjumps.items.iter() {
            if tgt.iter().any(|t| split_mid.contains(t)) {
                return Err(Fail::new(format!("jump table target into window {at:x}")));
            }
        }
    }

    crate::mark("functions");
    // Direct branches from other functions were not part of the per-function entry check above.
    for w in &rw.windows {
        if newly_accepted.contains(&w[0].address)
            && !w.windows(2).all(|p| p[1].address == p[0].address + 4)
        {
            return Err(Fail::new(format!(
                "noncontiguous window {:x}",
                w[0].address
            )));
        }
    }
    let mut new_mid: HashSet<i64> = rw
        .windows
        .iter()
        .filter(|w| newly_accepted.contains(&w[0].address))
        .flat_map(|w| w[1..].iter().map(|x| x.address))
        .collect();
    new_mid.extend(split_mid.iter().copied());
    // A table's targets in another function (or piece) are entries there that its proof did not see: prove those
    // functions again with them
    let range_of = |a: i64| -> Option<(i64, i64)> {
        let i = funcs.partition_point(|r| r.0 <= a) as i64 - 1;
        (i >= 0 && a < funcs[i as usize].1).then(|| funcs[i as usize])
    };
    let mut outside: Vec<((i64, i64), PySet)> = Vec::new();
    let mut add_outside = |r: (i64, i64), t: i64| match outside.iter_mut().find(|(x, _)| *x == r) {
        Some(e) => e.1.add(t as u64),
        None => {
            let mut s = PySet::new();
            s.add(t as u64);
            outside.push((r, s));
        }
    };
    for (at, tgt) in rw.tabjumps.items.iter() {
        for &t in tgt {
            if let Some(r) = range_of(t)
                && Some(r) != range_of(*at)
            {
                add_outside(r, t);
            }
        }
    }
    for (at, (b, width)) in rw.jumps.items.iter() {
        let Some(r0) = range_of(*at) else { continue };
        let mut t = *b;
        while t < b + 4 * width {
            if let Some(r) = range_of(t)
                && r != r0
            {
                add_outside(r, t);
            }
            t += 4;
        }
    }
    for ((fa, fb), ts) in &outside {
        let before: Vec<i64> = match solver.solved.get(&(*fa, *fb)) {
            None => continue,
            Some(Ok(s)) => s.found.iter().map(|(a, _)| *a).collect(),
            Some(Err(_)) => unreachable!("a failed solve stopped the module"),
        };
        let insl = disasm_fn(&rw.img.b, *fa, *fb);
        let found = solver.solve_fn(rw, *fa, *fb, &insl, ts)?.clone();
        for at in before {
            if let Some(tj) = rw.tabjumps.get(at) {
                let mut a: Vec<i64> = found.targets(at).cloned().unwrap_or_default();
                let mut b: Vec<i64> = tj.clone();
                a.sort_unstable();
                a.dedup();
                b.sort_unstable();
                b.dedup();
                if a != b {
                    return Err(Fail::new(format!(
                        "jump table {at:x}: an entry from another function is not proved"
                    )));
                }
            }
        }
    }
    drop(solver); // its answers, entries and landing pads are not needed past this point
    if !new_mid.is_empty() {
        for &(start, end) in &rw.code_ranges {
            let mut at = start;
            while at < end - 3 {
                let w = rw.img.w(at);
                let t = w >> 24;
                let d: i64 = if (t == 0x54 && w & 0x10 == 0) || t & 0x7E == 0x34 {
                    let v = ((w >> 5) & 0x7FFFF) as i64;
                    v - ((v & 0x40000) << 1)
                } else if t & 0x7E == 0x36 {
                    let v = ((w >> 5) & 0x3FFF) as i64;
                    v - ((v & 0x2000) << 1)
                } else if t & 0x7C == 0x14 {
                    let v = (w & 0x3FFFFFF) as i64;
                    v - ((v & 0x2000000) << 1)
                } else {
                    at += 4;
                    continue;
                };
                let dest = at + 4 * d;
                if new_mid.contains(&dest) && func_of(rw, at) != func_of(rw, dest) {
                    return Err(Fail::new(format!(
                        "branch into window from another function {at:x}"
                    )));
                }
                at += 4;
            }
        }
    }

    crate::mark("post checks");
    emit_all(rw, spin_cand)
}

/// Emission: windows, retry windows, every site, observation gates, address region gates, frame step, stubs, spin waits
fn emit_all(rw: &mut Rw, spin_cand: Vec<(i64, i64)>) -> Res<()> {
    rw.balance_gap_split();
    let name = rw.name.clone();
    let windows = std::mem::take(&mut rw.windows);
    for wseg in &windows {
        rw.use_area(wseg[0].address);
        let (st, lo, _hi) = windows::site_window(rw, wseg)?;
        rw.stat("window");
        rw.put_branch(lo, st)?;
    }
    rw.windows = windows;
    let retries = std::mem::take(&mut rw.retries);
    for parts in &retries {
        rw.use_area(parts[0].0[0].address);
        let st = windows::site_retry_window(rw, parts)?;
        rw.stat("retry_window");
        rw.put_branch(parts[0].0[0].address, st)?;
    }
    rw.retries = retries;
    // every site, in address order
    let kinds = rw.kinds.clone();
    for &(a, k) in &kinds {
        if rw.done.contains(&a) {
            continue;
        }
        rw.use_area(a);
        let ins = crate::ins::dis(rw.img.w(a), a)?;
        // stat() is called after the site is emitted, as in the Python (a hop made while emitting is counted first)
        let (st, stat_name): (i64, &'static str) = match k {
            Kind::X18 => crate::sites::x18_site(rw, &ins)?,
            Kind::TpidrR => (
                crate::sites::site_sysreg_read(rw, &ins, crate::rewriter::KEY_KTLS)?,
                "tpidr_r",
            ),
            Kind::TpidrroR => (
                crate::sites::site_sysreg_read(rw, &ins, crate::rewriter::KEY_KTLR)?,
                "tpidrro_r",
            ),
            Kind::TpidrW => (crate::sites::site_tpidr_write(rw, &ins)?, "tpidr_w"),
            Kind::Svc(arg) => (crate::sites::site_gate(rw, &ins, "svc", arg as i64)?, "svc"),
            Kind::Cntpct(arg) => (
                crate::sites::site_gate(rw, &ins, "cntpct", arg as i64)?,
                "cntpct",
            ),
            Kind::Cntvct(arg) => (
                crate::sites::site_gate(rw, &ins, "cntvct", arg as i64)?,
                "cntvct",
            ),
            Kind::SpAlign(arg) => (crate::sites::site_sp_align(rw, &ins, arg)?, "sp_align"),
            Kind::Ctr(arg) => {
                // a constant: DminLine = 4 (64-byte lines); movz xN, #4, lsl #16, in place, or into the slot K18 for x18
                if arg == 18 {
                    (
                        crate::sites::site_slot_copy(
                            rw,
                            &ins,
                            crate::sites::Src::Word(0xD2A00080 | 15),
                            KEY_K18,
                        )?,
                        "ctr",
                    )
                } else {
                    rw.img.set(a, 0xD2A00080 | arg);
                    rw.stat("ctr");
                    continue;
                }
            }
        };
        rw.stat(stat_name);
        rw.put_branch(a, st)?;
    }

    crate::mark("site emission");
    // registered observation gates of the build
    let reg_obs: Vec<ObsRow> = crate::patches::obs_for(&rw.build_id)
        .iter()
        .map(|o| ObsRow {
            off: o.off,
            number: o.number,
            word: o.word.to_string(),
            why: o.why.to_string(),
        })
        .collect();
    rw.obs = reg_obs.clone();
    for o in &reg_obs {
        let w = rw.img.w(o.off);
        if format!("{w:08x}") != o.word {
            return Err(Fail::new(format!(
                "observation gate original instruction mismatch {:#x}: {w:08x}",
                o.off
            )));
        }
        if !(o.off < rw.text_end && rw.kind_at(o.off).is_none() && !rw.in_window(o.off)) {
            return Err(Fail::new(format!(
                "observation gate conflicts with a rewrite site {:#x}",
                o.off
            )));
        }
        rw.use_area(o.off);
        let st = crate::sites::site_obs(rw, o.off, o.number, w, crate::sites::ObsReplay::Original)?;
        rw.put_branch(o.off, st)?;
        rw.stat("obs");
    }

    // ---- Address regions (every module that defines the SDK's VammManager: sdk) ----
    let mut region_obs: Vec<ObsRow> = Vec::new();
    let (r_obs, why_not) = crate::sites::region_gates(rw)?;
    region_obs.extend(r_obs);
    if let Some(w) = why_not {
        rw.say(format!("{name}: no address region gates: {w}"));
    }
    region_obs.extend(crate::sites::stdalloc_gates(rw));
    // Unreal's FMallocBinned3: the gate on each cut constructor call, a nop now; x0 is the object
    if let Some(f) = rw.ue_malloc.as_ref().map(|f| f.calls.clone()) {
        for c in f {
            if !(rw.kind_at(c).is_none() && !rw.in_window(c)) {
                return Err(Fail::new(format!(
                    "FMallocBinned3 gate conflicts with a rewrite site {c:#x}"
                )));
            }
            region_obs.push(ObsRow {
                off: c,
                number: crate::rewriter::OBS_UE_MALLOC,
                word: format!("{:08x}", ibuilder_a64::asm::NOP),
                why: "FMallocBinned3 constructor call (cut): the object in x0; the host puts its allocator's vtable in (hle_uemalloc.c)".into(),
            });
        }
    }
    // Unreal's engine region: the gate on the store of its size, which the callback changes in that register and x1
    if let Some((off, reg, x1)) = rw.ue_region {
        if !(rw.kind_at(off).is_none() && !rw.in_window(off)) {
            return Err(Fail::new(format!(
                "engine region gate conflicts with a rewrite site {off:#x}"
            )));
        }
        region_obs.push(ObsRow {
            off,
            number: crate::rewriter::OBS_UE_REGION | (reg as i64) << 8,
            word: format!("{:08x}", rw.img.w(off)),
            why: format!("Unreal's engine region: its size in x{reg}, stored before nninitStartup reserves it; the host gives what the alias region has room for (hle_svc.c)"),
        });
        if let Some(x1) = x1 {
            if !(rw.kind_at(x1).is_none() && !rw.in_window(x1)) {
                return Err(Fail::new(format!(
                    "engine region size conflicts with a rewrite site {x1:#x}"
                )));
            }
            rw.img.set(x1, 0xAA0003E1 | reg << 16);
        }
    }
    // Snowdrop's three-pool allocator: two gates replace mov x0,#12 GB and mov w5,#0x10000 without replaying them
    if let Some(s) = rw.snowdrop_sites.clone() {
        let sd_param = (s.xs as i64) | ((s.xb as i64) << 5) | ((s.field >> 3) << 10);
        for (off, oid, why) in [
            (
                s.total,
                crate::rewriter::OBS_SNOWDROP_POOLS | (sd_param << 8),
                format!(
                    "Snowdrop three-pool allocator: x{}+{:#x}, end x{}, size x0 (hle_svc.c)",
                    s.xs, s.field, s.xb
                ),
            ),
            (
                s.pages,
                crate::rewriter::OBS_SNOWDROP_PAGES,
                "Snowdrop three-pool allocator: large-allocator max 64 KB page count in w5 (hle_svc.c)"
                    .into(),
            ),
        ] {
            if !(rw.kind_at(off).is_none() && !rw.in_window(off)) {
                return Err(Fail::new(format!(
                    "Snowdrop pool gate conflicts with a rewrite site {off:#x}"
                )));
            }
            region_obs.push(ObsRow {
                off,
                number: oid,
                word: format!("{:08x}", rw.img.w(off)),
                why,
            });
        }
    }
    // Monolith's 60 GB allocator wrapper: gate replaces mov x0, #0xf00000000 without replaying it
    if let Some((off, count)) = rw.monolith_region {
        let plural = if count != 1 { "s" } else { "" };
        let why = format!(
            "Monolith 60 GB allocator wrapper: size x0 ({count} container{plural}, hle_svc.c)"
        );
        if !(rw.kind_at(off).is_none() && !rw.in_window(off)) {
            return Err(Fail::new(format!(
                "Monolith allocator gate conflicts with a rewrite site {off:#x}"
            )));
        }
        region_obs.push(ObsRow {
            off,
            number: crate::rewriter::OBS_MONOLITH_REGION | ((count as i64) << 8),
            word: format!("{:08x}", rw.img.w(off)),
            why,
        });
    }
    // Switch 2 RE Engine virtual allocator (32 GB) and GPU pool budget clamps (16 GB): gates replace all three loads without replaying them
    if let Some(sites) = rw.re_engine_region {
        for (off, reg, is_gpu, label) in [
            (
                sites.va.0,
                sites.va.1,
                0u32,
                "RE Engine Switch 2 virtual allocator size (32 GiB)",
            ),
            (
                sites.qmi_pre.0,
                sites.qmi_pre.1,
                1u32,
                "RE Engine Switch 2 startup GPU budget cap (16 GiB)",
            ),
            (
                sites.qmi_ret.0,
                sites.qmi_ret.1,
                1u32,
                "RE Engine Switch 2 GPU pool sizer cap (16 GiB)",
            ),
        ] {
            let why = format!("{label}: x{reg} (hle_svc.c)");
            if !(rw.kind_at(off).is_none() && !rw.in_window(off)) {
                return Err(Fail::new(format!(
                    "RE Engine allocator gate conflicts with a rewrite site {off:#x}"
                )));
            }
            let param = (reg | (is_gpu << 5)) as i64;
            region_obs.push(ObsRow {
                off,
                number: crate::rewriter::OBS_RE_ENGINE_REGION | (param << 8),
                word: format!("{:08x}", rw.img.w(off)),
                why,
            });
        }
    }
    for o in &region_obs {
        rw.use_area(o.off);
        let w = u32::from_str_radix(&o.word, 16).unwrap();
        let replay = if o.number == crate::rewriter::OBS_UE_MALLOC {
            match rw.ue_malloc.as_ref().and_then(|f| f.publish) {
                Some((a, g)) => crate::sites::ObsReplay::UePublish(a, g),
                None => crate::sites::ObsReplay::Original,
            }
        } else if matches!(
            o.number & 0xff,
            crate::rewriter::OBS_SNOWDROP_POOLS
                | crate::rewriter::OBS_SNOWDROP_PAGES
                | crate::rewriter::OBS_MONOLITH_REGION
                | crate::rewriter::OBS_RE_ENGINE_REGION
        ) {
            crate::sites::ObsReplay::Skip
        } else {
            crate::sites::ObsReplay::Original
        };
        let st = crate::sites::site_obs(rw, o.off, o.number, w, replay)?;
        rw.put_branch(o.off, st)?;
        rw.stat("obs");
    }
    rw.obs.extend(region_obs);

    // ---- Frame step in whole vsyncs, Stubs ----
    crate::stubs::emit(rw)?;
    if rw.native_fps_blocked {
        rw.say(format!(
            "[RED] {name}: native frame target disabled: a required timing correction did not match"
        ));
    }

    crate::mark("obs/stubs");
    // ---- Spin waits (every module) ----
    crate::spin::run(rw, spin_cand)?;
    crate::mark("spin");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn function_starts_accepts_omitted_eh_frame_hdr_table_and_requires_mod0() {
        // Minimal image with MOD0 at 0x20 and eh_frame_hdr at 0x60 with omitted search table (cenc=0xff, tenc=0xff, penc=0xff)
        let mut img = vec![0u8; 0x100];
        put32(&mut img, 4, 0x20);
        img[0x20..0x24].copy_from_slice(b"MOD0");
        put32(&mut img, 0x20 + 16, 0x40); // eh_frame_hdr_start = 0x60
        put32(&mut img, 0x20 + 20, 0x48); // eh_frame_hdr_end = 0x68
        img[0x60..0x64].copy_from_slice(&[1, 0xff, 0xff, 0xff]);
        assert_eq!(function_starts(&img, 0x100).unwrap(), Vec::<i64>::new());

        // Missing MOD0 must still error
        img[0x20..0x24].copy_from_slice(b"NOPE");
        assert!(function_starts(&img, 0x100).is_err());
    }

    fn words_bytes(ws: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(ws.len() * 4);
        for &w in ws {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    #[test]
    fn exclusive_swap_spill_arceus_and_guards() {
        use super::{exclusive_order_sites, exclusive_swap_spill_sites};
        const NOP: u32 = 0xD503201F;
        let ldaxr = |sz: u32, rt: u32, rn: u32| (sz << 30) | 0x085FFC00 | (rn << 5) | rt;
        let ldxr = |sz: u32, rt: u32, rn: u32| (sz << 30) | 0x085F7C00 | (rn << 5) | rt;
        let stlxr = |sz: u32, ws: u32, rv: u32, rn: u32| {
            (sz << 30) | 0x0800FC00 | (ws << 16) | (rn << 5) | rv
        };
        let stxr = |sz: u32, ws: u32, rv: u32, rn: u32| {
            (sz << 30) | 0x08007C00 | (ws << 16) | (rn << 5) | rv
        };
        let str_uimm = |sz: u32, rt: u32, rb: u32, imm: u32| {
            (sz << 30) | 0x39000000 | ((imm >> sz) << 10) | (rb << 5) | rt
        };
        let stur = |sz: u32, rt: u32, rb: u32, simm: i32| {
            (sz << 30) | 0x38000000 | (((simm as u32) & 0x1FF) << 12) | (rb << 5) | rt
        };
        let cbnz = |ws: u32, disp: i32, sf: u32| {
            (sf << 31) | 0x35000000 | (((disp as u32) & 0x7FFFF) << 5) | ws
        };
        let b_rel = |disp: i32| 0x14000000 | ((disp as u32) & 0x3FFFFFF);

        // Arceus 1.1.1 main+0x1e916b8
        let code = words_bytes(&[NOP, 0xC85FFD09, 0xF90053E9, 0xC809FD1F, 0x35FFFFA9, NOP]);
        let got = exclusive_swap_spill_sites(&code, &[(0, code.len() as i64)]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], (4, 0xF8FF8109, 0xF90053E9, 0x2A1F03E9));

        // Composes after exclusive_order_sites
        let mut buf = words_bytes(&[
            ldxr(3, 9, 8),
            str_uimm(3, 9, 31, 0xa0),
            stxr(3, 9, 31, 8),
            cbnz(9, -3, 0),
        ]);
        assert!(exclusive_swap_spill_sites(&buf, &[(0, buf.len() as i64)]).is_empty());
        for o in exclusive_order_sites(&buf, &[(0, buf.len() as i64)]) {
            let w =
                u32::from_le_bytes(buf[o as usize..o as usize + 4].try_into().unwrap()) | 0x8000;
            put32(&mut buf, o as usize, w);
        }
        assert_eq!(
            exclusive_swap_spill_sites(&buf, &[(0, buf.len() as i64)]).len(),
            1
        );

        // Rejects non-stack store, x18 register, and interior branch target
        let non_stack = words_bytes(&[
            ldaxr(3, 8, 24),
            str_uimm(3, 8, 21, 0),
            stlxr(3, 8, 21, 24),
            cbnz(8, -3, 0),
        ]);
        assert!(exclusive_swap_spill_sites(&non_stack, &[(0, non_stack.len() as i64)]).is_empty());

        let has_x18 = words_bytes(&[
            ldaxr(3, 9, 18),
            stur(3, 9, 29, -8),
            stlxr(3, 9, 31, 18),
            cbnz(9, -3, 0),
        ]);
        assert!(exclusive_swap_spill_sites(&has_x18, &[(0, has_x18.len() as i64)]).is_empty());

        let branch_mid = words_bytes(&[
            b_rel(2), // jumps to offset 8 (+4 inside the loop at offset 4)
            ldaxr(3, 9, 8),
            str_uimm(3, 9, 31, 0xa0),
            stlxr(3, 9, 31, 8),
            cbnz(9, -3, 0),
        ]);
        assert!(
            exclusive_swap_spill_sites(&branch_mid, &[(0, branch_mid.len() as i64)]).is_empty()
        );
    }

    /// xorshift64: the same words on every machine
    fn random(seed: &mut u64) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 16) as u32
    }

    /// A range is left undecoded only when the loop would find nothing in it: whatever the words around an exclusive load,
    /// a window that names x18 is announced; and most ranges without one are told apart
    #[test]
    fn a_range_with_a_window_of_x18_is_always_decoded() {
        let (mut seed, mut windows, mut skipped) = (0x1234_5678_9abc_def1u64, 0, 0);
        for _ in 0..60_000 {
            let n = 6 + random(&mut seed) % 40;
            let ws: Vec<u32> = (0..n)
                .map(|i| {
                    let r = random(&mut seed);
                    let near =
                        |bits: u32| ((r >> 12) % 24).wrapping_sub(12.min(i)) & ((1 << bits) - 1);
                    // x18 now and then, among a few registers
                    let reg = |k: u32| [0, 1, 8, 9, 10, 18][((r >> (3 * k)) % 48).min(5) as usize];
                    let size = r >> 30 << 30;
                    match random(&mut seed) % 24 {
                        0..3 => size | 0x085F_FC00 | reg(1) << 5 | reg(2), // ldaxr
                        3 => 0xC87F_0000 | reg(3) << 10 | reg(1) << 5 | reg(2), // ldxp
                        4..7 => size | 0x0800_FC00 | reg(4) << 16 | reg(1) << 5 | reg(2), // stlxr
                        7 => 0xC820_0000 | reg(4) << 16 | reg(3) << 10 | reg(1) << 5 | reg(2), // stxp
                        8..10 => 0x1400_0000 | near(26),
                        10..12 => 0x5400_0000 | near(19) << 5 | [0, 0, 1][(r % 3) as usize],
                        12..14 => 0x3500_0000 | near(19) << 5 | reg(2), // cbnz
                        14 => 0xD503_3F5F,                              // clrex
                        15 => [0xD65F_03C0, 0xD61F_0100, 0x9400_0010][(r % 3) as usize],
                        16 => 0xFFFF_FFFF, // not an instruction
                        17..20 => 0x9100_0400 | reg(1) << 5 | reg(2), // add
                        20 => 0xEB00_001F | reg(1) << 16 | reg(2) << 5, // cmp
                        21 => r,
                        _ => 0xD503_201F,
                    }
                })
                .collect();
            let img = words_bytes(&ws);
            let (out, splits) = windows::find_windows(&disasm_fn(&img, 0, img.len() as i64));
            let found = !out.is_empty() || !splits.is_empty();
            let worth = worth_decoding(&img, 0, img.len() as i64, false);
            assert!(worth || !found, "{ws:08x?}");
            windows += found as u32;
            skipped += !worth as u32;
        }
        assert!(windows > 1000 && skipped > 5000, "{windows} {skipped}");
    }

    /// What several workers decode is what one does, words that are not instructions included
    #[test]
    fn a_big_range_is_decoded_the_same_by_all_workers() {
        let mut seed = 0x9876_5432_1234_5671u64;
        let ws: Vec<u32> = (0..60_000).map(|_| random(&mut seed)).collect();
        let img = words_bytes(&ws);
        let (a, b) = (8, img.len() as i64 - 4);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        let (one, all) = (
            disasm_run(&img, a, b),
            pool.install(|| disasm_fn(&img, a, b)),
        );
        assert!(one.len() > 20_000 && one.len() < 59_000, "{}", one.len());
        assert_eq!(one.len(), all.len());
        for (p, q) in one.iter().zip(&all) {
            assert_eq!((p.address, p.word, p.mn()), (q.address, q.word, q.mn()));
            assert_eq!(p.op_str, q.op_str);
        }
    }

    #[test]
    fn gap_sites_split_between_front_and_back_padding_words() {
        // Mirrors Street Fighter 6 main: TWO + GAP where all gap sites sent to patch_back
        // exhaust the back padding words while front padding words remain plentiful.
        let opts = crate::rewriter::Options::default();
        let mut rw = crate::sites::tests::minimal_rw(&opts);
        let text_end: i64 = 0x920_0000;
        let mut buf = vec![0u8; text_end as usize];
        // Place 8 front padding words (two 4-word runs after `ret`, before 32-byte aligned starts)
        // in [0, PATCH_OFF + REACH] and 2 back padding words (one 2-word run) in [BACK_MIN - 0x100000, text_end).
        const RET: u32 = 0xD65F_03C0;
        const NOP_W: u32 = 0xD503_201F;
        let mut place_run = |start: i64, nwords: i64| {
            let ret_at = start - (nwords + 1) * 4;
            put32(&mut buf, ret_at as usize, RET);
            for k in 0..nwords {
                put32(&mut buf, (start - (k + 1) * 4) as usize, NOP_W);
            }
            rw.starts.push(start);
        };
        place_run(0x100_0020, 4); // 4 front holes (align = 0x20, 16 < 32)
        place_run(0x100_0060, 4); // 4 front holes -> 8 front holes total
        place_run(0x908_0020, 2); // 2 back holes (align = 0x20, 8 < 32)

        // 5 `mrs x0, tpidr_el0` sites inside the branch gap [0x6f00000, 0x9100000):
        // each site needs 2 hops (site -> stub, stub -> site+4), so 5 sites need 10 hops total.
        // Without gap balancing, all 5 go to patch_back and exhaust the 2 back holes.
        // With proportional balancing (8 front / 2 back), 4 go to patch_front (8 holes) and 1 to patch_back (2 holes).
        const MRS_X0_TPIDR: u32 = 0xD53B_D040;
        let sites = [
            0x700_0000i64,
            0x740_0000,
            0x780_0000,
            0x7c0_0000,
            0x800_0000,
        ];
        for &a in &sites {
            put32(&mut buf, a as usize, MRS_X0_TPIDR);
            rw.kinds.push((a, Kind::TpidrR));
        }

        rw.text_end = text_end;
        rw.ro_off = text_end;
        rw.data_off = text_end;
        rw.data_end = text_end;
        rw.img = crate::rewriter::Img::new(buf, text_end as usize);
        rw.far = true;
        rw.big_text = true;
        rw.two = true;
        rw.gap = true;
        rw.front = 0x100_0000;
        rw.patch_off = -0x100_0000;
        rw.back_off = 0x1100_0000;
        rw.back_min = 0x910_0000;
        rw.split = Some(0x6f0_0000);

        emit_all(&mut rw, Vec::new()).expect("gap split should balance front and back hop holes");
        assert_eq!(rw.split, Some(0x800_0000));
        assert!(
            rw.log.iter().any(|l| l.contains(
                "5 sites in the branch gap, split at 0x8000000 (8 front and 2 back padding words)"
            )),
            "unexpected log: {:?}",
            rw.log
        );
        assert!(!rw.patch_front.is_empty());
        assert!(!rw.patch_back.is_empty());
    }

    #[test]
    fn gap_split_handles_zero_back_or_zero_front_holes() {
        let opts = crate::rewriter::Options::default();
        let mut rw = crate::sites::tests::minimal_rw(&opts);
        let text_end: i64 = 0x920_0000;
        let mut buf = vec![0u8; text_end as usize];
        const RET: u32 = 0xD65F_03C0;
        const NOP_W: u32 = 0xD503_201F;
        put32(&mut buf, 0x100_000c, RET);
        for k in 1..=4 {
            put32(&mut buf, (0x100_0020 - k * 4) as usize, NOP_W);
        }
        rw.starts.push(0x100_0020); // 4 front holes, 0 back holes
        rw.kinds.push((0x700_0000, Kind::TpidrR));
        rw.kinds.push((0x740_0000, Kind::TpidrR));
        rw.text_end = text_end;
        rw.ro_off = text_end;
        rw.data_off = text_end;
        rw.data_end = text_end;
        rw.img = crate::rewriter::Img::new(buf, text_end as usize);
        rw.two = true;
        rw.gap = true;
        rw.front = 0x100_0000;
        rw.patch_off = -0x100_0000;
        rw.back_off = 0x1100_0000;
        rw.back_min = 0x910_0000;
        rw.split = Some(0x6f0_0000);

        // Zero back holes -> all gap sites move to patch_front (split = back_min)
        rw.balance_gap_split();
        assert_eq!(rw.split, Some(0x910_0000));

        // Zero front holes -> split stays untouched, no division by zero
        rw.starts.clear();
        rw.split = Some(0x6f0_0000);
        rw.balance_gap_split();
        assert_eq!(rw.split, Some(0x6f0_0000));
    }
}
