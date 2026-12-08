//! Widescreen Layer 2 generic aspect-ratio constant detector (`16:9` / `9:16`).
//!
//! Scans `.rodata`/`.data` (`text_end..img.len()`) first for aligned `f32`/`f64` `16:9` and
//! `9:16` constants, then cross-references `.text` (`0..text_end`) for AArch64 `ADRP+LDR` /
//! `ADRP+ADD+LDR` and `LDR (literal)` instructions targeting those candidate addresses.

use ibuilder_a64::bits::rd32;
use std::collections::{BTreeMap, BTreeSet};

const F32_16_9_A: u32 = 0x3FE3_8E39; // 1.7777778f
const F32_16_9_B: u32 = 0x3FE3_8E38; // 1.7777777f
const F32_9_16: u32 = 0x3F10_0000;   // 0.5625f
const F64_16_9: u64 = 0x3FFC_71C7_1C71_C71C; // 16.0 / 9.0
const F64_9_16: u64 = 0x3FE2_0000_0000_0000; // 9.0 / 16.0

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectKind {
    F32_16_9,
    F32_9_16,
    F64_16_9,
    F64_9_16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspectSite {
    pub data_offset: usize,
    pub kind: AspectKind,
    pub ref_offsets: Vec<usize>,
}

fn sign_extend(val: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val << shift) as i64) >> shift
}

