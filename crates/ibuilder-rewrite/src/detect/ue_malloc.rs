//! Unreal Engine 4 / 5's FMallocBinned3 in any module, found by what the engine itself holds, without a build ID
//! (`ue_malloc.py`). The chain, each link unique or nothing is cut: the allocator's name (UTF-8 or UTF-16 "Binned3"), its
//! getter (GetDescriptiveName), the one data word holding the getter (a vtable slot), the constructor (the one
//! function other than the vtable's two destructors that stores the vtable's address), and its call sites.

use super::{find, text, word};
use crate::fde::{Rel, try_got_values};
use ibuilder_a64::bits::{adrp_page, is_adrp, rd64};
use std::collections::{BTreeMap, BTreeSet};

/// the getter's slot -> the slot layouts of hle_uemalloc.c
fn layout(slot: i64) -> Option<&'static str> {
    match slot {
        17 => Some("Unreal Engine 4.24"),
        19 => Some("Unreal Engine 4.26 / 4.27"),
        22 => Some("Unreal Engine 5"),
        23 => Some("Unreal Engine 4.27 with async trim"),
        26 => Some("Unreal Engine 5.5 / 5.6"),
        _ => None,
    }
}
/// getter slot -> (Malloc, Free) vtable slots in hle_uemalloc.c
fn alloc_slots(slot: i64) -> Option<(i64, i64)> {
    match slot {
        17 => Some((3, 5)),
        19 => Some((3, 7)),
        22 => Some((6, 10)),
        23 => Some((3, 7)),
        26 => Some((6, 10)),
        _ => None,
    }
}
const TLS_SET_ALLOC: &str = "_ZN2nn2os32SetMemoryAllocatorForThreadLocalEPFPvmmEPFvS1_mE";
const RET: u32 = 0xD65F03C0;
/// `ret`, `retaa`, `retab` (pointer authentication; `ue_malloc.py::RETS`).
#[inline]
fn is_ret(w: u32) -> bool {
    matches!(w, RET | 0xD65F0BFF | 0xD65F0FFF)
}
const TYPE_NAME: &[u8] = b"14FMallocBinned3\0";

pub struct Found {
    pub calls: Vec<i64>,
    pub vtable: i64,
    pub slot: i64,
    /// (the allocator's global, the GOT slot that holds the address of that global) when the constructor publishes
    /// both before returning (UE 5.7.3): the observation gate replays the two stores
    pub publish: Option<(i64, i64)>,
    /// devirtualized tail calls in `nn::os::SetMemoryAllocatorForThreadLocal` callbacks: `(branch_pc, vtable_slot)`
    pub tls_calls: Vec<(i64, i64)>,
}

/// `loader_census.adrp`: (rd, page)
fn adrp_of(w: u32, pc: i64) -> Option<(u32, i64)> {
    is_adrp(w).then_some((w & 31, adrp_page(w, pc)))
}
/// `loader_census.addimm`: (rd, rn, imm12)
fn addimm(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffc00000 == 0x91000000).then_some((w & 31, (w >> 5) & 31, ((w >> 10) & 0xfff) as i64))
}
/// `loader_census.ldr64`: (rt, rn, byte offset)
fn ldr64(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffc00000 == 0xf9400000).then_some((
        w & 31,
        (w >> 5) & 31,
        ((w >> 10) & 0xfff) as i64 * 8,
    ))
}

