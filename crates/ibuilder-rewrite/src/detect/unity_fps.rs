//! Unity's frame-rate settings, found in main through the engine's internal-call table, without a build ID
//! (`unity_fps.py`): `Application.targetFrameRate` and `QualitySettings.vSyncCount`.

use super::{find, find_all_img, text, word};
use crate::fde::{Rel, try_got_values};
use ibuilder_a64::bits::{adrp_page, is_adrp};
use std::collections::HashMap;

const TFR: &str = "UnityEngine.Application::set_targetFrameRate";
const VSYNC: &str = "UnityEngine.QualitySettings::get_vSyncCount";
const RET: u32 = 0xD65F03C0;

/// the target of b / bl at pc
fn branch(w: u32, pc: i64) -> i64 {
    let off = ((w & 0x3FFFFFF) << 2) as i64;
    pc + if off & (1 << 27) != 0 {
        off - (1 << 28)
    } else {
        off
    }
}

/// {internal call name: native function offset} from the name table and the function table right after it
fn icall_table(img: &[u8], rel: &Rel, ro_off: i64, data_off: i64) -> Vec<(String, i64)> {
    let name_at = |v: i64| -> Option<String> {
        if !(ro_off <= v && v < data_off) {
            return None;
        }
        let e = find(img, b"\0", v, v + 256);
        let s: &[u8] = match e {
            Some(e) if e as i64 > v => &img[v as usize..e],
            _ => b"",
        };
        // b'::' in s and s.isascii()
        if s.windows(2).any(|w| w == b"::") && s.is_ascii() {
            Some(String::from_utf8_lossy(s).into_owned())
        } else {
            None
        }
    };
    let mut pat = vec![0u8];
    pat.extend(TFR.as_bytes());
    pat.push(0);
    let Some(key) = find_all_img(img, &pat) else {
        return vec![];
    };
    let Some(slot) = rel.iter().find(|&(_, v)| v == key as i64 + 1).map(|x| x.0) else {
        return vec![];
    };
    let (mut start, mut end) = (slot, slot);
    while rel.get(start - 8).is_some_and(|v| name_at(v).is_some()) {
        start -= 8;
    }
    while rel.get(end).is_some_and(|v| name_at(v).is_some()) {
        end += 8;
    }
    let n = (end - start) / 8;
    if !(0..n).all(|i| rel.get(end + 8 * i).is_some_and(|v| 0 < v && v < ro_off)) {
        return vec![]; // the functions right after the names, one per name
    }
    let mut out: Vec<(String, i64)> = Vec::new();
    for i in 0..n {
        let name = name_at(rel.get(start + 8 * i).unwrap()).unwrap();
        let f = rel.get(end + 8 * i).unwrap();
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 = f,
            None => out.push((name, f)),
        }
    }
    out
}

/// {internal call name: native function offset} for those of `names` that main registers from code (Unity 2019.4),
/// each registered exactly once
fn icall_code(
    img: &[u8],
    rel: &Rel,
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    names: &[&str],
) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for name in names {
        let mut pat = vec![0u8];
        pat.extend(name.as_bytes());
        pat.push(0);
        let Some(s) = find(img, &pat, ro_off, data_off) else {
            continue;
        };
        let s = s as i64 + 1;
        let (lo, page) = (s & 0xFFF, s & !0xFFF);
        let word_ = 0x91000000u32 | (lo as u32) << 10; // add x0, x0, #lo
        let needle = word_.to_le_bytes();
        let t = text(img, text_end);
        let mut fns: Vec<i64> = Vec::new();
        for j in memchr::memmem::find_iter(t, &needle) {
            let j = j as i64;
            if j % 4 != 0
                || j < 16
                || !is_adrp(word(img, j - 4))
                || word(img, j - 4) & 31 != 0
                || adrp_page(word(img, j - 4), j - 4) != page
            {
                continue;
            }
            if word(img, j + 4) & 0xFC000000 != 0x94000000 {
                continue; // bl the register call
            }
            let (p, l) = (word(img, j - 12), word(img, j - 8)); // the function into x1, just before
            if !is_adrp(p) || p & 31 != 1 {
                continue;
            }
            let f = if l & 0xFFC003FF == 0xF9400021 {
                rel.get(adrp_page(p, j - 12) + (((l >> 10) & 0xFFF) * 8) as i64) // ldr x1, [x1, #slot]
            } else if l & 0xFFC003FF == 0x91000021 {
                Some(adrp_page(p, j - 12) + ((l >> 10) & 0xFFF) as i64) // add x1, x1, #lo
            } else {
                continue;
            };
            if let Some(f) = f
                && 0 <= f
                && f < text_end
                && !fns.contains(&f)
            {
                fns.push(f);
            }
        }
        if fns.len() == 1 {
            out.push((name.to_string(), fns[0]));
        }
    }
    out
}

