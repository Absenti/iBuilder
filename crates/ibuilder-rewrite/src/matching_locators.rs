//! Dynamic `MATCH_CUTS` locators and finders ported from `dm/tools/{sdk_patches,engine_patches,monolith_region}.py`
//! and `dm/games/*/patches.py`. Included as a submodule of `matching`.

#![allow(clippy::needless_range_loop)]

use super::*;
use ibuilder_a64::asm::{NOP, b as asm_b};
use std::collections::BTreeMap;

fn enc_b(from: i64, to: i64) -> Res<u32> {
    asm_b(from, to).map_err(|e| MatchError(format!("b({from:#x}, {to:#x}): {e}")))
}

fn le_hex(w: u32) -> String {
    hex(&w.to_le_bytes())
}

fn pack_words(ws: &[u32]) -> String {
    let mut out = String::with_capacity(ws.len() * 8);
    for &w in ws {
        out.push_str(&le_hex(w));
    }
    out
}

fn sorted_starts(module: &Image) -> Vec<i64> {
    let mut v: Vec<i64> = module.functions.keys().copied().collect();
    v.sort_unstable();
    v
}

fn enclosing_fn(starts: &[i64], functions: &HashMap<i64, i64>, addr: i64) -> Option<i64> {
    let i = starts.partition_point(|&s| s <= addr);
    if i == 0 {
        return None;
    }
    let s = starts[i - 1];
    let e = *functions.get(&s)?;
    (s <= addr && addr < e).then_some(s)
}

fn fn_bounds(starts: &[i64], functions: &HashMap<i64, i64>, addr: i64) -> Option<(i64, i64)> {
    let s = enclosing_fn(starts, functions, addr)?;
    Some((s, functions[&s]))
}

fn find_bytes(img: &[u8], needle: &[u8], start: usize, end: usize) -> Option<usize> {
    let hi = end.min(img.len());
    if start >= hi || needle.is_empty() || hi - start < needle.len() {
        return None;
    }
    img[start..hi]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| start + p)
}

pub(crate) fn scan_words(img: &[u8], text_end: i64, pat: &[u32]) -> Vec<i64> {
    let mut needle = Vec::with_capacity(pat.len() * 4);
    for &w in pat {
        needle.extend_from_slice(&w.to_le_bytes());
    }
    let hi = (text_end as usize).min(img.len());
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(at) = find_bytes(img, &needle, pos, hi) {
        if at % 4 == 0 {
            out.push(at as i64);
            pos = at + 4;
        } else {
            pos = at + (4 - (at % 4));
        }
    }
    out
}

pub(crate) fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    if at < 0 || (at as usize) + 8 > img.len() {
        return None;
    }
    let w0 = rd32(img, at as usize);
    let w1 = rd32(img, at as usize + 4);
    if (w0 & 0x9f00_0000) != 0x9000_0000 || (w1 & 0xff80_0000) != 0x9100_0000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0x1f) != rd || ((w1 >> 5) & 0x1f) != rd {
        return None;
    }
    let imm = (((w0 >> 5) & 0x7ffff) << 2) | ((w0 >> 29) & 3);
    let page = (at & !0xfff) + (signed(imm as i64, 21) << 12);
    let mut off = ((w1 >> 10) & 0xfff) as i64;
    if ((w1 >> 22) & 1) != 0 {
        off <<= 12;
    }
    Some(page + off)
}

fn adrp_page(w: u32, pc: i64) -> Option<i64> {
    if (w & 0x9f00_0000) != 0x9000_0000 {
        return None;
    }
    let imm = (((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3);
    Some((pc & !0xfff) + (signed(imm as i64, 21) << 12))
}

fn b_target(w: u32, pc: i64) -> Option<i64> {
    if (w & 0xfc00_0000) != 0x1400_0000 {
        return None;
    }
    Some(pc + signed((w & 0x3ff_ffff) as i64, 26) * 4)
}

// ============================================================================
// 1. sdk_patches.py: _locate_old_vamm, _locate_node_area, _locate_allocate_alignment
// ============================================================================

const NODE_AREA: &str = "AddressRegionManager node area 1 GB → 62 MB";
const ALIGNMENT: &str =
    "AllocateAddressRegion: regions of 4 MB and more aligned to 2 MB, as SDK 20";
const OLD_VAMM: &str = "Older VammManager: 64 MB node area and 32 MB large-region alignment";

const NODE_MOV: u32 = 0x52a7_fc00;
const NODE_ORR: u32 = 0x320b_23e0;
const NODE_NEW: u32 = 0x52a0_7c00;
const C32M: [u32; 2] = [0x52a0_4000, 0x3207_03e0];
const C1G: [u32; 2] = [0x52a8_0000, 0x3202_03e0];
const C4M: [u32; 2] = [0x52a0_0800, 0x320a_03e0];
const ALIGN_NEW: u32 = 0x52a0_0400;
const OLD_NODE_NEW: u32 = 0x52a0_8000;
const OLD_ALIGN_NEW: u32 = 0x52a0_4000;

fn mov_asm(word: u32, value: u32) -> String {
    let rd = word & 31;
    if (word >> 24) == 0x32 {
        format!("orr w{rd},wzr,#{value:#x}")
    } else {
        format!("mov w{rd},#{value:#x}")
    }
}

fn direct_callees(words: &[u32], s: i64, e: i64) -> HashSet<i64> {
    let mut out = HashSet::new();
    for i in (s / 4) as usize..(e / 4) as usize {
        let w = words[i];
        if (w & 0x7c00_0000) == 0x1400_0000 {
            let imm = (w & 0x3ff_ffff) as i64;
            let delta = signed(imm, 26) * 4;
            let tgt = (i as i64) * 4 + delta;
            if !(s <= tgt && tgt < e) {
                out.insert(tgt);
            }
        }
    }
    out
}

fn node_constructors(module: &Image, words: &[u32], old: bool) -> Vec<(i64, usize, usize)> {
    let constants = if old { C1G } else { [NODE_MOV, NODE_ORR] };
    let mut matches = Vec::new();
    for (&s, &e) in &module.functions {
        if !(160..=512).contains(&(e - s)) || e > module.text_end {
            continue;
        }
        let (si, ei) = ((s / 4) as usize, (e / 4) as usize);
        let hits: Vec<usize> = (si..ei)
            .filter(|&i| constants.contains(&(words[i] & 0xffff_ffe0)))
            .collect();
        if hits.len() != 2 {
            continue;
        }
        let (i0, i1) = (hits[0], hits[1]);
        let (rd0, rd1) = (words[i0] & 31, words[i1] & 31);
        if rd0 == 31 || rd1 == 31 {
            continue;
        }
        let bls: Vec<usize> = ((i0 + 1)..i1)
            .filter(|&i| (words[i] & 0xfc00_0000) == 0x9400_0000)
            .collect();
        if bls.is_empty() {
            continue;
        }
        let first_bl = bls[0];
        if !old {
            let has_add_base = ((i0 + 1)..first_bl).any(|i| {
                let w = words[i];
                let rn = (w >> 5) & 31;
                let rm = (w >> 16) & 31;
                (w & 0xff20_fc00) == 0x8b00_0000
                    && ((rn == 1 && rm == rd0) || (rn == rd0 && rm == 1))
            });
            let has_stp_1_2 = (si..first_bl).any(|i| words[i] == 0xa900_0801);
            let has_limit_store = ((i0 + 1)..first_bl).any(|i| {
                (words[i] & 0xffff_ffe0) == 0xf900_1400 || (words[i] & 0xffff_83e0) == 0xa902_8000
            });
            let last_bl = *bls.last().unwrap();
            let has_occ_store = ((last_bl + 1)..ei).any(|i| {
                (words[i] & 0xffff_fc00) == (0xa902_0000 | (rd1 << 10))
                    || (words[i] & 0xffff_fc1f) == (0xf900_1400 | rd1)
            });
            if has_add_base && has_stp_1_2 && has_limit_store && has_occ_store {
                matches.push((s, i0, i1));
                continue;
            }
        }
        if bls.len() < 2 {
            continue;
        }
        let mut this_regs: HashSet<u32> = HashSet::from([0]);
        let mut base_regs: HashSet<u32> = HashSet::from([1]);
        for &w in &words[si..first_bl] {
            if (w & 0xffe0_ffe0) == 0xaa00_03e0 {
                let (dst, src) = (w & 31, (w >> 16) & 31);
                if this_regs.contains(&src) {
                    this_regs.insert(dst);
                }
                if base_regs.contains(&src) {
                    base_regs.insert(dst);
                }
            }
        }
        let has_stp_base_size = (si..first_bl).any(|i| {
            let w = words[i];
            (w & 0xffff_fc00) == 0xa900_0800
                && base_regs.contains(&(w & 31))
                && this_regs.contains(&((w >> 5) & 31))
        });
        let mut limit_regs = HashSet::new();
        for &w in &words[(i0 + 1)..first_bl] {
            if (w & 0xff20_fc00) == 0x8b00_0000 {
                let (rn, rm) = ((w >> 5) & 31, (w >> 16) & 31);
                if (rn == rd0 && base_regs.contains(&rm)) || (rm == rd0 && base_regs.contains(&rn))
                {
                    limit_regs.insert(w & 31);
                }
            }
        }
        let pre_18_regs: HashSet<u32> = (si..first_bl)
            .filter_map(|i| {
                let w = words[i];
                if (w & 0xffff_fc00) == 0xf801_8c00
                    && base_regs.contains(&(w & 31))
                    && this_regs.contains(&((w >> 5) & 31))
                {
                    Some((w >> 5) & 31)
                } else {
                    None
                }
            })
            .collect();
        let has_limit_store = ((i0 + 1)..first_bl).any(|i| {
            let w = words[i];
            ((w & 0xffff_fc00) == 0xf900_1400
                && limit_regs.contains(&(w & 31))
                && this_regs.contains(&((w >> 5) & 31)))
                || ((w & 0xffff_8000) == 0xa902_8000
                    && limit_regs.contains(&(w & 31))
                    && this_regs.contains(&((w >> 5) & 31)))
                || ((w & 0xffff_fc00) == 0xf900_0800
                    && limit_regs.contains(&(w & 31))
                    && pre_18_regs.contains(&((w >> 5) & 31)))
        });
        let has_page_before = (si..first_bl).any(|i| matches!(words[i], 0x5282_0001 | 0x3214_03e1));
        let has_unit_heap = ((first_bl + 1)..i1)
            .any(|i| matches!(words[i], 0x5282_0001 | 0x3214_03e1))
            && ((first_bl + 1)..i1).any(|i| matches!(words[i], 0x5280_0602 | 0x321c_07e2));
        let has_occ_store = ((i1 + 1)..ei).any(|i| {
            (words[i] & 0xffff_fc00) == (0xa902_0000 | (rd1 << 10))
                || (words[i] & 0xffff_fc1f) == (0xf900_1400 | rd1)
        });
        let has_sentinel = ((i1 + 1)..ei).any(|i| {
            (words[i] & 0xffff_fc00) == 0xa902_7c00 || (words[i] & 0xffff_fc1f) == 0xf900_141f
        });
        if has_stp_base_size
            && !limit_regs.is_empty()
            && has_limit_store
            && has_page_before
            && has_unit_heap
            && has_occ_store
            && has_sentinel
        {
            matches.push((s, i0, i1));
        }
    }
    matches
}

fn find_allocate_alignment(module: &Image, words: &[u32]) -> Res<(i64, usize, usize, usize)> {
    let mut matches = Vec::new();
    for (&s, &e) in &module.functions {
        if !(200..=600).contains(&(e - s)) || e > module.text_end {
            continue;
        }
        let (si, ei) = ((s / 4) as usize, (e / 4) as usize);
        let c32m: Vec<usize> = (si..ei)
            .filter(|&i| C32M.contains(&(words[i] & 0xffff_ffe0)))
            .collect();
        let c1g: Vec<usize> = (si..ei)
            .filter(|&i| C1G.contains(&(words[i] & 0xffff_ffe0)))
            .collect();
        let c4m: Vec<usize> = (si..ei)
            .filter(|&i| C4M.contains(&(words[i] & 0xffff_ffe0)))
            .collect();
        if c32m.len() != 1 || c1g.len() != 1 || c4m.len() != 1 {
            continue;
        }
        let (i32m, i1g, i4m) = (c32m[0], c1g[0], c4m[0]);
        let (r32m, r1g, r4m) = (words[i32m] & 31, words[i1g] & 31, words[i4m] & 31);
        if HashSet::from([r32m, r1g, r4m, 31]).len() != 4 {
            continue;
        }
        let hi_regs: HashSet<u32> = (si..ei)
            .filter(|&i| (words[i] & 0xffff_fc00) == 0xd35e_fc00)
            .map(|i| (words[i] >> 5) & 31)
            .collect();
        let mid_shift_regs: HashSet<u32> = (si..ei)
            .filter(|&i| (words[i] & 0xffff_fc00) == 0xd359_fc00)
            .map(|i| (words[i] >> 5) & 31)
            .collect();
        if hi_regs.is_disjoint(&mid_shift_regs) {
            continue;
        }
        let last_const = i32m.max(i1g).max(i4m);
        let csels: Vec<(usize, u32)> = ((last_const + 1)..ei.min(last_const + 16))
            .filter_map(|i| {
                let w = words[i];
                if (w & 0xffe0_0c00) == 0x9a80_0000 && matches!((w >> 12) & 15, 0 | 1) {
                    Some((i, w))
                } else {
                    None
                }
            })
            .collect();
        let mid_regs: HashSet<u32> = csels
            .iter()
            .filter_map(|&(_, cw)| {
                let (rn, rm) = ((cw >> 5) & 31, (cw >> 16) & 31);
                ((rn == r32m && rm == r1g) || (rn == r1g && rm == r32m)).then_some(cw & 31)
            })
            .collect();
        let out_regs: Vec<(usize, u32)> = csels
            .iter()
            .filter_map(|&(ci, cw)| {
                let (rn, rm) = ((cw >> 5) & 31, (cw >> 16) & 31);
                let has_4m = rn == r4m || rm == r4m;
                let has_mid = mid_regs.contains(&rn) || mid_regs.contains(&rm);
                (has_4m && has_mid).then_some((ci, cw & 31))
            })
            .collect();
        let Some(&(last_csel_i, align_reg)) = out_regs.iter().max() else {
            continue;
        };
        let has_orr_fff = ((last_csel_i + 1)..ei.min(last_csel_i + 24)).any(|i| {
            (words[i] & 0xffff_fc00) == 0xb240_2c00 && ((words[i] >> 5) & 31) == align_reg
        });
        let has_neg = ((last_csel_i + 1)..ei.min(last_csel_i + 24)).any(|i| {
            (words[i] & 0xffe0_ffe0) == 0xcb00_03e0 && ((words[i] >> 16) & 31) == align_reg
        });
        if has_orr_fff && has_neg {
            matches.push((s, i32m, i1g, i4m));
        }
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "{ALIGNMENT}: expected 1 match, got {}",
            matches.len()
        )));
    }
    Ok(matches[0])
}

pub(super) fn locate_old_vamm(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let words = text_words_vec(module.image, module.text_end);
    let node_matches = node_constructors(module, &words, true);
    if node_matches.len() != 1 {
        return Err(MatchError(format!(
            "{OLD_VAMM}: expected 1 node constructor, got {}",
            node_matches.len()
        )));
    }
    let (node_s, i0, i1) = node_matches[0];
    let (align_s, _, i1g, _) = find_allocate_alignment(module, &words)?;
    if node_s == align_s {
        return Err(MatchError(format!(
            "{OLD_VAMM}: node constructor and allocator resolved to the same function"
        )));
    }
    let c_node = direct_callees(&words, node_s, module.functions[&node_s]);
    let c_align = direct_callees(&words, align_s, module.functions[&align_s]);
    if c_node.is_disjoint(&c_align) {
        return Err(MatchError(format!(
            "{OLD_VAMM}: constructor and allocator share no common helper callee"
        )));
    }
    let (node_si, align_si) = ((node_s / 4) as usize, (align_s / 4) as usize);
    let (w0, w1, w1g) = (words[i0], words[i1], words[i1g]);
    let (rd0, rd1, r1g) = (w0 & 31, w1 & 31, w1g & 31);
    Ok(vec![
        (
            node_s,
            vec![
                (
                    4 * (i0 - node_si) as i64,
                    le_hex(w0),
                    le_hex(OLD_NODE_NEW | rd0),
                    "VammManager node area limit: 1 GB to 64 MB".into(),
                ),
                (
                    4 * (i1 - node_si) as i64,
                    le_hex(w1),
                    le_hex(OLD_NODE_NEW | rd1),
                    "VammManager occupied node area: 1 GB to 64 MB".into(),
                ),
            ],
        ),
        (
            align_s,
            vec![(
                4 * (i1g - align_si) as i64,
                le_hex(w1g),
                le_hex(OLD_ALIGN_NEW | r1g),
                "AllocateAddressRegion: align regions of 1 GB and more to 32 MB".into(),
            )],
        ),
    ])
}

pub(super) fn locate_node_area(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let words = text_words_vec(module.image, module.text_end);
    let matches = node_constructors(module, &words, false);
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "{NODE_AREA}: expected 1 match, got {}",
            matches.len()
        )));
    }
    let (s, i0, i1) = matches[0];
    let (w0, w1) = (words[i0], words[i1]);
    let (rd0, rd1) = (w0 & 31, w1 & 31);
    Ok(vec![(
        s,
        vec![
            (
                4 * i0 as i64 - s,
                le_hex(w0),
                le_hex(NODE_NEW | rd0),
                format!(
                    "AddressRegionManager constructor: node area limit {} → mov w{rd0},#0x3e00000",
                    mov_asm(w0, 0x3fe0_0000)
                ),
            ),
            (
                4 * i1 as i64 - s,
                le_hex(w1),
                le_hex(NODE_NEW | rd1),
                format!(
                    "AddressRegionManager constructor: length of the node area registered as an occupied region {} → mov w{rd1},#0x3e00000",
                    mov_asm(w1, 0x3fe0_0000)
                ),
            ),
        ],
    )])
}

pub(super) fn locate_allocate_alignment(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let words = text_words_vec(module.image, module.text_end);
    let (start, i32m, i1g, i4m) = find_allocate_alignment(module, &words)?;
    let si = (start / 4) as usize;
    let (w32m, w1g, w4m) = (words[i32m], words[i1g], words[i4m]);
    let (r32m, r1g, r4m) = (w32m & 31, w1g & 31, w4m & 31);
    let cuts = vec![
        (
            4 * (i32m - si) as i64,
            le_hex(w32m),
            le_hex(ALIGN_NEW | r32m),
            format!(
                "AllocateAddressRegion: alignment of regions from 32 MB to 1 GB {} → mov w{r32m},#0x200000 (2 MB, as SDK 20)",
                mov_asm(w32m, 0x200_0000)
            ),
        ),
        (
            4 * (i1g - si) as i64,
            le_hex(w1g),
            le_hex(ALIGN_NEW | r1g),
            format!(
                "AllocateAddressRegion: alignment of regions of 1 GB and more {} → mov w{r1g},#0x200000 (2 MB, as SDK 20)",
                mov_asm(w1g, 0x4000_0000)
            ),
        ),
        (
            4 * (i4m - si) as i64,
            le_hex(w4m),
            le_hex(ALIGN_NEW | r4m),
            format!(
                "AllocateAddressRegion: alignment of regions from 4 MB to 32 MB {} → mov w{r4m},#0x200000 (2 MB, as SDK 20)",
                mov_asm(w4m, 0x40_0000)
            ),
        ),
    ];
    let sites: HashSet<i64> = cuts.iter().map(|(off, ..)| start + off).collect();
    if let Ok(paired) = locate_old_vamm(module)
        && paired.iter().any(|(fn_s, fn_cuts)| {
            fn_cuts
                .iter()
                .any(|(off, ..)| sites.contains(&(fn_s + off)))
        })
    {
        return Err(MatchError(
            "alignment covered by the older VammManager pair".into(),
        ));
    }
    Ok(vec![(start, cuts)])
}

// ============================================================================
// 2. engine_patches.py: REDengine 3, Unity 2018 TSB, Snowdrop, LUNAR, Peace Walker
// ============================================================================

