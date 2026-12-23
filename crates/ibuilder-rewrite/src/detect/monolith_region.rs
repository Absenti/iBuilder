//! Monolith's 60 GiB allocator wrapper in `main`, found by its structure without a build ID
//! (`monolith_region.py`): places observation gate `OBS_MONOLITH_REGION` on its 60 GiB load
//! (`mov x0, #0xf00000000`) so the host decides the container size at run time from the alias
//! region's room.

use super::ue_region::plt_stubs;
use crate::fde::fde_ranges;
use ibuilder_a64::bits::rd32;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

const ALLOCATE: &str = "_ZN2nn2os21AllocateAddressRegionEPmm";
const MOV_X0_60G: u32 = 0xD2C0_01E0; // mov x0, #0xf00000000
const MOV_W1_1: u32 = 0x5280_0021; // mov w1, #1
const MOV_W2_WZR: u32 = 0x2A1F_03E2; // mov w2, wzr
const MAX_FALLBACK_INSNS: usize = 256;
const MAX_DEPTH: usize = 3;
const MAX_CALLS: u32 = 16;

#[inline]
fn is_ret(w: u32) -> bool {
    matches!(w, 0xD65F_03C0 | 0xD65F_0BFF | 0xD65F_0FFF)
}

#[inline]
fn is_b(w: u32) -> bool {
    (w & 0xFC00_0000) == 0x1400_0000
}

#[inline]
fn is_bl(w: u32) -> bool {
    (w & 0xFC00_0000) == 0x9400_0000
}

#[inline]
fn branch_target(w: u32, pc: i64) -> i64 {
    let imm = (w & 0x03FF_FFFF) as i64;
    let simm = if imm & (1 << 25) != 0 {
        imm - (1 << 26)
    } else {
        imm
    };
    pc + simm * 4
}

fn fde_map(img: &[u8], text_end: i64) -> HashMap<i64, i64> {
    let mut out = HashMap::new();
    if let Ok(ranges) = fde_ranges(img) {
        for (s, e) in ranges {
            let e = e.min(text_end);
            if s >= 0 && s < e && s % 4 == 0 && e % 4 == 0 {
                out.insert(s, e);
            }
        }
    }
    out
}

fn callees(words: &[u32], fn_start: i64, text_end: i64, fdes: &HashMap<i64, i64>) -> Vec<i64> {
    let n = words.len();
    let start_i = (fn_start / 4) as usize;
    if let Some(&fn_end) = fdes.get(&fn_start) {
        let end_i = ((fn_end / 4) as usize).min(n);
        let mut out = Vec::new();
        for (i, &w) in words.iter().enumerate().take(end_i).skip(start_i) {
            if is_bl(w) || is_b(w) {
                let t = branch_target(w, (i * 4) as i64);
                if t >= 0 && t < text_end && !(fn_start <= t && t < (end_i * 4) as i64) {
                    out.push(t);
                }
            }
        }
        return out;
    }
    let end_i = (start_i + MAX_FALLBACK_INSNS).min(n);
    let mut out = Vec::new();
    for (i, &w) in words.iter().enumerate().take(end_i).skip(start_i) {
        if is_ret(w) {
            break;
        }
        if is_bl(w) {
            let t = branch_target(w, (i * 4) as i64);
            if t >= 0 && t < text_end {
                out.push(t);
            }
        } else if is_b(w) {
            let t = branch_target(w, (i * 4) as i64);
            if t >= 0 && t < text_end && !(fn_start <= t && t < ((i + 1) * 4) as i64 + 0x100) {
                out.push(t);
                break;
            }
        }
    }
    out
}

fn reaches_allocate(
    words: &[u32],
    callee: i64,
    text_end: i64,
    alloc_stubs: &BTreeSet<i64>,
    fdes: &HashMap<i64, i64>,
) -> bool {
    let mut seen: HashSet<i64> = HashSet::new();
    seen.insert(callee);
    let mut q: VecDeque<(i64, usize)> = VecDeque::new();
    q.push_back((callee, 1));
    while let Some((fn_addr, depth)) = q.pop_front() {
        for t in callees(words, fn_addr, text_end, fdes) {
            if alloc_stubs.contains(&t) {
                return true;
            }
            if depth < MAX_DEPTH && seen.insert(t) {
                q.push_back((t, depth + 1));
            }
        }
    }
    false
}

fn callers_of(words: &[u32], target: i64) -> Vec<(i64, bool)> {
    let mut out = Vec::new();
    for (i, &w) in words.iter().enumerate() {
        if (is_bl(w) || is_b(w)) && branch_target(w, (i * 4) as i64) == target {
            out.push(((i * 4) as i64, is_bl(w)));
        }
    }
    out
}

fn count_call_sites(words: &[u32], wrapper: i64) -> u32 {
    let mut sites: HashSet<i64> = HashSet::new();
    let mut visited_thunks: HashSet<i64> = HashSet::new();
    visited_thunks.insert(wrapper);
    let mut queue: VecDeque<(i64, bool)> = callers_of(words, wrapper).into();
    while let Some((pc, bl)) = queue.pop_front() {
        if !bl && !visited_thunks.contains(&pc) {
            let up = callers_of(words, pc);
            if !up.is_empty() {
                visited_thunks.insert(pc);
                queue.extend(up);
                continue;
            }
        }
        sites.insert(pc);
    }
    (sites.len() as u32).clamp(1, MAX_CALLS)
}