/// f, or where the unconditional branches it starts with lead (up to `hops` of them), or None outside the text
fn follow(img: &[u8], mut f: i64, text_end: i64) -> Option<i64> {
    for _ in 0..2 {
        let u = word(img, f);
        if u & 0xFC000000 != 0x14000000 {
            break;
        }
        f = branch(u, f);
        if !(0 <= f && f < text_end) {
            return None;
        }
    }
    Some(f)
}

/// The global int32 the targetFrameRate setter stores w0 into (adrp xN, then str w0, [xN, #lo] among its first
/// instructions), or None
fn target_fps(img: &[u8], f: i64, text_end: i64) -> Option<i64> {
    let f = follow(img, f, text_end)?;
    let mut page: HashMap<u32, i64> = HashMap::new();
    for i in 0..8 {
        let a = f + 4 * i;
        let u = word(img, a);
        if is_adrp(u) {
            page.insert(u & 31, adrp_page(u, a));
            continue;
        }
        if u & 0xFFC00000 == 0xB9000000 && u & 31 == 0 {
            let n = (u >> 5) & 31;
            return page.get(&n).map(|p| p + (((u >> 10) & 0xFFF) * 4) as i64);
        }
        if u == RET {
            return None;
        }
    }
    None
}

/// The managers-array slot a manager getter reads
fn context_global(img: &[u8], mut f: i64, text_end: i64) -> Option<i64> {
    let w = |a: i64| word(img, a);
    let framed =
        w(f) == 0xA9BF7BFD && w(f + 4) == 0x910003FD && w(f + 16) == 0xA8C17BFD && w(f + 20) == RET;
    if framed {
        f += 8;
    }
    let u = w(f);
    if u & 0xFFE0001F != 0x52800000 {
        return None; // mov w0, #K
    }
    let v = w(f + 4);
    if v & 0xFC000000 != if framed { 0x94000000 } else { 0x14000000 } {
        return None; // b H (bl H in the framed form)
    }
    let h = branch(v, f + 4);
    if !(0 <= h && h < text_end - 12) {
        return None;
    }
    let (a, b, c, d) = (w(h), w(h + 4), w(h + 8), w(h + 12));
    if !is_adrp(a) || b & 0xFFC00000 != 0x91000000 || (b >> 5) & 31 != a & 31 {
        return None;
    }
    let (base, r) = (adrp_page(a, h) + ((b >> 10) & 0xFFF) as i64, b & 31);
    if c & 0xFFE0FC00 == 0xF860D800 && (c >> 5) & 31 == r && (c >> 16) & 31 == 0 {
        return Some(base + 8 * ((u >> 5) & 0xFFFF) as i64); // ldr x0, [xR, w0, sxtw #3]
    }
    // Unity 2017.4: add xR, xR, w0, sxtw #3; ldr x0, [xR, #off]
    if c & 0xFFE0FC00 == 0x8B20CC00
        && (c >> 16) & 31 == 0
        && c & 31 == r
        && (c >> 5) & 31 == r
        && d & 0xFFC003FF == (0xF9400000 | r << 5)
    {
        return Some(base + (((d >> 10) & 0xFFF) * 8) as i64 + 8 * ((u >> 5) & 0xFFFF) as i64);
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
enum R {
    Page(i64),
    Q,
    Idx,
    Arr,
    Imm(i64),
    Lvl(i64),
}

pub type Vsync = (i64, i64, i64, i64, i64);

/// (QualitySettings global, level index offset, levels offset, level size, count offset) from the vSyncCount getter
fn vsync_count(img: &[u8], f: i64, text_end: i64) -> Option<Vsync> {
    let f = follow(img, f, text_end)?;
    let mut regs: HashMap<u32, R> = HashMap::new();
    let (mut q, mut idx, mut arr): (Option<i64>, Option<i64>, Option<i64>) = (None, None, None);
    for i in 0..24 {
        let a = f + 4 * i;
        let u = word(img, a);
        let (d, n, m) = (u & 31, (u >> 5) & 31, (u >> 16) & 31);
        if u == RET {
            return None; // returned before the count was read
        }
        if is_adrp(u) {
            regs.insert(d, R::Page(adrp_page(u, a)));
        } else if u & 0xFC000000 == 0x94000000 {
            // bl: a manager getter, its result in x0
            let t = branch(u, a);
            q = if 0 <= t && t < text_end - 8 {
                context_global(img, t, text_end)
            } else {
                None
            };
            q?;
            regs.clear();
            regs.insert(0, R::Q);
        } else if u & 0xFFC00000 == 0xF9400000 {
            // ldr xD, [xN, #imm]
            let r = regs.get(&n).copied();
            let imm = (((u >> 10) & 0xFFF) * 8) as i64;
            match r {
                Some(R::Page(p)) if q.is_none() => {
                    q = Some(p + imm);
                    regs.insert(d, R::Q);
                }
                Some(R::Q) => {
                    arr = Some(imm);
                    regs.insert(d, R::Arr);
                }
                _ => {
                    regs.remove(&d);
                }
            }
        } else if u & 0xFFC00000 == 0xB9800000 {
            // ldrsw xD, [xN, #imm]
            if regs.get(&n) == Some(&R::Q) {
                idx = Some((((u >> 10) & 0xFFF) * 4) as i64);
                regs.insert(d, R::Idx);
            } else {
                regs.remove(&d);
            }
        } else if u & 0x7FE00000 == 0x52800000 {
            // mov wD / xD, #imm
            regs.insert(d, R::Imm(((u >> 5) & 0xFFFF) as i64));
        } else if u & 0xFFE00000 == 0x8B000000 && (u >> 22) & 3 == 0 {
            // add xD, xN, xM, lsl #s
            if regs.get(&n) == Some(&R::Arr) && regs.get(&m) == Some(&R::Idx) {
                regs.insert(d, R::Lvl(1i64 << ((u >> 10) & 63)));
            } else {
                regs.remove(&d);
            }
        } else if u & 0xFFE08000 == 0x9B000000 || u & 0xFFE08000 == 0x9B200000 {
            // madd xD, xN, xM, xA or smaddl xD, wN, wM, xA
            let (ri, rt, ra) = (
                regs.get(&n).copied(),
                regs.get(&m).copied(),
                regs.get(&((u >> 10) & 31)).copied(),
            );
            match (ri, rt, ra) {
                (Some(R::Idx), Some(R::Imm(v)), Some(R::Arr)) => {
                    regs.insert(d, R::Lvl(v));
                }
                _ => {
                    regs.remove(&d);
                }
            }
        } else if u & 0xFFC00000 == 0xB9400000 {
            // ldr wD, [xN, #imm]: the count, from the level
            return match regs.get(&n) {
                Some(R::Lvl(sz)) if d == 0 => match (q, idx, arr) {
                    (Some(q), Some(idx), Some(arr)) => {
                        Some((q, idx, arr, *sz, (((u >> 10) & 0xFFF) * 4) as i64))
                    }
                    _ => None,
                },
                _ => None,
            };
        } else if u & 0x0A000000 != 0x08000000 || (u >> 22) & 1 != 0 {
            regs.remove(&d); // anything else that may write a register (stores and FP loads do not)
        }
    }
    None
}

fn words<const N: usize>(ws: [u32; N]) -> Vec<u8> {
    ws.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// `re.finditer(re.escape(pat), img, start, end)`: the starts of the non-overlapping matches inside `img[start:end]`
fn finditer(img: &[u8], pat: &[u8], start: i64, end: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let mut at = start;
    while let Some(p) = find(img, pat, at, end) {
        out.push(p as i64);
        at = p as i64 + pat.len() as i64;
    }
    out
}

fn nvn_set_store() -> Vec<u8> {
    words([0x1e220020, 0x52a84e09, 0x1e270121, 0xb9000101])
}
fn nvn_wait_read() -> Vec<u8> {
    words([0xbd4002c0, 0x1e22c000, 0xc8dffea8, 0x9e670101])
}
/// subtract timestamps, multiply period by 0.9, compare
fn nvn_wait_compare() -> Vec<u8> {
    words([0x1e623821, 0x1e690800, 0x1e602020])
}
fn nvn_adjacent_set_scale() -> Vec<u8> {
    words([0x1e220020, 0x52a84e08, 0x1e270101])
}
fn nvn_adjacent_wait_compare() -> Vec<u8> {
    words([
        0x1e22c000, 0xc8dffe88, 0x9e670101, 0xfd400a82, 0x1e623821, 0x1e6a0800, 0x1e602020,
        0x54000185,
    ])
}
const NVN_FRESH_STAMP: [u32; 9] = [
    0xc8dffe88, 0xfd400a81, 0x9e670100, 0x1e602020, 0x54fffe24, 0xc8dffe88, 0xf240f91f, 0x54fffee1,
    0x17ffffed,
];

fn unpack<const N: usize>(img: &[u8], at: i64) -> [u32; N] {
    std::array::from_fn(|i| word(img, at + 4 * i as i64))
}

fn adrp_add(page: u32, add: u32, at: i64, reg: u32) -> Option<i64> {
    if page & 0x9f00001f != 0x90000000 | reg || add & 0xffc003ff != 0x91000000 | reg << 5 | reg {
        return None;
    }
    Some(adrp_page(page, at) + ((add >> 10) & 0xfff) as i64)
}

fn nvn_wait_reads(img: &[u8], wait: i64, text_end: i64, period: i64) -> bool {
    // The wait loads the period through x22 and the vblank stamp through x21.
    // The intervening instructions build the 0.9 literal and the SDK wait's arguments.
    if !(0 < wait && wait < text_end) || wait % 4 != 0 {
        return false;
    }
    let Some(at) = find(img, &nvn_wait_read(), wait, (wait + 0x140).min(text_end)) else {
        return false;
    };
    let at = at as i64;
    if at < wait + 48 || at % 4 != 0 || at + 32 > text_end {
        return false;
    }
    let p: [u32; 12] = unpack(img, at - 48);
    adrp_add(p[1], p[2], at - 44, 22) == Some(period)
        && adrp_add(p[4], p[5], at - 32, 21).is_some()
        && adrp_add(p[9], p[10], at - 12, 19).is_some()
        && p[8] & 0x9f00001f == 0x90000014
        && (p[0], p[3], p[6], p[7], p[11])
            == (0xb202e7e8, 0xf29999a8, 0xf2e7fd88, 0x9e670109, 0x1400000c)
        && word(img, at + 16) & 0xffc003ff == 0xfd400282
        && img.get((at + 20) as usize..(at + 32) as usize) == Some(&nvn_wait_compare()[..])
}

fn nvn_adjacent_wait_reads(img: &[u8], wait: i64, text_end: i64, period: i64) -> bool {
    // This layout loads the period directly from an ADRP page and keeps the
    // 0.9 threshold in d10. The compare uses stamps at x20 and x20 + 0x10.
    for m in finditer(
        img,
        &nvn_adjacent_wait_compare(),
        wait + 44,
        (wait + 0x140).min(text_end),
    ) {
        let at = m - 4;
        if at % 4 != 0 || at + 92 > text_end {
            continue;
        }
        let w: [u32; 11] = unpack(img, at - 40);
        if (w[0], w[3], w[7], w[8], w[9])
            != (0xb202e7e8, 0xf29999a8, 0xf2e7fd88, 0x9e67010a, 0x1400000c)
        {
            continue;
        }
        // Check the separate wait for a fresh stamp and its consumption on exit.
        let lp: [u32; 14] = unpack(img, at + 36);
        if lp[0] != 0xaa1303e0
            || lp[1] & 0xfc000000 != 0x94000000
            || lp[2..11] != NVN_FRESH_STAMP
            || lp[11] != 0xc8dffe88
            || lp[13] != 0xf9000a88
        {
            continue;
        }
        if adrp_add(w[1], w[2], at - 36, 20).is_some()
            && adrp_add(w[5], w[6], at - 20, 19).is_some()
            && w[4] & 0x9f00001f == 0x90000015
            && w[10] & 0xffc003ff == 0xbd4002a0
            && adrp_page(w[4], at - 24) + ((w[10] >> 10) & 0xfff) as i64 * 4 == period
        {
            return true;
        }
    }
    false
}

/// (setter, count, period) for each NVN SetVSyncCount shape
fn nvn_setters(img: &[u8], rel: &Rel, text_end: i64) -> Vec<(i64, Option<i64>, Option<i64>)> {
    let mut out = Vec::new();
    for m in finditer(img, &nvn_set_store(), 28, text_end) {
        let at = m - 28;
        if at % 4 != 0 || at + 60 > text_end {
            continue;
        }
        let w: [u32; 15] = unpack(img, at);
        // cmp/csinc clamps w1 to at least 1. Skip the two stores if the count is unchanged.
        if w[0] & 0x9f00001f != 0x90000008
            || w[2] & 0xffc003ff != 0xf9400108
            || (w[1], w[3], w[4], w[5], w[6])
                != (0x7100043f, 0x1a9f8421, 0xb9400109, 0x6b01013f, 0x540001a0)
            || w[13..] != [0x1e211800, 0xbd000100]
        {
            continue;
        }
        let count = rel.get(adrp_page(w[0], at) + ((w[2] >> 10) & 0xfff) as i64 * 8);
        let period = adrp_add(w[11], w[12], at + 44, 8);
        out.push((at, count, period));
    }
    for m in finditer(img, &nvn_adjacent_set_scale(), 28, text_end) {
        let at = m - 28;
        if at % 4 != 0 || at + 84 > text_end {
            continue;
        }
        let w: [u32; 21] = unpack(img, at);
        // A direct count load, clamp and same-count return, followed by
        // count / 60.0 and two adjacent stores before the NVN tail call.
        if w[0] & 0x9f00001f != 0x90000008
            || w[2] & 0xffc003ff != 0xb9400108
            || (w[1], w[3], w[4], w[5], w[6])
                != (0x7100043f, 0x1a9f8421, 0x6b01011f, 0x54000041, RET)
            || w[10] & 0x9f00001f != 0x90000008
            || w[11] & 0x9f00001f != 0x90000009
            || w[12] & 0xffc003ff != 0xf9400108
            || w[15] & 0xffc003ff != 0xf9400120
            || w[16..] != [0xb9000141, 0x1e211800, 0xf9400102, 0xbd000540, 0xd61f0040]
        {
            continue;
        }
        let count = adrp_page(w[0], at) + ((w[2] >> 10) & 0xfff) as i64 * 4;
        if adrp_add(w[13], w[14], at + 52, 10) == Some(count) {
            out.push((at, Some(count), Some(count + 4)));
        }
    }
    out
}

/// Find one pair of NVN device timing globals through their setter and waiter: (count, period, single vblank)
fn nvn_vblank(
    img: &[u8],
    rel: &Rel,
    text_end: i64,
    ro_off: i64,
    data_off: i64,
) -> Option<(i64, i64, bool)> {
    find(img, b"GfxDeviceNvn.GPUEndFrameThread\0", ro_off, data_off)?;
    let mut matches: Vec<(i64, i64, bool)> = Vec::new();
    let top = img.len() as i64 - 4;
    for (at, count, period) in nvn_setters(img, rel, text_end) {
        let (Some(count), Some(period)) = (count, period) else {
            continue;
        };
        if count == period
            || [count, period]
                .iter()
                .any(|&v| v % 4 != 0 || !(data_off <= v && v <= top))
        {
            continue;
        }
        // In the reviewed NVN vtables the vblank method precedes SetVSyncCount by 11 slots.
        for (slot, f) in rel.iter() {
            if f != at || slot < data_off + 0x58 || slot % 8 != 0 {
                continue;
            }
            let wait = rel.get(slot - 0x58).unwrap_or(0);
            if 0 < wait && wait < text_end && wait % 4 == 0 {
                let m = if nvn_adjacent_wait_reads(img, wait, text_end, period) {
                    Some((count, period, true))
                } else if nvn_wait_reads(img, wait, text_end, period) {
                    Some((count, period, false))
                } else {
                    None
                };
                if let Some(m) = m
                    && !matches.contains(&m)
                {
                    matches.push(m);
                }
            }
        }
    }
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

#[derive(Default, Clone, Debug)]
pub struct UnityFps {
    pub target: Option<i64>,
    pub qs: Option<Vsync>,
    /// the NVN device's vblank interval count and its period in seconds (UNITY_NVN_COUNT, UNITY_NVN_PERIOD)
    pub nvn: Option<(i64, i64)>,
    /// the NVN device's wait also waits for a fresh vblank stamp (UNITY_NVN_SINGLE_VBLANK)
    pub nvn_single_vblank: bool,
}

impl UnityFps {
    /// `bool(UNITY_FPS)`: anything was found
    pub fn any(&self) -> bool {
        self.target.is_some() || self.qs.is_some() || self.nvn.is_some()
    }
}

/// ({target, qs} with what was found, reason); (empty, why) when main has no table. The reason has "[RED] " when the
/// table is there but a function's code was not read
pub fn find_fps(img: &[u8], text_end: i64, ro_off: i64, data_off: i64) -> (UnityFps, String) {
    let rel = match try_got_values(img) {
        Ok(r) => r,
        Err(e) => {
            return (
                UnityFps::default(),
                format!("[RED] Unity frame rate: the module's relocations cannot be read ({e})"),
            );
        }
    };
    let mut calls = icall_table(img, &rel, ro_off, data_off);
    if calls.is_empty() {
        calls = icall_code(img, &rel, text_end, ro_off, data_off, &[TFR, VSYNC]);
    }
    let (mut out, mut why) = (UnityFps::default(), Vec::new());
    let get = |n: &str| calls.iter().find(|(k, _)| k == n).map(|x| x.1);
    if let Some(f) = get(TFR) {
        match target_fps(img, f, text_end) {
            Some(g) if g >= data_off => {
                out.target = Some(g);
                why.push(format!("targetFrameRate at {g:#x}"));
            }
            _ => why.push(format!("[RED] targetFrameRate setter at {f:#x} not read")),
        }
    }
    if let Some(f) = get(VSYNC) {
        match vsync_count(img, f, text_end) {
            Some(v) if v.0 >= data_off => {
                out.qs = Some(v);
                why.push(format!(
                    "vSyncCount at [[{:#x}]+{:#x}] + [[{:#x}]+{:#x}] * {:#x} + {:#x}",
                    v.0, v.2, v.0, v.1, v.3, v.4
                ));
            }
            _ => why.push(format!("[RED] vSyncCount getter at {f:#x} not read")),
        }
    }
    if let Some((count, period, single_vblank)) = nvn_vblank(img, &rel, text_end, ro_off, data_off)
    {
        out.nvn = Some((count, period));
        out.nvn_single_vblank = single_vblank;
        why.push(format!(
            "NVN vblank interval at {count:#x}, period at {period:#x}{}",
            if single_vblank {
                " with a fresh-stamp wait"
            } else {
                ""
            }
        ));
    }
    if !calls.is_empty() {
        return (
            out,
            format!("Unity internal calls ({}): {}", calls.len(), why.join(", ")),
        );
    }
    let why = match why.first() {
        Some(w) => format!("Unity {w}"),
        None => "no Unity internal-call table".into(),
    };
    (out, why)
}
