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

/// Decode a NUL-terminated ASCII internal call name containing `"::"` inside `[ro_off, data_off)`.
fn name_at(img: &[u8], ro_off: i64, data_off: i64, v: i64) -> Option<String> {
    if !(ro_off <= v && v < data_off) {
        return None;
    }
    let e = find(img, b"\0", v, v + 256);
    let s: &[u8] = match e {
        Some(e) if e as i64 > v => &img[v as usize..e],
        _ => b"",
    };
    if s.windows(2).any(|w| w == b"::") && s.is_ascii() {
        Some(String::from_utf8_lossy(s).into_owned())
    } else {
        None
    }
}

/// {internal call name: native function offset} from the name table and the function table right after it
fn icall_table(img: &[u8], rel: &Rel, ro_off: i64, data_off: i64) -> Vec<(String, i64)> {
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
    while rel
        .get(start - 8)
        .is_some_and(|v| name_at(img, ro_off, data_off, v).is_some())
    {
        start -= 8;
    }
    while rel
        .get(end)
        .is_some_and(|v| name_at(img, ro_off, data_off, v).is_some())
    {
        end += 8;
    }
    let n = (end - start) / 8;
    if !(0..n).all(|i| rel.get(end + 8 * i).is_some_and(|v| 0 < v && v < ro_off)) {
        return vec![]; // the functions right after the names, one per name
    }
    let mut out: Vec<(String, i64)> = Vec::new();
    for i in 0..n {
        let name = name_at(img, ro_off, data_off, rel.get(start + 8 * i).unwrap()).unwrap();
        let f = rel.get(end + 8 * i).unwrap();
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 = f,
            None => out.push((name, f)),
        }
    }
    out
}