pub(super) fn locate_redengine_va_reserve(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let ws = text_words_vec(module.image, module.text_end);
    let starts = sorted_starts(module);

    let mut va1_hits = Vec::new();
    for (fn_s, sites) in module.callers("_ZN2nn2os21AllocateAddressRegionEPmm") {
        let end = module.functions[&fn_s];
        if sites.len() != 1 || end - fn_s > 128 {
            continue;
        }
        let fws = &ws[(fn_s / 4) as usize..(end / 4) as usize];
        let bl_k = (sites[0] / 4) as usize;
        let win_lo = bl_k.saturating_sub(6);
        let mov48: Vec<usize> = (win_lo..bl_k)
            .filter(|&k| matches!(fws[k], 0xd2c0_0181 | 0xb25e_07e1))
            .collect();
        if mov48.len() != 1 {
            continue;
        }
        let k48 = mov48[0];
        if (k48..bl_k).any(|k| {
            relative(fws[k]).is_some() || matches!(fws[k], 0xd65f_03c0 | 0xd65f_0bff | 0xd65f_0fff)
        }) {
            continue;
        }
        if ((k48 + 1)..bl_k).any(|k| {
            (fws[k] & 31) == 1
                && !matches!(
                    fws[k] & 0xffc0_0000,
                    0xb900_0000 | 0xf900_0000 | 0x3900_0000
                )
        }) {
            continue;
        }
        let mut has_x0_addr = false;
        for k in win_lo..bl_k {
            if (fws[k] & 0xffc0_001f) == 0x9100_0000 {
                let r = (fws[k] >> 5) & 31;
                if (win_lo..k).any(|j| (fws[j] & 0x9f00_001f) == (0x9000_0000 | r)) {
                    has_x0_addr = true;
                    break;
                }
            }
        }
        if !has_x0_addr {
            continue;
        }
        if !((bl_k + 1)..fws.len()).any(|k| matches!(fws[k] & !0x1f, 0x3214_03e0 | 0x5282_0000)) {
            continue;
        }
        va1_hits.push((
            fn_s,
            vec![(
                (k48 * 4) as i64,
                le_hex(fws[k48]),
                "0180b6d2".into(),
                "REDengine 3 VA reservation: mov x1,#0xc00000000 (48 GiB) → #0xb4000000 (2.8125 GiB)"
                    .into(),
            )],
        ));
    }
    if va1_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 REDengine 3 48 GiB VA reservation wrapper, found {}",
            va1_hits.len()
        )));
    }

    let mut seen_fns = HashSet::new();
    let mut va2_hits = Vec::new();
    for (idx_abs, &w) in ws.iter().enumerate() {
        if !matches!(w & !0x1f, 0xd2c0_0040 | 0xb25f_03e0) {
            continue;
        }
        let Some(fn_s) = enclosing_fn(&starts, &module.functions, (idx_abs * 4) as i64) else {
            continue;
        };
        if !seen_fns.insert(fn_s) {
            continue;
        }
        let end = module.functions[&fn_s];
        if end - fn_s > 256 {
            continue;
        }
        let fws = &ws[(fn_s / 4) as usize..(end / 4) as usize];
        let i8: Vec<usize> = fws
            .iter()
            .enumerate()
            .filter_map(|(k, &u)| matches!(u & !0x1f, 0xd2c0_0040 | 0xb25f_03e0).then_some(k))
            .collect();
        let i32_: Vec<usize> = fws
            .iter()
            .enumerate()
            .filter_map(|(k, &u)| matches!(u & !0x1f, 0xd2c0_0100 | 0xb25d_03e0).then_some(k))
            .collect();
        if i8.len() != 1 || i32_.len() != 1 || i8[0] >= i32_[0] {
            continue;
        }
        let (k8, k32) = (i8[0], i32_[0]);
        let (r8, r32) = (fws[k8] & 31, fws[k32] & 31);
        if r8 > 28 || r32 > 28 {
            continue;
        }
        let bls_mid: Vec<usize> = ((k8 + 1)..k32)
            .filter(|&k| (fws[k] & 0xfc00_0000) == 0x9400_0000)
            .collect();
        let bls_end: Vec<usize> = ((k32 + 1)..fws.len())
            .filter(|&k| (fws[k] & 0xfc00_0000) == 0x9400_0000)
            .collect();
        if bls_mid.is_empty() || bls_end.is_empty() {
            continue;
        }
        if !((bls_mid[bls_mid.len() - 1] + 1)..bls_end[bls_end.len() - 1]).any(|k| {
            matches!(
                fws[k] & !0x1f,
                0x3200_07e0 | 0x5280_0060 | 0xb240_07e0 | 0xd280_0060
            )
        }) {
            continue;
        }
        va2_hits.push((
            fn_s,
            vec![
                (
                    (k8 * 4) as i64,
                    le_hex(fws[k8]),
                    le_hex(0xd2a3_0000 | r8),
                    format!("REDengine 3 small-block VA range: mov x{r8},#0x200000000 (8 GiB) → #0x18000000 (384 MiB)"),
                ),
                (
                    (k32 * 4) as i64,
                    le_hex(fws[k32]),
                    le_hex(0xd2b2_0000 | r32),
                    format!("REDengine 3 TLSF heap VA range: mov x{r32},#0x800000000 (32 GiB) → #0x90000000 (2.25 GiB)"),
                ),
            ],
        ));
    }
    if va2_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 REDengine 3 sub-range VA initializer, found {}",
            va2_hits.len()
        )));
    }
    Ok(vec![va1_hits.remove(0), va2_hits.remove(0)])
}

pub(super) fn locate_unity_2018_threaded_stream_buffer(
    module: &mut Image,
) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let img = module.image;
    let text_end = (module.text_end as usize).min(img.len());
    let starts = sorted_starts(module);

    let word_at = |at: usize| -> u32 { if at + 4 <= text_end { rd32(img, at) } else { 0 } };
    let store_release = |at: usize| -> Option<(u32, u32)> {
        if at + 8 > text_end {
            return None;
        }
        let add = rd32(img, at);
        let stlr = rd32(img, at + 4);
        if (add & 0xffc0_0000) == 0x9100_0000
            && (stlr & 0xffff_fc00) == 0x889f_fc00
            && ((stlr >> 5) & 31) == (add & 31)
        {
            Some(((add >> 5) & 31, (add >> 10) & 0xfff))
        } else {
            None
        }
    };

    // Each site by (word stored, word loaded): "add; stlr" followed at once by "add xC, xB, #off; ldr wD, [xC]" (direct),
    // or by "cmp wN, #1; b.eq; ldr xC, [sp, #slot]; ldr wD, [xC]; cbz wD" (tail: flag's address comes from the stack).
    let mut direct: HashMap<(u32, u32), Vec<i64>> = HashMap::new();
    let mut tail: HashMap<u32, Vec<i64>> = HashMap::new();
    let mut pos = 0usize;
    while let Some(rel) = find_bytes(img, &[0x9f, 0x88], pos, text_end) {
        pos = rel + 1;
        if rel < 6 || (rel - 6) % 4 != 0 {
            continue;
        }
        let p = rel - 6;
        let Some((base, off)) = store_release(p) else {
            continue;
        };
        if !matches!(off, 0x40 | 0x80 | 0xd8 | 0x118) {
            continue;
        }
        let (w2, w3, w4, w5, w6) = if p + 28 <= text_end {
            (
                rd32(img, p + 8),
                rd32(img, p + 12),
                rd32(img, p + 16),
                rd32(img, p + 20),
                rd32(img, p + 24),
            )
        } else {
            (0, 0, 0, 0, 0)
        };
        if (w2 & 0xffc0_03e0) == (0x9100_0000 | (base << 5))
            && (w3 & 0xffff_fc00) == 0xb940_0000
            && ((w3 >> 5) & 31) == (w2 & 31)
        {
            direct
                .entry((off, (w2 >> 10) & 0xfff))
                .or_default()
                .push((p + 12) as i64);
        } else if (w2 & 0xffff_fc1f) == 0x7100_041f
            && (w3 & 0xff00_001f) == 0x5400_0000
            && (w4 & 0xffc0_03e0) == 0xf940_03e0
            && (w5 & 0xffff_fc00) == 0xb940_0000
            && ((w5 >> 5) & 31) == (w4 & 31)
            && (w6 & 0xff00_001f) == (0x3400_0000 | (w5 & 31))
        {
            tail.entry(off).or_default().push((p + 20) as i64);
        }
    }

    let sleep = |name: &str, stored: u32, loaded: u32| -> Res<(i64, Vec<i64>)> {
        let hits = direct.get(&(stored, loaded)).cloned().unwrap_or_default();
        let fn_ = if hits.len() == 1 {
            fn_bounds(&starts, &module.functions, hits[0])
        } else {
            None
        };
        let Some((s, _)) = fn_ else {
            return Err(MatchError(format!(
                "expected 1 Unity 2018 ThreadedStreamBuffer {name} sleep site, found {}",
                hits.len()
            )));
        };
        let mut has_spin = false;
        let mut q = s;
        while q < hits[0] {
            if matches!(word_at(q as usize) & 0xffff_fc1f, 0x710f_9c1f | 0x710f_a01f) {
                has_spin = true;
                break;
            }
            q += 4;
        }
        if !has_spin {
            return Err(MatchError(format!(
                "ThreadedStreamBuffer {name} sleep missing spin limit check"
            )));
        }
        Ok((s, hits))
    };

    let wake = |name: &str, stored: u32, loaded: u32| -> Res<(i64, Vec<i64>)> {
        let mut by_fn: BTreeMap<(i64, i64), Vec<i64>> = BTreeMap::new();
        if let Some(list) = direct.get(&(stored, loaded)) {
            for &at in list {
                if let Some(b) = fn_bounds(&starts, &module.functions, at) {
                    by_fn.entry(b).or_default().push(at);
                }
            }
        }
        let tail_list = tail.get(&stored);
        let mut cands = Vec::new();
        for ((s, e), mut sites) in by_fn {
            if sites.len() != 2 {
                continue;
            }
            let tails: Vec<i64> = tail_list
                .map(|ts| ts.iter().copied().filter(|&at| s <= at && at < e).collect())
                .unwrap_or_default();
            if tails.len() == 1 {
                sites.extend(tails);
                sites.sort_unstable();
                cands.push((s, sites));
            }
        }
        if cands.len() != 1 {
            return Err(MatchError(format!(
                "expected 1 Unity 2018 ThreadedStreamBuffer {name}, found {}",
                cands.len()
            )));
        }
        Ok(cands.remove(0))
    };

    let cuts = |(start, sites): (i64, Vec<i64>), why: (&str, &str)| -> (i64, Vec<RawCut>) {
        let out = sites
            .into_iter()
            .map(|at| {
                let ldr = word_at(at as usize);
                let ldar = 0x88df_fc00 | (ldr & 0x3ff);
                (
                    at - start,
                    le_hex(ldr),
                    le_hex(ldar),
                    format!(
                        "{}: ldr w{},[x{}] → ldar ({})",
                        why.0,
                        ldr & 31,
                        (ldr >> 5) & 31,
                        why.1
                    ),
                )
            })
            .collect();
        (start, out)
    };

    Ok(vec![
        cuts(
            sleep("reader", 0x118, 0x80)?,
            (
                "stream reader going to sleep",
                "write position after the store-release of \"reader sleeping\"",
            ),
        ),
        cuts(
            wake("reader", 0x40, 0xd8)?,
            (
                "stream reader",
                "\"writer sleeping\" after the store-release of the read position",
            ),
        ),
        cuts(
            wake("writer", 0x80, 0x118)?,
            (
                "stream writer",
                "\"reader sleeping\" after the store-release of the write position",
            ),
        ),
        cuts(
            sleep("writer", 0xd8, 0x40)?,
            (
                "stream writer going to sleep",
                "read position after the store-release of \"writer sleeping\"",
            ),
        ),
    ])
}

pub(super) fn locate_snowdrop_unused_slot_pool(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    if crate::detect::snowdrop::find_sites(module.image, module.text_end)
        .0
        .is_none()
    {
        return Err(MatchError("not a Snowdrop three-pool engine binary".into()));
    }
    let ws = text_words_vec(module.image, module.text_end);
    let starts = sorted_starts(module);
    let mut hits = Vec::new();

    for (idx_abs, &w_cnt) in ws.iter().enumerate() {
        if !matches!(w_cnt, 0x52a0_0801 | 0x320a_03e1) {
            continue;
        }
        let Some(fn_start) = enclosing_fn(&starts, &module.functions, (idx_abs * 4) as i64) else {
            continue;
        };
        let fn_end = module.functions[&fn_start];
        let base_i = (fn_start / 4) as usize;
        let fws = &ws[base_i..(fn_end / 4) as usize];
        let w1_k = idx_abs - base_i;

        let mut bl_k = None;
        for k in (w1_k + 1)..fws.len().min(w1_k + 8) {
            let u = fws[k];
            if (u & 0xfc00_0000) == 0x9400_0000 {
                bl_k = Some(k);
                break;
            }
            if relative(u).is_some() || matches!(u, 0xd65f_03c0 | 0xd65f_0bff | 0xd65f_0fff) {
                break;
            }
            if (u & 31) == 1 && !matches!(u & 0xffc0_0000, 0xb900_0000 | 0xf900_0000 | 0x3900_0000)
            {
                break;
            }
        }
        let Some(bl_k) = bl_k else {
            continue;
        };
        let arg_lo = bl_k.saturating_sub(7);
        let w2_ks: Vec<usize> = (arg_lo..bl_k).filter(|&k| fws[k] == 0x5280_2202).collect();
        let w3_ks: Vec<usize> = (arg_lo..bl_k)
            .filter(|&k| matches!(fws[k], 0x2a1f_03e3 | 0xaa1f_03e3 | 0x5280_0003))
            .collect();
        let w4_ks: Vec<usize> = (arg_lo..bl_k)
            .filter(|&k| matches!(fws[k], 0x2a1f_03e4 | 0xaa1f_03e4 | 0x5280_0004))
            .collect();
        let x0_ks: Vec<usize> = (arg_lo..bl_k)
            .filter(|&k| {
                (fws[k] & 0xffe0_ffff) == 0xaa00_03e0 && (19..=28).contains(&((fws[k] >> 16) & 31))
            })
            .collect();
        if w2_ks.is_empty() || w3_ks.is_empty() || w4_ks.is_empty() || x0_ks.len() != 1 {
            continue;
        }
        let r_pool = (fws[x0_ks[0]] >> 16) & 31;
        let setup_lo = w1_k
            .min(*w2_ks.last().unwrap())
            .min(*w3_ks.last().unwrap())
            .min(*w4_ks.last().unwrap())
            .min(x0_ks[0]);
        if (setup_lo..bl_k).any(|k| {
            relative(fws[k]).is_some() || matches!(fws[k], 0xd65f_03c0 | 0xd65f_0bff | 0xd65f_0fff)
        }) {
            continue;
        }
        let targets = module.function(fn_start, Vec::new()).branch_targets();
        if ((setup_lo + 1)..=bl_k).any(|j| targets.contains(&(fn_start + (j as i64) * 4))) {
            continue;
        }
        let mut got_ok = false;
        for m in (0..bl_k).rev() {
            let um = fws[m];
            let is_ldr = (um & 0xffc0_001f) == (0xf940_0000 | r_pool);
            let is_add = (um & 0xffc0_001f) == (0x9100_0000 | r_pool);
            if !(is_ldr || is_add) {
                continue;
            }
            let rp = (um >> 5) & 31;
            if (m.saturating_sub(5)..m).any(|k| (fws[k] & 0x9f00_001f) == (0x9000_0000 | rp)) {
                got_ok = true;
                break;
            }
        }
        if !got_ok {
            continue;
        }
        let callee = ((base_i + bl_k) as i64) * 4 + signed((fws[bl_k] & 0x3ff_ffff) as i64, 26) * 4;
        let Some(&callee_end) = module.functions.get(&callee) else {
            continue;
        };
        let cs = (callee / 4) as usize;
        let ce = (callee_end / 4) as usize;
        if !ws[cs..ce.min(cs + 10)]
            .iter()
            .any(|&u| matches!(u, 0x9ba1_7c43 | 0x9ba2_7c23))
        {
            continue;
        }
        if bl_k + 3 >= fws.len() {
            continue;
        }
        let (w_chk, w_ld, w_st) = (fws[bl_k + 1], fws[bl_k + 2], fws[bl_k + 3]);
        if (w_chk & 0xfff8_001f) != 0x3600_0000 && (w_chk & 0xff00_001f) != 0x3400_0000 {
            continue;
        }
        if (w_ld & 0xffc0_03e0) != (0xf940_0000 | (r_pool << 5)) {
            continue;
        }
        let r_tmp = w_ld & 31;
        let off1 = ((w_ld >> 10) & 0xfff) * 8;
        if (w_st & 0xffc0_03ff) != (0xf900_0000 | (r_pool << 5) | r_tmp) {
            continue;
        }
        let off2 = ((w_st >> 10) & 0xfff) * 8;
        if off1 == off2 {
            continue;
        }
        let mut imports = HashSet::new();
        for (k, &u) in fws.iter().enumerate() {
            if (u & 0x7c00_0000) == 0x1400_0000 {
                let tgt = ((base_i + k) as i64) * 4 + signed((u & 0x3ff_ffff) as i64, 26) * 4;
                if let Some(sym) = module.plt_import(tgt) {
                    imports.insert(sym);
                }
            }
        }
        if !["__cxa_guard_acquire", "__cxa_guard_release", "memset"]
            .iter()
            .all(|s| imports.contains(*s))
        {
            continue;
        }
        hits.push((
            fn_start,
            vec![(
                (w1_k * 4) as i64,
                le_hex(w_cnt),
                "2100a052".into(),
                "Snowdrop unused 272-byte slot pool: 4,194,304 → 65,536 slots, 1.06 GiB → 17 MiB (mov w1,#0x10000)".into(),
            )],
        ));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Snowdrop unused 272-byte slot pool initializer, found {}",
            hits.len()
        )));
    }
    Ok(hits)
}

pub(super) fn locate_lunar_control_buffer(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let words = text_words_vec(module.image, module.text_end);
    let block1_tail: [u32; 7] = [
        0x5280_8002,
        0xf940_0109,
        0x8b09_0009,
        0xaa14_03e0,
        0xd100_0529,
        0x8a0a_0121,
        0xf900_0101,
    ];
    let mut rec_hits = Vec::new();
    for (&start, &end) in &module.functions {
        if end - start < 0x180 {
            continue;
        }
        let (si, ei) = ((start / 4) as usize, (end / 4) as usize);
        for idx in si..ei.saturating_sub(24) {
            if words[idx] != 0x52a0_0203 {
                continue;
            }
            for j in (idx + 6)..(idx + 18).min(ei.saturating_sub(10)) {
                let (w_a, w_n, w_l1) = (words[j], words[j + 1], words[j + 2]);
                if (w_a & 0x9f00_001f) != 0x9000_0008
                    || w_n != 0xcb00_03ea
                    || (w_l1 & 0xffc0_03ff) != 0xf940_0108
                    || words[j + 3..j + 10] != block1_tail
                {
                    continue;
                }
                let p1 = adrp_page(w_a, (j * 4) as i64).unwrap();
                let imm1 = (((w_l1 >> 10) & 0xfff) as i64) * 8;
                for k in (j + 12)..(j + 30).min(ei.saturating_sub(14)) {
                    if words[k] != 0x52a0_0203 {
                        continue;
                    }
                    for m in (k + 6)..(k + 18).min(ei.saturating_sub(5)) {
                        let (wa2, wn2, wl2, wm2) =
                            (words[m], words[m + 1], words[m + 2], words[m + 3]);
                        if (wa2 & 0x9f00_001f) != 0x9000_0008
                            || wn2 != 0xcb00_03ea
                            || (wl2 & 0xffc0_03ff) != 0xf940_0108
                            || wm2 != 0x5280_8002
                        {
                            continue;
                        }
                        let p2 = adrp_page(wa2, (m * 4) as i64).unwrap();
                        let imm2 = (((wl2 >> 10) & 0xfff) as i64) * 8;
                        let (cur1, cur2) = (p1 + imm1, p2 + imm2);
                        if p1 == p2 && cur1 != cur2 {
                            rec_hits.push((
                                start,
                                (j * 4 + 8) as i64,
                                ((j + 9) * 4) as i64,
                                w_l1,
                                (m * 4 + 8) as i64,
                                cur2,
                                imm2,
                            ));
                        }
                    }
                }
            }
        }
    }
    if rec_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 LUNAR control-buffer recording site, found {}",
            rec_hits.len()
        )));
    }
    let (rec_fn, ldr_off, str_off, old_ldr_w, ldr2_off, cur2, imm2) = rec_hits[0];

    let (cur2_page, cur2_off) = (cur2 & !0xfff, cur2 & 0xfff);
    let mut by_fn: BTreeMap<i64, Vec<(i64, u32)>> = BTreeMap::new();
    for (&s, &e) in &module.functions {
        let mut regs: HashMap<u32, i64> = HashMap::new();
        let mut p = s;
        while p < e {
            let w = words[(p / 4) as usize];
            if (w & 0x9f00_0000) == 0x9000_0000 {
                if let Some(pg) = adrp_page(w, p) {
                    regs.insert(w & 31, pg);
                }
            } else if (w & 0xffc0_0000) == 0xf940_0000 {
                let rn = (w >> 5) & 31;
                if regs.get(&rn) == Some(&cur2_page) && (((w >> 10) & 0xfff) as i64) * 8 == cur2_off
                {
                    by_fn.entry(s).or_default().push((p, w & 31));
                }
            }
            p += 4;
        }
    }
    if by_fn.len() != 3 || !by_fn.contains_key(&rec_fn) {
        return Err(MatchError(format!(
            "cur2 at {cur2:#x} has unexpected user functions"
        )));
    }
    let rec_accs: Vec<i64> = by_fn[&rec_fn].iter().map(|&(p, _)| p).collect();
    if rec_accs != vec![ldr2_off] {
        return Err(MatchError(format!(
            "unexpected cur2 access inside recording function {rec_fn:#x}"
        )));
    }

    let (mut has_init, mut has_alloc) = (false, false);
    for (&fn_s, accs) in &by_fn {
        if fn_s == rec_fn {
            continue;
        }
        let (p_load, r_cur) = *accs.last().unwrap();
        let fn_end = module.functions[&fn_s];
        let slice_words = &words[(p_load / 4) as usize..(p_load + 0x20).min(fn_end) as usize / 4];
        if slice_words.contains(&(0xf900_001f | (r_cur << 5))) {
            has_init = true;
        }
        if slice_words.contains(&(0xf900_0000 | (r_cur << 5))) {
            let back = &words[fn_s.max(p_load - 0x40) as usize / 4..(p_load / 4) as usize];
            if back
                .windows(2)
                .any(|w| w[0] == 0x52a0_0200 && (w[1] & 0xfc00_0000) == 0x9400_0000)
            {
                has_alloc = true;
            }
        }
    }
    if !(has_init && has_alloc) {
        return Err(MatchError(format!(
            "failed cur2 1 MiB allocation/reset proof (init={has_init}, alloc={has_alloc})"
        )));
    }

    let new_ldr_w = (old_ldr_w & 0xffc0_03ff) | (((imm2 / 8) as u32) << 10);
    Ok(vec![(
        rec_fn,
        vec![
            (
                ldr_off - rec_fn,
                le_hex(old_ldr_w),
                le_hex(new_ldr_w),
                "load the control-only cursor instead of the state cursor".into(),
            ),
            (
                str_off - rec_fn,
                "010100f9".into(),
                "21001091".into(),
                "add x1, x1, #0x400 instead of storing back the aligned cursor".into(),
            ),
        ],
    )])
}