/// `publication`: match the constructor's final stores: global = this; **got_slot = &global
fn publication(
    img: &[u8],
    ctor: i64,
    text_end: i64,
    data_off: i64,
    data_end: i64,
    rel: &Rel,
) -> Option<(i64, i64)> {
    let w = |a: i64| word(img, a);
    let end = (ctor..text_end.min(ctor + 0x1000))
        .step_by(4)
        .find(|&p| is_ret(w(p)))?;
    // The object is copied from x0 to a callee-saved register in the prologue.
    let saved: BTreeSet<u32> = (ctor..end.min(ctor + 64))
        .step_by(4)
        .map(w)
        .filter(|&x| x & 0xffffffe0 == 0xaa0003e0 && (19..=28).contains(&(x & 31)))
        .map(|x| x & 31)
        .collect();
    let mut matches = Vec::new();
    for p in ((ctor.max(end - 0x80))..end - 24).step_by(4) {
        let (Some(first), Some(got), again) = (
            adrp_of(w(p), p),
            adrp_of(w(p + 4), p + 4),
            adrp_of(w(p + 12), p + 12),
        ) else {
            continue;
        };
        if Some(first) != again || first.0 == got.0 || first.0 == 31 || got.0 == 31 {
            continue;
        }
        let (store, add, load) = (w(p + 8), addimm(w(p + 16)), ldr64(w(p + 20)));
        let (base, page) = first;
        if store & 0xffc003e0 != 0xf9000000 | base << 5 || !saved.contains(&(store & 31)) {
            continue;
        }
        let offset = ((store >> 10) & 0xfff) as i64 * 8;
        let Some(load) = load else { continue };
        if add != Some((base, base, offset)) || (load.0, load.1) != (got.0, got.0) {
            continue;
        }
        if w(p + 24) != 0xf9000000 | got.0 << 5 | base {
            continue;
        }
        let (global_addr, got_slot) = (page + offset, got.1 + load.2);
        let Some(pointer_addr) = rel.get(got_slot) else {
            continue;
        };
        if pointer_addr == global_addr || pointer_addr % 8 != 0 {
            continue;
        }
        if data_off <= global_addr
            && global_addr <= data_end - 8
            && data_off <= pointer_addr
            && pointer_addr <= data_end - 8
        {
            matches.push((global_addr, got_slot));
        }
    }
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

fn is_adrp_rd(w: u32, rd: u32) -> bool {
    is_adrp(w) && w & 31 == rd
}

/// (Some(found), reason) when the chain holds; (None, why not) otherwise, with why starting "[RED] " when the
/// allocator is there but cannot be replaced (its pools would take the address space)
pub fn find_malloc(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<Found>, String) {
    let mut names = Vec::new();
    let utf16: Vec<u8> = "Binned3\0"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    for (name, width) in [(b"Binned3\0".to_vec(), 1i64), (utf16, 2)] {
        let mut s = find(img, &name, ro_off, data_off);
        while let Some(p) = s {
            let p = p as i64;
            if p % width == 0
                && (p == ro_off
                    || img[(p - width) as usize..p as usize]
                        .iter()
                        .all(|&b| b == 0))
            {
                names.push(p);
            }
            s = find(img, &name, p + 1, data_off);
        }
    }
    if names.is_empty() {
        return (None, "no FMallocBinned3 name".into());
    }
    if names.len() > 1 {
        let mut sorted = names.clone();
        sorted.sort();
        let l: Vec<String> = sorted.iter().map(|x| format!("{x:#x}")).collect();
        return (
            None,
            format!(
                "[RED] {} FMallocBinned3 names: {}",
                names.len(),
                l.join(", ")
            ),
        );
    }
    let s = names[0];
    let mut tail = Vec::new();
    tail.extend((0x91000000u32 | ((s & 0xFFF) as u32) << 10).to_le_bytes()); // add x0, x0, #lo
    tail.extend(RET.to_le_bytes());
    let mut getters = Vec::new();
    let mut a: i64 = -1;
    loop {
        match find(img, &tail, a + 1, text_end) {
            None => break,
            Some(p) => {
                let p = p as i64;
                a = p;
                if p % 4 == 0
                    && p >= 4
                    && is_adrp_rd(word(img, p - 4), 0)
                    && adrp_page(word(img, p - 4), p - 4) == (s & !0xFFF)
                {
                    getters.push(p - 4);
                }
            }
        }
    }
    if getters.len() != 1 {
        return (
            None,
            format!(
                "[RED] FMallocBinned3 name at {s:#x}: {} getters",
                getters.len()
            ),
        );
    }
    let g = getters[0];
    // a module whose relocation table runs off the image is damaged (the Python's reader raises there): said, not guessed at
    let rel: Rel = match try_got_values(img) {
        Ok(r) => r,
        Err(e) => {
            return (
                None,
                format!(
                    "[RED] FMallocBinned3 name at {s:#x}: the module's relocations cannot be read ({e})"
                ),
            );
        }
    };
    let value = |a: i64| -> i64 { rel.get(a).unwrap_or_else(|| rd64(img, a as usize) as i64) };
    let mut slots: Vec<i64> = rel
        .iter()
        .filter(|&(o, v)| v == g && o >= data_off)
        .map(|x| x.0)
        .collect();
    // values in place (a module without relative relocations, or RELR)
    let gb = (g as u64).to_le_bytes();
    let mut a = data_off - 8;
    loop {
        // img.find(pack('<Q', g), a + 8)
        match find(img, &gb, a + 8, img.len() as i64) {
            None => break,
            Some(p) => {
                a = p as i64;
                if a % 8 == 0 && !slots.contains(&a) {
                    slots.push(a);
                }
            }
        }
    }
    if slots.len() != 1 {
        return (
            None,
            format!(
                "[RED] FMallocBinned3 getter at {g:#x}: {} vtable slots",
                slots.len()
            ),
        );
    }
    let is_code = |v: i64| 0 < v && v < text_end && v % 4 == 0;
    let mut vt = slots[0];
    while vt - 8 >= data_off && is_code(value(vt - 8)) {
        vt -= 8;
    }
    let slot = (slots[0] - vt) / 8;
    if vt - 16 < data_off || value(vt - 16) != 0 {
        return (
            None,
            format!("[RED] FMallocBinned3 vtable at {vt:#x}: no zero offset-to-top word"),
        );
    }
    let typeinfo = value(vt - 8);
    if typeinfo != 0 {
        if typeinfo % 8 != 0 || !(data_off <= typeinfo && typeinfo <= img.len() as i64 - 16) {
            return (
                None,
                format!(
                    "[RED] FMallocBinned3 vtable at {vt:#x}: invalid RTTI pointer {typeinfo:#x}"
                ),
            );
        }
        // Itanium typeinfo stores its mangled name immediately after its own vptr.
        let name = value(typeinfo + 8);
        if !(ro_off <= name && name < data_off)
            || img.get(name as usize..(name as usize).saturating_add(TYPE_NAME.len()))
                != Some(TYPE_NAME)
        {
            return (
                None,
                format!(
                    "[RED] FMallocBinned3 vtable at {vt:#x}: RTTI does not name FMallocBinned3"
                ),
            );
        }
    }
    let Some(lay) = layout(slot) else {
        return (
            None,
            format!(
                "[RED] FMallocBinned3 vtable at {vt:#x}: the name getter is slot {slot}, a slot layout the host does not know"
            ),
        );
    };
    let dtors: BTreeSet<i64> = [value(vt), value(vt + 8)].into_iter().collect();
    // direct calls and jumps in the text: bl (top bits 100101) and b (000101), by target
    let t = text(img, text_end);
    let (mut bl, mut b): (BTreeMap<i64, Vec<i64>>, BTreeMap<i64, Vec<i64>>) =
        (BTreeMap::new(), BTreeMap::new());
    let mut a = 0usize;
    while a + 4 <= t.len() {
        let top = t[a + 3];
        if matches!(top, 0x94..=0x97 | 0x14..=0x17) {
            let w = word(img, a as i64);
            let tg = a as i64 + ((((w & 0x3FFFFFF) ^ 0x2000000) as i64) - 0x2000000) * 4;
            (if w >> 26 == 0x25 { &mut bl } else { &mut b })
                .entry(tg)
                .or_default()
                .push(a as i64);
        }
        a += 4;
    }
    // stores of the vtable's address: add xD, xN, #lo (after an adrp xN of its page), then str xD, [xM]
    let lo = (vt & 0xFFF) as u32;
    let hi_byte = (lo >> 6) as u8;
    let mut ctors: BTreeSet<i64> = BTreeSet::new();
    let mut a = 0usize;
    while a + 4 <= t.len() {
        if t[a + 2] == hi_byte && t[a + 3] == 0x91 {
            let w = word(img, a as i64);
            if (w >> 10) & 0xFFF == lo {
                let (n, d) = ((w >> 5) & 31, w & 31);
                let ai = a as i64;
                // the str of the vtable's address comes within 128 bytes of its add, before any return (ret, retaa, retab)
                let str_vt = 0xF9000000 | d;
                if (((ai - 32).max(0))..ai).step_by(4).any(|p| {
                    is_adrp_rd(word(img, p), n) && adrp_page(word(img, p), p) == (vt & !0xFFF)
                }) && (ai + 4..text_end.min(ai + 128))
                    .step_by(4)
                    .map(|q| word(img, q))
                    .find(|&w| w & 0xFFFFFC1F == str_vt || is_ret(w))
                    .is_some_and(|w| w & 0xFFFFFC1F == str_vt)
                {
                    let start = bl
                        .keys()
                        .chain(b.keys())
                        .chain(dtors.iter())
                        .filter(|&&t| t <= ai)
                        .max()
                        .copied();
                    match start {
                        Some(start) if !(start..ai).step_by(4).any(|q| is_ret(word(img, q))) => {
                            if !dtors.contains(&start) {
                                ctors.insert(start);
                            }
                        }
                        _ => {
                            return (
                                None,
                                format!(
                                    "[RED] FMallocBinned3 vtable at {vt:#x}: no function start for its store at {ai:#x}"
                                ),
                            );
                        }
                    }
                }
            }
        }
        a += 4;
    }
    if ctors.len() != 1 {
        let l: Vec<String> = ctors.iter().map(|x| format!("{x:#x}")).collect();
        return (
            None,
            format!(
                "[RED] FMallocBinned3 vtable at {vt:#x}: {} constructors ({})",
                ctors.len(),
                l.join(", ")
            ),
        );
    }
    let c = *ctors.iter().next().unwrap();
    let mut calls = bl.get(&c).cloned().unwrap_or_default();
    calls.sort();
    let jumps = b.get(&c).map(|v| v.len()).unwrap_or(0);
    if calls.is_empty() || jumps != 0 {
        return (
            None,
            format!(
                "[RED] FMallocBinned3 constructor at {c:#x}: {} calls and {jumps} jumps, not calls alone",
                calls.len()
            ),
        );
    }
    let publish = publication(img, c, text_end, data_off, data_end, &rel);
    let detail = match publish {
        Some((g, s)) => {
            format!(", publishes the allocator at {g:#x} and its address through GOT slot {s:#x}")
        }
        None => String::new(),
    };
    let cl: Vec<String> = calls.iter().map(|x| format!("{x:#x}")).collect();
    let why = format!(
        "FMallocBinned3 ({lay}): its constructor at {c:#x}, called at {}; its vtable {vt:#x}, the name getter slot {slot}{detail}",
        cl.join(", ")
    );
    (
        Some(Found {
            calls,
            vtable: vt,
            slot,
            publish,
            tls_calls: Vec::new(),
        }),
        why,
    )
}

/// If `target` is an AArch64 PLT stub (`adrp x16; ldr x17, [x16, #off]; add x16, x16, #off; br x17`),
/// return its imported symbol name from `DT_JMPREL`.
fn plt_symbol(img: &[u8], text_end: i64, target: i64) -> Option<String> {
    if target < 0 || target + 16 > text_end || target % 4 != 0 {
        return None;
    }
    let w0 = word(img, target);
    let w1 = word(img, target + 4);
    let w3 = word(img, target + 12);
    let r0 = adrp_of(w0, target)?;
    let l1 = ldr64(w1)?;
    if r0.0 != 16 || (l1.0, l1.1) != (17, 16) || w3 != 0xD61F_0220 {
        return None;
    }
    let got = (r0.1 + l1.2) as u64;
    if img.len() < 8 {
        return None;
    }
    let mod0 = word(img, 4) as usize;
    if mod0 + 8 > img.len() || &img[mod0..mod0 + 4] != b"MOD0" {
        return None;
    }
    let dyn_rel = i32::from_le_bytes(img[mod0 + 4..mod0 + 8].try_into().ok()?) as isize;
    let dyn_off = (mod0 as isize).checked_add(dyn_rel)?;
    if dyn_off < 0 || dyn_off as usize >= img.len() {
        return None;
    }
    let dyn_off = dyn_off as usize;
    let mut tags: BTreeMap<i64, u64> = BTreeMap::new();
    for k in 0..4096usize {
        let off = dyn_off + k * 16;
        if off + 16 > img.len() {
            break;
        }
        let t = i64::from_le_bytes(img[off..off + 8].try_into().ok()?);
        let v = u64::from_le_bytes(img[off + 8..off + 16].try_into().ok()?);
        if t == 0 {
            break;
        }
        tags.entry(t).or_insert(v);
    }
    let symtab = *tags.get(&6)? as usize;
    let strtab = *tags.get(&5)? as usize;
    let jmprel = *tags.get(&23)? as usize;
    let pltrelsz = *tags.get(&2).unwrap_or(&0) as usize;
    let mut off = jmprel;
    while off
        .checked_add(24)
        .is_some_and(|e| e <= jmprel.saturating_add(pltrelsz) && e <= img.len())
    {
        let r_off = u64::from_le_bytes(img[off..off + 8].try_into().ok()?);
        let r_info = u64::from_le_bytes(img[off + 8..off + 16].try_into().ok()?);
        if r_off == got {
            let sym_off = symtab.checked_add(((r_info >> 32) as usize).checked_mul(24)?)?;
            if sym_off.checked_add(4).is_none_or(|e| e > img.len()) {
                return None;
            }
            let st_name = u32::from_le_bytes(img[sym_off..sym_off + 4].try_into().ok()?) as usize;
            let start = strtab.checked_add(st_name)?;
            if start >= img.len() {
                return None;
            }
            let end = img[start..]
                .iter()
                .position(|&b| b == 0)
                .map(|p| start + p)?;
            if end > start {
                return Some(String::from_utf8_lossy(&img[start..end]).into_owned());
            }
            return None;
        }
        off += 24;
    }
    None
}

/// Devirtualized tail calls in `nn::os::SetMemoryAllocatorForThreadLocal` callbacks right after a static
/// `FMallocBinned3` constructor call (`ue_malloc.py::tls_virtual_calls`).
/// Returns `[(branch_pc, vtable_slot), ...]` to redirect through `[x0]->vtable[vtable_slot]`.
pub fn tls_virtual_calls(img: &[u8], text_end: i64, calls: &[i64], slot: i64) -> Vec<(i64, i64)> {
    let Some((malloc_slot, free_slot)) = alloc_slots(slot) else {
        return Vec::new();
    };
    if calls.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &c in calls {
        let mut pre: BTreeMap<u32, i64> = BTreeMap::new();
        for p in ((c - 32).max(0)..c).step_by(4) {
            let w = word(img, p);
            if b_target(w, p).is_some() || (w & 0xFFFF_FC1F) == 0xD63F_0000 {
                pre.clear();
                continue;
            }
            track_addr(w, p, &mut pre);
        }
        let Some(&obj) = pre.get(&0) else {
            continue;
        };
        let mut post: BTreeMap<u32, i64> = BTreeMap::new();
        let mut cbs: Option<(i64, i64)> = None;
        for p in ((c + 4)..text_end.min(c + 0x60)).step_by(4) {
            let w = word(img, p);
            if let Some((_, dst)) = b_target(w, p) {
                if plt_symbol(img, text_end, dst).as_deref() == Some(TLS_SET_ALLOC)
                    && let (Some(&cb0), Some(&cb1)) = (post.get(&0), post.get(&1))
                {
                    cbs = Some((cb0, cb1));
                }
                break;
            }
            if is_ret(w) || (w & 0xFFFF_FC1F) == 0xD61F_0000 {
                break;
            }
            track_addr(w, p, &mut post);
        }
        let Some((cb0, cb1)) = cbs else {
            continue;
        };
        for (cb, vslot) in [(cb0, malloc_slot), (cb1, free_slot)] {
            if !(0 <= cb && cb < text_end && cb % 4 == 0) {
                continue;
            }
            let mut st: BTreeMap<u32, i64> = BTreeMap::new();
            for p in (cb..text_end.min(cb + 0x80)).step_by(4) {
                let w = word(img, p);
                if let Some((is_bl, dst)) = b_target(w, p)
                    && !is_bl
                {
                    if 0 <= dst
                        && dst < text_end
                        && !(cb <= dst && dst < cb + 0x80)
                        && st.get(&0) == Some(&obj)
                    {
                        out.push((p, vslot));
                    }
                    break;
                }
                if is_ret(w) || (w & 0xFFFF_FC1F) == 0xD61F_0000 || w == 0 {
                    break;
                }
                track_addr(w, p, &mut st);
            }
        }
    }
    out
}

/// UE3 inlined `FMallocBinned` constructor setup (`ue_malloc.py::find_ue3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ue3Found {
    pub obj: i64,
    pub vtable: i64,
    pub cut_site: i64,
    pub cut_insn: u32,
}

