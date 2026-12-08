//! Opt-in Apple Silicon AOT optimizations ("Turbo Rewrite"):
//! promotes canonical ARMv8.0 LL/SC atomic loops (`ldaxr` / `stlxr` / `cbnz`)
//! into single-instruction ARMv8.1 LSE hardware atomics (`ldaddal` / `swpal`), preserving exact
//! code length and all branch offsets, and every register the loop leaves behind:
//!
//! ```text
//! ldaxr Rd, [Rn]                     ldaddal Rm, Rd, [Rn]   ; Rd = old, mem = old + Rm
//! add   Rt, Rd, Rm           ==>     add     Rt, Rd, Rm     ; Rt = old + Rm (what was stored)
//! stlxr Ws, Rt, [Rn]                 mov     Ws, wzr        ; the loop leaves Ws = 0
//! cbnz  Ws, <ldaxr>                  nop
//!
//! ldaxr Rd, [Rn]                     swpal   Rm, Rd, [Rn]   ; Rd = old, mem = Rm
//! stlxr Ws, Rm, [Rn]         ==>     mov     Ws, wzr
//! cbnz  Ws, <ldaxr>                  nop
//! ```
//!
//! Three more shapes, the same way (acquire-release kept: `ldaxr` / `stlxr` become the `AL` forms):
//!
//! ```text
//! ldaxr Rd, [Rn]                     ldsetal Rm, Rd, [Rn]   ; (ldclral for bic, ldeoral for eor) Rd = old
//! orr   Rt, Rd, Rm           ==>     orr     Rt, Rd, Rm     ; Rt = old | Rm (what was stored)
//! stlxr Ws, Rt, [Rn]                 mov     Ws, wzr
//! cbnz  Ws, <ldaxr>                  nop
//!
//! ldaxr Rd, [Rn]                     mov     Rd, Re         ; the expected value, which casal takes as Rs and returns the old one in
//! cmp   Rd, Re                       casal   Rd, Rm, [Rn]   ; mem = Rm when mem == Re; Rd = old
//! b.ne  done                 ==>     cmp     Rd, Re         ; the flags the loop leaves (EQ: the swap happened)
//! stlxr Ws, Rm, [Rn]                 csel    Xs, xzr, Xs, eq ; a success leaves Ws = 0, a mismatch leaves it as it was
//! cbnz  Ws, <ldaxr>                  nop
//! ```
//!
//! Refused (left as they are): a loop naming x18 (the rewriter's x18 windows own those), a loop
//! naming register 31 (zr / sp), and every register overlap whose LL/SC semantics differ from the
//! LSE form (status register equal to another operand, `Rm == Rd`, `Rt == Rm`, the base register
//! overwritten by the loop).