fn find_peace_walker_vblank_setter(module: &Image, words: &[u32]) -> Res<i64> {
    let mut setters = Vec::new();
    for start in sorted_starts(module) {
        let end = module.functions[&start];
        if !(0x40..=0x100).contains(&(end - start)) {
            continue;
        }
        let (lo, hi) = ((start / 4) as usize, (end / 4) as usize);
        let mut matched = false;
        for i in lo..hi {
            if words[i] != 0x7100_0c1f {
                continue;
            }
            let (mut bhi_idx, mut skip_idx) = (None, None);
            for j in (i + 1)..(i + 5).min(hi) {
                let w = words[j];
                if (w & 0xff00_001f) == 0x5400_0008 {
                    let tgt = (j as i64) * 4 + signed(((w >> 5) & 0x7ffff) as i64, 19) * 4;
                    if start < tgt && tgt < end && tgt > (j as i64) * 4 {
                        bhi_idx = Some(j);
                        skip_idx = Some((tgt / 4) as usize);
                    }
                    break;
                }
                if (w & 0x7c00_0000) == 0x1400_0000
                    || (w & 0xfe00_0000) == 0x5400_0000
                    || (w & 0x7e00_0000) == 0x3400_0000
                {
                    break;
                }
            }
            let (Some(bhi_idx), Some(skip_idx)) = (bhi_idx, skip_idx) else {
                continue;
            };
            let mut ptr_reg = None;
            for k in (bhi_idx + 1)..skip_idx.saturating_sub(1) {
                let wk = words[k];
                if (wk & 0xffff_ffe0) != 0x1100_0400 {
                    continue;
                }
                let val_reg = wk & 31;
                if val_reg == 31 {
                    continue;
                }
                for m in (k + 1)..(k + 3).min(skip_idx) {
                    let wm = words[m];
                    if (wm & 0xffff_fc1f) == (0xb900_0000 | val_reg) {
                        let rn = (wm >> 5) & 31;
                        if rn != 31 {
                            ptr_reg = Some(rn);
                            break;
                        }
                    }
                }
                if ptr_reg.is_some() {
                    break;
                }
            }
            let Some(ptr_reg) = ptr_reg else {
                continue;
            };
            let has_old_load =
                (lo..bhi_idx).any(|k| (words[k] & 0xffff_ffe0) == (0xb940_0000 | (ptr_reg << 5)));
            let has_after_bl = (skip_idx..hi).any(|k| (words[k] & 0xfc00_0000) == 0x9400_0000);
            if has_old_load && has_after_bl {
                matched = true;
                break;
            }
        }
        if matched {
            setters.push(start);
        }
    }
    if setters.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Peace Walker VBlank mode setter, found {}",
            setters.len()
        )));
    }
    Ok(setters[0])
}

pub(super) fn locate_peace_walker_60_fps(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let words = text_words_vec(module.image, module.text_end);
    let setter = find_peace_walker_vblank_setter(module, &words)?;
    let mut callers: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for (&start, &end) in &module.functions {
        for idx in (start / 4) as usize..(end / 4) as usize {
            let w = words[idx];
            if bl_target(w, (idx as i64) * 4) == Some(setter) {
                callers.entry(start).or_default().push((idx as i64) * 4);
            }
        }
    }
    let multi_callers: Vec<(i64, Vec<i64>)> = callers
        .into_iter()
        .filter(|(_, cs)| cs.len() >= 2)
        .collect();
    if multi_callers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Peace Walker timing selector calling setter {setter:#x} (>=2x), found {}",
            multi_callers.len()
        )));
    }
    let (fn_start, call_addrs) = &multi_callers[0];
    let fn_start = *fn_start;
    let fn_end = module.functions[&fn_start];
    let targets = module.function(fn_start, Vec::new()).branch_targets();
    let (lo, hi) = ((fn_start / 4) as usize, (fn_end / 4) as usize);

    let mut hits = Vec::new();
    for idx in lo..hi.saturating_sub(1) {
        let w = words[idx];
        if (w & 0xffff_fc00) != 0x1a9f_1400 {
            continue;
        }
        let (out_reg, src_reg) = (w & 31, (w >> 5) & 31);
        if out_reg == 31 || src_reg == 31 || targets.contains(&((idx as i64) * 4)) {
            continue;
        }
        let nxt = words[idx + 1];
        if (nxt & 0xfef8_0000) != 0x3600_0000 {
            continue;
        }
        let nxt_tgt = ((idx + 1) as i64) * 4 + signed(((nxt >> 5) & 0x3fff) as i64, 14) * 4;
        if !(fn_start <= nxt_tgt && nxt_tgt < fn_end) {
            continue;
        }
        let (mut saw_tst, mut saw_ldr) = (false, false);
        for k in (lo.max(idx.saturating_sub(4))..idx).rev() {
            let wk = words[k];
            if (wk & 0x7c00_0000) == 0x1400_0000
                || (wk & 0xfe00_0000) == 0x5400_0000
                || (wk & 0x7e00_0000) == 0x3400_0000
            {
                break;
            }
            if !saw_tst && (wk & 0xffff_fc1f) == 0x7200_001f && ((wk >> 5) & 31) != 31 {
                saw_tst = true;
            } else if !saw_tst
                && matches!(
                    wk & 0x7f00_0000,
                    0x3100_0000
                        | 0x7100_0000
                        | 0x2b00_0000
                        | 0x6b00_0000
                        | 0x7200_0000
                        | 0x6a00_0000
                )
            {
                break;
            }
            if !saw_ldr && (wk & 0xffc0_001f) == (0xb940_0000 | src_reg) && ((wk >> 5) & 31) != 31 {
                saw_ldr = true;
            }
        }
        if !(saw_tst && saw_ldr) {
            continue;
        }
        let mut feeds_all = true;
        let mov_w0_out = 0x2a00_03e0 | (out_reg << 16);
        for &ca in call_addrs {
            let cidx = (ca / 4) as usize;
            let mut fed = false;
            for k in (lo.max(cidx.saturating_sub(4))..cidx).rev() {
                let wk = words[k];
                if wk == mov_w0_out {
                    fed = true;
                    break;
                }
                if (wk & 0x7c00_0000) == 0x1400_0000
                    || (wk & 0xfe00_0000) == 0x5400_0000
                    || (wk & 0x7e00_0000) == 0x3400_0000
                {
                    break;
                }
                if (wk & 0x1f) == 0
                    && matches!(wk & 0x3b00_0000, 0x1100_0000 | 0x2a00_0000 | 0x3900_0000)
                {
                    break;
                }
            }
            if !fed {
                feeds_all = false;
                break;
            }
        }
        if feeds_all {
            hits.push(((idx as i64) * 4 - fn_start, w));
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Peace Walker timing csinc site in {fn_start:#x}, found {}",
            hits.len()
        )));
    }
    let (delta, orig) = hits[0];
    let patched = orig & !0x400;
    Ok(vec![(
        fn_start,
        vec![(
            delta,
            le_hex(orig),
            le_hex(patched),
            "select one VBlank for ordinary game frames".into(),
        )],
    )])
}

// ============================================================================
// 3. monolith_region.py: locate_compact_region_and_arena
// ============================================================================

pub(super) fn locate_compact_region_and_arena(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let (img, text_end) = (module.image, module.text_end);
    let mut reg_sig = [0u8; 12];
    reg_sig[0..4].copy_from_slice(&0xd2c0_01e0u32.to_le_bytes());
    reg_sig[4..8].copy_from_slice(&0x5280_0021u32.to_le_bytes());
    reg_sig[8..12].copy_from_slice(&0x2a1f_03e2u32.to_le_bytes());
    let regions: Vec<i64> = module
        .functions
        .iter()
        .filter_map(|(&s, &e)| {
            (e - s == 0x10 && s + 0x10 <= text_end && img[s as usize..s as usize + 12] == reg_sig)
                .then_some(s)
        })
        .collect();
    if regions.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Monolith 60 GB region setter, found {}",
            regions.len()
        )));
    }
    let region_fn = regions[0];

    let mut sub_hits = Vec::new();
    for (&s, &e) in &module.functions {
        if e - s < 8 {
            continue;
        }
        let n = ((e - s) / 4) as usize;
        let words: Vec<u32> = (0..n).map(|i| rd32(img, s as usize + i * 4)).collect();
        for i in 0..n.saturating_sub(1) {
            let w0 = words[i];
            if (w0 & 0xffff_ffe0) != 0xb25f_7be0 {
                continue;
            }
            let reg = w0 & 0x1f;
            if ((i + 1)..(i + 4).min(n)).any(|j| words[j] == (0xf2bf_ffc0 | reg)) {
                sub_hits.push((s, e, reg));
                break;
            }
        }
    }
    if sub_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Monolith first-arena bump allocator, found {}",
            sub_hits.len()
        )));
    }
    let (arena_fn, arena_end, sub_reg) = sub_hits[0];

    let patterns = [
        (
            0xb240_83e9u32,
            "e98340b2".to_string(),
            "e9ff9fd2".to_string(),
            "first arena bump size, low part: mov x9,#0xffff",
        ),
        (
            0xf2a0_0049u32,
            "4900a0f2".to_string(),
            "4900a4f2".to_string(),
            "first arena bump size: 512 MB + 128 KB + 64 KB - 1",
        ),
        (
            0xb25f_7be0 | sub_reg,
            le_hex(0xb25f_7be0 | sub_reg),
            le_hex(0xb261_83e0 | sub_reg),
            "first arena subtraction, sign extension",
        ),
        (
            0xf2bf_ffc0 | sub_reg,
            le_hex(0xf2bf_ffc0 | sub_reg),
            le_hex(0xf2bb_ffc0 | sub_reg),
            "first arena subtraction: -(512 MB + 128 KB)",
        ),
        (
            0xf2c0_0028u32,
            "2800c0f2".to_string(),
            "4800a4f2".to_string(),
            "first arena stored capacity: 512 MB + 128 KB",
        ),
    ];
    let mut arena_cuts = Vec::new();
    for (old_w, old_hex, new_hex, reason) in patterns {
        let mut hits = Vec::new();
        let mut p = arena_fn;
        while p < arena_end {
            if rd32(img, p as usize) == old_w {
                hits.push(p);
            }
            p += 4;
        }
        if hits.len() != 1 {
            return Err(MatchError(format!(
                "expected 1 {old_hex} inside arena {arena_fn:#x}, found {}",
                hits.len()
            )));
        }
        arena_cuts.push((hits[0] - arena_fn, old_hex, new_hex, reason.into()));
    }

    Ok(vec![
        (
            region_fn,
            vec![(
                0,
                "e001c0d2".into(),
                "2000c0d2".into(),
                "malloc address region: 60 GB to 4 GB".into(),
            )],
        ),
        (arena_fn, arena_cuts),
    ])
}

// ============================================================================
// 4. Game locators: 01001920156C2000, 01001A5014220000, 010029B0118E8000,
//    01004AB00A260000, 0100544020572000, 010055D009F78000, 010062E01FE0C000,
//    01006A800016E000, 01006BB00C6F0000
// ============================================================================

pub(super) fn locate_dxvk_feature_predicates(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const UNSUPPORTED: &[(u32, &str)] = &[
        (0x20, "geometryShader"),
        (0x24, "tessellationShader"),
        (0x30, "logicOp"),
        (0x74, "vertexPipelineStoresAndAtomics"),
        (0x90, "shaderStorageImageWriteWithoutFormat"),
        (0xa8, "shaderCullDistance"),
        (0xe4, "variableMultisampleRate"),
        (0x100, "shaderDrawParameters"),
        (0x1e0, "transformFeedback"),
    ];
    let img = module.image;
    let mut hits = Vec::new();
    for (&start, &end) in &module.functions {
        if end - start < 0x300 {
            continue;
        }
        let mut by_off: HashMap<u32, Vec<(i64, u32)>> = HashMap::new();
        let mut fail_targets = HashSet::new();
        let mut p = start;
        while p < end - 16 {
            let pu = p as usize;
            let (w0, w1, w2, w3) = (
                rd32(img, pu),
                rd32(img, pu + 4),
                rd32(img, pu + 8),
                rd32(img, pu + 12),
            );
            if (w0 & 0xffc0_03ff) == 0xb940_0008
                && w1 == 0x3500_0068
                && (w2 & 0xffc0_03ff) == 0xb940_0028
                && (w3 & 0xff00_001f) == 0x3500_0008
            {
                let tgt = p + 12 + signed(((w3 >> 5) & 0x7ffff) as i64, 19) * 4;
                if start <= tgt && tgt < end {
                    fail_targets.insert(tgt);
                    let off = ((w2 >> 10) & 0xfff) * 4;
                    by_off.entry(off).or_default().push((p + 12, w3));
                }
            }
            p += 4;
        }
        if by_off.len() >= 50
            && fail_targets.len() == 1
            && by_off.contains_key(&0x14)
            && by_off.contains_key(&0x18)
            && UNSUPPORTED
                .iter()
                .all(|(off, _)| by_off.get(off).is_some_and(|v| v.len() == 1))
        {
            let cuts = UNSUPPORTED
                .iter()
                .map(|&(off, name)| {
                    let (at, w3) = by_off[&off][0];
                    (
                        at - start,
                        le_hex(w3),
                        "1f2003d5".into(),
                        format!("DXVK feature check: {name}"),
                    )
                })
                .collect();
            hits.push((start, cuts));
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 DXVK feature predicate table, found {}",
            hits.len()
        )));
    }
    Ok(hits)
}

pub(super) fn locate_boot_sysload_hold(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const WHY: &str = "Atelier Lydie & Suelle DX boot system-load banner deadlock";
    let img = module.image;
    let starts = sorted_starts(module);
    let mut matches = Vec::new();
    for pc in scan_words(img, module.text_end, &[0x710f_9c1f]) {
        let Some((fn_start, fn_end)) = fn_bounds(&starts, &module.functions, pc) else {
            continue;
        };
        if pc + 52 > fn_end {
            continue;
        }
        let u = (pc + 4) as usize;
        let w = [
            rd32(img, u),
            rd32(img, u + 4),
            rd32(img, u + 8),
            rd32(img, u + 12),
            rd32(img, u + 16),
            rd32(img, u + 20),
            rd32(img, u + 24),
            rd32(img, u + 28),
            rd32(img, u + 32),
            rd32(img, u + 36),
            rd32(img, u + 40),
            rd32(img, u + 44),
        ];
        if (w[0] & 0xff00_001f) != 0x5400_0001 {
            continue;
        }
        if (w[1] & 0xffc0_0000) != 0xbd40_0000 {
            continue;
        }
        let (s_a, x_b) = (w[1] & 31, (w[1] >> 5) & 31);
        if (w[2] & 0xffff_ffe0) != 0x1e2e_1000 {
            continue;
        }
        let s_c = w[2] & 31;
        if w[3] != (0x1e20_2000 | (s_c << 16) | (s_a << 5)) {
            continue;
        }
        if w[4] != 0x5400_00a5 {
            continue;
        }
        if (w[5] & 0x9f00_0000) != 0x9000_0000 {
            continue;
        }
        let x_g = w[5] & 31;
        if (w[6] & 0xffc0_03ff) != (0xf940_0000 | (x_g << 5) | x_g) {
            continue;
        }
        if w[7] != (0x3940_0000 | (x_g << 5) | x_g) {
            continue;
        }
        if (w[8] & 0xff00_001f) != (0x3500_0000 | x_g) {
            continue;
        }
        if (w[9] & 0xffc0_03ff) != (0xf940_0000 | (x_b << 5)) {
            continue;
        }
        if !matches!(w[10] & 0xffff_ffe0, 0x3200_07e0 | 0x5280_0060) {
            continue;
        }
        let w_s = w[10] & 31;
        if (w[11] & 0xffc0_03ff) != (0xb900_0000 | (x_b << 5) | w_s) {
            continue;
        }
        matches.push((
            fn_start,
            vec![(
                pc + 36 - fn_start,
                le_hex(w[8]),
                "1f2003d5".into(),
                WHY.into(),
            )],
        ));
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 boot system-load banner wait, found {}",
            matches.len()
        )));
    }
    Ok(matches)
}

pub(super) fn locate_frame_limiter_spin(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let callers = module.callers("_ZN2nn2os13GetSystemTickEv");
    let img = module.image;
    let mut matches = Vec::new();
    for (start, call_offs) in callers {
        let end = module.functions[&start];
        for rel in call_offs {
            let bl = start + rel;
            if bl + 0x20 > end {
                continue;
            }
            let bu = bl as usize;
            let (w1, w2, w3, w4, w5, w6, w7) = (
                rd32(img, bu + 4),
                rd32(img, bu + 8),
                rd32(img, bu + 12),
                rd32(img, bu + 16),
                rd32(img, bu + 20),
                rd32(img, bu + 24),
                rd32(img, bu + 28),
            );
            if (w7 & 0xff00_001f) != 0x5400_000c {
                continue;
            }
            let disp = signed(((w7 >> 5) & 0x7ffff) as i64, 19) * 4;
            if bl + 7 * 4 + disp != bl {
                continue;
            }
            if (w1 & 0xffc0_0000) != 0xa940_0000 || ((w1 >> 15) & 0x7f) != 1 {
                continue;
            }
            if (w2 & 0xffc0_0000) != 0xf940_0000 || ((w2 >> 10) & 0xfff) * 8 != 0x20 {
                continue;
            }
            if (w3 & 0xffe0_fc00) != 0x8b00_0000 || ((w3 >> 16) & 0x1f) != 0 {
                continue;
            }
            if (w4 & 0xff20_0000) != 0xcb00_0000 || (w5 & 0xff20_0000) != 0x8b00_0000 {
                continue;
            }
            if (w6 & 0xffe0_001f) != 0xeb00_001f {
                continue;
            }
            matches.push((
                start,
                vec![(
                    rel + 7 * 4,
                    le_hex(w7),
                    "1f2003d5".into(),
                    "frame limiter spin: b.gt GetSystemTick → nop (the host paces the frames)"
                        .into(),
                )],
            ));
        }
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 GetSystemTick spin limiter, found {}",
            matches.len()
        )));
    }
    Ok(matches)
}