/// `{internal call name: native function offset}` from Unity 2022.3's per-module registration loops:
/// a rodata table of int32 offsets from the table base to each name string and a parallel relocated
/// function table (`ldrsw xO,[xT,xI,lsl #2]; add x0,xT,xO; ldr x1,[xF,xI,lsl #3]; bl reg; add xI,xI,#1; cmp xI,#N|xC; b.ne loop`).
/// Any name mapped to two distinct functions is rejected.
fn icall_offset_table(
    img: &[u8],
    rel: &Rel,
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    names: &[&str],
) -> Vec<(String, i64)> {
    let has_any = names.iter().any(|nm| {
        let mut pat = Vec::with_capacity(nm.len() + 2);
        pat.push(0);
        pat.extend_from_slice(nm.as_bytes());
        pat.push(0);
        find(img, &pat, ro_off, data_off).is_some()
    });
    if !has_any {
        return vec![];
    }
    let te = (text_end.max(0) as usize).min(img.len());
    let mut seen: HashMap<String, std::collections::BTreeSet<i64>> = HashMap::new();
    let mut a = 0usize;
    while a + 28 <= te {
        let u0 = word(img, a as i64);
        // ldrsw xO, [xT, xI, lsl #2]: 0xB8A07800 .. 0xB8BF7BFF -> byte3 == 0xB8, (byte2 & 0xE0) == 0xA0, (byte1 & 0xFC) == 0x78
        if (u0 & 0xFFE0_FC00) != 0xB8A0_7800 {
            a += 4;
            continue;
        }
        let u1 = word(img, a as i64 + 4);
        let u2 = word(img, a as i64 + 8);
        let u3 = word(img, a as i64 + 12);
        let u4 = word(img, a as i64 + 16);
        let u5 = word(img, a as i64 + 20);
        let u6 = word(img, a as i64 + 24);
        let o = u0 & 31;
        let t = (u0 >> 5) & 31;
        let idx = (u0 >> 16) & 31;
        if o == 31 || t == 31 || idx == 31 {
            a += 4;
            continue;
        }
        let is_add_x0 = |u: u32| -> bool {
            let rn = (u >> 5) & 31;
            let rm = (u >> 16) & 31;
            (u & 0xFFE0_FC1F) == 0x8B00_0000 && ((rn == t && rm == o) || (rn == o && rm == t))
        };
        let ldr_x1_base = |u: u32| -> Option<u32> {
            if (u & 0xFFE0_FC1F) == 0xF860_7801 && ((u >> 16) & 31) == idx {
                Some((u >> 5) & 31)
            } else {
                None
            }
        };
        let f = if is_add_x0(u1) {
            ldr_x1_base(u2)
        } else if is_add_x0(u2) {
            ldr_x1_base(u1)
        } else {
            None
        };
        let Some(f) = f else {
            a += 4;
            continue;
        };
        if f == 31
            || (u3 & 0xFC00_0000) != 0x9400_0000
            || u4 != (0x9100_0400 | (idx << 5) | idx)
            || (u6 & 0xFF00_001F) != 0x5400_0001
        {
            a += 4;
            continue;
        }
        let off = ((u6 >> 5) & 0x7FFFF) as i64;
        if off - ((off & 0x40000) << 1) != -6 {
            a += 4;
            continue;
        }
        // Resolve loop prologue (index = 0, table bases T and F, optional register bound C).
        let mut pages: HashMap<u32, i64> = HashMap::new();
        let mut addrs: HashMap<u32, i64> = HashMap::new();
        let mut imms: HashMap<u32, u64> = HashMap::new();
        let lo_pc = (a as i64 - 64).max(0);
        let mut pc = lo_pc;
        while pc < a as i64 {
            let u = word(img, pc);
            if u == RET || (u & 0x7C00_0000) == 0x1400_0000 {
                pages.clear();
                addrs.clear();
                imms.clear();
                pc += 4;
                continue;
            }
            let d = u & 31;
            if is_adrp(u) {
                let p = adrp_page(u, pc);
                pages.insert(d, p);
                addrs.insert(d, p);
                imms.remove(&d);
            } else if (u & 0xFFC0_0000) == 0x9100_0000 {
                let rn = (u >> 5) & 31;
                if let Some(&pg) = pages.get(&rn) {
                    addrs.insert(d, pg + ((u >> 10) & 0xFFF) as i64);
                } else {
                    addrs.remove(&d);
                }
                pages.remove(&d);
                imms.remove(&d);
            } else if u == (0xAA1F_03E0 | d) || u == (0x2A1F_03E0 | d) {
                imms.insert(d, 0);
                pages.remove(&d);
                addrs.remove(&d);
            } else if (u & 0x7F80_0000) == 0x5280_0000 {
                let sh = ((u >> 21) & 3) * 16;
                imms.insert(d, (((u >> 5) & 0xFFFF) as u64) << sh);
                pages.remove(&d);
                addrs.remove(&d);
            } else if (u & 0x7F80_0000) == 0x7280_0000 {
                if let Some(cur) = imms.get_mut(&d) {
                    let sh = ((u >> 21) & 3) * 16;
                    *cur = (*cur & !(0xFFFFu64 << sh)) | ((((u >> 5) & 0xFFFF) as u64) << sh);
                }
            } else if (u & 0x0A00_0000) != 0x0800_0000 || ((u >> 22) & 1) != 0 {
                pages.remove(&d);
                addrs.remove(&d);
                imms.remove(&d);
            }
            pc += 4;
        }
        if imms.get(&idx) != Some(&0) {
            a += 4;
            continue;
        }
        let n: i64 = if (u5 & 0xFF80_03FF) == (0xF100_001F | (idx << 5)) {
            let imm = ((u5 >> 10) & 0xFFF) as i64;
            if ((u5 >> 22) & 1) != 0 {
                imm << 12
            } else {
                imm
            }
        } else if (u5 & 0xFFE0_FFFF) == (0xEB00_001F | (idx << 5)) {
            imms.get(&((u5 >> 16) & 31)).copied().unwrap_or(0) as i64
        } else {
            a += 4;
            continue;
        };
        let (Some(&t_base), Some(&f_base)) = (addrs.get(&t), addrs.get(&f)) else {
            a += 4;
            continue;
        };
        // n is any 64-bit immediate of the code: divide the room instead of multiplying n, which could wrap past the test
        if n <= 0
            || t_base % 4 != 0
            || f_base % 8 != 0
            || !(ro_off <= t_base
                && n <= (data_off - t_base) / 4
                && data_off <= f_base
                && n <= (img.len() as i64 - f_base) / 8)
        {
            a += 4;
            continue;
        }
        let mut entries: Option<Vec<(String, i64)>> = Some(Vec::with_capacity(n as usize));
        for i in 0..n {
            let rel_off = word(img, t_base + 4 * i) as i32 as i64;
            let sa = t_base + rel_off;
            let nm = name_at(img, ro_off, data_off, sa);
            let fn_off = rel.get(f_base + 8 * i).unwrap_or(0);
            match nm {
                Some(nm) if 0 < fn_off && fn_off < text_end => {
                    entries.as_mut().unwrap().push((nm, fn_off));
                }
                _ => {
                    entries = None;
                    break;
                }
            }
        }
        if let Some(entries) = entries {
            for (nm, fn_off) in entries {
                seen.entry(nm).or_default().insert(fn_off);
            }
        }
        a += 4;
    }
    seen.into_iter()
        .filter_map(|(nm, fns)| {
            if fns.len() == 1 {
                Some((nm, *fns.iter().next().unwrap()))
            } else {
                None
            }
        })
        .collect()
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
    words([0x1e623821, 0x1e6a0800, 0x1e602020, 0x54000185])
}