fn adr_of(w: u32, pc: i64) -> Option<(u32, i64)> {
    if (w & 0x9F00_0000) != 0x1000_0000 {
        return None;
    }
    let imm = (((w >> 5) & 0x7FFFF) << 2) | ((w >> 29) & 3);
    let simm = if imm & (1 << 20) != 0 {
        imm as i64 - (1i64 << 21)
    } else {
        imm as i64
    };
    Some((w & 31, pc + simm))
}

fn b_target(w: u32, pc: i64) -> Option<(bool, i64)> {
    if (w & 0x7C00_0000) != 0x1400_0000 {
        return None;
    }
    let imm = (w & 0x03FF_FFFF) as i64;
    let simm = if imm & 0x0200_0000 != 0 {
        imm - 0x0400_0000
    } else {
        imm
    };
    Some(((w >> 31) != 0, pc + simm * 4))
}

fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    if at < 0 || (at as usize) + 8 > img.len() {
        return None;
    }
    let w0 = word(img, at);
    let w1 = word(img, at + 4);
    if (w0 & 0x9F00_0000) != 0x9000_0000 || (w1 & 0xFF80_0000) != 0x9100_0000 {
        return None;
    }
    let rd = w0 & 0x1F;
    if (w1 & 0x1F) != rd || ((w1 >> 5) & 0x1F) != rd {
        return None;
    }
    let page = adrp_page(w0, at);
    let mut off = ((w1 >> 10) & 0xFFF) as i64;
    if (w1 >> 22) & 1 != 0 {
        off <<= 12;
    }
    Some(page + off)
}