pub(super) fn locate_frame_limiter_target(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let tick_callers: HashSet<i64> = module
        .callers("_ZN2nn2os13GetSystemTickEv")
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    let img = module.image;
    let mut hits = Vec::new();
    for (&start, &end) in &module.functions {
        let mut p = start;
        while p < end - 16 {
            let pu = p as usize;
            let (w0, w1, w2) = (rd32(img, pu), rd32(img, pu + 4), rd32(img, pu + 8));
            if w0 == 0x321f_0fe1 && w1 == 0xaa13_03e0 && (w2 & 0xfc00_0000) == 0x9400_0000 {
                let tgt = p + 8 + signed((w2 & 0x3ff_ffff) as i64, 26) * 4;
                if tick_callers.contains(&tgt) {
                    let mut q = p + 12;
                    let q_end = (p + 28).min(end);
                    let mut has_ldr = false;
                    while q < q_end {
                        if rd32(img, q as usize) == 0xf940_1660 {
                            has_ldr = true;
                            break;
                        }
                        q += 4;
                    }
                    if has_ldr {
                        hits.push((start, p - start));
                    }
                }
            }
            p += 4;
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Dark Souls frame limiter target site, found {}",
            hits.len()
        )));
    }
    let (start, delta) = hits[0];
    Ok(vec![(
        start,
        vec![(
            delta,
            "e10f1f32".into(),
            "81078052".into(),
            "frame limiter target: mov w1,#30 → mov w1,#60 (sleeps out 1000 / fps ms since the last frame)".into(),
        )],
    )])
}

pub(super) fn locate_frame_update_step(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let step_fn = module.locate(
        0x3c,
        &["6fd7b8a95d7eeb80652e4b64e84e8f57dd43b4dcbeae6e26ec37af1c83ea5c7e"],
    )?;
    let img = module.image;
    let mut callers = Vec::new();
    for (&start, &end) in &module.functions {
        let mut p = start;
        while p < end {
            let w = rd32(img, p as usize);
            if bl_target(w, p) == Some(step_fn) {
                callers.push((start, p));
            }
            p += 4;
        }
    }
    if callers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 caller of fixed-step function {step_fn:#x}, found {}",
            callers.len()
        )));
    }
    let (start, bl_at) = callers[0];
    if bl_at - start < 12 {
        return Err(MatchError(format!(
            "caller at {start:#x} too short before bl"
        )));
    }
    let base = (bl_at - 12) as usize;
    let (adrp_w, ldr_w, fmov_w) = (rd32(img, base), rd32(img, base + 4), rd32(img, base + 8));
    if (adrp_w & 0x9f00_001f) != 0x9000_0008
        || (ldr_w & 0xffc0_03ff) != 0xbd40_0108
        || fmov_w != 0x4ea8_1d00
    {
        return Err(MatchError(format!(
            "unexpected fixed-step load sequence at {:#x}",
            bl_at - 12
        )));
    }
    let page = adrp_page(adrp_w, bl_at - 12).unwrap();
    let off30 = (((ldr_w >> 10) & 0xfff) as i64) * 4;
    if word_at(img, page + off30)? != 0x3d08_8889 {
        return Err(MatchError(format!(
            "constant at {:#x} is not 1/30f",
            page + off30
        )));
    }
    let mut c60 = Vec::new();
    let mut p = page;
    let hi = (page + 0x1000).min(img.len() as i64 - 4);
    while p < hi {
        if rd32(img, p as usize) == 0x3c88_8889 {
            c60.push(p);
        }
        p += 4;
    }
    if c60.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 1/60f constant on page {page:#x}, found {}",
            c60.len()
        )));
    }
    let new_ldr = 0xbd40_0108 | (((((c60[0] - page) / 4) as u32) & 0xfff) << 10);
    Ok(vec![(
        start,
        vec![(
            bl_at - 8 - start,
            le_hex(ldr_w),
            le_hex(new_ldr),
            "frame update step: ldr s8 (1/30) → ldr s8 (1/60)".into(),
        )],
    )])
}

pub(super) fn locate_native_interval(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const WHY: &str = "Atelier Yumia native 60 Hz interval";
    let img = module.image;
    let starts = sorted_starts(module);
    let mut matches = Vec::new();

    for idx in 1..starts.len() {
        let fn_start = starts[idx];
        let prev_start = starts[idx - 1];
        if module.functions[&fn_start] - fn_start != 24 {
            continue;
        }
        if module.functions[&prev_start] - prev_start != 12 || prev_start + 12 != fn_start {
            continue;
        }
        let pu = prev_start as usize;
        let (pw0, pw1, pw2) = (rd32(img, pu), rd32(img, pu + 4), rd32(img, pu + 8));
        if (pw0 & 0xffc0_03e0) != 0xb940_0000 || pw2 != 0xd65f_03c0 {
            continue;
        }
        let rr = pw0 & 31;
        if rr == 31 || pw1 != (0xb900_0020 | rr) {
            continue;
        }
        let ref_off = ((pw0 >> 10) & 0xfff) * 4;

        let fu = fn_start as usize;
        let (w0, w1, w2, w3, w4, w5) = (
            rd32(img, fu),
            rd32(img, fu + 4),
            rd32(img, fu + 8),
            rd32(img, fu + 12),
            rd32(img, fu + 16),
            rd32(img, fu + 20),
        );
        if w5 != 0xd65f_03c0 || (w0 & 0xffc0_03e0) != 0x3940_0000 {
            continue;
        }
        let flag_reg = w0 & 31;
        let flag_off = (w0 >> 10) & 0xfff;
        if flag_reg == 31 {
            continue;
        }
        let want_cmp = 0x7100_001f | (flag_reg << 5);
        let (w_cmp, w_ldr) = if w1 == want_cmp && (w2 & 0xffc0_03e0) == 0xb940_0000 {
            (w1, w2)
        } else if w2 == want_cmp && (w1 & 0xffc0_03e0) == 0xb940_0000 {
            (w2, w1)
        } else {
            continue;
        };
        let iv_reg = w_ldr & 31;
        let iv_off = ((w_ldr >> 10) & 0xfff) * 4;
        if iv_reg == flag_reg || iv_reg == 31 {
            continue;
        }
        if iv_off != ref_off + 4 || !(iv_off < flag_off && flag_off <= iv_off + 0x40) {
            continue;
        }
        let out_reg = w3 & 31;
        if out_reg == 31 {
            continue;
        }
        let want_csel_eq = 0x1a80_03e0 | (iv_reg << 16) | out_reg;
        let want_csel_ne = 0x1a9f_1000 | (iv_reg << 5) | out_reg;
        if (w3 != want_csel_eq && w3 != want_csel_ne) || w4 != (0xb900_0020 | out_reg) {
            continue;
        }
        let old_hex = pack_words(&[w1, w2]);
        let new_hex = pack_words(&[
            w_ldr,
            0x7100_081f | (iv_reg << 5),
            0x1a9f_1400 | (iv_reg << 5) | iv_reg,
            w_cmp,
        ]);
        matches.push((fn_start, vec![(4, old_hex, new_hex, WHY.into())]));
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Atelier Yumia interval reader, found {}",
            matches.len()
        )));
    }
    Ok(matches)
}

pub(super) fn locate_table_readers(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    fn rodata_unique_table(module: &Image, sig: &[u8], label: &str) -> Res<i64> {
        let img = module.image;
        let mut hits = Vec::new();
        let mut off = module.text_end as usize;
        let end = img.len().saturating_sub(sig.len());
        while off <= end {
            if &img[off..off + sig.len()] == sig {
                hits.push(off as i64);
            }
            off += 4;
        }
        if hits.len() != 1 {
            return Err(MatchError(format!(
                "expected 1 {label} table in rodata, found {}",
                hits.len()
            )));
        }
        let target = hits[0] as u64;
        let mut pos = module.text_end as usize;
        while pos + 8 <= img.len() {
            if rd64(img, pos) == target {
                return Err(MatchError(format!(
                    "unexpected direct pointer to {label} table at {pos:#x}"
                )));
            }
            pos += 8;
        }
        Ok(hits[0])
    }

    let mut t_int_sig = [0u8; 24];
    for (i, &v) in [2u32, 1, 2, 2, 1, 2].iter().enumerate() {
        t_int_sig[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut t_flt_sig = [0u8; 24];
    for (i, &v) in [2.0f32, 1.0, 2.0, 2.0, 1.0, 2.0].iter().enumerate() {
        t_flt_sig[i * 4..i * 4 + 4].copy_from_slice(&v.to_bits().to_le_bytes());
    }
    let t_int = rodata_unique_table(module, &t_int_sig, "t_int")?;
    let t_flt = rodata_unique_table(module, &t_flt_sig, "t_flt")?;

    let img = module.image;
    let starts = sorted_starts(module);
    let mut by_fn: BTreeMap<i64, Vec<RawCut>> = BTreeMap::new();
    let (mut seen_int, mut seen_flt) = (0usize, 0usize);
    let limit = (module.text_end as usize).min(img.len()).saturating_sub(8);
    let mut off = 0usize;
    while off < limit {
        let w0 = rd32(img, off);
        if (w0 & 0x9f00_0000) == 0x9000_0000
            && let Some(tgt) = adrp_add_target(img, off as i64)
        {
            for (taddr, is_int) in [(t_int, true), (t_flt, false)] {
                if !(taddr <= tgt && tgt < taddr + 24) {
                    continue;
                }
                let kind = if is_int { "int" } else { "flt" };
                if tgt != taddr {
                    return Err(MatchError(format!(
                        "unexpected interior reference {tgt:#x} into {kind} table at {off:#x}"
                    )));
                }
                if is_int {
                    seen_int += 1;
                } else {
                    seen_flt += 1;
                }
                let rd_base = rd32(img, off + 4) & 0x1f;
                let ldr_off = (off + 8) as i64;
                let ldr_w = rd32(img, off + 8);
                let Some(fn_start) = enclosing_fn(&starts, &module.functions, ldr_off) else {
                    return Err(MatchError(format!(
                        "{kind} table reader at {ldr_off:#x} has no unique FDE"
                    )));
                };
                let (new_w, why) = if is_int {
                    if (ldr_w & 0xffe0_fc00) != 0xb860_7800 || ((ldr_w >> 5) & 0x1f) != rd_base {
                        return Err(MatchError(format!(
                            "unexpected int table load {ldr_w:#08x} at {ldr_off:#x}"
                        )));
                    }
                    let rt = ldr_w & 0x1f;
                    if rt == rd_base {
                        return Err(MatchError(format!(
                            "int table load overwrites base register at {ldr_off:#x}"
                        )));
                    }
                    (
                        0x3200_03e0 | rt,
                        format!("per-render-mode present interval read → mov w{rt}, #1"),
                    )
                } else {
                    if (ldr_w & 0xffe0_fc00) != 0xbc60_7800 || ((ldr_w >> 5) & 0x1f) != rd_base {
                        return Err(MatchError(format!(
                            "unexpected float table load {ldr_w:#08x} at {ldr_off:#x}"
                        )));
                    }
                    let rt = ldr_w & 0x1f;
                    (
                        0x1e2e_1000 | rt,
                        format!("per-render-mode interval float read → fmov s{rt}, #1.0"),
                    )
                };
                by_fn.entry(fn_start).or_default().push((
                    ldr_off - fn_start,
                    le_hex(ldr_w),
                    le_hex(new_w),
                    why,
                ));
            }
        }
        off += 4;
    }
    if seen_int == 0 || seen_flt == 0 {
        return Err(MatchError(format!(
            "missing KTGL interval table readers: int={seen_int}, flt={seen_flt}"
        )));
    }
    Ok(by_fn.into_iter().collect())
}

// ---------- 010062E01FE0C000 (Digimon Story Time Stranger) ----------

fn direct_bl_callers(
    module: &Image,
    words: &[u32],
    targets: &HashSet<i64>,
) -> BTreeMap<i64, Vec<usize>> {
    let mut out: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    if targets.is_empty() {
        return out;
    }
    for (&start, &end) in &module.functions {
        let base_i = (start / 4) as usize;
        for i in base_i..(end / 4) as usize {
            let w = words[i];
            if let Some(tgt) = bl_target(w, (i as i64) * 4)
                && targets.contains(&tgt)
            {
                out.entry(start).or_default().push(i - base_i);
            }
        }
    }
    out
}

fn import_targets(module: &mut Image, sym: &str) -> HashSet<i64> {
    let mut plts = HashSet::new();
    for (start, offsets) in module.callers(sym) {
        for off in offsets {
            let pc = start + off;
            let w = rd32(module.image, pc as usize);
            if let Some(tgt) = bl_target(w, pc) {
                plts.insert(tgt);
            }
        }
    }
    let mut thunks = HashSet::new();
    let single_word_fns: Vec<i64> = module
        .functions
        .iter()
        .filter_map(|(&s, &e)| (e - s == 4).then_some(s))
        .collect();
    for start in single_word_fns {
        let w = rd32(module.image, start as usize);
        if let Some(tgt) = b_target(w, start)
            && module.plt_import(tgt).as_deref() == Some(sym)
        {
            plts.insert(tgt);
            thunks.insert(start);
        }
    }
    plts.extend(thunks);
    plts
}

pub(super) fn locate_rate_startup(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let img = module.image;
    let text_end = (module.text_end as usize).min(img.len());
    let starts = sorted_starts(module);
    let words = text_words_vec(img, module.text_end);

    let mut inner_cands = BTreeSet::new();
    let mut pos = 0usize;
    while let Some(hit) = find_bytes(img, b"\x90\x90\x52", pos, text_end) {
        pos = hit + 1;
        if hit % 4 != 1 {
            continue;
        }
        let at = (hit - 1) as i64;
        let w = rd32(img, at as usize);
        if (w & 0xffff_ffe0) != 0x5290_9000 {
            continue;
        }
        if let Some(fn_start) = enclosing_fn(&starts, &module.functions, at) {
            inner_cands.insert(fn_start);
        }
    }

    let mut inner_hits = Vec::new();
    for fn_start in inner_cands {
        let fn_end = module.functions[&fn_start];
        if fn_end - fn_start > 0x80 {
            continue;
        }
        let ws = &words[(fn_start / 4) as usize..(fn_end / 4) as usize];
        let mut mov_reg = None;
        for i in 0..ws.len().saturating_sub(1) {
            if (ws[i] & 0xffff_ffe0) == 0x5290_9000
                && (ws[i + 1] & 0xffff_ffe0) == 0x72a0_03c0
                && (ws[i] & 31) == (ws[i + 1] & 31)
            {
                mov_reg = Some(ws[i] & 31);
                break;
            }
        }
        let Some(mov_reg) = mov_reg else {
            continue;
        };
        let want_sdiv = 0x1ac0_0c00 | (mov_reg << 5) | mov_reg;
        let want_add1 = 0x1100_0400 | (mov_reg << 5) | mov_reg;
        let want_asr1 = 0x1301_7c00 | (mov_reg << 5) | mov_reg;
        let has_tail_b = b_target(*ws.last().unwrap(), fn_end - 4).is_some();
        if ws.contains(&want_sdiv)
            && ws.contains(&0x7100_f41f)
            && ws.contains(&0x1a9f_a7e0)
            && ws.contains(&want_add1)
            && ws.contains(&want_asr1)
            && has_tail_b
        {
            inner_hits.push(fn_start);
        }
    }
    if inner_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 MVGL frame-budget setter, found {}",
            inner_hits.len()
        )));
    }
    let inner_fn = inner_hits[0];

    let outer_callers = direct_bl_callers(module, &words, &HashSet::from([inner_fn]));
    let mut outer_hits = Vec::new();
    for (fn_start, call_idxs) in outer_callers {
        if call_idxs.len() != 1 {
            continue;
        }
        let fn_end = module.functions[&fn_start];
        let ws = &words[(fn_start / 4) as usize..(fn_end / 4) as usize];
        let ci = call_idxs[0];
        let stores_w0 = ws[..ci].iter().any(|&w| (w & 0xffc0_001f) == 0xb900_0000);
        let saves_w1: Vec<u32> = ws[..ci]
            .iter()
            .filter_map(|&w| ((w & 0xffff_ffe0) == 0x2a01_03e0).then_some(w & 31))
            .collect();
        let stores_flag = ws[ci + 1..]
            .iter()
            .any(|&w| (w & 0xffc0_0000) == 0x3900_0000 && saves_w1.contains(&(w & 31)));
        if stores_w0 && !saves_w1.is_empty() && stores_flag {
            outer_hits.push(fn_start);
        }
    }
    if outer_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 MVGL rate setter wrapper, found {}",
            outer_hits.len()
        )));
    }
    let outer_fn = outer_hits[0];

    let rate_callers = direct_bl_callers(module, &words, &HashSet::from([outer_fn]));
    let mut sites = Vec::new();
    for (fn_start, call_idxs) in rate_callers {
        let fn_end = module.functions[&fn_start];
        let ws = &words[(fn_start / 4) as usize..(fn_end / 4) as usize];
        let targets = module.function(fn_start, Vec::new()).branch_targets();
        let mut fn_hits = Vec::new();
        for ci in call_idxs {
            let mut mov30_i = None;
            let mut saw_w1_zero = false;
            for k in (ci.saturating_sub(4)..ci).rev() {
                if targets.contains(&(fn_start + ((k + 1) as i64) * 4)) {
                    break;
                }
                let u = ws[k];
                if relative(u).is_some() || (u & 0xfc00_0000) == 0x9400_0000 || u == 0xd65f_03c0 {
                    break;
                }
                if u == 0x5280_03c0 {
                    mov30_i = Some(k);
                } else if u == 0x2a1f_03e1 {
                    saw_w1_zero = true;
                } else if (u & 0x1f) == 0 && (u & 0x9f00_0000) != 0x9000_0000 && mov30_i.is_none() {
                    break;
                }
            }
            if let Some(m) = mov30_i
                && saw_w1_zero
            {
                fn_hits.push((m * 4) as i64);
            }
        }
        if fn_hits.len() > 1 {
            return Err(MatchError(format!(
                "ambiguous 30 fps rate calls in {fn_start:#x}"
            )));
        }
        if fn_hits.len() == 1 {
            sites.push((fn_start, fn_hits[0]));
        }
    }
    if sites.len() != 2 {
        return Err(MatchError(format!(
            "expected 2 Time Stranger 30 fps startup callers, found {}",
            sites.len()
        )));
    }
    let reasons = [
        "Startup frame rate 30 to 60",
        "Post-initialization frame rate 30 to 60",
    ];
    Ok(sites
        .into_iter()
        .zip(reasons)
        .map(|((fn_start, delta), reason)| {
            (
                fn_start,
                vec![(delta, "c0038052".into(), "80078052".into(), reason.into())],
            )
        })
        .collect())
}