/// Core search with an explicit `alloc_stubs` set (exposed for unit tests).
pub(crate) fn find_with_stubs(
    img: &[u8],
    text_end: i64,
    alloc_stubs: &BTreeSet<i64>,
) -> (Option<i64>, u32, String) {
    if alloc_stubs.is_empty() {
        return (None, 0, "no nn::os::AllocateAddressRegion import".into());
    }
    let te = (text_end.max(0) as usize).min(img.len());
    let mut needle = [0u8; 12];
    needle[0..4].copy_from_slice(&MOV_X0_60G.to_le_bytes());
    needle[4..8].copy_from_slice(&MOV_W1_1.to_le_bytes());
    needle[8..12].copy_from_slice(&MOV_W2_WZR.to_le_bytes());

    let mut cands: Vec<(i64, i64)> = Vec::new();
    let mut pos = 0usize;
    while pos < te {
        let Some(rel) = memchr::memmem::find(&img[pos..te], &needle) else {
            break;
        };
        let at = pos + rel;
        pos = at + 1;
        if !at.is_multiple_of(4) || at + 16 > te {
            continue;
        }
        let w3 = rd32(img, at + 12);
        if !is_b(w3) {
            continue;
        }
        let callee = branch_target(w3, (at + 12) as i64);
        if callee >= 0 && callee < text_end {
            cands.push((at as i64, callee));
        }
    }
    if cands.is_empty() {
        return (None, 0, "no Monolith 60 GB allocator wrapper".into());
    }
    let words: Vec<u32> = img[..te & !3]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect();
    let fdes = fde_map(img, text_end);
    let mut good: Vec<(i64, i64)> = Vec::new();
    let mut bad: Vec<(i64, i64)> = Vec::new();
    for (off, callee) in cands {
        if reaches_allocate(&words, callee, text_end, alloc_stubs, &fdes) {
            good.push((off, callee));
        } else {
            bad.push((off, callee));
        }
    }
    if good.len() > 1 {
        let list: Vec<String> = good.iter().map(|(o, _)| format!("{o:#x}")).collect();
        return (
            None,
            0,
            format!(
                "[RED] {} Monolith 60 GB allocator wrappers: {}",
                good.len(),
                list.join(", ")
            ),
        );
    }
    if good.is_empty() {
        let list: Vec<String> = bad.iter().map(|(o, c)| format!("{o:#x}->{c:#x}")).collect();
        return (
            None,
            0,
            format!(
                "[RED] Monolith 60 GB allocator wrapper shape, but callee does not reach AllocateAddressRegion: {}",
                list.join(", ")
            ),
        );
    }
    let (off, callee) = good[0];
    let count = count_call_sites(&words, off);
    let plural = if count != 1 { "s" } else { "" };
    (
        Some(off),
        count,
        format!(
            "Monolith 60 GB allocator wrapper at {off:#x} (callee {callee:#x}, {count} call site{plural})"
        ),
    )
}

/// `(wrapper_off, call_count, why)`: wrapper offset and static call-site count when Monolith's
/// 60 GB allocator wrapper is uniquely found; `(None, 0, why)` otherwise.
pub fn find_monolith_region(img: &[u8], text_end: i64) -> (Option<i64>, u32, String) {
    let alloc_stubs = plt_stubs(img, text_end, ALLOCATE);
    find_with_stubs(img, text_end, &alloc_stubs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(buf: &mut [u8], off: usize, w: u32) {
        buf[off..off + 4].copy_from_slice(&w.to_le_bytes());
    }
    fn b_to(from: usize, to: usize) -> u32 {
        let d = ((to as i64 - from as i64) / 4) as u32;
        0x1400_0000 | (d & 0x03FF_FFFF)
    }
    fn bl_to(from: usize, to: usize) -> u32 {
        let d = ((to as i64 - from as i64) / 4) as u32;
        0x9400_0000 | (d & 0x03FF_FFFF)
    }

    #[test]
    fn finds_unique_wrapper_and_counts_call_sites_through_thunk() {
        let mut img = vec![0u8; 0x200];
        let stub = 0x180usize;
        let alloc_fn = 0x100usize;
        let wrapper = 0x40usize;
        let thunk = 0x80usize;

        // wrapper at 0x40 -> b alloc_fn
        put(&mut img, wrapper, MOV_X0_60G);
        put(&mut img, wrapper + 4, MOV_W1_1);
        put(&mut img, wrapper + 8, MOV_W2_WZR);
        put(&mut img, wrapper + 12, b_to(wrapper + 12, alloc_fn));

        // alloc_fn at 0x100 -> bl stub; ret
        put(&mut img, alloc_fn, bl_to(alloc_fn, stub));
        put(&mut img, alloc_fn + 4, 0xD65F_03C0);

        // direct caller at 0x10, and a tail-call thunk at 0x80 called from 0x20
        put(&mut img, 0x10, bl_to(0x10, wrapper));
        put(&mut img, thunk, b_to(thunk, wrapper));
        put(&mut img, 0x20, bl_to(0x20, thunk));

        let mut stubs = BTreeSet::new();
        stubs.insert(stub as i64);
        let (off, count, why) = find_with_stubs(&img, 0x200, &stubs);
        assert_eq!(off, Some(wrapper as i64), "{why}");
        assert_eq!(count, 2);
    }

    #[test]
    fn rejects_wrapper_not_reaching_allocate() {
        let mut img = vec![0u8; 0x100];
        let wrapper = 0x20usize;
        let dead_fn = 0x60usize;
        put(&mut img, wrapper, MOV_X0_60G);
        put(&mut img, wrapper + 4, MOV_W1_1);
        put(&mut img, wrapper + 8, MOV_W2_WZR);
        put(&mut img, wrapper + 12, b_to(wrapper + 12, dead_fn));
        put(&mut img, dead_fn, 0xD65F_03C0);

        let mut stubs = BTreeSet::new();
        stubs.insert(0xc0);
        let (off, _, why) = find_with_stubs(&img, 0x100, &stubs);
        assert!(off.is_none());
        assert!(why.starts_with("[RED] "), "{why}");
    }
}