fn read_u64_le(img: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = img.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn is_unconditional_branch_or_ret(insn: u32) -> bool {
    insn == 0xD65F_03C0 // RET
        || (insn & 0xFFFF_FC1F) == 0xD65F_0000 // RET Xn
        || (insn & 0xFC00_0000) == 0x1400_0000 // B imm26
        || (insn & 0xFFFF_FC1F) == 0xD61F_0000 // BR Xn
}

fn is_call(insn: u32) -> bool {
    (insn & 0xFC00_0000) == 0x9400_0000 // BL imm26
        || (insn & 0xFFFF_FC1F) == 0xD63F_0000 // BLR Xn
}

/// Returns a bitmask of GP registers (`0..30`) written by `insn` (conservatively excluding
/// branches, stores, and SIMD/FP scalar ops whose `rd` field names `S`/`D`/`Q`).
fn written_gp_mask(insn: u32) -> u32 {
    let rd = (insn & 0x1F) as usize;
    let is_branch = (insn & 0x7C00_0000) == 0x1400_0000
        || (insn & 0xFE00_0000) == 0xD600_0000
        || (insn & 0xFE00_0000) == 0x5400_0000
        || (insn & 0x7E00_0000) == 0x3400_0000
        || (insn & 0x7E00_0000) == 0x3600_0000;
    if is_branch {
        return 0;
    }
    // SIMD/FP data-processing (bits 28..25 == 0b1111), FP literal load (0x1C/0x5C/0x9C), or SIMD/FP load/store (0x3C/0x2C)
    let is_fp_or_simd = (insn & 0x1E00_0000) == 0x1E00_0000
        || (insn & 0x3F00_0000) == 0x1C00_0000
        || (insn & 0x3C00_0000) == 0x3C00_0000
        || (insn & 0x3C00_0000) == 0x2C00_0000;
    if is_fp_or_simd {
        return 0;
    }
    // GP store (STR/STRB/STRH/STP): bit 22 == 0 in load/store encodings
    let is_gp_store_uimm = (insn & 0x3BC0_0000) == 0x3900_0000;
    if is_gp_store_uimm {
        return 0;
    }
    let mut mask = 0u32;
    if rd < 31 {
        mask |= 1u32 << rd;
    }
    // LDP Xt1, Xt2, [...] writes Xt2 (bits 14..10) as well
    if (insn & 0x3A40_0000) == 0x2840_0000 {
        let rt2 = ((insn >> 10) & 0x1F) as usize;
        if rt2 < 31 {
            mask |= 1u32 << rt2;
        }
    }
    mask
}

fn collect_candidate_refs(
    img: &[u8],
    text_end: usize,
    candidates: &BTreeSet<usize>,
) -> BTreeMap<usize, Vec<usize>> {
    let limit = text_end.min(img.len()) & !3;
    let mut refs: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut adrp_page: [Option<u64>; 31] = [None; 31];

    let mut pc = 0usize;
    while pc < limit {
        let insn = rd32(img, pc);

        if is_unconditional_branch_or_ret(insn) {
            adrp_page = [None; 31];
            pc += 4;
            continue;
        }
        if is_call(insn) {
            // Caller-saved X0..X18 and X30
            for r in 0..=18 {
                adrp_page[r] = None;
            }
            adrp_page[30] = None;
            pc += 4;
            continue;
        }

        if (insn & 0x9F00_0000) == 0x9000_0000 {
            let rd = (insn & 0x1F) as usize;
            let immlo = ((insn >> 29) & 3) as u64;
            let immhi = ((insn >> 5) & 0x7FFFF) as u64;
            let imm = sign_extend((immhi << 2) | immlo, 21) << 12;
            let page = ((pc as u64) & !0xFFF).checked_add_signed(imm);
            if rd < 31 {
                adrp_page[rd] = page;
            }
            pc += 4;
            continue;
        }

        let mut target: Option<u64> = None;
        let mut forwarded_add: Option<(usize, u64)> = None;

        // LDR (literal): Wt(0x18), Xt(0x58), St(0x1C), Dt(0x5C)
        if matches!(
            insn & 0xFF00_0000,
            0x1800_0000 | 0x5800_0000 | 0x1C00_0000 | 0x5C00_0000
        ) {
            let imm19 = sign_extend(((insn >> 5) & 0x7FFFF) as u64, 19) << 2;
            target = (pc as u64).checked_add_signed(imm19);
        } else if matches!(
            insn & 0xFFC0_0000,
            0xB940_0000 | 0xF940_0000 | 0xBD40_0000 | 0xFD40_0000
        ) {
            let rn = ((insn >> 5) & 0x1F) as usize;
            if rn < 31 {
                if let Some(page) = adrp_page[rn] {
                    let scale = if (insn & 0x4000_0000) != 0 { 8 } else { 4 };
                    let imm12 = ((insn >> 10) & 0xFFF) as u64;
                    target = page.checked_add(imm12 * scale);
                }
            }
        } else if (insn & 0xFF80_0000) == 0x9100_0000 {
            let rn = ((insn >> 5) & 0x1F) as usize;
            let rd = (insn & 0x1F) as usize;
            if rn < 31 {
                if let Some(page) = adrp_page[rn] {
                    let shift = ((insn >> 22) & 1) * 12;
                    let imm12 = (((insn >> 10) & 0xFFF) as u64) << shift;
                    if let Some(ea) = page.checked_add(imm12) {
                        target = Some(ea);
                        if rd < 31 {
                            forwarded_add = Some((rd, ea));
                        }
                    }
                }
            }
        }

        if let Some(ea) = target {
            if let Ok(ea_usize) = usize::try_from(ea) {
                if candidates.contains(&ea_usize) {
                    refs.entry(ea_usize).or_default().push(pc);
                }
            }
        }

        if let Some((rd, ea)) = forwarded_add {
            adrp_page[rd] = Some(ea);
        } else {
            let wmask = written_gp_mask(insn);
            if wmask != 0 {
                for r in 0..31 {
                    if (wmask & (1u32 << r)) != 0 {
                        adrp_page[r] = None;
                    }
                }
            }
        }

        pc += 4;
    }
    refs
}

/// Detect code-referenced `16:9` / `9:16` constants in `[text_end, img.len())`.
pub fn detect_aspect_sites(img: &[u8], text_end: usize) -> Vec<AspectSite> {
    let start = text_end.saturating_add(3) & !3;
    if start >= img.len() {
        return Vec::new();
    }

    // 1. Scan .rodata/.data first for candidate offsets.
    let mut candidate_kinds: BTreeMap<usize, AspectKind> = BTreeMap::new();
    let mut matched_f64: BTreeSet<usize> = BTreeSet::new();

    let mut off = start.saturating_add(7) & !7;
    while off.checked_add(8).is_some_and(|e| e <= img.len()) {
        let kind = match read_u64_le(img, off) {
            Some(F64_16_9) => Some(AspectKind::F64_16_9),
            Some(F64_9_16) => Some(AspectKind::F64_9_16),
            _ => None,
        };
        if let Some(kind) = kind {
            matched_f64.insert(off);
            candidate_kinds.insert(off, kind);
        }
        off += 8;
    }

    let mut off = start;
    while off.checked_add(4).is_some_and(|e| e <= img.len()) {
        if !matched_f64.contains(&(off & !7)) {
            let w = rd32(img, off);
            let kind = match w {
                F32_16_9_A | F32_16_9_B => Some(AspectKind::F32_16_9),
                F32_9_16 => Some(AspectKind::F32_9_16),
                _ => None,
            };
            if let Some(kind) = kind {
                candidate_kinds.insert(off, kind);
            }
        }
        off += 4;
    }

    if candidate_kinds.is_empty() {
        return Vec::new();
    }

    // 2. Cross-reference .text only against candidate offsets.
    let cand_set: BTreeSet<usize> = candidate_kinds.keys().copied().collect();
    let refs = collect_candidate_refs(img, text_end, &cand_set);
    let mut sites = Vec::new();
    for (data_offset, kind) in candidate_kinds {
        if let Some(r) = refs.get(&data_offset) {
            sites.push(AspectSite {
                data_offset,
                kind,
                ref_offsets: r.clone(),
            });
        }
    }
    sites
}

pub fn patch_aspect_sites(sites: &[AspectSite], target_aspect: f64) -> Vec<(usize, Vec<u8>)> {
    if !(target_aspect.is_finite() && target_aspect > 0.0) {
        return Vec::new();
    }
    sites
        .iter()
        .map(|s| {
            let bytes = match s.kind {
                AspectKind::F32_16_9 => (target_aspect as f32).to_le_bytes().to_vec(),
                AspectKind::F32_9_16 => ((1.0 / target_aspect) as f32).to_le_bytes().to_vec(),
                AspectKind::F64_16_9 => target_aspect.to_le_bytes().to_vec(),
                AspectKind::F64_9_16 => (1.0 / target_aspect).to_le_bytes().to_vec(),
            };
            (s.data_offset, bytes)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn detects_referenced_f32_f64_reused_adrp_add_and_ret_boundary() {
        let mut img = vec![0u8; 0x3000];
        let text_end = 0x1000;

        // 0x1000 & 0x1004: two f32 constants loaded via same ADRP X0 (tests LDR S0 does NOT wipe X0!)
        write_u32(&mut img, 0x000, 0xB000_0000); // ADRP X0, 0x1000
        write_u32(&mut img, 0x004, 0xBD40_0000); // LDR S0, [X0, #0]
        write_u32(&mut img, 0x008, 0xBD40_0401); // LDR S1, [X0, #4]
        write_u32(&mut img, 0x1000, F32_16_9_A);
        write_u32(&mut img, 0x1004, F32_9_16);

        // RET clears adrp_page[0], so an unrelated LDR after RET must NOT match 0x1000!
        write_u32(&mut img, 0x00C, 0xD65F_03C0); // RET
        write_u32(&mut img, 0x010, 0xBD40_0002); // LDR S2, [X0, #0] (stale X0 after RET)

        // 0x1020: ADRP X3, 0x1000 + ADD X3, X3, #0x10 + LDR S3, [X3, #0x10] (forwarded ADD!)
        write_u32(&mut img, 0x014, 0xB000_0003); // ADRP X3, 0x1000
        write_u32(&mut img, 0x018, 0x9100_4063); // ADD X3, X3, #0x10
        write_u32(&mut img, 0x01C, 0xBD40_1063); // LDR S3, [X3, #0x10] -> 0x1020
        write_u32(&mut img, 0x1020, F32_16_9_B);

        // 0x2008: referenced f64 9:16 via ADRP X2, 0x2000 + LDR D2, [X2, #8]
        write_u32(&mut img, 0x020, 0xD000_0002); // ADRP X2, 0x2000
        write_u32(&mut img, 0x024, 0xFD40_0442); // LDR D2, [X2, #8]
        write_u64(&mut img, 0x2008, F64_9_16);

        // 0x2020: unreferenced f32 16:9 (rejected!)
        write_u32(&mut img, 0x2020, F32_16_9_B);

        let sites = detect_aspect_sites(&img, text_end);
        assert_eq!(sites.len(), 4);
        assert_eq!(sites[0].data_offset, 0x1000);
        assert_eq!(sites[0].ref_offsets, vec![0x004]);
        assert_eq!(sites[1].data_offset, 0x1004);
        assert_eq!(sites[1].ref_offsets, vec![0x008]);
        assert_eq!(sites[2].data_offset, 0x1020);
        assert_eq!(sites[2].ref_offsets, vec![0x01C]);
        assert_eq!(sites[3].data_offset, 0x2008);
        assert_eq!(sites[3].kind, AspectKind::F64_9_16);

        let patches = patch_aspect_sites(&sites, 21.0 / 9.0);
        assert_eq!(patches[3].1, (9.0_f64 / 21.0).to_le_bytes());
    }
}