fn match_pose_enqueue(
    fn_: &Function,
    lock_targets: &HashSet<i64>,
    unlock_targets: &HashSet<i64>,
) -> Res<Option<Vec<RawCut>>> {
    let ws = &fn_.words;
    let fn_start = fn_.start;
    let targets = fn_.branch_targets();
    let n = ws.len();
    let mut hits = Vec::new();

    for (i, &w) in ws.iter().enumerate() {
        if (w & 0xffe0_ffff) != 0xaa00_03e0 || i + 10 >= n {
            continue;
        }
        let mu_reg = (w >> 16) & 31;
        if !(19..=28).contains(&mu_reg) {
            continue;
        }
        let Some(unlock_tgt) = bl_target(ws[i + 1], fn_start + ((i + 1) as i64) * 4) else {
            continue;
        };
        if !unlock_targets.contains(&unlock_tgt) {
            continue;
        }
        if targets.contains(&(fn_start + ((i + 1) as i64) * 4))
            || targets.contains(&(fn_start + ((i + 2) as i64) * 4))
        {
            continue;
        }
        let held_before = (0..i.saturating_sub(1)).any(|k| {
            ws[k] == w
                && bl_target(ws[k + 1], fn_start + ((k + 1) as i64) * 4)
                    .is_some_and(|t| lock_targets.contains(&t))
        });
        if !held_before {
            continue;
        }

        let (mut bge_i, mut set_state_i) = (None, None);
        let (mut saw_lsr3, mut saw_cmp8) = (false, false);
        for j in (i + 2)..(i + 12).min(n) {
            if targets.contains(&(fn_start + (j as i64) * 4)) {
                break;
            }
            let u = ws[j];
            if (u & 0xffff_fc00) == 0xd343_fc00 {
                saw_lsr3 = true;
            } else if (u & 0xffff_fc1f) == 0x7100_201f {
                saw_cmp8 = true;
            } else if saw_lsr3 && saw_cmp8 && (u & 0xff00_001f) == 0x5400_000a {
                if let Some((_, disp)) = relative(u) {
                    let tgt_i = (j as i64) + disp / 4;
                    if (j as i64) + 2 < tgt_i && tgt_i < n as i64 {
                        bge_i = Some(j);
                        set_state_i = Some(tgt_i as usize);
                    }
                }
                break;
            } else if relative(u).is_some() || (u & 0xfc00_0000) == 0x9400_0000 || u == 0xd65f_03c0
            {
                break;
            }
        }
        let (Some(bge_i), Some(set_state_i)) = (bge_i, set_state_i) else {
            continue;
        };

        let cut2_i = bge_i + 1;
        let ret_i = set_state_i - 1;
        if ws[ret_i] != 0xd65f_03c0 || ret_i <= cut2_i {
            continue;
        }
        if (cut2_i..=ret_i).any(|k| targets.contains(&(fn_start + (k as i64) * 4))) {
            continue;
        }
        let early_restores = &ws[cut2_i..ret_i];

        if set_state_i + 3 >= n {
            continue;
        }
        let (m1, stlr_w, mov_mu, bl_lock) = (
            ws[set_state_i],
            ws[set_state_i + 1],
            ws[set_state_i + 2],
            ws[set_state_i + 3],
        );
        if (m1 & 0xffff_ffe0) != 0x5280_0020 {
            continue;
        }
        let wt = m1 & 31;
        if (stlr_w & 0xffff_fc1f) != (0x889f_fc00 | wt) {
            continue;
        }
        if mov_mu != w
            || !bl_target(bl_lock, fn_start + ((set_state_i + 3) as i64) * 4)
                .is_some_and(|t| lock_targets.contains(&t))
        {
            continue;
        }
        let cut3_i = set_state_i + 2;
        if targets.contains(&(fn_start + ((cut3_i + 1) as i64) * 4))
            || targets.contains(&(fn_start + ((cut3_i + 2) as i64) * 4))
        {
            continue;
        }

        let rlen = early_restores.len();
        let mut epi_hits = Vec::new();
        for k in (cut3_i + 2)..n.saturating_sub(rlen + 1) {
            if ws[k] == w
                && &ws[k + 1..k + 1 + rlen] == early_restores
                && b_target(ws[k + 1 + rlen], fn_start + ((k + 1 + rlen) as i64) * 4)
                    == Some(unlock_tgt)
            {
                epi_hits.push(k);
            }
        }
        if epi_hits.len() != 1 {
            continue;
        }
        let unlock_epi_i = epi_hits[0];

        hits.push(vec![
            (
                (i * 4) as i64,
                le_hex(ws[i]),
                le_hex(enc_b((i * 4) as i64, ((i + 2) * 4) as i64)?),
                "Keep mutex_A locked across queue2 length check".into(),
            ),
            (
                (cut2_i * 4) as i64,
                le_hex(ws[cut2_i]),
                le_hex(enc_b((cut2_i * 4) as i64, (unlock_epi_i * 4) as i64)?),
                "Unlock mutex_A before returning when queue2 < 8".into(),
            ),
            (
                (cut3_i * 4) as i64,
                le_hex(ws[cut3_i]),
                le_hex(enc_b((cut3_i * 4) as i64, ((cut3_i + 2) * 4) as i64)?),
                "Skip redundant Lock(mutex_A) while already holding it".into(),
            ),
        ]);
    }
    if hits.len() > 1 {
        return Err(MatchError(format!(
            "ambiguous PoseManager::Enqueue lock sites in {fn_start:#x}"
        )));
    }
    Ok(hits.pop())
}

fn match_pose_worker_run(
    fn_: &Function,
    unlock_targets: &HashSet<i64>,
    std_lock: &HashSet<i64>,
    std_unlock: &HashSet<i64>,
    std_notify: &HashSet<i64>,
) -> Res<Option<Vec<RawCut>>> {
    let ws = &fn_.words;
    let fn_start = fn_.start;
    let targets = fn_.branch_targets();
    let n = ws.len();
    let mut hits = Vec::new();

    for (i, &w) in ws.iter().enumerate() {
        if (w & 0xffff_fc1f) != 0x889f_fc1f || i < 5 || i + 8 >= n {
            continue;
        }
        let (cmp3, bne) = (ws[i - 2], ws[i - 1]);
        if (cmp3 & 0xffff_fc1f) != 0xf100_0c1f || (bne & 0xff00_001f) != 0x5400_0001 {
            continue;
        }
        let Some((_, disp)) = relative(bne) else {
            continue;
        };
        let unlock_mu_i_s = ((i - 1) as i64) + disp / 4;
        if !((i as i64) + 6 < unlock_mu_i_s && unlock_mu_i_s < (n as i64) - 2) {
            continue;
        }
        let unlock_mu_i = unlock_mu_i_s as usize;

        let mut has_pending_check = false;
        for k in i.saturating_sub(6)..(i - 2) {
            if (ws[k] & 0xffff_fc00) == 0x88df_fc00
                && (ws[k + 1] & 0xff00_001f) == (0x3500_0000 | (ws[k] & 31))
                && let Some((_, cdisp)) = relative(ws[k + 1])
                && ((k + 1) as i64) + cdisp / 4 == unlock_mu_i_s
            {
                has_pending_check = true;
                break;
            }
        }
        if !has_pending_check {
            continue;
        }

        let cut4_i = i + 1;
        let Some(unlock_tgt) = bl_target(ws[cut4_i + 1], fn_start + ((cut4_i + 1) as i64) * 4)
        else {
            continue;
        };
        if !unlock_targets.contains(&unlock_tgt) {
            continue;
        }
        if targets.contains(&(fn_start + ((cut4_i + 1) as i64) * 4))
            || targets.contains(&(fn_start + ((cut4_i + 2) as i64) * 4))
        {
            continue;
        }
        if ws[unlock_mu_i] != ws[cut4_i] {
            continue;
        }
        if bl_target(
            ws[unlock_mu_i + 1],
            fn_start + ((unlock_mu_i + 1) as i64) * 4,
        ) != Some(unlock_tgt)
        {
            continue;
        }
        if targets.contains(&(fn_start + ((unlock_mu_i + 1) as i64) * 4)) {
            continue;
        }

        let cut5_i = unlock_mu_i - 1;
        if b_target(ws[cut5_i], fn_start + (cut5_i as i64) * 4)
            != Some(fn_start + ((unlock_mu_i + 2) as i64) * 4)
        {
            continue;
        }
        if targets.contains(&(fn_start + (cut5_i as i64) * 4)) {
            continue;
        }
        let mid = &ws[cut4_i + 2..cut5_i];
        let mid_calls: Vec<i64> = mid
            .iter()
            .enumerate()
            .filter_map(|(k, &u)| bl_target(u, fn_start + ((cut4_i + 2 + k) as i64) * 4))
            .collect();
        let saw_lock = mid_calls.iter().any(|t| std_lock.contains(t));
        let saw_notify = mid_calls.iter().any(|t| std_notify.contains(t));
        let saw_unlock_last = mid_calls.last().is_some_and(|t| std_unlock.contains(t))
            && bl_target(ws[cut5_i - 1], fn_start + ((cut5_i - 1) as i64) * 4)
                .is_some_and(|t| std_unlock.contains(&t));
        let saw_ldarb = mid.iter().any(|&u| (u & 0xffff_fc00) == 0x08df_fc00);
        let saw_stlrb_z = mid.iter().any(|&u| (u & 0xffff_fc1f) == 0x089f_fc1f);
        if !(saw_lock && saw_notify && saw_unlock_last && saw_ldarb && saw_stlrb_z) {
            continue;
        }

        hits.push(vec![
            (
                (cut4_i * 4) as i64,
                le_hex(ws[cut4_i]),
                le_hex(enc_b((cut4_i * 4) as i64, ((cut4_i + 2) * 4) as i64)?),
                "Keep mutex_A locked while signalling main_cv_mu".into(),
            ),
            (
                (cut5_i * 4) as i64,
                le_hex(ws[cut5_i]),
                le_hex(NOP),
                "Unlock mutex_A after releasing main_cv_mu".into(),
            ),
        ]);
    }
    if hits.len() > 1 {
        return Err(MatchError(format!(
            "ambiguous PoseManager::WorkerRun lock sites in {fn_start:#x}"
        )));
    }
    Ok(hits.pop())
}

pub(super) fn locate_pose_manager_locks(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let img = module.image;
    let needle = b"PoseWorker%02d\0";
    let mut str_hits = Vec::new();
    let mut pos = 0usize;
    while let Some(h) = find_bytes(img, needle, pos, img.len()) {
        str_hits.push(h as i64);
        pos = h + 1;
    }
    if str_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 PoseWorker format string, found {}",
            str_hits.len()
        )));
    }
    let str_va = str_hits[0];
    let pw_refs: Vec<i64> = module
        .functions
        .iter()
        .filter_map(|(&fn_start, &fn_end)| {
            let mut at = fn_start;
            while at < fn_end - 4 {
                if adrp_add_target(img, at) == Some(str_va) {
                    return Some(fn_start);
                }
                at += 4;
            }
            None
        })
        .collect();
    if pw_refs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 PoseWorker thread-setup function, found {}",
            pw_refs.len()
        )));
    }

    let lock_targets = import_targets(module, "_ZN2nn2os9LockMutexEPNS0_9MutexTypeE");
    let unlock_targets = import_targets(module, "_ZN2nn2os11UnlockMutexEPNS0_9MutexTypeE");
    let std_lock = import_targets(module, "_ZNSt3__15mutex4lockEv");
    let std_unlock = import_targets(module, "_ZNSt3__15mutex6unlockEv");
    let std_notify = import_targets(module, "_ZNSt3__118condition_variable10notify_oneEv");
    if lock_targets.is_empty()
        || unlock_targets.is_empty()
        || std_lock.is_empty()
        || std_unlock.is_empty()
        || std_notify.is_empty()
    {
        return Err(MatchError(
            "missing required mutex/condition_variable imports for PoseManager".into(),
        ));
    }

    let words = text_words_vec(module.image, module.text_end);
    let lock_callers = direct_bl_callers(module, &words, &lock_targets);
    let unlock_callers = direct_bl_callers(module, &words, &unlock_targets);
    let both: Vec<i64> = lock_callers
        .keys()
        .copied()
        .filter(|s| unlock_callers.contains_key(s))
        .collect();

    let mut enqueue_hits = Vec::new();
    let mut worker_hits = Vec::new();
    for fn_start in both {
        let fn_ = module.function(fn_start, Vec::new());
        if let Some(enq) = match_pose_enqueue(&fn_, &lock_targets, &unlock_targets)? {
            enqueue_hits.push((fn_start, enq));
        }
        if let Some(wrk) =
            match_pose_worker_run(&fn_, &unlock_targets, &std_lock, &std_unlock, &std_notify)?
        {
            worker_hits.push((fn_start, wrk));
        }
    }
    if enqueue_hits.len() != 1 || worker_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 PoseManager::Enqueue and 1 WorkerRun, found {} and {}",
            enqueue_hits.len(),
            worker_hits.len()
        )));
    }
    if enqueue_hits[0].0 == worker_hits[0].0 {
        return Err(MatchError(
            "PoseManager::Enqueue and WorkerRun matched the same function".into(),
        ));
    }
    Ok(vec![enqueue_hits.remove(0), worker_hits.remove(0)])
}

pub(super) fn locate_nu_allocator_region(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let aar_callers: BTreeMap<i64, Vec<i64>> = module
        .callers("_ZN2nn2os21AllocateAddressRegionEPmm")
        .into_iter()
        .collect();
    let amp_callers: BTreeMap<i64, Vec<i64>> = module
        .callers("_ZN2nn2os19AllocateMemoryPagesEmm")
        .into_iter()
        .collect();
    let img = module.image;

    let mut init_cands = Vec::new();
    for (&s, offs) in &aar_callers {
        if !amp_callers.contains_key(&s) {
            continue;
        }
        if offs
            .iter()
            .any(|&off| off >= 4 && rd32(img, (s + off - 4) as usize) == 0xb261_13e1)
        {
            init_cands.push(s);
        }
    }
    if init_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 nu:: AllocateAddressRegion initializer, found {}",
            init_cands.len()
        )));
    }
    let init = init_cands[0];
    let init_end = module.functions[&init];

    let mut size62_hits = Vec::new();
    let mut top_lo_hits = Vec::new();
    let mut top_hi_hits = Vec::new();
    let mut start_lo_hits = Vec::new();
    let mut start_hi_hits = Vec::new();
    let mut free_lo_hits = Vec::new();
    let mut free_hi_hits = Vec::new();
    let mut p = init;
    while p < init_end {
        let w = rd32(img, p as usize);
        let r = w & 31;
        let hx = le_hex(w);
        match w & 0xffff_ffe0 {
            0xb261_13e0 => size62_hits.push((
                p - init,
                hx,
                le_hex(0xd2c0_0020 | r),
                "AllocateAddressRegion/bound size 62 GB → 4 GB".to_string(),
            )),
            0xb27c_7fe0 => top_lo_hits.push((
                (
                    p - init,
                    hx,
                    le_hex(0xd29f_fe00 | r),
                    "node pool top check low part → 0xfff0".to_string(),
                ),
                r,
            )),
            0xf2af_e400 => top_hi_hits.push((
                (
                    p - init,
                    hx,
                    le_hex(0xf2bf_e400 | r),
                    "node pool top check high part → 0xff20fff0".to_string(),
                ),
                r,
            )),
            0xd2af_e400 => start_lo_hits.push((
                (
                    p - init,
                    hx,
                    le_hex(0xd2bf_e400 | r),
                    "node pool start low part → 0xff200000".to_string(),
                ),
                r,
            )),
            0xf2c0_01e0 => start_hi_hits.push((
                (
                    p - init,
                    hx,
                    le_hex(0xf2c0_0000 | r),
                    "node pool start high part → 4 GB - 14 MB".to_string(),
                ),
                r,
            )),
            0x528f_e400 => free_lo_hits.push((
                (
                    p - init,
                    hx,
                    le_hex(0x529f_e400 | r),
                    "first free range in 64 KB units → 0xff20".to_string(),
                ),
                r,
            )),
            0x72a0_01e0 => free_hi_hits.push((
                (
                    p - init,
                    hx,
                    le_hex(0x72a0_0000 | r),
                    "first free range high part → 0xff20 units".to_string(),
                ),
                r,
            )),
            _ => {}
        }
        p += 4;
    }
    if size62_hits.len() != 2
        || top_lo_hits.len() != 1
        || top_hi_hits.len() != 1
        || start_lo_hits.len() != 1
        || start_hi_hits.len() != 1
        || free_lo_hits.len() != 1
        || free_hi_hits.len() != 1
    {
        return Err(MatchError(
            "nu:: allocator initializer constant signature mismatch".into(),
        ));
    }
    if top_lo_hits[0].1 != top_hi_hits[0].1
        || start_lo_hits[0].1 != start_hi_hits[0].1
        || free_lo_hits[0].1 != free_hi_hits[0].1
    {
        return Err(MatchError(
            "nu:: allocator initializer paired mov/movk registers disagree".into(),
        ));
    }
    let mut init_cuts = size62_hits;
    init_cuts.push(top_lo_hits.remove(0).0);
    init_cuts.push(top_hi_hits.remove(0).0);
    init_cuts.push(start_lo_hits.remove(0).0);
    init_cuts.push(start_hi_hits.remove(0).0);
    init_cuts.push(free_lo_hits.remove(0).0);
    init_cuts.push(free_hi_hits.remove(0).0);
    init_cuts.sort_by_key(|c| c.0);

    let mut companions = Vec::new();
    for &s in amp_callers.keys() {
        if s == init {
            continue;
        }
        let e = module.functions[&s];
        let mut hits = Vec::new();
        let mut p = s;
        while p < e {
            let w = rd32(img, p as usize);
            if (w & 0xffff_ffe0) == 0xb261_13e0 {
                let r = w & 31;
                hits.push((
                    p - s,
                    le_hex(w),
                    le_hex(0xd2c0_0020 | r),
                    "node pool bound: region end 62 GB → 4 GB".to_string(),
                ));
            }
            p += 4;
        }
        if !hits.is_empty() {
            if hits.len() != 1 {
                return Err(MatchError(format!(
                    "nu:: bound function {s:#x} has {} 62 GB bounds (expected 1)",
                    hits.len()
                )));
            }
            companions.push((s, hits));
        }
    }
    if companions.len() != 3 {
        return Err(MatchError(format!(
            "expected 3 nu:: region-end bound functions, found {}",
            companions.len()
        )));
    }
    let mut out = vec![(init, init_cuts)];
    out.extend(companions);
    out.sort_by_key(|(s, _)| *s);
    Ok(out)
}

pub(super) fn locate_physx_completion_release(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let (img, text_end) = (module.image, module.text_end);
    let sig = b"Substep Completion Task\0";
    let Some(str_at) = find_bytes(img, sig, 0, img.len()) else {
        return Err(MatchError(
            "unique \"Substep Completion Task\" string not found".into(),
        ));
    };
    if find_bytes(img, sig, str_at + 1, img.len()).is_some() {
        return Err(MatchError(
            "unique \"Substep Completion Task\" string not found".into(),
        ));
    }
    let str_va = str_at as i64;
    let get_names: Vec<i64> = module
        .functions
        .iter()
        .filter_map(|(&s, &e)| {
            (e - s == 0xc
                && s + 0xc <= text_end
                && adrp_add_target(img, s) == Some(str_va)
                && rd32(img, (s + 8) as usize) == 0xd65f_03c0)
                .then_some(s)
        })
        .collect();
    if get_names.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Substep Completion Task getName FDE, found {}",
            get_names.len()
        )));
    }
    let get_name = get_names[0];
    let release_sig = unhex("080040f9010140f920001fd6");
    let mut releases = Vec::new();
    let mut s = (get_name - 0x40).max(0);
    let hi = (get_name + 0x40).min(text_end - 0xc);
    while s < hi {
        if module.functions.get(&s) == Some(&(s + 0xc))
            && img[s as usize..s as usize + 0xc] == release_sig[..]
        {
            releases.push(s);
        }
        s += 4;
    }
    if releases.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 PhysX completion release beside getName at {get_name:#x}, found {}",
            releases.len()
        )));
    }
    Ok(vec![(
        releases[0],
        vec![(
            0,
            "080040f9".into(),
            "c0035fd6".into(),
            "physics completion task release (calls its own destructor): ldr x8,[x0] → ret (no longer destroyed; the step function rebuilds it in place every step)".into(),
        )],
    )])
}

// ============================================================================
// 5. Remaining game locators & finder: 0100801011C3E000, 0100ACD0163D0000,
//    0100CBF022E18000, 0100ECD018EBE000, 0100F43008C44000, 0400486024DEC000,
//    04007EF01F8AE000
// ============================================================================