fn track_addr(w: u32, pc: i64, state: &mut BTreeMap<u32, i64>) {
    if let Some((rd, page)) = adrp_of(w, pc) {
        state.insert(rd, page);
        return;
    }
    if let Some((rd, addr)) = adr_of(w, pc) {
        state.insert(rd, addr);
        return;
    }
    if let Some((rd, rn, imm)) = addimm(w) {
        if let Some(&base) = state.get(&rn) {
            state.insert(rd, base + imm);
        } else {
            state.remove(&rd);
        }
        return;
    }
    if (w & 0x1C00_0000) == 0x1400_0000 && (w & 0xFFF0_0000) != 0xD530_0000 {
        return;
    }
    if (w & 0x0A00_0000) == 0x0800_0000 {
        if (w & 0x3A00_0000) == 0x2800_0000 {
            if (w >> 22) & 1 != 0 {
                state.remove(&(w & 31));
                state.remove(&((w >> 10) & 31));
            }
            if (w >> 23) & 1 != 0 || ((w >> 24) & 1) == 0 {
                state.remove(&((w >> 5) & 31));
            }
        } else {
            let load = if (w & 0x3B00_0000) == 0x3900_0000 {
                ((w >> 22) & 3) != 0
            } else {
                ((w >> 22) & 3) != 0
                    || matches!(
                        w & 0x3F00_0000,
                        0x0800_0000 | 0x1800_0000 | 0x5800_0000 | 0x9800_0000
                    )
            };
            if load {
                state.remove(&(w & 31));
            }
        }
        return;
    }
    state.remove(&(w & 31));
}