fn unpack<const N: usize>(img: &[u8], at: i64) -> [u32; N] {
    std::array::from_fn(|i| word(img, at + 4 * i as i64))
}

fn adrp_add(page: u32, add: u32, at: i64, reg: u32) -> Option<i64> {
    if page & 0x9f00001f != 0x90000000 | reg || add & 0xffc003ff != 0x91000000 | reg << 5 | reg {
        return None;
    }
    Some(adrp_page(page, at) + ((add >> 10) & 0xfff) as i64)
}

/// `_nvn_wait_reads`: `None` when the wait is not this one, else whether it also waits for a newer nonzero stamp on its own and consumes it.
fn nvn_wait_reads(img: &[u8], wait: i64, text_end: i64, period: i64) -> Option<bool> {
    // The wait loads the period through x22 and the vblank stamp through x21.
    // The intervening instructions build the 0.9 literal and the SDK wait's arguments.
    if !(0 < wait && wait < text_end) || wait % 4 != 0 {
        return None;
    }
    let at = find(img, &nvn_wait_read(), wait, (wait + 0x140).min(text_end))? as i64;
    if at < wait + 48 || at % 4 != 0 || at + 32 > text_end {
        return None;
    }
    let p: [u32; 12] = unpack(img, at - 48);
    let consumed_load = word(img, at + 16);
    let read = adrp_add(p[1], p[2], at - 44, 22) == Some(period)
        && adrp_add(p[4], p[5], at - 32, 21).is_some()
        && adrp_add(p[9], p[10], at - 12, 19).is_some()
        && p[8] & 0x9f00001f == 0x90000014
        && (p[0], p[3], p[6], p[7], p[11])
            == (0xb202e7e8, 0xf29999a8, 0xf2e7fd88, 0x9e670109, 0x1400000c)
        && consumed_load & 0xffc003ff == 0xfd400282
        && img.get((at + 20) as usize..(at + 32) as usize) == Some(&nvn_wait_compare()[..]);
    if !read {
        return None;
    }
    if at + 88 > text_end {
        return Some(false);
    }
    let consumed_imm = consumed_load & 0x003ffc00;
    let tail: [u32; 14] = unpack(img, at + 32);
    let fresh = nvn_fresh_stamp(0xc8dffea8, 0xfd400281 | consumed_imm);
    if tail[..2] != [0x54000185, 0xaa1303e0]
        || tail[2] & 0xfc000000 != 0x94000000
        || tail[3..12] != fresh
    {
        return Some(false);
    }
    let saved = tail[12] & 31;
    let write_consumed = if tail[13] == 0x1e693900 && at + 92 <= text_end {
        word(img, at + 88)
    } else {
        tail[13]
    };
    Some(
        !matches!(saved, 20 | 21 | 31)
            && tail[12] == 0xc8dffea0 | saved
            && write_consumed == 0xf9000280 | consumed_imm | saved,
    )
}

/// The loop that leaves only on a newer, nonzero stamp: `current` reads it (`ldar x8`), `consumed` the one taken last (`ldr d1`).
fn nvn_fresh_stamp(current: u32, consumed: u32) -> [u32; 9] {
    [
        current, consumed, 0x9e670100, 0x1e602020, 0x54fffe24, current, 0xf240f91f, 0x54fffee1,
        0x17ffffed,
    ]
}