pub(super) fn locate_strikers_60hz(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const FULL_RATE: &str = "select the 60 Hz timing mode";
    const RATE: &str = "set the integer update rate to 60 Hz";
    const STEP: &str = "advance gameplay counters by one 60 Hz unit per update";
    const FLOAT_RATE: &str = "set the float update rate to 60 Hz";

    let (img, text_end) = (module.image, module.text_end);
    let starts = sorted_starts(module);
    let mut ss_callers: Vec<i64> = module
        .callers("_ZN2nn2oe16EnableScreenShotEv")
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    ss_callers.sort_unstable();

    let mut anchors = Vec::new();
    for s in ss_callers {
        let e = module.functions[&s];
        let mut pages: HashMap<u32, i64> = HashMap::new();
        let mut writes: Vec<(i64, u8, i64)> = Vec::new(); // 1=half, 2=rate, 3=step, 4=float
        let mut last_imm: HashMap<u32, (i64, u32)> = HashMap::new();
        let mut p = s;
        while p < e {
            let w = rd32(img, p as usize);
            if let Some(page) = adrp_page(w, p) {
                pages.insert(w & 31, page);
            } else if (w & 0xffff_ffe0) == 0x3200_03e0 {
                last_imm.insert(w & 31, (p, 1));
            } else if (w & 0xffff_ffe0) == 0x321f_0fe0 {
                last_imm.insert(w & 31, (p, 30));
            } else if (w & 0xffff_ffe0) == 0x321f_03e0 {
                last_imm.insert(w & 31, (p, 2));
            } else if (w & 0xffff_ffe0) == 0x52a8_3e00 {
                last_imm.insert(w & 31, (p, 0x41f0_0000));
            } else if (w & 0xffc0_0000) == 0x3900_0000 {
                let (rt, rn, imm) = (w & 31, (w >> 5) & 31, ((w >> 10) & 0xfff) as i64);
                if let (Some(&pg), Some(&(ip, val))) = (pages.get(&rn), last_imm.get(&rt))
                    && p - ip <= 16
                    && val == 1
                {
                    writes.push((p, 1, pg + imm));
                }
            } else if (w & 0xffc0_0000) == 0xb900_0000 {
                let (rt, rn, imm) = (w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) as i64) * 4);
                if let (Some(&pg), Some(&(ip, val))) = (pages.get(&rn), last_imm.get(&rt))
                    && p - ip <= 16
                {
                    let kind = match val {
                        30 => 2,
                        2 => 3,
                        0x41f0_0000 => 4,
                        _ => 0,
                    };
                    if kind != 0 {
                        writes.push((p, kind, pg + imm));
                    }
                }
            }
            p += 4;
        }
        for &(pf, kind, _) in &writes {
            if kind != 4 {
                continue;
            }
            let (mut half, mut rate, mut step, mut flt) = (None, None, None, None);
            for &(pw, kw, addr) in &writes {
                if (pw - pf).abs() <= 0x40 {
                    match kw {
                        1 => half = Some(addr),
                        2 => rate = Some(addr),
                        3 => step = Some(addr),
                        4 => flt = Some(addr),
                        _ => {}
                    }
                }
            }
            if let (Some(gh), Some(gr), Some(gs), Some(gf)) = (half, rate, step, flt)
                && gs == gr + 4
            {
                anchors.push((s, gh, gr, gs, gf));
            }
        }
    }
    if anchors.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Strikers EnableScreenShot timing initializer, found {}",
            anchors.len()
        )));
    }
    let (_, g_half, g_rate, g_step, g_float) = anchors[0];
    let g_addrs = HashSet::from([g_half, g_rate, g_step, g_float]);

    let mut out: Vec<(i64, Vec<RawCut>)> = Vec::new();
    let mut seen_fns = HashSet::new();
    let mut p_hit = 0i64;
    while p_hit < text_end {
        let w_hit = rd32(img, p_hit as usize);
        if (w_hit & 0xffff_ffe0) == 0x52a8_3e00
            && let Some(s) = enclosing_fn(&starts, &module.functions, p_hit)
            && !seen_fns.contains(&s)
        {
            let e = module.functions[&s];
            let rt_hit = w_hit & 31;
            let mut stores_g_float = false;
            let mut q = s.max(p_hit - 16);
            while q < p_hit {
                let wq = rd32(img, q as usize);
                if adrp_page(wq, q) == Some(g_float & !0xfff) {
                    let rn_page = wq & 31;
                    let mut r = p_hit + 4;
                    let r_hi = e.min(p_hit + 24);
                    while r < r_hi {
                        let wr = rd32(img, r as usize);
                        if (wr & 0xffc0_0000) == 0xb900_0000
                            && (wr & 31) == rt_hit
                            && ((wr >> 5) & 31) == rn_page
                            && (((wr >> 10) & 0xfff) as i64) * 4 == (g_float & 0xfff)
                        {
                            stores_g_float = true;
                        }
                        r += 4;
                    }
                }
                q += 4;
            }
            if stores_g_float {
                seen_fns.insert(s);
                let mut pages: HashMap<u32, i64> = HashMap::new();
                let mut edge_pages: HashMap<i64, HashMap<u32, i64>> = HashMap::new();
                let mut fallthrough = true;
                let mut last_imm: HashMap<u32, (i64, u32, u32)> = HashMap::new();
                let mut cuts: Vec<RawCut> = Vec::new();
                let mut used: HashSet<i64> = HashSet::new();
                let mut p = s;
                while p < e {
                    if let Some(ep) = edge_pages.get(&p) {
                        if !fallthrough {
                            pages = ep.clone();
                        } else {
                            for (&reg, &val) in ep {
                                pages.entry(reg).or_insert(val);
                            }
                        }
                    }
                    fallthrough = true;
                    let w = rd32(img, p as usize);
                    if let Some((_, disp)) = relative(w) {
                        let tgt = p + disp;
                        if p < tgt && tgt < e {
                            edge_pages
                                .entry(tgt)
                                .or_default()
                                .extend(pages.iter().map(|(&k, &v)| (k, v)));
                        }
                    }
                    if (w & 0xfc00_0000) == 0x1400_0000 || matches!(w, 0xd65f_03c0 | 0xd61f_0000) {
                        fallthrough = false;
                        last_imm.clear();
                        p += 4;
                        continue;
                    }
                    if let Some(page) = adrp_page(w, p) {
                        pages.insert(w & 31, page);
                        p += 4;
                        continue;
                    }
                    if (w & 0xffff_ffe0) == 0x3200_03e0 {
                        last_imm.insert(w & 31, (p, 1, w));
                    } else if (w & 0xffff_ffe0) == 0x321f_0fe0 {
                        last_imm.insert(w & 31, (p, 30, w));
                    } else if (w & 0xffff_ffe0) == 0x321f_03e0 {
                        last_imm.insert(w & 31, (p, 2, w));
                    } else if (w & 0xffff_ffe0) == 0x52a8_3e00 {
                        last_imm.insert(w & 31, (p, 0x41f0_0000, w));
                    } else if (w & 0xffc0_0000) == 0x3900_0000 {
                        let (rt, rn, imm) = (w & 31, (w >> 5) & 31, ((w >> 10) & 0xfff) as i64);
                        if pages.get(&rn).is_some_and(|&pg| pg + imm == g_half)
                            && let Some(&(ip, val, iw)) = last_imm.get(&rt)
                            && p - ip <= 24
                            && val == 1
                            && used.insert(ip)
                        {
                            cuts.push((
                                ip - s,
                                le_hex(iw),
                                le_hex(0x5280_0000 | (iw & 31)),
                                FULL_RATE.into(),
                            ));
                        }
                    } else if (w & 0xffc0_0000) == 0xb940_0000 {
                        let (rt, rn, imm) =
                            (w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) as i64) * 4);
                        if pages.get(&rn).is_some_and(|&pg| pg + imm == g_step) && p + 4 < e {
                            let wc = rd32(img, (p + 4) as usize);
                            if wc == (0x7100_081f | (rt << 5)) && used.insert(p + 4) {
                                cuts.push((
                                    p + 4 - s,
                                    le_hex(wc),
                                    le_hex(0x7100_041f | (rt << 5)),
                                    "compare the current step against the one-unit scene default"
                                        .into(),
                                ));
                            }
                        }
                    } else if (w & 0xffc0_0000) == 0xb900_0000 {
                        let (rt, rn, imm) =
                            (w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) as i64) * 4);
                        if let Some(&pg) = pages.get(&rn) {
                            let target = pg + imm;
                            if g_addrs.contains(&target)
                                && let Some(&(ip, val, iw)) = last_imm.get(&rt)
                                && p - ip <= 24
                                && !used.contains(&ip)
                            {
                                let r = iw & 31;
                                if target == g_rate && val == 30 {
                                    used.insert(ip);
                                    cuts.push((
                                        ip - s,
                                        le_hex(iw),
                                        le_hex(0x5280_0780 | r),
                                        RATE.into(),
                                    ));
                                } else if target == g_step && val == 2 {
                                    used.insert(ip);
                                    cuts.push((
                                        ip - s,
                                        le_hex(iw),
                                        le_hex(0x5280_0020 | r),
                                        STEP.into(),
                                    ));
                                } else if target == g_float && val == 0x41f0_0000 {
                                    used.insert(ip);
                                    cuts.push((
                                        ip - s,
                                        le_hex(iw),
                                        le_hex(0x52a8_4e00 | r),
                                        FLOAT_RATE.into(),
                                    ));
                                }
                            }
                        }
                    }
                    p += 4;
                }
                if cuts.len() < 3 {
                    return Err(MatchError(format!(
                        "Strikers timing writer {s:#x} incomplete ({} cuts)",
                        cuts.len()
                    )));
                }
                cuts.sort_by_key(|c| c.0);
                out.push((s, cuts));
            }
        }
        p_hit += 4;
    }
    if out.len() != 6 {
        return Err(MatchError(format!(
            "expected 6 Strikers gameplay timing writers, found {}",
            out.len()
        )));
    }

    let pat_ktgl = unhex("a80080d24800c0f2");
    let mut ktgl_hits = Vec::new();
    let mut pos = 0usize;
    let hi = (text_end as usize).saturating_sub(16);
    while let Some(idx) = find_bytes(img, &pat_ktgl, pos, hi) {
        if (idx + 8..idx + 20)
            .step_by(4)
            .any(|q| q + 4 <= img.len() && rd32(img, q) == 0xb260_03e8)
        {
            ktgl_hits.push((idx + 4) as i64);
        }
        pos = idx + 4;
    }
    if ktgl_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Strikers KTGL swap interval site, found {}",
            ktgl_hits.len()
        )));
    }
    let Some(ktgl_fn) = enclosing_fn(&starts, &module.functions, ktgl_hits[0]) else {
        return Err(MatchError(
            "Strikers KTGL swap interval site outside unwind function".into(),
        ));
    };
    out.push((
        ktgl_fn,
        vec![(
            ktgl_hits[0] - ktgl_fn,
            "4800c0f2".into(),
            "2800c0f2".into(),
            "initialize the KTGL device with a one-vsync interval".into(),
        )],
    ));
    out.sort_by_key(|(s, _)| *s);
    Ok(out)
}

pub(super) fn locate_gmalloc_setup(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let acq: HashMap<i64, Vec<i64>> = module.callers("__cxa_guard_acquire").into_iter().collect();
    let rel: HashMap<i64, Vec<i64>> = module.callers("__cxa_guard_release").into_iter().collect();
    let img = module.image;
    let pool_37gb = unhex("0100a8d22101c0f2");
    let hits: Vec<i64> = acq
        .keys()
        .copied()
        .filter(|s| {
            rel.contains_key(s)
                && find_bytes(img, &pool_37gb, *s as usize, module.functions[s] as usize).is_some()
        })
        .collect();
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 UE3 GMalloc setup function, found {}",
            hits.len()
        )));
    }
    let start = hits[0];
    let acq_offs = &acq[&start];
    let rel_offs = &rel[&start];
    if acq_offs.len() != 1 || rel_offs.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 __cxa_guard acquire/release pair inside {start:#x}"
        )));
    }
    let acq_bl = start + acq_offs[0];
    let rel_bl = start + rel_offs[0];
    if acq_bl < start + 8 || rel_bl < start + 8 {
        return Err(MatchError("unexpected __cxa_guard setup sequence".into()));
    }
    let guard_ptr = adrp_add_target(img, acq_bl - 8);
    let rel_setup = rel_bl - 8;
    if guard_ptr.is_none() || adrp_add_target(img, rel_setup) != guard_ptr {
        return Err(MatchError(format!(
            "__cxa_guard address mismatch in {start:#x}"
        )));
    }
    let fn_end = module.functions[&start];
    let mut site = None;
    let mut p = acq_bl + 4;
    let p_hi = (acq_bl + 20).min(fn_end);
    while p < p_hi {
        if (rd32(img, p as usize) & 0xff00_001f) == 0x3400_0000 {
            site = Some(p + 4);
            break;
        }
        p += 4;
    }
    let Some(site) = site else {
        return Err(MatchError(format!(
            "expected adrp at UE3 GMalloc constructor start after {acq_bl:#x}"
        )));
    };
    let site_w = rd32(img, site as usize);
    if (site_w & 0x9f00_0000) != 0x9000_0000 {
        return Err(MatchError(format!(
            "expected adrp at UE3 GMalloc constructor start after {acq_bl:#x}"
        )));
    }
    Ok(vec![(
        start,
        vec![(
            site - start,
            le_hex(site_w),
            le_hex(enc_b(site, rel_setup)?),
            "GMalloc setup: adrp x8 (first instruction of the inlined allocator constructor, 1 GB + 37 GB of address space) → b __cxa_guard_release; the host allocator is in the object already (hle_uemalloc.c)".into(),
        )],
    )])
}

pub(super) fn locate_task_ring_barriers(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let trylock: HashSet<i64> = module
        .callers("_ZN2nn2os12TryLockMutexEPNS0_9MutexTypeE")
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    let (img, text_end) = (module.image, module.text_end);
    let starts = sorted_starts(module);

    let pop_sig = unhex("680240f935008052691e40b9293d4092");
    let mut pop_hits = Vec::new();
    let mut pos = 0usize;
    while let Some(at) = find_bytes(img, &pop_sig, pos, text_end as usize) {
        if at % 4 == 0
            && at + 20 <= img.len()
            && rd32(img, at + 16) == 0xf869_7908
            && let Some(fn_s) = enclosing_fn(&starts, &module.functions, at as i64)
            && trylock.contains(&fn_s)
        {
            pop_hits.push((fn_s, at as i64));
        }
        pos = at + if at % 4 == 0 { 4 } else { 1 };
    }
    if pop_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 task ring pop site, found {}",
            pop_hits.len()
        )));
    }
    let (pop_fn, pop_at) = pop_hits[0];

    let push_sig = unhex("4a3d409228792af8681a40b908050011");
    let mut push_hits = Vec::new();
    let mut pos = (pop_fn - 0x1000).max(0) as usize;
    let hi = (pop_fn + 0x1000).min(text_end) as usize;
    while let Some(at) = find_bytes(img, &push_sig, pos, hi) {
        if at % 4 == 0
            && let Some(fn_s) = enclosing_fn(&starts, &module.functions, at as i64)
            && trylock.contains(&fn_s)
        {
            push_hits.push((fn_s, at as i64));
        }
        pos = at + if at % 4 == 0 { 4 } else { 1 };
    }
    if push_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 task ring push beside pop {pop_fn:#x}, found {}",
            push_hits.len()
        )));
    }
    let (push_fn, push_at) = push_hits[0];

    let (pd, qd) = (push_at - push_fn, pop_at - pop_fn);
    Ok(vec![
        (
            push_fn,
            vec![
                (pd, "4a3d4092".into(), "4b3d4092".into(), "queue push: and x10, x10, #0xffff → and x11, x10, #0xffff (w10 keeps the tail)".into()),
                (pd + 4, "28792af8".into(), "28792bf8".into(), "queue push: str x8, [x9, x10, lsl #3] → str x8, [x9, x11, lsl #3] (the item)".into()),
                (pd + 8, "681a40b9".into(), "bf3a03d5".into(), "queue push: ldr w8, [x19, #0x18] (the tail again) → dmb ishst".into()),
                (pd + 12, "08050011".into(), "48050011".into(), "queue push: add w8, w8, #1 → add w8, w10, #1 (then str w8, [x19, #0x18]: the new tail)".into()),
            ],
        ),
        (
            pop_fn,
            vec![
                (qd, "680240f9".into(), "bf3903d5".into(), "queue pop: ldr x8, [x19] → dmb ishld (after the tail load; w8 = head)".into()),
                (qd + 8, "691e40b9".into(), "093d4092".into(), "queue pop: ldr w9, [x19, #0x1c] (the head again) → and x9, x8, #0xffff".into()),
                (qd + 12, "293d4092".into(), "680240f9".into(), "queue pop: and x9, x9, #0xffff → ldr x8, [x19] (the ring; then ldr x8, [x8, x9, lsl #3]: the item)".into()),
            ],
        ),
    ])
}

pub(super) fn locate_default_frame_lock(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const WHY: &str = "Visual Concepts default frame lock 2 → 1 vsync";
    const INIT_SYM: &str = "_Z20FrameLock_InitModulev";

    fn match_frame_lock_init(module: &Image, fn_start: i64) -> Option<Vec<RawCut>> {
        let fn_ = module.function(fn_start, Vec::new());
        let ws = &fn_.words;
        if ws.len() < 20 {
            return None;
        }
        let last = *ws.last()?;
        let tail_tgt = b_target(last, fn_.end - 4)?;
        if fn_start <= tail_tgt && tail_tgt < fn_.end {
            return None;
        }
        let ones_hits: Vec<(usize, u32)> = ws
            .iter()
            .enumerate()
            .filter_map(|(i, &w)| {
                ((w & 0xffff_ffe0) == 0xb200_03e0 && (w & 31) != 31).then_some((i, w & 31))
            })
            .collect();
        let twos_hits: Vec<(usize, u32)> = ws
            .iter()
            .enumerate()
            .filter_map(|(i, &w)| {
                ((w & 0xffff_ffe0) == 0xd2c0_0040 && (w & 31) != 31).then_some((i, w & 31))
            })
            .collect();
        if ones_hits.len() != 1 || twos_hits.len() != 1 {
            return None;
        }
        let (ones_i, reg_a) = ones_hits[0];
        let (twos_i, reg_b) = twos_hits[0];
        if reg_a == reg_b {
            return None;
        }
        let targets = fn_.branch_targets();
        let init_lo = ones_i.min(twos_i);
        let mut base_reg = None;
        let (mut saw_pair_ba, mut saw_pair_aa, mut saw_str_a) = (false, false, false);
        for j in (init_lo + 1)..(init_lo + 16).min(ws.len()) {
            if targets.contains(&(fn_start + (j as i64) * 4)) {
                break;
            }
            let u = ws[j];
            if relative(u).is_some() || (u & 0xfc00_0000) == 0x9400_0000 || u == 0xd65f_03c0 {
                break;
            }
            if (u & 0xffc0_0000) == 0xa900_0000 {
                let (rt, rn, rt2) = (u & 31, (u >> 5) & 31, (u >> 10) & 31);
                if rt == reg_b && rt2 == reg_a {
                    let b = *base_reg.get_or_insert(rn);
                    if rn == b {
                        saw_pair_ba = true;
                    }
                } else if rt == reg_a && rt2 == reg_a {
                    let b = *base_reg.get_or_insert(rn);
                    if rn == b {
                        saw_pair_aa = true;
                    }
                }
            } else if (u & 0xffc0_0000) == 0xf900_0000 && (u & 31) == reg_a {
                let rn = (u >> 5) & 31;
                let b = *base_reg.get_or_insert(rn);
                if rn == b {
                    saw_str_a = true;
                }
            }
        }
        if !(saw_pair_ba && saw_pair_aa && saw_str_a && base_reg.is_some_and(|b| b != 31)) {
            return None;
        }
        let gt_csels = ws
            .iter()
            .filter(|&&u| (u & 0xffe0_fc00) == 0x1a80_c000)
            .count();
        if gt_csels < 6 {
            return None;
        }
        let clamp_regs: HashSet<u32> = (0..ws.len().saturating_sub(1))
            .filter_map(|k| {
                let r = (ws[k] >> 5) & 31;
                ((ws[k] & 0xffff_fc1f) == 0x7100_041f && ws[k + 1] == (0x1a9f_c400 | (r << 5) | r))
                    .then_some(r)
            })
            .collect();
        if !clamp_regs
            .iter()
            .any(|&r| ws.contains(&(0x1a9f_0000 | (r << 5))))
        {
            return None;
        }
        let old_word = ws[twos_i];
        let new_word = 0xd2c0_0020 | reg_b;
        Some(vec![(
            (twos_i * 4) as i64,
            le_hex(old_word),
            le_hex(new_word),
            WHY.into(),
        )])
    }

    let img = module.image;
    let defs = crate::fde::defined(img);
    if let Some(&(fn_start, _)) = defs.get(INIT_SYM) {
        if !module.functions.contains_key(&fn_start) {
            return Err(MatchError(format!(
                "{INIT_SYM} at {fn_start:#x} is not a verified unwind function"
            )));
        }
        let Some(cuts) = match_frame_lock_init(module, fn_start) else {
            return Err(MatchError(format!(
                "{INIT_SYM} at {fn_start:#x} failed channel-table structural check"
            )));
        };
        return Ok(vec![(fn_start, cuts)]);
    }

    let text_end = (module.text_end as usize).min(img.len());
    let starts = sorted_starts(module);
    let mut cand_fns = BTreeSet::new();
    let mut pos = 0usize;
    while let Some(hit) = find_bytes(img, b"\x00\xc0\xd2", pos, text_end) {
        pos = hit + 1;
        if hit % 4 != 1 {
            continue;
        }
        let at = (hit - 1) as i64;
        if (rd32(img, at as usize) & 0xffff_ffe0) != 0xd2c0_0040 {
            continue;
        }
        if let Some(fn_start) = enclosing_fn(&starts, &module.functions, at) {
            cand_fns.insert(fn_start);
        }
    }
    let mut matches = Vec::new();
    for fn_start in cand_fns {
        if let Some(cuts) = match_frame_lock_init(module, fn_start) {
            matches.push((fn_start, cuts));
        }
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 FrameLock_InitModule, found {}",
            matches.len()
        )));
    }
    Ok(matches)
}