/// Core `find_ue3` logic with precomputed caller maps (exposed for unit tests).
#[allow(clippy::too_many_arguments)]
pub(crate) fn find_ue3_raw(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    data_end: i64,
    functions: &std::collections::HashMap<i64, i64>,
    acq: &BTreeMap<i64, Vec<i64>>,
    rel_callers: &BTreeMap<i64, Vec<i64>>,
    relmap: &BTreeMap<i64, i64>,
) -> (Option<Ue3Found>, String) {
    const POOL_37GB: [u8; 8] = [0x01, 0x00, 0xa8, 0xd2, 0x21, 0x01, 0xc0, 0xf2];
    if find(img, &POOL_37GB, 0, text_end).is_none() {
        return (None, String::new());
    }
    let hits: Vec<i64> = acq
        .keys()
        .copied()
        .filter(|s| {
            rel_callers.contains_key(s)
                && functions
                    .get(s)
                    .is_some_and(|&e| find(img, &POOL_37GB, *s, e).is_some())
        })
        .collect();
    if hits.is_empty() {
        return (None, String::new());
    }
    if hits.len() != 1 {
        return (
            None,
            format!(
                "[RED] UE3 GMalloc: expected 1 guarded 37 GB pool setup, found {}",
                hits.len()
            ),
        );
    }
    let start = hits[0];
    let end = functions[&start];
    if acq[&start].len() != 1 || rel_callers[&start].len() != 1 {
        return (
            None,
            format!(
                "[RED] UE3 GMalloc: expected 1 __cxa_guard acquire/release pair inside {start:#x}"
            ),
        );
    }
    let acq_bl = start + acq[&start][0];
    let rel_bl = start + rel_callers[&start][0];
    if acq_bl < start + 8 || rel_bl < start + 8 || acq_bl >= rel_bl {
        return (
            None,
            format!("[RED] UE3 GMalloc: unexpected __cxa_guard order inside {start:#x}"),
        );
    }
    let guard_ptr = adrp_add_target(img, acq_bl - 8);
    let rel_setup = rel_bl - 8;
    if guard_ptr.is_none() || adrp_add_target(img, rel_setup) != guard_ptr {
        return (
            None,
            format!("[RED] UE3 GMalloc: __cxa_guard address mismatch inside {start:#x}"),
        );
    }
    let cbz_hits: Vec<i64> = ((acq_bl + 4)..(acq_bl + 20).min(end))
        .step_by(4)
        .filter(|&p| (word(img, p) & 0xFF00_001F) == 0x3400_0000)
        .collect();
    if cbz_hits.len() != 1 {
        return (
            None,
            format!("[RED] UE3 GMalloc: expected 1 cbz guard check after {acq_bl:#x}"),
        );
    }
    let site = cbz_hits[0] + 4;
    if site >= rel_setup || (word(img, site) & 0x9F00_0000) != 0x9000_0000 {
        return (
            None,
            format!("[RED] UE3 GMalloc: expected adrp at constructor start {site:#x}"),
        );
    }
    let vt_reg = word(img, site) & 31;

    let mut state: BTreeMap<u32, i64> = BTreeMap::new();
    for p in ((acq_bl + 4)..site).step_by(4) {
        let w = word(img, p);
        if b_target(w, p).is_none() {
            track_addr(w, p, &mut state);
        }
    }
    let (mut obj, mut vt): (Option<i64>, Option<i64>) = (None, None);
    for p in (site..(site + 32).min(rel_setup)).step_by(4) {
        let w = word(img, p);
        track_addr(w, p, &mut state);
        if (w & 0xFFE0_FC00) == 0xF900_0000 && (w & 31) == vt_reg {
            let base_reg = (w >> 5) & 31;
            vt = state.get(&vt_reg).copied();
            obj = state.get(&base_reg).copied();
            break;
        }
    }
    let (Some(obj), Some(vt)) = (obj, vt) else {
        return (
            None,
            format!("[RED] UE3 GMalloc: missing vtable store from {site:#x}"),
        );
    };
    if !(data_off <= obj && obj <= data_end - 8) {
        return (
            None,
            format!("[RED] UE3 GMalloc: allocator object {obj:#x} outside writable data"),
        );
    }
    if !(ro_off <= vt && vt <= img.len() as i64 - 25 * 8) || (vt & 7) != 0 {
        return (
            None,
            format!("[RED] UE3 GMalloc: vtable {vt:#x} out of range"),
        );
    }
    for k in 0..25i64 {
        let slot_addr = vt + 8 * k;
        let t = relmap
            .get(&slot_addr)
            .copied()
            .unwrap_or_else(|| rd64(img, slot_addr as usize) as i64);
        if !(0 < t && t < text_end) {
            return (
                None,
                format!("[RED] UE3 GMalloc: vtable {vt:#x} lacks 25 text slots"),
            );
        }
    }
    let disp = ((rel_setup - site) / 4) as u32;
    let cut_insn = 0x1400_0000 | (disp & 0x03FF_FFFF);
    (
        Some(Ue3Found {
            obj,
            vtable: vt,
            cut_site: site,
            cut_insn,
        }),
        format!("UE3 GMalloc at {obj:#x}, vtable {vt:#x}, cut {site:#x}"),
    )
}