fn nvn_adjacent_wait_reads(img: &[u8], wait: i64, text_end: i64, period: i64) -> bool {
    // This layout loads the period directly from an ADRP page and keeps the
    // 0.9 threshold in d10. The current and consumed stamps share a base register.
    for m in finditer(
        img,
        &nvn_adjacent_wait_compare(),
        wait + 60,
        (wait + 0x140).min(text_end),
    ) {
        let at = m - 20;
        if at % 4 != 0 || at + 92 > text_end {
            continue;
        }
        let [load, convert, current, to_float, consumed]: [u32; 5] = unpack(img, at);
        let (period_reg, stamp_reg) = ((load >> 5) & 31, (current >> 5) & 31);
        // Both bases survive the wait call. x19 holds the event object.
        if !(20..=28).contains(&stamp_reg)
            || !(20..=28).contains(&period_reg)
            || stamp_reg == period_reg
        {
            continue;
        }
        let stamp_base = stamp_reg << 5;
        let read_current = 0xc8dffc08 | stamp_base; // ldar x8, [stamp]
        if load & 0xffc0001f != 0xbd400000
            || (convert, current, to_float, consumed)
                != (
                    0x1e22c000,
                    read_current,
                    0x9e670101,
                    0xfd400802 | stamp_base,
                )
        {
            continue;
        }
        // The entry jump must reach the fresh-stamp check before testing the period.
        let padding = if word(img, at - 4) == 0xd503201f {
            4
        } else {
            0
        };
        let prefix = at - 40 - padding;
        if prefix < wait {
            continue;
        }
        let w: [u32; 10] = unpack(img, prefix);
        if (w[0], w[3], w[7], w[8]) != (0xb202e7e8, 0xf29999a8, 0xf2e7fd88, 0x9e67010a)
            || w[9] & 0xfc000000 != 0x14000000
            || branch(w[9], prefix + 36) != at + 44
            || adrp_add(w[1], w[2], prefix + 4, stamp_reg).is_none()
            || adrp_add(w[5], w[6], prefix + 20, 19).is_none()
            || w[4] & 0x9f00001f != 0x90000000 | period_reg
            || adrp_page(w[4], prefix + 16) + ((load >> 10) & 0xfff) as i64 * 4 != period
        {
            continue;
        }
        // Check the wait for a newer, nonzero stamp and its consumption on exit.
        let lp: [u32; 14] = unpack(img, at + 36);
        if lp[0] != 0xaa1303e0
            || lp[1] & 0xfc000000 != 0x94000000
            || lp[2..11] != nvn_fresh_stamp(read_current, 0xfd400801 | stamp_base)
        {
            continue;
        }
        let saved = lp[11] & 31;
        let write_consumed = if lp[12] == 0x1e693900 { lp[13] } else { lp[12] };
        if saved != stamp_reg
            && saved != 31
            && lp[11] == 0xc8dffc00 | stamp_base | saved
            && write_consumed == 0xf9000800 | stamp_base | saved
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
                } else {
                    nvn_wait_reads(img, wait, text_end, period)
                        .map(|single| (count, period, single))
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
    /// the calls « Qualité du jeu » needs (`game_quality`): the rewriter keeps them beside Unreal's
    pub quality: super::game_quality::Quality,
}

impl UnityFps {
    /// `bool(UNITY_FPS)`: anything was found
    pub fn any(&self) -> bool {
        self.target.is_some() || self.qs.is_some() || self.nvn.is_some()
    }
}

/// Unity's internal calls by name, from whichever table this version has; a version that registers them from code gives only the names the rewriter looks for
pub fn internal_calls(
    img: &[u8],
    rel: &Rel,
    text_end: i64,
    ro_off: i64,
    data_off: i64,
) -> Vec<(String, i64)> {
    let mut calls = icall_table(img, rel, ro_off, data_off);
    if calls.is_empty() {
        calls = icall_offset_table(img, rel, text_end, ro_off, data_off, &[TFR, VSYNC]);
    }
    if calls.is_empty() {
        let names: Vec<&str> = [TFR, VSYNC]
            .into_iter()
            .chain(super::game_quality::unity_names())
            .collect();
        calls = icall_code(img, rel, text_end, ro_off, data_off, &names);
    }
    calls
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
    let calls = internal_calls(img, &rel, text_end, ro_off, data_off);
    let (mut out, mut why) = (UnityFps::default(), Vec::new());
    out.quality = super::game_quality::from_unity(&calls);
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

#[cfg(test)]
mod tests {
    use super::*;
    use ibuilder_a64::asm;

    fn put32(buf: &mut [u8], off: usize, w: u32) {
        buf[off..off + 4].copy_from_slice(&w.to_le_bytes());
    }

    /// The module of the registration loop with its count in x22, set by `count` (two words)
    fn icall_loop(count: [u32; 2]) -> (Vec<u8>, Rel) {
        // text [0, 0x1000), ro [0x1000, 0x2000), data [0x2000, 0x3000)
        let mut img = vec![0u8; 0x3000];
        let t_base = 0x1100i64;
        let str0 = 0x1200i64;
        let str1 = 0x1240i64;
        let f_base = 0x2100i64;

        img[str0 as usize..str0 as usize + TFR.len()].copy_from_slice(TFR.as_bytes());
        img[str1 as usize..str1 as usize + VSYNC.len()].copy_from_slice(VSYNC.as_bytes());
        put32(&mut img, t_base as usize, (str0 - t_base) as i32 as u32);
        put32(&mut img, t_base as usize + 4, (str1 - t_base) as i32 as u32);

        // Prologue at 0x100:
        // mov x19, xzr (idx=19)
        // adrp x20, t_base; add x20, x20, #0x100 (t=20)
        // adrp x21, f_base; add x21, x21, #0x100 (f=21)
        let p = 0x100usize;
        put32(&mut img, p, 0xAA1F_03E0 | 19);
        put32(
            &mut img,
            p + 4,
            asm::adrp(20, (p + 4) as i64, t_base).unwrap(),
        );
        put32(&mut img, p + 8, asm::addi(20, 20, 0x100, 0));
        put32(
            &mut img,
            p + 12,
            asm::adrp(21, (p + 12) as i64, f_base).unwrap(),
        );
        put32(&mut img, p + 16, asm::addi(21, 21, 0x100, 0));
        put32(&mut img, p + 20, count[0]);
        put32(&mut img, p + 24, count[1]);
        // Loop at p + 28:
        let l = p + 28;
        put32(&mut img, l, 0xB8A0_7800 | (19 << 16) | (20 << 5) | 8); // ldrsw x8, [x20, x19, lsl #2]
        put32(&mut img, l + 4, 0x8B00_0000 | (8 << 16) | (20 << 5)); // add x0, x20, x8
        put32(&mut img, l + 8, 0xF860_7801 | (19 << 16) | (21 << 5)); // ldr x1, [x21, x19, lsl #3]
        put32(&mut img, l + 12, 0x9400_0010); // bl reg
        put32(&mut img, l + 16, 0x9100_0400 | (19 << 5) | 19); // add x19, x19, #1
        put32(&mut img, l + 20, 0xF100_001F | (2 << 10) | (19 << 5)); // cmp x19, #2
        put32(&mut img, l + 24, 0x54FF_FF41); // b.ne -6

        let mut rel = Rel::default();
        rel.insert(f_base, 0x300);
        rel.insert(f_base + 8, 0x340);
        (img, rel)
    }

    #[test]
    fn icall_offset_table_extracts_unity_2022_loop() {
        let nop = 0xd503_201f;
        let (mut img, rel) = icall_loop([nop, nop]);
        let read = |img: &[u8]| -> HashMap<String, i64> {
            icall_offset_table(img, &rel, 0x1000, 0x1000, 0x2000, &[TFR, VSYNC])
                .into_iter()
                .collect()
        };
        let want = HashMap::from([(TFR.to_string(), 0x300), (VSYNC.to_string(), 0x340)]);
        assert_eq!(read(&img), want);
        // the count in a register: mov x22, #2; cmp x19, x22
        let cmp = 0x11c + 20;
        put32(&mut img, cmp, 0xEB00_001F | (22 << 16) | (19 << 5));
        put32(&mut img, 0x114, 0xD280_0000 | (2 << 5) | 22);
        assert_eq!(read(&img), want);
        // movz x22, #0x4000, lsl #48: 4 and 8 times this count wrap to 0, which is inside the tables
        put32(&mut img, 0x114, 0xD2E0_0000 | (0x4000 << 5) | 22);
        assert_eq!(read(&img), HashMap::new());
    }
    const PERIOD: i64 = 0xaa14;
    const WAIT: i64 = 0x400;
    const END: i64 = 0x1000;

    fn adrp_addi(w: &mut Vec<u32>, reg: u32, to: i64) {
        let at = WAIT + 4 * w.len() as i64;
        w.push(asm::adrp(reg, at, to & !0xfff).unwrap());
        w.push(asm::addi(reg, reg, (to & 0xfff) as u32, 0));
    }

    /// The device's wait with relocated fields, and its fresh-stamp loop (`nvn_wait` of the engine's test_unity_fps.py).
    fn relocated_wait(account_wait: bool) -> Vec<u32> {
        let mut w = vec![0xb202e7e8];
        adrp_addi(&mut w, 22, PERIOD);
        w.push(0xf29999a8);
        adrp_addi(&mut w, 21, 0xab00);
        w.extend([0xf2e7fd88, 0x9e670109]);
        w.push(asm::adrp(20, WAIT + 32, 0xa000).unwrap());
        adrp_addi(&mut w, 19, 0xad00);
        w.extend([
            0x1400000c, 0xbd4002c0, 0x1e22c000, 0xc8dffea8, 0x9e670101, 0xfd45c282, 0x1e623821,
            0x1e690800, 0x1e602020, 0x54000185, 0xaa1303e0, 0x94000011,
        ]);
        w.extend(nvn_fresh_stamp(0xc8dffea8, 0xfd45c281));
        w.push(0xc8dffeb3);
        w.extend(account_wait.then_some(0x1e693900));
        w.extend([0xf905c293, RET]);
        w
    }

    /// The wait on adjacent globals (`nvn_adjacent_wait`), in the two register layouts seen.
    fn adjacent_wait(alternate: bool) -> Vec<u32> {
        let (stamp, page, saved) = if alternate { (23, 22, 22) } else { (20, 21, 8) };
        let base = stamp << 5;
        let mut w = vec![0xb202e7e8];
        adrp_addi(&mut w, stamp, 0xab00);
        w.push(0xf29999a8);
        w.push(asm::adrp(page, WAIT + 16, PERIOD & !0xfff).unwrap());
        adrp_addi(&mut w, 19, 0xad00);
        w.extend([0xf2e7fd88, 0x9e67010a, 0x1400000c + u32::from(alternate)]);
        w.extend(alternate.then_some(0xd503201f));
        w.extend([
            0xbd400000 | ((PERIOD & 0xfff) as u32 / 4) << 10 | page << 5,
            0x1e22c000,
            0xc8dffc08 | base,
            0x9e670101,
            0xfd400802 | base,
            0x1e623821,
            0x1e6a0800,
            0x1e602020,
            0x54000185,
            0xaa1303e0,
            0x9400000d,
        ]);
        w.extend(nvn_fresh_stamp(0xc8dffc08 | base, 0xfd400801 | base));
        w.push(0xc8dffc00 | base | saved);
        w.extend((!alternate).then_some(0x1e693900));
        w.extend([0xf9000800 | base | saved, RET]);
        w
    }

    fn at_wait(w: &[u32]) -> Vec<u8> {
        let mut img = vec![0u8; END as usize];
        for (i, x) in w.iter().enumerate() {
            put32(&mut img, WAIT as usize + 4 * i, *x);
        }
        img
    }

    #[test]
    fn a_relocated_wait_tells_whether_it_waits_for_a_fresh_stamp() {
        let read = |w: &[u32], period| nvn_wait_reads(&at_wait(w), WAIT, END, period);
        for account_wait in [false, true] {
            assert_eq!(read(&relocated_wait(account_wait), PERIOD), Some(true));
        }
        let w = relocated_wait(false);
        assert_eq!(read(&w[..20], PERIOD), Some(false), "no loop behind it");
        assert_eq!(read(&w, PERIOD + 4), None, "another period");
        // the last stamp's offset, the branch that takes only a newer stamp, the store of the stamp
        for (i, bit) in [(24, 1 << 10), (27, 1), (33, 1)] {
            let mut broken = w.clone();
            broken[i] ^= bit;
            assert_eq!(read(&broken, PERIOD), Some(false), "word {i}");
        }
    }

    #[test]
    fn an_adjacent_wait_is_read_in_both_register_layouts() {
        let read = |w: &[u32], period| nvn_adjacent_wait_reads(&at_wait(w), WAIT, END, period);
        for alternate in [false, true] {
            let w = adjacent_wait(alternate);
            assert!(read(&w, PERIOD), "alternate {alternate}");
            assert!(!read(&w, PERIOD + 4), "another period");
        }
        // the entry jump, the previous stamp's base, the source of the last store
        for (i, bit) in [(9, 1), (23, 1 << 5), (32, 1)] {
            let mut broken = adjacent_wait(true);
            broken[i] ^= bit;
            assert!(!read(&broken, PERIOD), "word {i}");
        }
        let mut no_loop = adjacent_wait(false);
        no_loop[25] = RET;
        assert!(!read(&no_loop, PERIOD));
    }
}