use ibuilder_a64::asm::NOP;
use ibuilder_a64::fast::{
    decode_ldaxr, decode_stlxr, encode_casal, encode_ldaddal, encode_ldclral, encode_ldeoral,
    encode_ldsetal, encode_swpal,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurboReport {
    pub ldadd_promoted: usize,
    pub swp_promoted: usize,
    pub bitop_promoted: usize,
    pub cas_promoted: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LseKind {
    Swp,
    Ldadd,
    Bitop,
    Cas,
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Decodes `add Rd, Rn, #imm12` or `sub Rd, Rn, #imm12` (unshifted imm12 > 0) -> `(is_sub, rd, rn, imm12, is_64)`.
fn decode_add_sub_imm(w: u32) -> Option<(bool, u8, u8, u16, bool)> {
    // 0x1100_0000 = 32-bit ADD imm, 0x5100_0000 = 32-bit SUB imm (sh=0 -> bits[23:22] == 0b00)
    let op = w & 0x7FC0_0000;
    let is_sub = match op {
        0x1100_0000 => false,
        0x5100_0000 => true,
        _ => return None,
    };
    let is_64 = (w >> 31) & 1 == 1;
    let imm12 = ((w >> 10) & 0xFFF) as u16;
    if imm12 == 0 {
        return None;
    }
    let rn = ((w >> 5) & 0x1F) as u8;
    let rd = (w & 0x1F) as u8;
    Some((is_sub, rd, rn, imm12, is_64))
}

/// Decodes `cmp Rn, #imm12` (`subs wzr/xzr, Rn, #imm12`, unshifted) -> `(rn, imm12, is_64)`.
fn decode_cmp_imm(w: u32) -> Option<(u8, u16, bool)> {
    if (w & 0x7FC0_001F) != 0x7100_001F {
        return None;
    }
    let is_64 = (w >> 31) & 1 == 1;
    let imm12 = ((w >> 10) & 0xFFF) as u16;
    let rn = ((w >> 5) & 0x1F) as u8;
    Some((rn, imm12, is_64))
}

/// `movz Rd, #imm16` (hw=0).
fn encode_movz(rd: u8, imm16: u16, is_64: bool) -> u32 {
    (if is_64 { 0xD280_0000 } else { 0x5280_0000 }) | ((imm16 as u32) << 5) | (rd as u32 & 0x1F)
}

/// `movn Rd, #imm16` (hw=0), producing `!(imm16)` (so `imm16 = k - 1` yields `-k`).
fn encode_movn(rd: u8, imm16: u16, is_64: bool) -> u32 {
    (if is_64 { 0x9280_0000 } else { 0x1280_0000 }) | ((imm16 as u32) << 5) | (rd as u32 & 0x1F)
}

/// Decodes `add Rd, Rn, Rm` (shifted register, shift=0) -> `(rd, rn, rm, is_64)`.
fn decode_add_reg(w: u32) -> Option<(u8, u8, u8, bool)> {
    // 0x0B00_0000 = 32-bit ADD (shifted reg), 0x8B00_0000 = 64-bit
    if (w & 0x7FE0_FC00) != 0x0B00_0000 {
        return None;
    }
    let is_64 = (w >> 31) & 1 == 1;
    let rm = ((w >> 16) & 0x1F) as u8;
    let rn = ((w >> 5) & 0x1F) as u8;
    let rd = (w & 0x1F) as u8;
    Some((rd, rn, rm, is_64))
}

/// Decodes `orr`/`bic`/`eor` (shifted register, shift=0) -> `(op, rd, rn, rm, is_64)`.
#[derive(Clone, Copy)]
enum BitOp {
    Orr,
    Bic,
    Eor,
}

fn decode_bitop_reg(w: u32) -> Option<(BitOp, u8, u8, u8, bool)> {
    let op = match w & 0x7FE0_FC00 {
        0x2A00_0000 => BitOp::Orr,
        0x0A20_0000 => BitOp::Bic,
        0x4A00_0000 => BitOp::Eor,
        _ => return None,
    };
    let is_64 = (w >> 31) & 1 == 1;
    let rm = ((w >> 16) & 0x1F) as u8;
    let rn = ((w >> 5) & 0x1F) as u8;
    let rd = (w & 0x1F) as u8;
    Some((op, rd, rn, rm, is_64))
}

/// Decodes `cmp Rn, Rm` (`subs wzr/xzr, Rn, Rm`, shifted register, shift=0) -> `(rn, rm, is_64)`.
fn decode_cmp_reg(w: u32) -> Option<(u8, u8, bool)> {
    if (w & 0x7FE0_FC1F) != 0x6B00_001F {
        return None;
    }
    let is_64 = (w >> 31) & 1 == 1;
    let rm = ((w >> 16) & 0x1F) as u8;
    let rn = ((w >> 5) & 0x1F) as u8;
    Some((rn, rm, is_64))
}

/// Decodes `b.ne imm19` -> `imm_bytes`.
fn decode_b_ne(w: u32) -> Option<i32> {
    if (w & 0xFF00_001F) != 0x5400_0001 {
        return None;
    }
    let imm19 = ((w >> 5) & 0x7FFFF) as i32;
    let signed = if (imm19 & 0x40000) != 0 {
        imm19 | !0x7FFFF
    } else {
        imm19
    };
    Some(signed * 4)
}

/// `mov Rd, Rm` (`orr Rd, zr, Rm`).
fn encode_mov_reg(rd: u8, rm: u8, is_64: bool) -> u32 {
    (if is_64 { 0xAA00_03E0 } else { 0x2A00_03E0 })
        | ((rm as u32 & 0x1F) << 16)
        | (rd as u32 & 0x1F)
}

/// `csel Xd, xzr, Xm, eq`: clears status register when `eq` (CAS succeeded), preserves non-zero when `ne`.
fn encode_csel_eq_xzr(rd: u8, rm: u8) -> u32 {
    0x9A80_03E0 | ((rm as u32 & 0x1F) << 16) | (rd as u32 & 0x1F)
}

/// `add Rd, Rn, Rm` (shifted register, no shift).
#[cfg(test)]
fn encode_add_reg(rd: u8, rn: u8, rm: u8, is_64: bool) -> u32 {
    (if is_64 { 0x8B00_0000 } else { 0x0B00_0000 })
        | ((rm as u32 & 0x1F) << 16)
        | ((rn as u32 & 0x1F) << 5)
        | (rd as u32 & 0x1F)
}

/// `mov Wd, wzr` (`orr Wd, wzr, wzr`): also clears the upper half of Xd, as `stlxr` does.
fn encode_mov_wzr(rd: u8) -> u32 {
    0x2A1F_03E0 | (rd as u32 & 0x1F)
}

/// Decodes `cbnz Rs, imm19` -> `(rs, imm_bytes, is_64)`.
fn decode_cbnz(w: u32) -> Option<(u8, i32, bool)> {
    if (w & 0x7F00_0000) != 0x3500_0000 {
        return None;
    }
    let is_64 = (w >> 31) & 1 == 1;
    let imm19 = ((w >> 5) & 0x7FFFF) as i32;
    let signed = if (imm19 & 0x40000) != 0 {
        imm19 | !0x7FFFF
    } else {
        imm19
    };
    let rs = (w & 0x1F) as u8;
    Some((rs, signed * 4, is_64))
}

/// x18 belongs to the rewriter's exclusive windows; 31 is zr or sp depending on the instruction.
fn usable(regs: &[u8]) -> bool {
    regs.iter().all(|&r| r != 18 && r != 31)
}

fn distinct(regs: &[u8]) -> bool {
    regs.iter()
        .enumerate()
        .all(|(i, a)| regs[i + 1..].iter().all(|b| a != b))
}

/// The replacement of the LL/SC loop at `i` (words `i..i + 4 * n`, all below `end`), if it is one
/// this pass promotes: `(words, kind)`.
fn match_loop(code: &[u8], i: usize, end: usize) -> Option<(Vec<u32>, LseKind)> {
    if i + 12 > end {
        return None;
    }
    let (rd, rn, is_64, acq) = decode_ldaxr(rd_u32(code, i))?;
    if !acq {
        return None;
    }
    let w1 = rd_u32(code, i + 4);
    let w2 = rd_u32(code, i + 8);
    // swap: ldaxr Rd, [Rn]; stlxr Ws, Rm, [Rn]; cbnz Ws, -8
    if let Some((rs, rm, rn2, is_64_2, rel)) = decode_stlxr(w1)
        && rel
        && is_64_2 == is_64
        && rn2 == rn
        && let Some((cb_rs, off, _)) = decode_cbnz(w2)
        && cb_rs == rs
        && off == -8
    {
        // rs != rd: the loop would end with Rd = 0; rm != rd: the store would write the loaded
        // value; rd != rn: the retry would use a clobbered base; rs != rm / rn: unpredictable.
        if !usable(&[rd, rn, rm, rs]) || !distinct(&[rd, rn, rm, rs]) {
            return None;
        }
        return Some((
            vec![encode_swpal(rm, rd, rn, is_64), encode_mov_wzr(rs), NOP],
            LseKind::Swp,
        ));
    }
    if i + 16 > end {
        return None;
    }
    let w3 = rd_u32(code, i + 12);

    // 4-instruction ALU/Bitwise loops: ldaxr Rd, [Rn]; <op> Rt, Rd, Rm; stlxr Ws, Rt, [Rn]; cbnz Ws, -12
    let alu = decode_add_reg(w1)
        .map(|(rt, a_rn, rm, is_64_a)| (None, rt, a_rn, rm, is_64_a))
        .or_else(|| {
            decode_bitop_reg(w1)
                .map(|(bop, rt, a_rn, rm, is_64_a)| (Some(bop), rt, a_rn, rm, is_64_a))
        });
    if let Some((bop, rt, a_rn, rm, is_64_a)) = alu
        && is_64_a == is_64
        && a_rn == rd
        && let Some((rs, s_rt, s_rn, is_64_s, rel)) = decode_stlxr(w2)
        && rel
        && is_64_s == is_64
        && s_rt == rt
        && s_rn == rn
        && let Some((cb_rs, off, _)) = decode_cbnz(w3)
        && cb_rs == rs
        && off == -12
    {
        if !usable(&[rd, rn, rm, rt, rs])
            || rm == rd
            || rt == rm
            || rd == rn
            || rt == rn
            || [rd, rn, rm, rt].contains(&rs)
        {
            return None;
        }
        let (lse_word, kind) = match bop {
            None => (encode_ldaddal(rm, rd, rn, is_64), LseKind::Ldadd),
            Some(BitOp::Orr) => (encode_ldsetal(rm, rd, rn, is_64), LseKind::Bitop),
            Some(BitOp::Bic) => (encode_ldclral(rm, rd, rn, is_64), LseKind::Bitop),
            Some(BitOp::Eor) => (encode_ldeoral(rm, rd, rn, is_64), LseKind::Bitop),
        };
        return Some((vec![lse_word, w1, encode_mov_wzr(rs), NOP], kind));
    }

    // 4-instruction immediate ADD/SUB loops: ldaxr Rd, [Rn]; add/sub Rt, Rd, #imm12; stlxr Ws, Rt, [Rn]; cbnz Ws, -12
    if let Some((is_sub, rt, a_rn, imm12, is_64_a)) = decode_add_sub_imm(w1)
        && is_64_a == is_64
        && a_rn == rd
        && let Some((rs, s_rt, s_rn, is_64_s, rel)) = decode_stlxr(w2)
        && rel
        && is_64_s == is_64
        && s_rt == rt
        && s_rn == rn
        && let Some((cb_rs, off, _)) = decode_cbnz(w3)
        && cb_rs == rs
        && off == -12
    {
        if !usable(&[rd, rn, rt, rs]) || rd == rn || rt == rn || [rd, rn, rt].contains(&rs) {
            return None;
        }
        let load_imm = if is_sub {
            encode_movn(rs, imm12 - 1, is_64)
        } else {
            encode_movz(rs, imm12, is_64)
        };
        return Some((
            vec![
                load_imm,
                encode_ldaddal(rs, rd, rn, is_64),
                w1,
                encode_mov_wzr(rs),
            ],
            LseKind::Ldadd,
        ));
    }

    // 5-instruction CAS loop: ldaxr Rd, [Rn]; cmp Rd, Re; b.ne +12; stlxr Ws, Rm, [Rn]; cbnz Ws, -16
    if i + 20 > end {
        return None;
    }
    let w4 = rd_u32(code, i + 16);
    if let Some((c_rn, re, is_64_c)) = decode_cmp_reg(w1)
        && is_64_c == is_64
        && c_rn == rd
        && decode_b_ne(w2) == Some(12)
        && let Some((rs, rm, s_rn, is_64_s, rel)) = decode_stlxr(w3)
        && rel
        && is_64_s == is_64
        && s_rn == rn
        && let Some((cb_rs, off, _)) = decode_cbnz(w4)
        && cb_rs == rs
        && off == -16
    {
        if !usable(&[rd, rn, re, rm, rs])
            || rd == rn
            || rd == re
            || rd == rm
            || [rd, rn, re, rm].contains(&rs)
        {
            return None;
        }
        return Some((
            vec![
                encode_mov_reg(rd, re, is_64),
                encode_casal(rd, rm, rn, is_64),
                w1,
                encode_csel_eq_xzr(rs, rs),
                NOP,
            ],
            LseKind::Cas,
        ));
    }

    // 5-instruction immediate CAS loop: ldaxr Rd, [Rn]; cmp Rd, #imm12; b.ne +12; stlxr Ws, Rm, [Rn]; cbnz Ws, -16
    if let Some((c_rn, imm12, is_64_c)) = decode_cmp_imm(w1)
        && is_64_c == is_64
        && c_rn == rd
        && decode_b_ne(w2) == Some(12)
        && let Some((rs, rm, s_rn, is_64_s, rel)) = decode_stlxr(w3)
        && rel
        && is_64_s == is_64
        && s_rn == rn
        && let Some((cb_rs, off, _)) = decode_cbnz(w4)
        && cb_rs == rs
        && off == -16
    {
        if !usable(&[rd, rn, rm, rs]) || rd == rn || rd == rm || [rd, rn, rm].contains(&rs) {
            return None;
        }
        return Some((
            vec![
                encode_movz(rd, imm12, is_64),
                encode_casal(rd, rm, rn, is_64),
                w1,
                encode_csel_eq_xzr(rs, rs),
                NOP,
            ],
            LseKind::Cas,
        ));
    }
    None
}

/// The target of a direct branch at `pc` (`b`, `bl`, `b.cond`, `cbz`/`cbnz`, `tbz`/`tbnz`).
fn branch_target(w: u32, pc: usize) -> Option<usize> {
    let sext = |v: u32, bits: u32| ((v << (32 - bits)) as i32 >> (32 - bits)) as i64;
    let off = if w & 0x7C00_0000 == 0x1400_0000 {
        sext(w & 0x03FF_FFFF, 26)
    } else if w & 0xFF00_0010 == 0x5400_0000 || w & 0x7E00_0000 == 0x3400_0000 {
        sext((w >> 5) & 0x7FFFF, 19)
    } else if w & 0x7E00_0000 == 0x3600_0000 {
        sext((w >> 5) & 0x3FFF, 14)
    } else {
        return None;
    };
    usize::try_from(pc as i64 + off * 4).ok()
}

/// The words to change so the LL/SC loops inside `ranges` (byte ranges of code, ends exclusive)
/// become LSE atomics: `(offset, new word)`, in address order. Reads `code` only. A loop that a
/// direct branch anywhere in `ranges` enters past its first word is left alone (the replacement
/// is only equivalent when entered at the top).
pub fn plan_llsc_to_lse(
    code: &[u8],
    ranges: &[(usize, usize)],
) -> (Vec<(usize, u32)>, TurboReport) {
    let mut loops: Vec<(usize, Vec<u32>, LseKind)> = Vec::new();
    for &(start, end) in ranges {
        let end = end.min(code.len());
        let mut i = start;
        while i + 4 <= end {
            match match_loop(code, i, end) {
                Some((words, kind)) => {
                    let n = words.len();
                    loops.push((i, words, kind));
                    i += 4 * n;
                }
                None => i += 4,
            }
        }
    }
    if !loops.is_empty() {
        let mut interior = std::collections::HashSet::new();
        for (i, words, _) in &loops {
            interior.extend((1..words.len()).map(|k| i + 4 * k));
        }
        let mut entered = std::collections::HashSet::new();
        for &(start, end) in ranges {
            let end = end.min(code.len());
            let mut pc = start;
            while pc + 4 <= end {
                if let Some(t) = branch_target(rd_u32(code, pc), pc)
                    && interior.contains(&t)
                {
                    entered.insert(t);
                }
                pc += 4;
            }
        }
        loops.retain(|(i, words, _)| (1..words.len()).all(|k| !entered.contains(&(i + 4 * k))));
    }
    let mut edits = Vec::new();
    let mut rep = TurboReport::default();
    for (i, words, kind) in loops {
        edits.extend(words.into_iter().enumerate().map(|(k, w)| (i + 4 * k, w)));
        match kind {
            LseKind::Ldadd => rep.ldadd_promoted += 1,
            LseKind::Swp => rep.swp_promoted += 1,
            LseKind::Bitop => rep.bitop_promoted += 1,
            LseKind::Cas => rep.cas_promoted += 1,
        }
    }
    (edits, rep)
}

/// [`plan_llsc_to_lse`] over the whole of `code`, applied in place.
pub fn promote_llsc_to_lse(code: &mut [u8]) -> TurboReport {
    let (edits, rep) = plan_llsc_to_lse(code, &[(0, code.len())]);
    for (off, w) in edits {
        code[off..off + 4].copy_from_slice(&w.to_le_bytes());
    }
    rep
}

/// Candidate guest `ZSTD_*` decompression export that can be hooked to the host's native ARM64
/// `libzstd` for faster RomFS asset streaming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZstdHookCandidate {
    pub symbol: String,
    pub offset: u64,
}

/// Scans an NSO/ELF symbol table `(name, offset)` for standard libzstd decompression symbols.
pub fn detect_zstd_exports(symbols: &[(&str, u64)]) -> Vec<ZstdHookCandidate> {
    const TARGETS: [&str; 4] = [
        "ZSTD_decompress",
        "ZSTD_decompressDCtx",
        "ZSTD_decompress_usingDDict",
        "ZSTD_decompressStream",
    ];
    symbols
        .iter()
        .filter(|(name, _)| TARGETS.contains(name))
        .map(|(name, off)| ZstdHookCandidate {
            symbol: (*name).to_string(),
            offset: *off,
        })
        .collect()
}

/// Hot 16 KiB code pages sorted by hit count descending for PGO / boot-time `madvise` prefetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotPagePlan {
    pub page_size: u64,
    pub pages: Vec<u64>,
}

/// Aggregates `<pc_hex>\t<hits>` sample lines into 16 KiB pages sorted from hottest to coldest.
pub fn build_hot_page_plan(pcs_tsv: &str, page_size: u64) -> HotPagePlan {
    use std::collections::HashMap;
    let ps = page_size.max(4096);
    let mut counts: HashMap<u64, u64> = HashMap::new();
    for line in pcs_tsv.lines() {
        let mut it = line.split('\t');
        let Some(pc_str) = it.next() else { continue };
        let hits = it
            .next()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(1);
        let hex = pc_str.trim().trim_start_matches("0x");
        if let Ok(pc) = u64::from_str_radix(hex, 16) {
            *counts.entry(pc / ps).or_insert(0) += hits;
        }
    }
    let mut ranked: Vec<(u64, u64)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    HotPagePlan {
        page_size: ps,
        pages: ranked.into_iter().map(|(p, _)| p).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibuilder_a64::cs;

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn words(code: &[u8]) -> Vec<u32> {
        code.chunks(4).map(|c| rd_u32(c, 0)).collect()
    }

    // ---- a small AArch64 interpreter: exactly the instructions these loops use ----

    /// One address of memory, `x0..x30`, and a store-exclusive that fails `fail` times; before
    /// the last failure another "thread" writes `contended` to memory.
    struct Cpu {
        x: [u64; 31],
        mem_addr: u64,
        mem: u64,
        fail: u32,
        contended: u64,
        monitor: bool,
        steps: u32,
        /// the Z flag (`cmp`)
        z: bool,
    }

    impl Cpu {
        fn r(&self, n: u32) -> u64 {
            if n == 31 { 0 } else { self.x[n as usize] }
        }
        fn w(&mut self, n: u32, v: u64, is_64: bool) {
            if n != 31 {
                self.x[n as usize] = if is_64 { v } else { v & 0xFFFF_FFFF };
            }
        }
        fn load(&self, base: u32, is_64: bool) -> u64 {
            assert_eq!(
                self.r(base),
                self.mem_addr,
                "the loop addresses the one location"
            );
            if is_64 {
                self.mem
            } else {
                self.mem & 0xFFFF_FFFF
            }
        }
        fn store(&mut self, base: u32, v: u64, is_64: bool) {
            assert_eq!(self.r(base), self.mem_addr);
            self.mem = if is_64 {
                v
            } else {
                (self.mem & !0xFFFF_FFFF) | (v & 0xFFFF_FFFF)
            };
        }
        fn run(&mut self, code: &[u32]) {
            let mut pc = 0usize;
            while pc < code.len() {
                self.steps += 1;
                assert!(self.steps < 1000, "runaway loop");
                let w = code[pc];
                let (rt, rn, rs) = (w & 31, (w >> 5) & 31, (w >> 16) & 31);
                let is_64 = (w >> 30) & 1 == 1;
                if w == NOP {
                } else if decode_ldaxr(w).is_some() {
                    let v = self.load(rn, is_64);
                    self.w(rt, v, is_64);
                    self.monitor = true;
                } else if decode_stlxr(w).is_some() {
                    if self.fail > 0 || !self.monitor {
                        self.fail = self.fail.saturating_sub(1);
                        if self.fail == 0 {
                            self.mem = self.contended;
                        }
                        self.w(rs, 1, false);
                    } else {
                        let v = self.r(rt);
                        self.store(rn, v, is_64);
                        self.w(rs, 0, false);
                    }
                    self.monitor = false;
                } else if let Some((rd, an, am, a64)) = decode_add_reg(w) {
                    let v = self.r(an as u32).wrapping_add(self.r(am as u32));
                    self.w(rd as u32, v, a64);
                } else if let Some((cr, off, c64)) = decode_cbnz(w) {
                    let v = if c64 {
                        self.r(cr as u32)
                    } else {
                        self.r(cr as u32) & 0xFFFF_FFFF
                    };
                    if v != 0 {
                        pc = (pc as i64 + off as i64 / 4) as usize;
                        continue;
                    }
                } else if w & 0x3FE0_FC00 == 0x38E0_0000 {
                    // ldaddal Rs, Rt, [Rn]: Rt = old, mem = old + Rs (both before the write)
                    let (old, add) = (self.load(rn, is_64), self.r(rs));
                    self.store(rn, old.wrapping_add(add), is_64);
                    self.w(rt, old, is_64);
                } else if w & 0x3FE0_FC00 == 0x38E0_8000 {
                    // swpal Rs, Rt, [Rn]
                    let (old, new) = (self.load(rn, is_64), self.r(rs));
                    self.store(rn, new, is_64);
                    self.w(rt, old, is_64);
                } else if w & 0x3FE0_FC00 == 0x38E0_1000 {
                    // ldclral Rs, Rt, [Rn]: Rt = old, mem = old & !Rs
                    let (old, m) = (self.load(rn, is_64), self.r(rs));
                    self.store(rn, old & !m, is_64);
                    self.w(rt, old, is_64);
                } else if w & 0x3FE0_FC00 == 0x38E0_2000 {
                    // ldeoral Rs, Rt, [Rn]: Rt = old, mem = old ^ Rs
                    let (old, m) = (self.load(rn, is_64), self.r(rs));
                    self.store(rn, old ^ m, is_64);
                    self.w(rt, old, is_64);
                } else if w & 0x3FE0_FC00 == 0x38E0_3000 {
                    // ldsetal Rs, Rt, [Rn]: Rt = old, mem = old | Rs
                    let (old, m) = (self.load(rn, is_64), self.r(rs));
                    self.store(rn, old | m, is_64);
                    self.w(rt, old, is_64);
                } else if w & 0x3FE0_FC00 == 0x08E0_FC00 {
                    // casal Rs, Rt, [Rn]: Rs = old; mem = Rt when old == Rs (the compare is the width's)
                    let mask = if is_64 { u64::MAX } else { 0xFFFF_FFFF };
                    let (old, want, new) = (self.load(rn, is_64), self.r(rs) & mask, self.r(rt));
                    if old == want {
                        self.store(rn, new, is_64);
                    }
                    self.w(rs, old, is_64);
                } else if w & 0xFFE0_FFE0 == 0x2A00_03E0 {
                    // mov Wd, Wm (orr Wd, wzr, Wm)
                    let v = self.r(rs);
                    self.w(rt, v, false);
                } else if w & 0xFFE0_FFE0 == 0xAA00_03E0 {
                    let v = self.r(rs);
                    self.w(rt, v, true);
                } else if let Some((op, d, n, m, b64)) = decode_bitop_reg(w) {
                    let (a, b) = (self.r(n as u32), self.r(m as u32));
                    let v = match op {
                        BitOp::Orr => a | b,
                        BitOp::Bic => a & !b,
                        BitOp::Eor => a ^ b,
                    };
                    self.w(d as u32, v, b64);
                } else if let Some((n, m, c64)) = decode_cmp_reg(w) {
                    let mask = if c64 { u64::MAX } else { 0xFFFF_FFFF };
                    self.z = self.r(n as u32) & mask == self.r(m as u32) & mask;
                } else if let Some((n, imm12, c64)) = decode_cmp_imm(w) {
                    let mask = if c64 { u64::MAX } else { 0xFFFF_FFFF };
                    self.z = (self.r(n as u32) & mask) == (imm12 as u64);
                } else if let Some((is_sub, d, n, imm12, a64)) = decode_add_sub_imm(w) {
                    let v = if is_sub {
                        self.r(n as u32).wrapping_sub(imm12 as u64)
                    } else {
                        self.r(n as u32).wrapping_add(imm12 as u64)
                    };
                    self.w(d as u32, v, a64);
                } else if w & 0x7F80_0000 == 0x5280_0000 {
                    // movz
                    let m64 = (w >> 31) & 1 == 1;
                    let imm16 = ((w >> 5) & 0xFFFF) as u64;
                    self.w(rt, imm16, m64);
                } else if w & 0x7F80_0000 == 0x1280_0000 {
                    // movn
                    let m64 = (w >> 31) & 1 == 1;
                    let imm16 = ((w >> 5) & 0xFFFF) as u64;
                    self.w(rt, !imm16, m64);
                } else if let Some(off) = decode_b_ne(w) {
                    if !self.z {
                        pc = (pc as i64 + off as i64 / 4) as usize;
                        continue;
                    }
                } else if w & 0xFFE0_FFE0 == 0x9A80_03E0 {
                    // csel Xd, xzr, Xm, eq
                    let v = if self.z { 0 } else { self.r(rs) };
                    self.w(rt, v, true);
                } else {
                    panic!("the interpreter does not know {w:#010x}");
                }
                pc += 1;
            }
        }
    }

    /// Runs `orig` with `fail` failed store-exclusives (memory moving to `contended` meanwhile)
    /// and `new` on memory that already is `contended`: the linearization the atomic takes.
    fn run_both(orig: &[u32], new: &[u32], regs: [u64; 31], base: u32, fail: u32) -> (Cpu, Cpu) {
        let (start, contended) = (0x1111_2222_7FFF_FFF0u64, 0x0000_0001_FFFF_FFF5u64);
        let mk = |mem, fail| {
            let mut c = Cpu {
                x: regs,
                mem_addr: 0,
                mem,
                fail,
                contended,
                monitor: false,
                steps: 0,
                z: false,
            };
            c.mem_addr = c.x[base as usize];
            c
        };
        let mut a = mk(if fail > 0 { start } else { contended }, fail);
        a.run(orig);
        let mut b = mk(contended, 0);
        b.run(new);
        (a, b)
    }

    fn regs() -> [u64; 31] {
        let mut r = [0u64; 31];
        for (i, v) in r.iter_mut().enumerate() {
            *v = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(i as u64 + 1) ^ 0xDEAD_BEEF;
        }
        r[0] = 0x10_0000; // x0, x2, x8: addresses
        r[2] = 0x20_0000;
        r[8] = 0x30_0000;
        r
    }

    /// clang's `atomic_fetch_add(p, v) + v` (xcrun clang -target arm64-apple-ios -mcpu=apple-a7
    /// -O2, otool -tv), then `mov x0, x8`: it returns the NEW value. The old rewrite (`ldaddal`
    /// + 3 NOPs) left w8 = the old value and w9 = stale; the result must equal the LL/SC run.
    const CLANG_INC: [u32; 5] = [
        0x885F_FC08, // ldaxr w8, [x0]
        0x0B01_0108, // add   w8, w8, w1
        0x8809_FC08, // stlxr w9, w8, [x0]
        0x35FF_FFA9, // cbnz  w9, <ldaxr>
        0xAA08_03E0, // mov   x0, x8
    ];

    #[test]
    fn promoted_clang_increment_returns_the_new_value() {
        let mut code = bytes(&CLANG_INC);
        let rep = promote_llsc_to_lse(&mut code);
        assert_eq!(rep.ldadd_promoted, 1);
        // the encodings xcrun clang -march=armv8.1-a gives for the intended replacement
        assert_eq!(
            words(&code),
            vec![
                0xB8E1_0008, // ldaddal w1, w8, [x0]
                0x0B01_0108, // add     w8, w8, w1
                0x2A1F_03E9, // mov     w9, wzr
                NOP,
                0xAA08_03E0,
            ]
        );
        for fail in [0, 1, 3] {
            let (a, b) = run_both(&CLANG_INC, &words(&code), regs(), 0, fail);
            assert_eq!(a.mem, b.mem, "memory, {fail} failed stores");
            assert_eq!(a.x, b.x, "registers, {fail} failed stores");
            assert_eq!(a.x[0], (b.mem & 0xFFFF_FFFF), "returns the new value");
            assert_eq!(a.x[9], 0);
        }
        // the rewrite this replaces (`ldaddal` + 3 NOPs) is caught by the same check: it returns
        // the old value and leaves w9 stale
        let old_rewrite = [0xB8E1_0008, NOP, NOP, NOP, 0xAA08_03E0];
        let (a, b) = run_both(&CLANG_INC, &old_rewrite, regs(), 0, 1);
        assert_eq!(a.mem, b.mem);
        assert_ne!(a.x[0], b.x[0], "the old rewrite returned the old value");
        assert_ne!(
            a.x[9], b.x[9],
            "the old rewrite left the status register stale"
        );
    }

    #[test]
    fn promoted_64bit_add_and_swaps_match_the_llsc_loops() {
        let cases: [(&[u32], &[u32], u32); 3] = [
            (
                // ldaxr x0, [x2]; add x1, x0, x3; stlxr w4, x1, [x2]; cbnz w4, -12
                &[0xC85F_FC40, 0x8B03_0001, 0xC804_FC41, 0x35FF_FFA4],
                // ldaddal x3, x0, [x2]; add x1, x0, x3; mov w4, wzr; nop
                &[0xF8E3_0040, 0x8B03_0001, 0x2A1F_03E4, NOP],
                2,
            ),
            (
                // ldaxr x0, [x8]; stlxr w9, x1, [x8]; cbnz w9, -8  (clang's atomic_exchange)
                &[0xC85F_FD00, 0xC809_FD01, 0x35FF_FFC9],
                // swpal x1, x0, [x8]; mov w9, wzr; nop
                &[0xF8E1_8100, 0x2A1F_03E9, NOP],
                8,
            ),
            (
                // ldaxr w0, [x2]; stlxr w4, w3, [x2]; cbnz w4, -8
                &[0x885F_FC40, 0x8804_FC43, 0x35FF_FFC4],
                // swpal w3, w0, [x2]; mov w4, wzr; nop
                &[0xB8E3_8040, 0x2A1F_03E4, NOP],
                2,
            ),
        ];
        for (orig, want, base) in cases {
            let mut code = bytes(orig);
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep.ldadd_promoted + rep.swp_promoted, 1);
            assert_eq!(words(&code), want, "{orig:08x?}");
            for fail in [0, 2] {
                let (a, b) = run_both(orig, want, regs(), base, fail);
                assert_eq!(
                    (a.mem, a.x),
                    (b.mem, b.x),
                    "{orig:08x?}, {fail} failed stores"
                );
            }
        }
    }

    #[test]
    fn promotes_atomic_add_and_swap_loops_preserving_length() {
        let mut code = bytes(&[
            0xC85F_FC40,
            0x8B03_0001,
            0xC804_FC41,
            0x35FF_FFA4, // 64-bit add loop
            0x885F_FC40,
            0x8804_FC43,
            0x35FF_FFC4, // 32-bit swap loop
        ]);
        let orig_len = code.len();
        let rep = promote_llsc_to_lse(&mut code);
        assert_eq!(code.len(), orig_len);
        assert_eq!(
            rep,
            TurboReport {
                ldadd_promoted: 1,
                swp_promoted: 1,
                ..Default::default()
            }
        );
        assert_eq!(cs::decode(rd_u32(&code, 0), 0).unwrap().mn(), "ldaddal");
        assert_eq!(cs::decode(rd_u32(&code, 4), 4).unwrap().mn(), "add");
        assert_eq!(cs::decode(rd_u32(&code, 8), 8).unwrap().mn(), "mov");
        assert_eq!(rd_u32(&code, 12), NOP);
        assert_eq!(cs::decode(rd_u32(&code, 16), 16).unwrap().mn(), "swpal");
        assert_eq!(cs::decode(rd_u32(&code, 20), 20).unwrap().mn(), "mov");
        assert_eq!(rd_u32(&code, 24), NOP);
    }

    fn ldaxr(rt: u32, rn: u32, x: bool) -> u32 {
        (if x { 0xC85F_FC00 } else { 0x885F_FC00 }) | (rn << 5) | rt
    }
    fn stlxr(rs: u32, rt: u32, rn: u32, x: bool) -> u32 {
        (if x { 0xC800_FC00 } else { 0x8800_FC00 }) | (rs << 16) | (rn << 5) | rt
    }
    fn add(rd: u32, rn: u32, rm: u32, x: bool) -> u32 {
        encode_add_reg(rd as u8, rn as u8, rm as u8, x)
    }
    fn cbnz(rs: u32, back: u32) -> u32 {
        0x3500_0000 | (((0x80000 - back) & 0x7FFFF) << 5) | rs
    }

    #[test]
    fn overlapping_registers_x18_and_zr_are_left_alone() {
        let refused: Vec<(&str, Vec<u32>)> = vec![
            // add: status == loaded, == stored, == addend, == base
            (
                "rs==rd",
                vec![
                    ldaxr(8, 0, false),
                    add(9, 8, 1, false),
                    stlxr(8, 9, 0, false),
                    cbnz(8, 3),
                ],
            ),
            (
                "rs==rt",
                vec![
                    ldaxr(8, 0, false),
                    add(9, 8, 1, false),
                    stlxr(9, 9, 0, false),
                    cbnz(9, 3),
                ],
            ),
            (
                "rs==rm",
                vec![
                    ldaxr(8, 0, false),
                    add(9, 8, 1, false),
                    stlxr(1, 9, 0, false),
                    cbnz(1, 3),
                ],
            ),
            (
                "rm==rd",
                vec![
                    ldaxr(8, 0, false),
                    add(9, 8, 8, false),
                    stlxr(10, 9, 0, false),
                    cbnz(10, 3),
                ],
            ),
            (
                "rt==rm",
                vec![
                    ldaxr(8, 0, false),
                    add(1, 8, 1, false),
                    stlxr(10, 1, 0, false),
                    cbnz(10, 3),
                ],
            ),
            (
                "rd==rn",
                vec![
                    ldaxr(0, 0, true),
                    add(9, 0, 1, true),
                    stlxr(10, 9, 0, true),
                    cbnz(10, 3),
                ],
            ),
            (
                "rt==rn",
                vec![
                    ldaxr(8, 0, true),
                    add(0, 8, 1, true),
                    stlxr(10, 0, 0, true),
                    cbnz(10, 3),
                ],
            ),
            (
                "x18 base",
                vec![
                    ldaxr(8, 18, false),
                    add(8, 8, 1, false),
                    stlxr(9, 8, 18, false),
                    cbnz(9, 3),
                ],
            ),
            (
                "x18 value",
                vec![
                    ldaxr(18, 0, false),
                    add(8, 18, 1, false),
                    stlxr(9, 8, 0, false),
                    cbnz(9, 3),
                ],
            ),
            (
                "x18 status",
                vec![
                    ldaxr(8, 0, false),
                    add(8, 8, 1, false),
                    stlxr(18, 8, 0, false),
                    cbnz(18, 3),
                ],
            ),
            (
                "sp base",
                vec![
                    ldaxr(8, 31, false),
                    add(8, 8, 1, false),
                    stlxr(9, 8, 31, false),
                    cbnz(9, 3),
                ],
            ),
            (
                "wzr addend",
                vec![
                    ldaxr(8, 0, false),
                    add(8, 8, 31, false),
                    stlxr(9, 8, 0, false),
                    cbnz(9, 3),
                ],
            ),
            // swap: status == loaded, == stored, == base; value == base; x18
            (
                "swp rs==rd",
                vec![ldaxr(8, 0, true), stlxr(8, 1, 0, true), cbnz(8, 2)],
            ),
            (
                "swp rs==rm",
                vec![ldaxr(8, 0, true), stlxr(1, 1, 0, true), cbnz(1, 2)],
            ),
            (
                "swp rd==rn",
                vec![ldaxr(0, 0, true), stlxr(9, 1, 0, true), cbnz(9, 2)],
            ),
            (
                "swp rm==rd",
                vec![ldaxr(8, 0, true), stlxr(9, 8, 0, true), cbnz(9, 2)],
            ),
            (
                "swp x18",
                vec![ldaxr(18, 0, true), stlxr(9, 1, 0, true), cbnz(9, 2)],
            ),
            (
                "swp xzr",
                vec![ldaxr(8, 0, true), stlxr(9, 31, 0, true), cbnz(9, 2)],
            ),
            // not acquire / release (the rewriter orders them first), wrong back-edge
            (
                "ldxr",
                vec![
                    ldaxr(8, 0, false) & !0x8000,
                    stlxr(9, 1, 0, false),
                    cbnz(9, 2),
                ],
            ),
            (
                "cbnz -4",
                vec![ldaxr(8, 0, false), stlxr(9, 1, 0, false), cbnz(9, 1)],
            ),
        ];
        for (why, w) in refused {
            let mut code = bytes(&w);
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep, TurboReport::default(), "{why}");
            assert_eq!(words(&code), w, "{why}");
        }
        // the helpers build the accepted shapes too
        let ok = [
            ldaxr(8, 0, false),
            add(8, 8, 1, false),
            stlxr(9, 8, 0, false),
            cbnz(9, 3),
        ];
        assert_eq!(ok, CLANG_INC[..4]);
    }

    #[test]
    fn plan_only_touches_the_ranges_given() {
        let mut w = CLANG_INC[..4].to_vec();
        w.extend_from_slice(&CLANG_INC[..4]);
        let code = bytes(&w);
        let (edits, rep) = plan_llsc_to_lse(&code, &[(16, 32)]);
        assert_eq!(rep.ldadd_promoted, 1);
        assert!(edits.iter().all(|&(o, _)| (16..32).contains(&o)));
        // a loop cut by the end of a range is not one
        let (edits, _) = plan_llsc_to_lse(&code, &[(0, 12)]);
        assert!(edits.is_empty());
    }

    #[test]
    fn a_loop_entered_in_its_middle_is_left_alone() {
        // b <stlxr of the loop below> ; the loop
        let mut w = vec![0x1400_0003u32];
        w.extend_from_slice(&CLANG_INC[..4]);
        let code = bytes(&w);
        assert_eq!(branch_target(w[0], 0), Some(12));
        let (edits, rep) = plan_llsc_to_lse(&code, &[(0, code.len())]);
        assert!(edits.is_empty() && rep == TurboReport::default());
        // a branch to its top is fine
        w[0] = 0x1400_0001;
        let (_, rep) = plan_llsc_to_lse(&bytes(&w), &[(0, 20)]);
        assert_eq!(rep.ldadd_promoted, 1);
        // the other direct branches are seen too
        assert_eq!(branch_target(0x5400_0060, 0x20), Some(0x2C)); // b.eq +12
        assert_eq!(branch_target(0x3600_0060, 0x20), Some(0x2C)); // tbz w0, #0, +12
        assert_eq!(branch_target(0x35FF_FFA9, 0x0C), Some(0)); // cbnz w9, -12
        assert_eq!(branch_target(0x97FF_FFFF, 8), Some(4)); // bl -4
    }

    #[test]
    fn detects_zstd_exports_and_ranks_hot_pages() {
        let syms = [
            ("main", 0x1000u64),
            ("ZSTD_decompress", 0x42000),
            ("ZSTD_decompressDCtx", 0x43000),
        ];
        let found = detect_zstd_exports(&syms);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].symbol, "ZSTD_decompress");

        let plan = build_hot_page_plan("0x4004\t10\n0x4010\t5\n0x8000\t30\n", 16384);
        assert_eq!(plan.pages, vec![2, 1]);
    }

    #[test]
    fn promotes_bitwise_llsc_to_ldset_ldclr_ldeor() {
        // ldaxr x8, [x0]; {orr,bic,eor} x8, x8, x1; stlxr w9, x8, [x0]; cbnz w9, -12
        let orr_w = 0xAA01_0108u32;
        let bic_w = 0x8A21_0108u32;
        let eor_w = 0xCA01_0108u32;
        for (op_w, expected_mn) in [(orr_w, "ldsetal"), (bic_w, "ldclral"), (eor_w, "ldeoral")] {
            let mut buf = bytes(&[0xC85F_FC08, op_w, 0xC809_FC08, 0x35FF_FFA9]);
            let rep = promote_llsc_to_lse(&mut buf);
            assert_eq!(rep.bitop_promoted, 1);
            let out = words(&buf);
            assert_eq!(cs::decode(out[0], 0x1000).unwrap().mn(), expected_mn);
            assert_eq!(out[1], op_w);
            assert_eq!(cs::decode(out[2], 0x1008).unwrap().mn(), "mov");
            assert_eq!(out[3], NOP);
        }
    }

    #[test]
    fn promotes_canonical_cas_loop_and_rejects_overlap() {
        // ldaxr x8, [x0]; cmp x8, x1; b.ne +12; stlxr w9, x2, [x0]; cbnz w9, -16
        let cas_words = [
            0xC85F_FC08u32, // ldaxr x8, [x0]
            0xEB01_011F,    // cmp x8, x1
            0x5400_0061,    // b.ne +12
            0xC809_FC02,    // stlxr w9, x2, [x0]
            0x35FF_FF89,    // cbnz w9, -16
        ];
        let mut buf = bytes(&cas_words);
        let rep = promote_llsc_to_lse(&mut buf);
        assert_eq!(rep.cas_promoted, 1);
        let out = words(&buf);
        assert_eq!(cs::decode(out[0], 0x1000).unwrap().mn(), "mov");
        assert_eq!(cs::decode(out[1], 0x1004).unwrap().mn(), "casal");
        assert_eq!(out[2], cas_words[1]);
        let csel = cs::decode(out[3], 0x100C).unwrap();
        assert_eq!(csel.mn(), "csel");
        assert!(
            csel.op_str.contains("eq"),
            "unexpected csel: {}",
            csel.op_str
        );
        assert_eq!(out[4], NOP);

        // Reject when Rd == Re (clobbering expected value)
        let bad = [
            0xC85F_FC08u32,
            0xEB08_011F, // cmp x8, x8
            0x5400_0061,
            0xC809_FC02,
            0x35FF_FF89,
        ];
        let mut bad_buf = bytes(&bad);
        assert_eq!(promote_llsc_to_lse(&mut bad_buf), TurboReport::default());
    }

    // ---- LSE v2: bit operations and compare-and-swap ----

    fn bitop(kind: u8, rd: u32, rn: u32, rm: u32, x: bool) -> u32 {
        let base: u32 = match kind {
            0 => 0x2A00_0000, // orr
            1 => 0x0A20_0000, // bic
            _ => 0x4A00_0000, // eor
        };
        base | (if x { 0x8000_0000 } else { 0 }) | (rm << 16) | (rn << 5) | rd
    }

    /// The exact words `xcrun clang -march=armv8.1-a` assembles for the replacements, so a field in the wrong place (Rs and Rt swapped, a wrong size bit, a wrong opcode) fails.
    #[test]
    fn the_lse_v2_encodings_are_the_assemblers() {
        use ibuilder_a64::fast::{encode_casal, encode_ldclral, encode_ldeoral, encode_ldsetal};
        assert_eq!(encode_ldsetal(1, 8, 0, true), 0xF8E1_3008); // ldsetal x1, x8, [x0]
        assert_eq!(encode_ldsetal(1, 8, 0, false), 0xB8E1_3008); // ldsetal w1, w8, [x0]
        assert_eq!(encode_ldclral(1, 8, 0, true), 0xF8E1_1008); // ldclral x1, x8, [x0]
        assert_eq!(encode_ldclral(3, 9, 2, false), 0xB8E3_1049); // ldclral w3, w9, [x2]
        assert_eq!(encode_ldeoral(1, 8, 0, true), 0xF8E1_2008); // ldeoral x1, x8, [x0]
        assert_eq!(encode_ldeoral(3, 9, 2, false), 0xB8E3_2049); // ldeoral w3, w9, [x2]
        assert_eq!(encode_casal(8, 2, 0, true), 0xC8E8_FC02); // casal x8, x2, [x0]
        assert_eq!(encode_casal(8, 2, 0, false), 0x88E8_FC02); // casal w8, w2, [x0]
        assert_eq!(encode_casal(10, 3, 5, true), 0xC8EA_FCA3); // casal x10, x3, [x5]
        assert_eq!(encode_mov_reg(8, 1, true), 0xAA01_03E8); // mov x8, x1
        assert_eq!(encode_mov_reg(8, 1, false), 0x2A01_03E8); // mov w8, w1
        assert_eq!(encode_csel_eq_xzr(9, 9), 0x9A89_03E9); // csel x9, xzr, x9, eq
        // and the operands as a disassembler reads them
        let op = |w: u32| cs::decode(w, 0x1000).unwrap().op_str.as_str().to_string();
        assert_eq!(op(encode_ldsetal(1, 8, 0, true)), "x1, x8, [x0]");
        assert_eq!(op(encode_casal(8, 2, 0, false)), "w8, w2, [x0]");
        assert_eq!(op(encode_csel_eq_xzr(9, 9)), "x9, xzr, x9, eq");
    }

    #[test]
    fn promoted_bitwise_loops_have_the_right_operands_and_match_the_llsc_loops() {
        // (kind, rd = loaded, rt = result, rm = operand, rs = status, base, 64-bit)
        let cases: [(u8, u32, u32, u32, u32, u32, bool); 8] = [
            (0, 8, 8, 1, 9, 0, true),
            (1, 8, 8, 1, 9, 0, true),
            (2, 8, 8, 1, 9, 0, true),
            (0, 8, 10, 1, 9, 0, false), // the result in another register than the loaded value
            (1, 3, 4, 5, 6, 2, false),
            (2, 3, 4, 5, 6, 2, true),
            (0, 20, 21, 22, 23, 24, true),
            (1, 1, 2, 3, 4, 8, false),
        ];
        for (kind, rd, rt, rm, rs, base, x) in cases {
            let orig = [
                ldaxr(rd, base, x),
                bitop(kind, rt, rd, rm, x),
                stlxr(rs, rt, base, x),
                cbnz(rs, 3),
            ];
            let mut code = bytes(&orig);
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(
                rep.bitop_promoted, 1,
                "{kind} {rd} {rt} {rm} {rs} {base} {x}"
            );
            let new = words(&code);
            let lse = cs::decode(new[0], 0).unwrap();
            let (want_mn, reg): (&str, fn(u32, bool) -> String) =
                (["ldsetal", "ldclral", "ldeoral"][kind as usize], |n, x| {
                    format!("{}{n}", if x { "x" } else { "w" })
                });
            assert_eq!(lse.mn(), want_mn);
            // Rs = the operand, Rt = where the OLD value lands, [Rn] = the base
            assert_eq!(
                lse.op_str.as_str(),
                format!("{}, {}, [x{base}]", reg(rm, x), reg(rd, x)),
                "{want_mn}"
            );
            assert_eq!(
                new[1], orig[1],
                "the operation is kept: it recomputes what the loop stored"
            );
            assert_eq!(new[2], encode_mov_wzr(rs as u8));
            assert_eq!(new[3], NOP);
            for fail in [0, 2] {
                let (a, b) = run_both(&orig, &new, regs(), base, fail);
                assert_eq!(a.mem, b.mem, "{want_mn}: memory, {fail} failed stores");
                assert_eq!(a.x, b.x, "{want_mn}: registers, {fail} failed stores");
            }
        }
    }

    /// Both sides on the same memory; the CAS loop never fails a store here (a failure is a retry, which the compare then decides).
    fn run_cas(
        orig: &[u32],
        new: &[u32],
        base: u32,
        mem: u64,
        expected_reg: u32,
        equal: bool,
    ) -> (Cpu, Cpu) {
        let mut r = regs();
        let mk = |r: [u64; 31]| Cpu {
            x: r,
            mem_addr: r[base as usize],
            mem,
            fail: 0,
            contended: 0,
            monitor: false,
            steps: 0,
            z: true, // stale on purpose: the compare must set it
        };
        r[expected_reg as usize] = if equal { mem } else { !mem };
        let (mut a, mut b) = (mk(r), mk(r));
        a.run(orig);
        b.run(new);
        (a, b)
    }

    #[test]
    fn promoted_cas_loops_match_the_llsc_loops_equal_or_not_and_keep_the_flags() {
        // (loaded rd, expected re, new value rm, status rs, base, 64-bit)
        let cases: [(u32, u32, u32, u32, u32, bool); 5] = [
            (8, 1, 2, 9, 0, true),
            (8, 1, 2, 9, 0, false),
            (3, 4, 5, 6, 7, true),
            (10, 11, 12, 13, 14, false),
            (20, 21, 22, 23, 24, true),
        ];
        for (rd, re, rm, rs, base, x) in cases {
            let cmp = 0x6B00_001F | (if x { 0x8000_0000 } else { 0 }) | (re << 16) | (rd << 5);
            let orig = [
                ldaxr(rd, base, x),
                cmp,
                0x5400_0061, // b.ne +12
                stlxr(rs, rm, base, x),
                cbnz(rs, 4),
            ];
            let mut code = bytes(&orig);
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep.cas_promoted, 1, "{rd} {re} {rm} {rs} {base} {x}");
            let new = words(&code);
            assert_eq!(cs::decode(new[0], 0).unwrap().mn(), "mov");
            let cas = cs::decode(new[1], 4).unwrap();
            assert_eq!(cas.mn(), "casal");
            let r = |n: u32| format!("{}{n}", if x { "x" } else { "w" });
            // Rs = the copy of the expected value that comes back as the old one, Rt = the new value
            assert_eq!(
                cas.op_str.as_str(),
                format!("{}, {}, [x{base}]", r(rd), r(rm))
            );
            assert_eq!(
                new[2], cmp,
                "the compare is kept: the flags the loop leaves"
            );
            assert_eq!(new[4], NOP);
            for equal in [true, false] {
                let mem = 0x1111_2222_7FFF_FFF0u64;
                let (a, b) = run_cas(&orig, &new, base, mem, re, equal);
                assert_eq!(a.mem, b.mem, "memory, equal {equal}");
                assert_eq!(a.x, b.x, "registers, equal {equal}");
                assert_eq!(a.z, b.z, "the Z flag, equal {equal}");
                assert_eq!(a.z, equal);
                if equal {
                    assert_eq!(b.x[rs as usize], 0, "a success leaves the status 0");
                    assert_ne!(a.mem, mem, "and stored");
                } else {
                    assert_eq!(b.mem, mem, "a failed compare stores nothing");
                }
            }
        }
    }

    #[test]
    fn the_new_loops_refuse_what_their_semantics_cannot_keep() {
        let cmp = |rn: u32, rm: u32| 0x6B00_001F | 0x8000_0000 | (rm << 16) | (rn << 5);
        let bne = 0x5400_0061u32;
        let refused: Vec<(&str, Vec<u32>)> = vec![
            (
                "cas rd==re",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 8),
                    bne,
                    stlxr(9, 2, 0, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas rd==rm",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 1),
                    bne,
                    stlxr(9, 8, 0, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas rd==rn",
                vec![
                    ldaxr(0, 0, true),
                    cmp(0, 1),
                    bne,
                    stlxr(9, 2, 0, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas rs==re",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 1),
                    bne,
                    stlxr(1, 2, 0, true),
                    cbnz(1, 4),
                ],
            ),
            (
                "cas rs==rm",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 1),
                    bne,
                    stlxr(2, 2, 0, true),
                    cbnz(2, 4),
                ],
            ),
            (
                "cas x18 expected",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 18),
                    bne,
                    stlxr(9, 2, 0, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas x18 base",
                vec![
                    ldaxr(8, 18, true),
                    cmp(8, 1),
                    bne,
                    stlxr(9, 2, 18, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas mixed widths",
                vec![
                    ldaxr(8, 0, false),
                    cmp(8, 1),
                    bne,
                    stlxr(9, 2, 0, false),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas branch skips the wrong way",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 1),
                    0x5400_0081,
                    stlxr(9, 2, 0, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas without release",
                vec![
                    ldaxr(8, 0, true),
                    cmp(8, 1),
                    bne,
                    stlxr(9, 2, 0, true) & !(1 << 15),
                    cbnz(9, 4),
                ],
            ),
            (
                "cas without acquire",
                vec![
                    ldaxr(8, 0, true) & !(1 << 15),
                    cmp(8, 1),
                    bne,
                    stlxr(9, 2, 0, true),
                    cbnz(9, 4),
                ],
            ),
            (
                "orr rs==rd",
                vec![
                    ldaxr(8, 0, true),
                    bitop(0, 9, 8, 1, true),
                    stlxr(8, 9, 0, true),
                    cbnz(8, 3),
                ],
            ),
            (
                "orr rm==rd",
                vec![
                    ldaxr(8, 0, true),
                    bitop(0, 9, 8, 8, true),
                    stlxr(10, 9, 0, true),
                    cbnz(10, 3),
                ],
            ),
            (
                "eor rt==rm",
                vec![
                    ldaxr(8, 0, true),
                    bitop(2, 1, 8, 1, true),
                    stlxr(10, 1, 0, true),
                    cbnz(10, 3),
                ],
            ),
            (
                "bic rt==rn",
                vec![
                    ldaxr(8, 0, true),
                    bitop(1, 0, 8, 1, true),
                    stlxr(10, 0, 0, true),
                    cbnz(10, 3),
                ],
            ),
            (
                "bic x18",
                vec![
                    ldaxr(8, 0, true),
                    bitop(1, 9, 8, 18, true),
                    stlxr(10, 9, 0, true),
                    cbnz(10, 3),
                ],
            ),
            (
                "orr wrong source (rm loaded, rn other)",
                vec![
                    ldaxr(8, 0, true),
                    bitop(0, 9, 7, 8, true),
                    stlxr(10, 9, 0, true),
                    cbnz(10, 3),
                ],
            ),
        ];
        for (name, loop_) in refused {
            let mut code = bytes(&loop_);
            let before = code.clone();
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep, TurboReport::default(), "{name}");
            assert_eq!(code, before, "{name}: left byte for byte");
        }
        // a CAS loop entered in its middle is left alone, as the other loops are
        let loop_ = [
            ldaxr(8, 0, true),
            cmp(8, 1),
            bne,
            stlxr(9, 2, 0, true),
            cbnz(9, 4),
        ];
        let mut words_ = vec![0x1400_0004u32]; // b +16: into the stlxr
        words_.extend_from_slice(&loop_);
        let mut code = bytes(&words_);
        assert_eq!(promote_llsc_to_lse(&mut code), TurboReport::default());
        // while the same loop alone is promoted
        let mut code = bytes(&loop_);
        assert_eq!(promote_llsc_to_lse(&mut code).cas_promoted, 1);
    }

    fn add_imm(rd: u32, rn: u32, imm12: u32, is_64: bool) -> u32 {
        (if is_64 { 0x9100_0000 } else { 0x1100_0000 }) | (imm12 << 10) | (rn << 5) | rd
    }
    fn sub_imm(rd: u32, rn: u32, imm12: u32, is_64: bool) -> u32 {
        (if is_64 { 0xD100_0000 } else { 0x5100_0000 }) | (imm12 << 10) | (rn << 5) | rd
    }
    fn cmp_imm(rn: u32, imm12: u32, is_64: bool) -> u32 {
        (if is_64 { 0xF100_001F } else { 0x7100_001F }) | (imm12 << 10) | (rn << 5)
    }

    /// Everything the loop can leave behind: memory, ALL registers and the flags.
    fn same_state(a: &Cpu, b: &Cpu, what: &str) {
        assert_eq!(a.mem, b.mem, "{what}: memory");
        assert_eq!(a.x, b.x, "{what}: registers");
        assert_eq!(a.z, b.z, "{what}: the Z flag");
    }

    #[test]
    fn promotes_immediate_add_sub_and_cmp_cas_loops_matching_llsc() {
        let bne = 0x5400_0061u32; // b.ne +12

        for is_64 in [false, true] {
            for (is_sub, imm) in [
                (false, 1u32),
                (true, 1u32),
                (false, 42),
                (true, 7),
                (false, 4095),
                (true, 4095),
                (false, 2048),
                (true, 2048),
            ] {
                let op = if is_sub {
                    sub_imm(9, 8, imm, is_64)
                } else {
                    add_imm(9, 8, imm, is_64)
                };
                let orig = [ldaxr(8, 0, is_64), op, stlxr(10, 9, 0, is_64), cbnz(10, 3)];
                let mut code = bytes(&orig);
                let rep = promote_llsc_to_lse(&mut code);
                assert_eq!(rep.ldadd_promoted, 1);
                let new = words(&code);
                for fail in [0, 2] {
                    let (a, b) = run_both(&orig, &new, regs(), 0, fail);
                    same_state(&a, &b, &format!("imm {is_64} {is_sub} {imm} fail {fail}"));
                }
            }

            // Immediate CMP CAS loop: match (mem == imm, nonzero and the largest imm12) and mismatch paths
            for (imm, start_val) in [
                (0u32, 0u64),
                (5, 5),
                (4095, 4095),
                (4095, 0x0000_0001_FFFF_FFF5),
                (5, 0x0000_0001_FFFF_FFF5),
                (5, 0x0000_0001_0000_0005), // equal in the low word only
                (4095, 0x0000_0001_0000_0FFF),
            ] {
                let orig = [
                    ldaxr(8, 0, is_64),
                    cmp_imm(8, imm, is_64),
                    bne,
                    stlxr(9, 2, 0, is_64),
                    cbnz(9, 4),
                ];
                let mut code = bytes(&orig);
                let rep = promote_llsc_to_lse(&mut code);
                assert_eq!(rep.cas_promoted, 1);
                let new = words(&code);
                let mut r = regs();
                r[9] = 77;
                let mk = |r: [u64; 31]| Cpu {
                    x: r,
                    mem_addr: r[0],
                    mem: start_val,
                    fail: 0,
                    contended: start_val,
                    monitor: false,
                    steps: 0,
                    z: true, // stale on purpose: the compare must set it
                };
                let (mut c1, mut c2) = (mk(r), mk(r));
                c1.run(&orig);
                c2.run(&new);
                same_state(&c1, &c2, &format!("cas imm {is_64} {imm} {start_val:#x}"));
            }
        }
    }

    #[test]
    fn the_immediate_loops_refuse_what_their_semantics_cannot_keep() {
        let bne = 0x5400_0061u32;
        // ldaxr Rd,[Rn]; add Rt,Rd,#1; stlxr Ws,Rt,[Rn]; cbnz Ws
        let addl = |rd: u32, rn: u32, rt: u32, rs: u32| {
            vec![
                ldaxr(rd, rn, true),
                add_imm(rt, rd, 1, true),
                stlxr(rs, rt, rn, true),
                cbnz(rs, 3),
            ]
        };
        // ldaxr Rd,[Rn]; cmp Rd,#5; b.ne; stlxr Ws,Rm,[Rn]; cbnz Ws
        let casl = |rd: u32, rn: u32, rm: u32, rs: u32| {
            vec![
                ldaxr(rd, rn, true),
                cmp_imm(rd, 5, true),
                bne,
                stlxr(rs, rm, rn, true),
                cbnz(rs, 4),
            ]
        };
        // the control: these are promoted
        for (loop_, field) in [(addl(8, 0, 9, 10), 0), (casl(8, 0, 2, 9), 1)] {
            let mut code = bytes(&loop_);
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep.ldadd_promoted + rep.cas_promoted, 1, "control {field}");
        }
        let mut refused: Vec<(String, Vec<u32>)> = vec![];
        // x18 anywhere
        for (name, l) in [
            ("add x18 rd", addl(18, 0, 9, 10)),
            ("add x18 rn", addl(8, 18, 9, 10)),
            ("add x18 rt", addl(8, 0, 18, 10)),
            ("add x18 rs", addl(8, 0, 9, 18)),
            ("add rs==rd", addl(8, 0, 9, 8)),
            ("add rs==rn", addl(8, 0, 9, 0)),
            ("add rs==rt", addl(8, 0, 9, 9)),
            ("add rd==rn", addl(8, 8, 9, 10)),
            ("add rt==rn", addl(8, 0, 0, 10)),
            ("cas x18 rd", casl(18, 0, 2, 9)),
            ("cas x18 rn", casl(8, 18, 2, 9)),
            ("cas x18 rm", casl(8, 0, 18, 9)),
            ("cas x18 rs", casl(8, 0, 2, 18)),
            ("cas rs==rd", casl(8, 0, 2, 8)),
            ("cas rs==rn", casl(8, 0, 2, 0)),
            ("cas rs==rm", casl(8, 0, 2, 2)),
            ("cas rd==rn", casl(8, 8, 2, 9)),
            ("cas rd==rm", casl(8, 0, 8, 9)),
        ] {
            refused.push((name.into(), l));
        }
        // sh=1 (imm12 << 12) is another number: add, sub and cmp
        let mut l = addl(8, 0, 9, 10);
        l[1] |= 1 << 22;
        refused.push(("add sh=1".into(), l));
        let mut l = addl(8, 0, 9, 10);
        l[1] = sub_imm(9, 8, 1, true) | (1 << 22);
        refused.push(("sub sh=1".into(), l));
        let mut l = casl(8, 0, 2, 9);
        l[1] |= 1 << 22;
        refused.push(("cmp sh=1".into(), l));
        // mixed widths
        let mut l = addl(8, 0, 9, 10);
        l[1] = add_imm(9, 8, 1, false);
        refused.push(("add mixed widths".into(), l));
        let mut l = casl(8, 0, 2, 9);
        l[1] = cmp_imm(8, 5, false);
        refused.push(("cmp mixed widths".into(), l));
        for (name, loop_) in refused {
            let mut code = bytes(&loop_);
            let before = code.clone();
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep, TurboReport::default(), "{name}");
            assert_eq!(code, before, "{name}: left byte for byte");
        }
        // a branch into the middle of either loop leaves it alone (to the stlxr and to the compare / operation)
        for (loop_, into) in [
            (addl(8, 0, 9, 10), vec![0x1400_0003u32, 0x1400_0002]),
            (casl(8, 0, 2, 9), vec![0x1400_0004, 0x1400_0002]),
        ] {
            for b in into {
                let mut words_ = vec![b];
                words_.extend_from_slice(&loop_);
                let mut code = bytes(&words_);
                assert_eq!(promote_llsc_to_lse(&mut code), TurboReport::default());
            }
            let mut code = bytes(&loop_);
            let rep = promote_llsc_to_lse(&mut code);
            assert_eq!(rep.ldadd_promoted + rep.cas_promoted, 1);
        }
    }
}
