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
const RET: u32 = 0xD65F03C0;
const TYPE_NAME: &[u8] = b"14FMallocBinned3\0";

pub struct Found {
    pub calls: Vec<i64>,
    pub vtable: i64,
    pub slot: i64,
    /// (the allocator's global, the GOT slot that holds the address of that global) when the constructor publishes
    /// both before returning (UE 5.7.3): the observation gate replays the two stores
    pub publish: Option<(i64, i64)>,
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
        .find(|&p| w(p) == RET)?;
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
                if (((ai - 32).max(0))..ai).step_by(4).any(|p| {
                    is_adrp_rd(word(img, p), n) && adrp_page(word(img, p), p) == (vt & !0xFFF)
                }) && (ai + 4..text_end.min(ai + 48))
                    .step_by(4)
                    .any(|q| word(img, q) & 0xFFFFFC1F == (0xF9000000 | d))
                {
                    let start = bl
                        .keys()
                        .chain(b.keys())
                        .chain(dtors.iter())
                        .filter(|&&t| t <= ai)
                        .max()
                        .copied();
                    match start {
                        Some(start) if !(start..ai).step_by(4).any(|q| word(img, q) == RET) => {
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
        }),
        why,
    )
}