pub(super) fn find_frame_step_floor(fn_: &Function) -> Res<Vec<RawCut>> {
    let ws = &fn_.words;
    let mut hits = Vec::new();
    for (i, &w) in ws.iter().enumerate() {
        if (w & 0xffff_ffe0) != 0x5280_0040 {
            continue;
        }
        let reg = w & 0x1f;
        let csel_want = 0x1a80_c108 | (reg << 16);
        for j in (i + 1)..(i + 14).min(ws.len().saturating_sub(1)) {
            if ws[j] == 0x7100_091f && ws[j + 1] == csel_want {
                hits.push(((i * 4) as i64, w));
                break;
            }
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Paper Mario 2-vsync clamp floor, found {}",
            hits.len()
        )));
    }
    let (delta, w) = hits[0];
    let new_w = (w & !0x003f_ffe0) | 0x20;
    Ok(vec![(
        delta,
        le_hex(w),
        le_hex(new_w),
        "frame step floor in 60 Hz vsyncs: mov w9,#2 → mov w9,#1 (the game steps by the vsyncs that passed, down to one)".into(),
    )])
}

pub(super) fn locate_za_60fps(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const THRESHOLDS: &[(u32, u32)] = &[
        (0x5288_1560, 0x72a0_7f20),
        (0x529e_1000, 0x72a0_5f40),
        (0x5294_0ac0, 0x72a0_3f80),
        (0x528a_0560, 0x72a0_1fc0),
    ];
    fn has_mov_pair(ws: &[u32], lo: u32, hi: u32) -> bool {
        ws.windows(2).any(|p| {
            (p[0] & 0xffff_ffe0) == lo && (p[1] & 0xffff_ffe0) == hi && (p[0] & 31) == (p[1] & 31)
        })
    }
    fn has_overflow_cap(ws: &[u32], mode_reg: u32) -> bool {
        let has_83ms = ws.windows(3).any(|p| {
            (p[0] & 0xffff_ffe0) == 0xd2aa_8000
                && (p[1] & 0xffff_ffe0) == 0xf2db_c860
                && (p[2] & 0xffff_ffe0) == 0xf2e8_3260
                && (p[0] & 31) == (p[1] & 31)
                && (p[1] & 31) == (p[2] & 31)
        });
        has_83ms && ws.contains(&(0x5280_0080 | mode_reg))
    }
    fn is_singleton_getter(module: &Image, target: i64) -> bool {
        if module.functions.get(&target) != Some(&(target + 12)) {
            return false;
        }
        let u = target as usize;
        let (w0, w1, w2) = (
            rd32(module.image, u),
            rd32(module.image, u + 4),
            rd32(module.image, u + 8),
        );
        (w0 & 0x9f00_001f) == 0x9000_0000
            && ((w1 & 0xffc0_03ff) == 0x9100_0000 || (w1 & 0xffc0_03ff) == 0xf940_0000)
            && w2 == 0xd65f_03c0
    }
    fn is_interval_setter(module: &Image, target: i64) -> bool {
        if module.functions.get(&target) != Some(&(target + 8)) {
            return false;
        }
        let u = target as usize;
        let (w0, w1) = (rd32(module.image, u), rd32(module.image, u + 4));
        (w0 & 0xffc0_03ff) == 0xb900_0001 && w1 == 0xd65f_03c0
    }

    let img = module.image;
    let text_end = (module.text_end as usize).min(img.len());
    let starts = sorted_starts(module);
    let mut cand_fns = BTreeSet::new();
    let mut pos = 0usize;
    while let Some(hit) = find_bytes(img, b"\x15\x88\x52", pos, text_end) {
        pos = hit + 1;
        if hit % 4 != 1 {
            continue;
        }
        let at = (hit - 1) as i64;
        if (rd32(img, at as usize) & 0xffff_ffe0) != 0x5288_1560 {
            continue;
        }
        if let Some(fn_start) = enclosing_fn(&starts, &module.functions, at) {
            cand_fns.insert(fn_start);
        }
    }

    let mut matches = Vec::new();
    for fn_start in cand_fns {
        let fn_ = module.function(fn_start, Vec::new());
        let ws = &fn_.words;
        if !THRESHOLDS.iter().all(|&(lo, hi)| has_mov_pair(ws, lo, hi)) {
            continue;
        }
        let targets = fn_.branch_targets();
        let mut sites = Vec::new();
        for (i, &w) in ws.iter().enumerate() {
            if (w & 0xffc0_0000) != 0x39c0_0000 {
                continue;
            }
            let mode_reg = w & 31;
            let base_reg = (w >> 5) & 31;
            let mode_off = (w >> 10) & 0xfff;
            if !(19..=28).contains(&mode_reg) || base_reg == 31 || mode_off >= 0xfff {
                continue;
            }
            let want_flag_ldrb = 0x3940_0000 | ((mode_off + 1) << 10) | (base_reg << 5);
            let want_mov_w1 = 0x2a00_03e1 | (mode_reg << 16);
            let mut saw_flag = false;
            let mut step_reg = None;
            let mut bl_targets = Vec::new();
            let mut saw_mov_w1 = false;
            let mut saw_max_cmp = false;
            for j in (i + 1)..(i + 14).min(ws.len()) {
                let u = ws[j];
                if targets.contains(&(fn_start + (j as i64) * 4)) {
                    break;
                }
                if let Some(tgt) = bl_target(u, fn_start + (j as i64) * 4) {
                    bl_targets.push((j, tgt));
                    continue;
                }
                if relative(u).is_some() || u == 0xd65f_03c0 {
                    break;
                }
                if !saw_flag && (u & 0xffff_ffe0) == want_flag_ldrb {
                    saw_flag = true;
                } else if saw_flag && step_reg.is_none() && (u & 0xffe0_fc00) == 0x1a80_0000 {
                    if ((u >> 5) & 31) == mode_reg || ((u >> 16) & 31) == mode_reg {
                        step_reg = Some(u & 31);
                    }
                } else if u == want_mov_w1 {
                    saw_mov_w1 = true;
                } else if bl_targets.len() == 2
                    && step_reg.is_some()
                    && (u & 0xffe0_fc1f) == 0x6b00_001f
                {
                    let sr = step_reg.unwrap();
                    let (rn, rm) = ((u >> 5) & 31, (u >> 16) & 31);
                    if (rn == sr && rm == mode_reg) || (rn == mode_reg && rm == sr) {
                        saw_max_cmp = true;
                        break;
                    }
                }
            }
            if saw_flag
                && step_reg.is_some()
                && saw_mov_w1
                && saw_max_cmp
                && bl_targets.len() == 2
                && is_singleton_getter(module, bl_targets[0].1)
                && is_interval_setter(module, bl_targets[1].1)
                && has_overflow_cap(ws, mode_reg)
            {
                sites.push(((i * 4) as i64, w, mode_reg));
            }
        }
        if sites.len() > 1 {
            return Err(MatchError(format!(
                "ambiguous Z-A frame-clock mode loads in {fn_start:#x}"
            )));
        }
        if sites.len() == 1 {
            let (delta, old_word, mode_reg) = sites[0];
            matches.push((
                fn_start,
                vec![(
                    delta,
                    le_hex(old_word),
                    le_hex(0x2a1f_03e0 | mode_reg),
                    "select one vsync in the frame clock".into(),
                )],
            ));
        }
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Legends Z-A frame clock, found {}",
            matches.len()
        )));
    }
    Ok(matches)
}

// ---------- 0400486024DEC000 (Ocarina movie rules) ----------

fn reg_dead_after(fn_: &Function, start_off: i64, regs: &[&str], kill_on_bl: bool) -> Res<bool> {
    let ops = fn_.decoded()?;
    let n = ops.len();
    let mut seen = HashSet::new();
    let mut stack = vec![(start_off / 4) as isize];
    while let Some(i) = stack.pop() {
        if i < 0 || i as usize >= n {
            continue;
        }
        let iu = i as usize;
        if !seen.insert(iu) {
            continue;
        }
        let op = &ops[iu];
        let Some((rd, wr)) = op.regs.as_ref() else {
            return Err(MatchError(format!(
                "cannot read registers at {:#x}",
                op.address
            )));
        };
        if rd.iter().any(|&r| regs.contains(&cs::reg_name(r))) {
            return Ok(false);
        }
        if wr.iter().any(|&r| regs.contains(&cs::reg_name(r))) {
            continue;
        }
        let mn = op.mn();
        if matches!(mn, "ret" | "retaa" | "retab") || (kill_on_bl && mn == "bl") {
            continue;
        }
        if matches!(mn, "br" | "blr") {
            return Ok(false);
        }
        if let Some((_, disp)) = relative(fn_.words[iu]) {
            let tgt = (op.address + disp - fn_.start) / 4;
            if mn == "b" {
                if tgt < 0 || tgt as usize >= n {
                    return Ok(false);
                }
                stack.push(tgt as isize);
            } else {
                if tgt >= 0 && (tgt as usize) < n {
                    stack.push(tgt as isize);
                }
                stack.push(i + 1);
            }
        } else {
            stack.push(i + 1);
        }
    }
    Ok(true)
}

fn find_unique_cstr(img: &[u8], te: i64, text: &[u8]) -> Res<i64> {
    let mut needle = Vec::with_capacity(text.len() + 1);
    needle.extend_from_slice(text);
    needle.push(0);
    let mut hits = Vec::new();
    let mut pos = te as usize;
    while let Some(i) = find_bytes(img, &needle, pos, img.len()) {
        if i == te as usize || img[i - 1] == 0 {
            hits.push(i as i64);
        }
        pos = i + 1;
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 {:?} string, found {}",
            String::from_utf8_lossy(text),
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn str_ref_fns(module: &Image, ws: &[u32], starts: &[i64], target_va: i64) -> HashSet<i64> {
    let (page, lo) = (target_va & !0xfff, (target_va & 0xfff) as u32);
    let mut fns = HashSet::new();
    for (i, &w) in ws.iter().enumerate() {
        let pc = (i * 4) as i64;
        if (w & 0x9f00_0000) == 0x1000_0000 {
            let imm = (((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3);
            if pc + signed(imm as i64, 21) == target_va
                && let Some(fn_s) = enclosing_fn(starts, &module.functions, pc)
            {
                fns.insert(fn_s);
            }
        } else if (w & 0x9f00_0000) == 0x9000_0000 && adrp_page(w, pc) == Some(page) {
            let rd = w & 31;
            for &u in &ws[i + 1..(i + 9).min(ws.len())] {
                if (u & 0xffff_fc00) == (0x9100_0000 | (lo << 10)) && ((u >> 5) & 31) == rd {
                    if let Some(fn_s) = enclosing_fn(starts, &module.functions, pc) {
                        fns.insert(fn_s);
                    }
                    break;
                }
                if relative(u).is_some() || matches!(u, 0xd65f_03c0 | 0xd65f_0bff | 0xd65f_0fff) {
                    break;
                }
            }
        }
    }
    fns
}

pub(super) fn locate_movie_pictures(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const MOVIE_PICTURES: &str = "movie pictures a frame: up to 2, the constructor's value for an argument of 2 or more, whatever its caller passes (1)";
    const FLAG_WRITERS: &[&str] = &[
        "cmp", "cmn", "tst", "fcmp", "fcmpe", "ccmp", "ccmn", "msr", "adds", "subs", "ands",
        "bics", "adcs", "sbcs", "bl", "blr",
    ];
    let starts = sorted_starts(module);
    let ws_all = text_words_vec(module.image, module.text_end);
    let mm = find_unique_cstr(module.image, module.text_end, b"MultimediaHeap")?;
    let mt = find_unique_cstr(module.image, module.text_end, b"MovieOperateThread")?;
    let mm_fns = str_ref_fns(module, &ws_all, &starts, mm);
    let mt_fns = str_ref_fns(module, &ws_all, &starts, mt);
    let mut cands: Vec<i64> = mm_fns.intersection(&mt_fns).copied().collect();
    cands.sort_unstable();
    if cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 movie player constructor referencing MultimediaHeap/MovieOperateThread, found {}",
            cands.len()
        )));
    }
    let s = cands[0];
    let fn_ = module.function(s, Vec::new());
    let ws = &fn_.words;
    let ops = fn_.decoded()?;
    let targets = fn_.branch_targets();

    let writes_any = |op: &cs::Ins, names: &[String]| -> bool {
        let Some((_, wr)) = op.regs.as_ref() else {
            return true;
        };
        wr.iter().any(|&r| {
            let rn = cs::reg_name(r);
            names.iter().any(|n| n == rn)
        })
    };

    let mut hits = Vec::new();
    for (i, &w) in ws.iter().enumerate() {
        if (w & 0xffe0_fc00) != 0x1a80_b400 {
            continue;
        }
        let (r_d, r_n, r_m) = (w & 31, (w >> 5) & 31, (w >> 16) & 31);
        if r_n != r_m || r_d == 31 || r_n == 31 {
            continue;
        }
        let rn_names = vec![format!("w{r_n}"), format!("x{r_n}"), "nzcv".into()];
        let mut cmp_i = None;
        for j in (i.saturating_sub(13)..i).rev() {
            if targets.contains(&(s + ((j + 1) as i64) * 4)) {
                break;
            }
            let u = ws[j];
            if (u & 0xffff_fc1f) == 0x7100_081f {
                cmp_i = Some(j);
                break;
            }
            let op = &ops[j];
            let mn = op.mn();
            if relative(u).is_some()
                || FLAG_WRITERS.contains(&mn)
                || matches!(mn, "br" | "ret" | "retaa" | "retab")
                || writes_any(op, &rn_names)
            {
                break;
            }
        }
        let Some(cmp_i) = cmp_i else {
            continue;
        };
        if !(0..cmp_i).any(|k| ws[k] == (0x5280_0020 | r_n) || ws[k] == (0x3200_03e0 | r_n)) {
            continue;
        }

        let (mut str_i, mut lsl_i, mut stp_i) = (None, None, None);
        let (mut r_self, mut r_d2, mut r_16) = (0u32, 0u32, 0u32);
        let mut bad = false;
        let rd_names = vec![format!("w{r_d}"), format!("x{r_d}")];
        for j in (i + 1)..ws.len().min(i + 12) {
            if targets.contains(&(s + (j as i64) * 4)) {
                break;
            }
            let u = ws[j];
            if str_i.is_none() && (u & 0xffff_fc1f) == (0xb900_2000 | r_d) {
                let rs = (u >> 5) & 31;
                if (19..=28).contains(&rs) && rs != r_d {
                    str_i = Some(j);
                    r_self = rs;
                    continue;
                }
            } else if str_i.is_some()
                && lsl_i.is_none()
                && (u & 0xffff_ffe0) == (0x531f_7800 | (r_d << 5))
            {
                let cand_d2 = u & 31;
                if cand_d2 != r_self {
                    lsl_i = Some(j);
                    r_d2 = cand_d2;
                    continue;
                }
            } else if lsl_i.is_some() && (u & 0xffff_83ff) == (0x290a_0000 | (r_self << 5) | r_d2) {
                let cand_16 = (u >> 10) & 31;
                if cand_16 != r_self {
                    stp_i = Some(j);
                    r_16 = cand_16;
                    break;
                }
            }
            let op = &ops[j];
            let mn = op.mn();
            if relative(u).is_some()
                || matches!(mn, "bl" | "br" | "blr" | "ret" | "retaa" | "retab")
            {
                bad = true;
                break;
            }
            if str_i.is_none() && writes_any(op, &rd_names) {
                bad = true;
                break;
            }
            if str_i.is_some() && writes_any(op, &[format!("w{r_self}"), format!("x{r_self}")]) {
                bad = true;
                break;
            }
            if str_i.is_some() && lsl_i.is_none() && writes_any(op, &rd_names) {
                bad = true;
                break;
            }
            if lsl_i.is_some() && writes_any(op, &[format!("w{r_d2}"), format!("x{r_d2}")]) {
                bad = true;
                break;
            }
        }
        let Some(stp_i) = stp_i else {
            continue;
        };
        if bad {
            continue;
        }
        let mov16: Vec<usize> = (cmp_i.saturating_sub(8)..stp_i)
            .filter(|&k| ws[k] == (0x5280_0200 | r_16) || ws[k] == (0x321c_03e0 | r_16))
            .collect();
        if mov16.is_empty() {
            continue;
        }
        let r16_names = vec![format!("w{r_16}"), format!("x{r_16}")];
        if ((mov16[mov16.len() - 1] + 1)..stp_i).any(|k| writes_any(&ops[k], &r16_names)) {
            continue;
        }
        hits.push(((i * 4) as i64, w, r_d));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 movie player limit cinc in {s:#x}, found {}",
            hits.len()
        )));
    }
    let (off, old_w, r_d) = hits[0];
    let why = format!(
        "{MOVIE_PICTURES} (cinc w{r_d}, w{}, ge → mov w{r_d}, #2)",
        (old_w >> 5) & 31
    );
    Ok(vec![(
        s,
        vec![(off, le_hex(old_w), le_hex(0x5280_0040 | r_d), why)],
    )])
}

pub(super) fn locate_movie_cap(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const MOVIE_CAP: &str = "movie update cap: 3 pictures a frame, the frame step's largest hold, in place of the limit (2), which also sizes the decoder pipeline";
    let starts = sorted_starts(module);
    let ws = text_words_vec(module.image, module.text_end);
    let mut hits = Vec::new();
    for (k, &w) in ws.iter().enumerate() {
        if (w & 0xffff_fc00) != 0xb940_2000 {
            continue;
        }
        let (r_cap, r_pl) = (w & 31, (w >> 5) & 31);
        if r_cap == 31 || r_pl == 31 || r_cap == r_pl || k < 4 || k + 12 >= ws.len() {
            continue;
        }
        let (w_csinc, w_cmp, w_csel) = (ws[k + 1], ws[k + 2], ws[k + 3]);
        if (w_csinc & 0xffff_fc00) != 0x1a9f_1400 {
            continue;
        }
        let r_pics = w_csinc & 31;
        if ((w_csinc >> 5) & 31) != r_pics || r_pics == r_cap {
            continue;
        }
        if w_cmp != (0x6b00_001f | (r_cap << 16) | (r_pics << 5)) {
            continue;
        }
        if (w_csel & 0xffff_ffe0) != (0x1a80_b000 | (r_cap << 16) | (r_pics << 5)) {
            continue;
        }
        let r_adv = w_csel & 31;
        let (w_m3, w_m2, w_m1) = (ws[k - 3], ws[k - 2], ws[k - 1]);
        if (w_m3 & 0xffff_fc00) != 0xb940_0c00 {
            continue;
        }
        let (r_tmp, r_self) = (w_m3 & 31, (w_m3 >> 5) & 31);
        if !(19..=28).contains(&r_self) {
            continue;
        }
        if (w_m2 & 0xffe0_fc00) != 0x2a00_0000 {
            continue;
        }
        let r_orr = w_m2 & 31;
        let (rn2, rm2) = ((w_m2 >> 5) & 31, (w_m2 >> 16) & 31);
        if !((rn2 == r_pics && rm2 == r_tmp) || (rn2 == r_tmp && rm2 == r_pics)) {
            continue;
        }
        if w_m1 != (0x7100_001f | (r_orr << 5)) {
            continue;
        }
        let Some(s) = enclosing_fn(&starts, &module.functions, (k * 4) as i64) else {
            continue;
        };
        if ((k + 4) * 4) as i64 > module.functions[&s] {
            continue;
        }
        let fn_ = module.function(s, Vec::new());
        let fws = &fn_.words;
        let targets = fn_.branch_targets();
        let rel_k = k - (s / 4) as usize;
        if (0..=3).any(|d| targets.contains(&(s + ((rel_k + d) as i64) * 4))) {
            continue;
        }
        let has_fps = fws
            .iter()
            .any(|&u| (u & 0xffff_ffe0) == (0xbd43_2400 | (r_pl << 5)));
        let has_60 = fws.iter().any(|&u| (u & 0xffff_ffe0) == 0x52a8_4e00);
        let has_acc = fws
            .iter()
            .any(|&u| (u & 0xffff_ffe0) == (0xbd00_0800 | (r_self << 5)));
        let has_inc = ((rel_k + 5)..fws.len().saturating_sub(2).min(rel_k + 20)).any(|j| {
            let rj = fws[j] & 31;
            (fws[j] & 0xffff_ffe0) == (0xb940_0c00 | (r_self << 5))
                && fws[j + 1] == (0x0b00_0000 | (r_adv << 16) | (rj << 5) | rj)
                && fws[j + 2] == (0xb900_0c00 | (r_self << 5) | rj)
                && ((rel_k + 4)..j).any(|b| (fws[b] & 0xfc00_0000) == 0x9400_0000)
        });
        if !(has_fps && has_60 && has_acc && has_inc) {
            continue;
        }
        let wcap = format!("w{r_cap}");
        let xcap = format!("x{r_cap}");
        if !reg_dead_after(
            &fn_,
            ((rel_k + 4) * 4) as i64,
            &[wcap.as_str(), xcap.as_str()],
            r_cap < 19,
        )? {
            continue;
        }
        hits.push((s, (rel_k * 4) as i64, w, r_cap, r_pl));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 movie player update cap site, found {}",
            hits.len()
        )));
    }
    let (s, off, old_w, r_cap, r_pl) = hits[0];
    let why = format!("{MOVIE_CAP} (ldr w{r_cap}, [x{r_pl}, #0x20] → mov w{r_cap}, #3)");
    Ok(vec![(
        s,
        vec![(off, le_hex(old_w), le_hex(0x5280_0060 | r_cap), why)],
    )])
}