/// Find UE3's inlined `FMallocBinned` constructor setup guarded by `__cxa_guard_acquire` / `__cxa_guard_release`.
pub fn find_ue3(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<Ue3Found>, String) {
    const POOL_37GB: [u8; 8] = [0x01, 0x00, 0xa8, 0xd2, 0x21, 0x01, 0xc0, 0xf2];
    if find(img, &POOL_37GB, 0, text_end).is_none() {
        return (None, String::new());
    }
    let Ok(mut module) = crate::matching::Image::new(img, text_end) else {
        return (None, String::new());
    };
    let acq: BTreeMap<i64, Vec<i64>> = module.callers("__cxa_guard_acquire").into_iter().collect();
    let rel_callers: BTreeMap<i64, Vec<i64>> =
        module.callers("__cxa_guard_release").into_iter().collect();
    let relmap: BTreeMap<i64, i64> = try_got_values(img).unwrap_or_default().iter().collect();
    find_ue3_raw(
        img,
        text_end,
        ro_off,
        data_off,
        data_end,
        &module.functions,
        &acq,
        &rel_callers,
        &relmap,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibuilder_a64::asm;

    fn put32(buf: &mut [u8], off: usize, w: u32) {
        buf[off..off + 4].copy_from_slice(&w.to_le_bytes());
    }
    fn put64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn find_ue3_detects_guarded_37gb_constructor() {
        // Layout: text [0, 0x1000), ro [0x1000, 0x2000), data [0x2000, 0x3000)
        let mut img = vec![0u8; 0x3000];
        let fn_start = 0x100usize;
        let guard_va = 0x2100i64;
        let obj_va = 0x2200i64;
        let vt_va = 0x1100i64;

        // Populate 25 valid text pointers at vt_va
        for k in 0..25 {
            put64(&mut img, vt_va as usize + k * 8, 0x40 + (k as u64) * 4);
        }

        // acq_bl at fn_start + 8: adrp x0, guard; add x0, x0, #0x100; bl acq
        put32(
            &mut img,
            fn_start,
            asm::adrp(0, fn_start as i64, guard_va).unwrap(),
        );
        put32(
            &mut img,
            fn_start + 4,
            asm::addi(0, 0, (guard_va & 0xfff) as u32, 0),
        );
        put32(&mut img, fn_start + 8, 0x9400_0000); // bl acq
        // obj address setup before cbz
        put32(
            &mut img,
            fn_start + 12,
            asm::adrp(19, (fn_start + 12) as i64, obj_va).unwrap(),
        );
        put32(
            &mut img,
            fn_start + 16,
            asm::addi(19, 19, (obj_va & 0xfff) as u32, 0),
        );
        put32(&mut img, fn_start + 20, 0x3400_0040); // cbz w0, ...
        // constructor site at fn_start + 24: adrp x8, vt; add x8, x8, #0x100; str x8, [x19]
        let site = fn_start + 24;
        put32(&mut img, site, asm::adrp(8, site as i64, vt_va).unwrap());
        put32(
            &mut img,
            site + 4,
            asm::addi(8, 8, (vt_va & 0xfff) as u32, 0),
        );
        put32(&mut img, site + 8, 0xF900_0268); // str x8, [x19]
        // 37 GB pool setup
        put32(&mut img, site + 12, 0xD2A8_0001);
        put32(&mut img, site + 16, 0xF2C0_0121);
        // rel_setup at site + 20: adrp x0, guard; add x0, x0, #0x100; bl rel
        let rel_setup = site + 20;
        put32(
            &mut img,
            rel_setup,
            asm::adrp(0, rel_setup as i64, guard_va).unwrap(),
        );
        put32(
            &mut img,
            rel_setup + 4,
            asm::addi(0, 0, (guard_va & 0xfff) as u32, 0),
        );
        put32(&mut img, rel_setup + 8, 0x9400_0000); // bl rel

        let functions: std::collections::HashMap<i64, i64> =
            [(fn_start as i64, (rel_setup + 16) as i64)]
                .into_iter()
                .collect();
        let acq: BTreeMap<i64, Vec<i64>> = [(fn_start as i64, vec![8])].into_iter().collect();
        let rel_callers: BTreeMap<i64, Vec<i64>> =
            [(fn_start as i64, vec![(rel_setup + 8 - fn_start) as i64])]
                .into_iter()
                .collect();
        let relmap = BTreeMap::new();

        let (found, why) = find_ue3_raw(
            &img,
            0x1000,
            0x1000,
            0x2000,
            0x3000,
            &functions,
            &acq,
            &rel_callers,
            &relmap,
        );
        let f = found.expect(&why);
        assert_eq!(f.obj, obj_va);
        assert_eq!(f.vtable, vt_va);
        assert_eq!(f.cut_site, site as i64);
        assert_eq!(f.cut_insn, 0x1400_0005); // b +20
    }

    #[test]
    fn tls_virtual_calls_detects_devirtualized_malloc_and_free() {
        // Synthetic image with MOD0 -> .dynamic -> DT_SYMTAB/DT_STRTAB/DT_JMPREL,
        // a PLT stub for SetMemoryAllocatorForThreadLocal, a constructor call site,
        // and two TLS callbacks tail-branching with x0 == static allocator object.
        let mut img = vec![0u8; 0x3000];
        let text_end = 0x1000i64;
        let obj_va = 0x2200i64;
        let got_va = 0x2080i64;
        let plt_va = 0x0500i64;
        let malloc_ext = 0x0900i64;
        let free_ext = 0x0940i64;
        let cb_alloc = 0x0600i64;
        let cb_free = 0x0700i64;
        let ctor_call = 0x0110i64;

        // MOD0 pointer at offset 4 -> 0x1000
        let mod0 = 0x1000usize;
        let dyn_off = 0x1020usize;
        let symtab = 0x1100usize;
        let strtab = 0x1200usize;
        let jmprel = 0x1300usize;
        put32(&mut img, 4, mod0 as u32);
        img[mod0..mod0 + 4].copy_from_slice(b"MOD0");
        put32(&mut img, mod0 + 4, (dyn_off - mod0) as u32);

        // .dynamic entries: DT_STRTAB(5), DT_SYMTAB(6), DT_PLTRELSZ(2), DT_JMPREL(23), DT_NULL(0)
        let entries: [(i64, u64); 5] = [
            (5, strtab as u64),
            (6, symtab as u64),
            (2, 24),
            (23, jmprel as u64),
            (0, 0),
        ];
        for (i, (t, v)) in entries.iter().enumerate() {
            put64(&mut img, dyn_off + i * 16, *t as u64);
            put64(&mut img, dyn_off + i * 16 + 8, *v);
        }
        // strtab: NUL + TLS_SET_ALLOC + NUL
        let sym_name_off = 1usize;
        img[strtab + sym_name_off..strtab + sym_name_off + TLS_SET_ALLOC.len()]
            .copy_from_slice(TLS_SET_ALLOC.as_bytes());
        // symtab[1].st_name = 1
        put32(&mut img, symtab + 24, sym_name_off as u32);
        // jmprel[0]: r_offset = got_va, r_info = (1 << 32) | 1026
        put64(&mut img, jmprel, got_va as u64);
        put64(&mut img, jmprel + 8, (1u64 << 32) | 1026);

        // PLT stub at plt_va: adrp x16, got_va; ldr x17, [x16, #0x80]; add x16, x16, #0x80; br x17
        put32(
            &mut img,
            plt_va as usize,
            asm::adrp(16, plt_va, got_va).unwrap(),
        );
        put32(
            &mut img,
            plt_va as usize + 4,
            asm::ldrx(17, 16, ((got_va & 0xfff) / 8) as u32),
        );
        put32(
            &mut img,
            plt_va as usize + 8,
            asm::addi(16, 16, (got_va & 0xfff) as u32, 0),
        );
        put32(&mut img, plt_va as usize + 12, asm::br(17));

        // Before ctor_call: adrp x0, obj_va; add x0, x0, #lo; bl ctor
        put32(
            &mut img,
            (ctor_call - 8) as usize,
            asm::adrp(0, ctor_call - 8, obj_va).unwrap(),
        );
        put32(
            &mut img,
            (ctor_call - 4) as usize,
            asm::addi(0, 0, (obj_va & 0xfff) as u32, 0),
        );
        put32(&mut img, ctor_call as usize, 0x9400_0000);
        // After ctor_call: adrp+add x0=cb_alloc, adrp+add x1=cb_free, bl plt_va
        put32(
            &mut img,
            (ctor_call + 4) as usize,
            asm::adrp(0, ctor_call + 4, cb_alloc).unwrap(),
        );
        put32(
            &mut img,
            (ctor_call + 8) as usize,
            asm::addi(0, 0, (cb_alloc & 0xfff) as u32, 0),
        );
        put32(
            &mut img,
            (ctor_call + 12) as usize,
            asm::adrp(1, ctor_call + 12, cb_free).unwrap(),
        );
        put32(
            &mut img,
            (ctor_call + 16) as usize,
            asm::addi(1, 1, (cb_free & 0xfff) as u32, 0),
        );
        put32(
            &mut img,
            (ctor_call + 20) as usize,
            asm::bl(ctor_call + 20, plt_va).unwrap(),
        );

        // cb_alloc: adrp x0, obj_va; add x0, x0, #lo; b malloc_ext
        put32(
            &mut img,
            cb_alloc as usize,
            asm::adrp(0, cb_alloc, obj_va).unwrap(),
        );
        put32(
            &mut img,
            (cb_alloc + 4) as usize,
            asm::addi(0, 0, (obj_va & 0xfff) as u32, 0),
        );
        put32(
            &mut img,
            (cb_alloc + 8) as usize,
            asm::b(cb_alloc + 8, malloc_ext).unwrap(),
        );

        // cb_free: adrp x0, obj_va; add x0, x0, #lo; b free_ext
        put32(
            &mut img,
            cb_free as usize,
            asm::adrp(0, cb_free, obj_va).unwrap(),
        );
        put32(
            &mut img,
            (cb_free + 4) as usize,
            asm::addi(0, 0, (obj_va & 0xfff) as u32, 0),
        );
        put32(
            &mut img,
            (cb_free + 8) as usize,
            asm::b(cb_free + 8, free_ext).unwrap(),
        );

        // Slot 26 (UE 5.5/5.6) -> Malloc=6, Free=10
        let res = tls_virtual_calls(&img, text_end, &[ctor_call], 26);
        assert_eq!(res, vec![(cb_alloc + 8, 6), (cb_free + 8, 10)]);
    }
}