pub(super) fn locate_movie_frame(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const MOVIE_FRAME: &str = "movie frame: the pictures the player has taken (its +0xc), not 1 more for each frame drawn";
    let starts = sorted_starts(module);
    let ws = text_words_vec(module.image, module.text_end);
    let mut hits = Vec::new();
    for add_addr in scan_words(module.image, module.text_end, &[0x1100_0508]) {
        let k = (add_addr / 4) as usize;
        if k < 6 || k + 1 >= ws.len() {
            continue;
        }
        let (ldr_w, str_w) = (ws[k - 1], ws[k + 1]);
        if (ldr_w & 0xffff_fc1f) != 0xb942_f808 {
            continue;
        }
        let reg = (ldr_w >> 5) & 31;
        if !(19..=28).contains(&reg) || str_w != (0xb902_f808 | (reg << 5)) {
            continue;
        }
        if ws[k - 6] != (0xf940_0800 | (reg << 5))
            || (ws[k - 5] & 0xfc00_0000) != 0x9400_0000
            || (ws[k - 4] & 0xfff8_001f) != 0x3600_0000
            || ws[k - 3] != 0x5280_0028
            || ws[k - 2] != (0x3900_a408 | (reg << 5))
        {
            continue;
        }
        let Some(start) = enclosing_fn(&starts, &module.functions, add_addr) else {
            continue;
        };
        if add_addr - start < 24 || add_addr + 8 > module.functions[&start] {
            continue;
        }
        let idx = (add_addr - start) / 4;
        let helper = add_addr - 20 + signed((ws[k - 5] & 0x3ff_ffff) as i64, 26) * 4;
        let old_hex = pack_words(&[ldr_w, 0x1100_0508]);
        let new_hex = pack_words(&[0xf940_0808 | (reg << 5), 0xb940_0d08]);
        let why = format!(
            "{MOVIE_FRAME} (ldr w8, [x{reg}, #0x2f8]; add w8, w8, #1 → ldr x8, [x{reg}, #0x10]; ldr w8, [x8, #0xc])"
        );
        hits.push((start, helper, ((idx - 1) * 4, old_hex, new_hex, why)));
    }
    if hits.len() != 2 || hits[0].1 != hits[1].1 || hits[0].0 == hits[1].0 {
        return Err(MatchError(format!(
            "{} movie draw frame-increment sites match (need 2 distinct draws sharing their player query)",
            hits.len()
        )));
    }
    hits.sort_by_key(|(s, _, _)| *s);
    Ok(hits.into_iter().map(|(s, _, cut)| (s, vec![cut])).collect())
}

// ---------- 04007EF01F8AE000 (Fire Emblem Fortune's Weave) ----------

pub(super) fn locate_physx_dispatchers(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const CLOTH_LAMBDA_RTTI: &[u8] = b"\0NSt3__110__function6__funcIZN3wld11ClothModuleC1ERNS2_6ObjectERNS2_19ClothColliderModuleERNS2_15ClothWindModuleEE3$_0FvvEEE\0";

    fn resolve_adrp_ldr_x(img: &[u8], end_pc: i64, start_pc: i64, reg: u32) -> Option<i64> {
        let mut pc = end_pc - 4;
        let lo_bound = start_pc.max(end_pc - 36);
        while pc >= lo_bound {
            let w = rd32(img, pc as usize);
            if (w & 0xffc0_001f) == (0xf940_0000 | reg) {
                let base = (w >> 5) & 31;
                let lo = (((w >> 10) & 0xfff) as i64) * 8;
                let mut p = pc - 4;
                let p_lo = start_pc.max(pc - 36);
                while p >= p_lo {
                    if let Some((rd, pg)) = adrp_of(rd32(img, p as usize), p)
                        && rd == base
                    {
                        return Some(pg + lo);
                    }
                    p -= 4;
                }
                return None;
            }
            pc -= 4;
        }
        None
    }

    let img = module.image;
    let Some(pos) = find_bytes(img, CLOTH_LAMBDA_RTTI, module.text_end as usize, img.len()) else {
        return Err(MatchError(
            "expected unique wld::ClothModule update lambda RTTI string".into(),
        ));
    };
    if find_bytes(img, CLOTH_LAMBDA_RTTI, pos + 1, img.len()).is_some() {
        return Err(MatchError(
            "expected unique wld::ClothModule update lambda RTTI string".into(),
        ));
    }
    let name_off = (pos + 1) as i64;
    let rel = crate::fde::got_values(img);
    let ti_hits: Vec<i64> = rel
        .iter()
        .filter_map(|(slot, target)| (target == name_off && slot >= 8).then_some(slot - 8))
        .collect();
    if ti_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ClothModule lambda typeinfo, found {}",
            ti_hits.len()
        )));
    }
    let ti_off = ti_hits[0];
    let vt_hits: Vec<i64> = rel
        .iter()
        .filter_map(|(slot, target)| (target == ti_off && slot >= 8).then_some(slot - 8))
        .collect();
    if vt_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 ClothModule lambda vtable, found {}",
            vt_hits.len()
        )));
    }
    let vt_off = vt_hits[0];
    let Some(lambda_start) = rel.get(vt_off + 0x40) else {
        return Err(MatchError(
            "ClothModule lambda operator() is not a verified unwind function".into(),
        ));
    };
    let Some(&lambda_end) = module.functions.get(&lambda_start) else {
        return Err(MatchError(
            "ClothModule lambda operator() is not a verified unwind function".into(),
        ));
    };

    let mut lambda_hits = Vec::new();
    let mut pc = lambda_start;
    while pc < lambda_end - 4 {
        let w = rd32(img, pc as usize);
        let nxt = rd32(img, (pc + 4) as usize);
        if (w & 0xffff_fc1f) == 0xbd40_9c00
            && let Some(upd) = b_target(nxt, pc + 4)
            && module.functions.contains_key(&upd)
        {
            let reg = (w >> 5) & 31;
            if let Some(mgr) = resolve_adrp_ldr_x(img, pc, lambda_start, reg) {
                lambda_hits.push((pc, mgr));
            }
        }
        pc += 4;
    }
    if lambda_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Clock3.speed_scale tail-call in ClothModule lambda, found {}",
            lambda_hits.len()
        )));
    }
    let (ldr_pc, time_mgr) = lambda_hits[0];
    if module
        .function(lambda_start, Vec::new())
        .branch_targets()
        .contains(&ldr_pc)
    {
        return Err(MatchError(
            "branch targets ClothModule lambda speed_scale load".into(),
        ));
    }

    let starts = sorted_starts(module);
    let mut by_fn: BTreeMap<i64, Vec<RawCut>> = BTreeMap::new();
    let mut pc = 0i64;
    while pc < module.text_end - 8 {
        let w = rd32(img, pc as usize);
        if (w & 0xffff_fc1f) == 0xbd40_9c01 {
            let mreg = (w >> 5) & 31;
            if let Some((fn_start, fn_end)) = fn_bounds(&starts, &module.functions, pc)
                && resolve_adrp_ldr_x(img, pc, fn_start, mreg) == Some(time_mgr)
            {
                let mut movk_hits = Vec::new();
                let mut kpc = fn_start.max(pc - 32);
                while kpc < pc {
                    let kw = rd32(img, kpc as usize);
                    if (kw & 0xffff_ffe0) == 0x72a7_a100 {
                        let kreg = kw & 31;
                        let mut has_mov = false;
                        let mut p = fn_start.max(kpc - 8);
                        while p < kpc {
                            if rd32(img, p as usize) == (0x5291_1120 | kreg) {
                                has_mov = true;
                                break;
                            }
                            p += 4;
                        }
                        let has_fmov = kpc + 4 < pc
                            && rd32(img, (kpc + 4) as usize) == (0x1e27_0001 | (kreg << 5));
                        let mut has_mul1 = false;
                        let mut p = kpc + 8;
                        while p < pc {
                            if rd32(img, p as usize) == 0x1e21_0800 {
                                has_mul1 = true;
                                break;
                            }
                            p += 4;
                        }
                        let mut has_mul2 = false;
                        let mut p = pc + 4;
                        let p_hi = fn_end.min(pc + 20);
                        while p < p_hi {
                            if (rd32(img, p as usize) & 0xffff_ffe0) == 0x1e21_0800 {
                                has_mul2 = true;
                                break;
                            }
                            p += 4;
                        }
                        if has_mov && has_fmov && has_mul1 && has_mul2 {
                            movk_hits.push((kpc, kreg, kw));
                        }
                    }
                    kpc += 4;
                }
                if movk_hits.len() != 1 {
                    return Err(MatchError(format!(
                        "expected 1 1/30.0f multiplier before Clock3.speed_scale load at {pc:#x}"
                    )));
                }
                let (movk_pc, kreg, movk_word) = movk_hits[0];
                if by_fn.contains_key(&fn_start) {
                    return Err(MatchError(format!(
                        "multiple PhysX timestep sites in function {fn_start:#x}"
                    )));
                }
                let new_movk = 0x72a7_9100 | kreg;
                let new_ldr = 0xbd40_a001 | (mreg << 5);
                by_fn.insert(
                    fn_start,
                    vec![
                        (
                            movk_pc - fn_start,
                            le_hex(movk_word),
                            le_hex(new_movk),
                            "PhysX timestep base: 1/30 s to 1/60 s".into(),
                        ),
                        (
                            pc - fn_start,
                            le_hex(w),
                            le_hex(new_ldr),
                            "PhysX time scale: Clock3.speed_scale (+0x9c) to Clock3.step (+0xa0)"
                                .into(),
                        ),
                    ],
                );
            }
        }
        pc += 4;
    }
    if by_fn.len() != 2 {
        return Err(MatchError(format!(
            "expected 2 PhysX timestep dispatchers, found {}",
            by_fn.len()
        )));
    }
    Ok(by_fn.into_iter().collect())
}

/// Frostbite 2018 (Plants vs. Zombies: Battle for Neighborville, 0100C56010FD8000) reserves three
/// 2 GiB (`0x80000000`) virtual NVN arenas (including `TextureStreamingPool`), which overflows a
/// non-EVA iPhone's ~4.5–5.4 GiB alias region at startup. Locate the unique virtual-arena
/// constructor by its `nvnDeviceGetInteger(MEMORY_POOL_PAGE_SIZE = 0x3a)` query followed by the
/// three `mov w*, #0x80000000` loads (`w1` for `AllocateAddressRegion`, callee-saved `wR` for the
/// NVN virtual pool descriptor, and `w2` for the range tracker) and shrink them to 512 MiB
/// (`0x20000000`, `alias_only` so 64 GiB Mac hosts keep 2 GiB). Clang writes that `mov` as an ORR, later versions as a MOVZ, and one
/// function may hold both: each load is taken in either form and rewritten in the same one.
pub(super) fn locate_frostbite_2g_arenas(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let img = module.image;
    let starts = sorted_starts(module);
    let n = (module.text_end as usize) / 4;
    let mut hits: Vec<(i64, Vec<RawCut>)> = Vec::new();
    let mut seen_fns: HashSet<i64> = HashSet::new();

    // `orr wN, wzr, #imm` and `movz wN, #imm16, lsl #16`, without the register: 2 GiB as it is found, 512 MiB as it is written
    const ORR_2G: u32 = 0x3201_03e0;
    const ORR_512M: u32 = 0x3203_03e0;
    const MOVZ_2G: u32 = 0x52b0_0000;
    const MOVZ_512M: u32 = 0x52a4_0000;
    let is_2g = |u: u32| matches!(u & !31, ORR_2G | MOVZ_2G);
    let to_512m = |u: u32| {
        let form = if u & !31 == ORR_2G {
            ORR_512M
        } else {
            MOVZ_512M
        };
        form | (u & 31)
    };

    for i in 0..n.saturating_sub(32) {
        // mov w1, #0x3a (NVN_DEVICE_INFO_MEMORY_POOL_PAGE_SIZE)
        if rd32(img, i * 4) != 0x5280_0741 {
            continue;
        }
        let Some((fn_s, fn_e)) = fn_bounds(&starts, &module.functions, (i * 4) as i64) else {
            continue;
        };
        let end_i = ((fn_e as usize) / 4).min(i + 32).min(n);
        let mut w1_idx: Option<usize> = None;
        let mut wr_idx: Option<(usize, u32)> = None;
        let mut w2_idx: Option<usize> = None;
        for j in (i + 1)..end_i {
            let u = rd32(img, j * 4);
            if !is_2g(u) {
                continue;
            }
            let rd = u & 31;
            if rd == 1 && w1_idx.is_none() {
                w1_idx = Some(j);
            } else if (19..=28).contains(&rd) && wr_idx.is_none() {
                wr_idx = Some((j, rd));
            } else if rd == 2 && w1_idx.is_some() && w2_idx.is_none() {
                w2_idx = Some(j);
            }
        }
        let (Some(i1), Some((ir, reg)), Some(i2)) = (w1_idx, wr_idx, w2_idx) else {
            continue;
        };
        let has_bl1 = ((i1 + 1)..i2).any(|k| (rd32(img, k * 4) & 0xfc00_0000) == 0x9400_0000);
        let bl2_end = ((fn_e as usize) / 4).min(i2 + 6).min(n);
        let has_bl2 = ((i2 + 1)..bl2_end).any(|k| (rd32(img, k * 4) & 0xfc00_0000) == 0x9400_0000);
        if !has_bl1 || !has_bl2 || !seen_fns.insert(fn_s) {
            continue;
        }
        let (u1, ur, u2) = (rd32(img, i1 * 4), rd32(img, ir * 4), rd32(img, i2 * 4));
        hits.push((
            fn_s,
            vec![
                (
                    (i1 * 4) as i64 - fn_s,
                    le_hex(u1),
                    le_hex(to_512m(u1)),
                    "Frostbite virtual arena AllocateAddressRegion size: 2 GiB → 512 MiB".into(),
                ),
                (
                    (ir * 4) as i64 - fn_s,
                    le_hex(ur),
                    le_hex(to_512m(ur)),
                    format!("Frostbite virtual NVN pool descriptor size (w{reg}): 2 GiB → 512 MiB"),
                ),
                (
                    (i2 * 4) as i64 - fn_s,
                    le_hex(u2),
                    le_hex(to_512m(u2)),
                    "Frostbite virtual arena range tracker size: 2 GiB → 512 MiB".into(),
                ),
            ],
        ));
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Frostbite 2 GiB virtual arena constructor, found {}",
            hits.len()
        )));
    }
    Ok(hits)
}

#[cfg(test)]
mod unity_2018_tests {
    use super::*;

    /// The image, the functions' bounds in order, and the same by start.
    type Built = (Vec<u8>, Vec<(i64, i64)>, HashMap<i64, i64>);

    fn build_image(fns: &[(i64, Vec<u32>)]) -> Built {
        let mut img = vec![0u8; 0x2000];
        let mut function_list = Vec::new();
        let mut functions = HashMap::new();
        for (start, words) in fns {
            let end = *start + (words.len() as i64) * 4;
            for (i, &w) in words.iter().enumerate() {
                let off = (*start as usize) + i * 4;
                img[off..off + 4].copy_from_slice(&w.to_le_bytes());
            }
            function_list.push((*start, end));
            functions.insert(*start, end);
        }
        (img, function_list, functions)
    }

    fn run_2018_1(override_word: Option<(i64, usize, u32)>) -> Res<Vec<(i64, String, String)>> {
        let mut fn200 = vec![NOP, 0x710f_a33f];
        fn200.extend(std::iter::repeat_n(NOP, 22));
        fn200.extend_from_slice(&[
            0x9104_6288,
            0x889f_fd17,
            0x9102_0288,
            0xb940_0108,
            0xd65f_03c0,
        ]);
        let fn300 = vec![
            NOP,
            0x9101_0269,
            0x889f_fd28,
            0x9103_6268,
            0xb940_0108,
            NOP,
            0x9101_0269,
            0x889f_fd28,
            0x9103_6268,
            0xb940_0108,
            NOP,
            0x9101_0269,
            0x889f_fd28,
            0x7100_069f,
            0x5400_0080,
            0xf940_0be8,
            0xb940_0108,
            0x3400_0048,
            0xd65f_03c0,
        ];
        let fn500 = vec![
            NOP,
            0x9102_0269,
            0x889f_fd28,
            0x9104_6268,
            0xb940_0108,
            NOP,
            0x9102_0269,
            0x889f_fd28,
            0x9104_6268,
            0xb940_0108,
            NOP,
            0x9102_0269,
            0x889f_fd28,
            0x7100_069f,
            0x5400_0080,
            0xf940_0fe8,
            0xb940_0108,
            0x3400_0048,
            0xd65f_03c0,
        ];
        let mut fn700 = vec![NOP, 0x710f_a13f];
        fn700.extend(std::iter::repeat_n(NOP, 22));
        fn700.extend_from_slice(&[
            0x9103_6269,
            0x889f_fd37,
            0x9101_0269,
            0xb940_0129,
            0xd65f_03c0,
        ]);
        let mut fns = vec![
            (0x200, fn200),
            (0x300, fn300),
            (0x500, fn500),
            (0x700, fn700),
        ];
        if let Some((start, idx, word)) = override_word {
            for (s, ws) in &mut fns {
                if *s == start {
                    ws[idx] = word;
                }
            }
        }
        let (img, function_list, functions) = build_image(&fns);
        let mut m = Image {
            image: &img,
            text_end: 0x2000,
            function_list,
            functions,
            bodies: HashMap::new(),
            fingerprints: HashMap::new(),
            imports: None,
        };
        let got = locate_unity_2018_threaded_stream_buffer(&mut m)?;
        let mut flat = Vec::new();
        for (s, cuts) in got {
            for (off, orig, repl, _) in cuts {
                flat.push((s + off, orig, repl));
            }
        }
        Ok(flat)
    }

    #[test]
    fn unity_2018_1_threaded_stream_buffer_matches_and_rejects_mismatches() {
        let cuts = run_2018_1(None).expect("Unity 2018.1 ThreadedStreamBuffer must match");
        assert_eq!(
            cuts,
            vec![
                (0x26c, "080140b9".into(), "08fddf88".into()),
                (0x310, "080140b9".into(), "08fddf88".into()),
                (0x324, "080140b9".into(), "08fddf88".into()),
                (0x340, "080140b9".into(), "08fddf88".into()),
                (0x510, "080140b9".into(), "08fddf88".into()),
                (0x524, "080140b9".into(), "08fddf88".into()),
                (0x540, "080140b9".into(), "08fddf88".into()),
                (0x76c, "290140b9".into(), "29fddf88".into()),
            ]
        );
        for (name, bad) in [
            ("store goes to another address", (0x200, 25, 0x889f_fd37)),
            (
                "second address off another register",
                (0x200, 26, 0x9102_0268),
            ),
            ("load reads another address", (0x700, 27, 0xb940_0109)),
            ("no spin limit", (0x700, 1, NOP)),
            ("tail tests another register", (0x300, 17, 0x3400_0049)),
        ] {
            assert!(
                run_2018_1(Some(bad)).is_err(),
                "must reject mismatch: {name}"
            );
        }
    }
}
