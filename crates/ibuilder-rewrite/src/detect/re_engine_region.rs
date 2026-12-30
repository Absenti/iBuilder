//! Switch 2 RE Engine's 32 GiB virtual allocator and 16 GiB GPU pool budget clamps in `main`,
//! found structurally without build IDs or function hashes (`re_engine_region.py`): places
//! observation gate `OBS_RE_ENGINE_REGION` on all three size loads so the host adapts both
//! reservations at run time to `alias_room()`.

use crate::matching::Image;
use std::collections::{HashMap, HashSet};

const ALLOC_REGION: &str = "_ZN2nn2os21AllocateAddressRegionEPmm";
const ALLOC_PAGES: &str = "_ZN2nn2os19AllocateMemoryPagesEmm";
const QUERY_MEM: &str = "_ZN2nn2os15QueryMemoryInfoEPNS0_10MemoryInfoE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReEngineSites {
    /// Virtual allocator 32 GiB load `(offset, reg)`.
    pub va: (i64, u32),
    /// Startup precomputed GPU budget 16 GiB load `(offset, reg)`.
    pub qmi_pre: (i64, u32),
    /// On-demand GPU pool sizer 16 GiB load `(offset, reg)`.
    pub qmi_ret: (i64, u32),
}

#[inline]
fn valid_gate_reg(r: u32) -> bool {
    r <= 28 && r != 18
}

#[inline]
fn is_ret(w: u32) -> bool {
    matches!(w, 0xD65F_03C0 | 0xD65F_0BFF | 0xD65F_0FFF)
}

#[inline]
fn signed(n: i64, bits: u32) -> i64 {
    let sign = 1i64 << (bits - 1);
    if n & sign != 0 { n - (sign << 1) } else { n }
}

/// Same predicate as `nso_match._relative`: true for direct branches only (not `adr`/`adrp` or
/// literal `ldr`, which QMI fn 1 schedules between `mov x_cap, #0x400000000` and `cmp`).
#[inline]
fn is_relative(w: u32) -> bool {
    (w & 0x7C00_0000) == 0x1400_0000 // b, bl
        || (w & 0x7E00_0000) == 0x3400_0000 // cbz, cbnz
        || (w & 0xFF00_0010) == 0x5400_0000 // b.cond
        || (w & 0x7E00_0000) == 0x3600_0000 // tbz, tbnz
}

/// Core structural locator operating on words, sorted function ranges, and precomputed caller maps
/// (exposed for unit tests without needing full ELF/MOD0/eh_frame headers).
pub(crate) fn locate_raw(
    ws: &[u32],
    functions: &HashMap<i64, i64>,
    alloc_callers: &[(i64, Vec<i64>)],
    map_callers: &HashMap<i64, Vec<i64>>,
    query_callers: &[i64],
) -> (Option<ReEngineSites>, String) {
    let mut starts: Vec<i64> = functions.keys().copied().collect();
    starts.sort_unstable();

    let fn_of = |addr: i64| -> Option<i64> {
        let i = starts.partition_point(|&s| s <= addr);
        if i > 0 {
            let s = starts[i - 1];
            if let Some(&e) = functions.get(&s)
                && s <= addr
                && addr < e
            {
                return Some(s);
            }
        }
        None
    };

    let find_direct_branches = |target: i64| -> Vec<(i64, bool)> {
        let mut hits = Vec::new();
        for (idx, &w) in ws.iter().enumerate() {
            if (w & 0x7C00_0000) == 0x1400_0000 {
                let pc = (idx * 4) as i64;
                if pc + signed((w & 0x03FF_FFFF) as i64, 26) * 4 == target {
                    hits.push((pc, (w >> 31) != 0));
                }
            }
        }
        hits
    };

    // 1. Unique virtual-allocator initializer
    let mut va_init_hits: Vec<(i64, u32)> = Vec::new();
    for (fn_addr, sites) in alloc_callers {
        if sites.len() != 2 {
            continue;
        }
        let Some(map_sites) = map_callers.get(fn_addr) else {
            continue;
        };
        let Some(&end) = functions.get(fn_addr) else {
            continue;
        };
        let lo_i = (*fn_addr / 4) as usize;
        let hi_i = ((end / 4) as usize).min(ws.len());
        if lo_i >= hi_i {
            continue;
        }
        let fws = &ws[lo_i..hi_i];
        let s1 = (sites[0] / 4) as usize;
        let s2 = (sites[1] / 4) as usize;
        if s2 > fws.len() || s1 >= s2 {
            continue;
        }
        let Some(ms1) = map_sites
            .iter()
            .map(|&ms| (ms / 4) as usize)
            .filter(|&ms| ms > s1 && ms <= s1 + 6)
            .min()
        else {
            continue;
        };
        if ms1 >= fws.len() || ms1 >= s2 {
            continue;
        }
        let has_610k_before = fws[s1.saturating_sub(4)..s1].contains(&0x52A0_0C21);
        let has_610k_between = fws[s1 + 1..ms1].contains(&0x52A0_0C21);
        if !has_610k_before || !has_610k_between {
            continue;
        }
        if !fws[ms1 + 1..s2].contains(&0x5280_5D02) {
            continue;
        }
        let al_regs: Vec<u32> = fws[(ms1 + 1).max(s2.saturating_sub(8))..s2]
            .iter()
            .filter(|&&w| (w & 0xFFE0_FFFF) == 0xAA00_03E1)
            .map(|&w| (w >> 16) & 31)
            .collect();
        let Some(&r_al) = al_regs.last() else {
            continue;
        };
        let and_hits: Vec<usize> = (ms1 + 1..s2)
            .filter(|&k| (fws[k] & 0xFFFF_FC1F) == (0x9270_BC00 | r_al))
            .collect();
        if and_hits.len() != 1 {
            continue;
        }
        let and_k = and_hits[0];
        let r_tmp = (fws[and_k] >> 5) & 31;
        let ffff_regs: HashSet<u32> = (ms1 + 1..and_k)
            .filter(|&k| (fws[k] & !0x1F) == 0x529F_FFE0)
            .map(|k| fws[k] & 31)
            .collect();
        let add_hits: Vec<usize> = (ms1 + 1..and_k)
            .filter(|&k| (fws[k] & 0xFFE0_FC1F) == (0x8B00_0000 | r_tmp))
            .collect();
        let mut r_saved: Option<u32> = None;
        for &k in add_hits.iter().rev() {
            let rn = (fws[k] >> 5) & 31;
            let rm = (fws[k] >> 16) & 31;
            if ffff_regs.contains(&rm) && !ffff_regs.contains(&rn) {
                r_saved = Some(rn);
                break;
            }
            if ffff_regs.contains(&rn) && !ffff_regs.contains(&rm) {
                r_saved = Some(rm);
                break;
            }
        }
        let Some(r_saved) = r_saved else {
            continue;
        };
        let arg_hit = fws[..s1].iter().find_map(|&w| {
            let src = (w >> 16) & 31;
            if (w & 0xFFE0_FFFF) == (0xAA00_03E0 | r_saved) && src <= 7 {
                Some(src)
            } else {
                None
            }
        });
        if let Some(arg) = arg_hit {
            va_init_hits.push((*fn_addr, arg));
        }
    }

    if va_init_hits.is_empty() {
        return (None, "no Switch 2 RE Engine virtual allocator".into());
    }
    if va_init_hits.len() != 1 {
        return (
            None,
            format!(
                "[RED] expected 1 RE Engine 0x610000 virtual-allocator initializer, found {}",
                va_init_hits.len()
            ),
        );
    }

    // Walk up the unique direct call/tail-call chain (up to 4 hops) to the caller loading #0x800000000 (32 GiB).
    let (mut cur_target, mut arg_reg) = va_init_hits[0];
    let mut va_site: Option<(i64, u32)> = None;
    let mut va_err: Option<String> = None;
    for _ in 0..4 {
        let callers = find_direct_branches(cur_target);
        if callers.len() != 1 {
            va_err = Some(format!(
                "expected 1 caller of RE Engine VA init {cur_target:#x}, found {}",
                callers.len()
            ));
            break;
        }
        let (csite, is_bl) = callers[0];
        if !is_bl && csite >= 4 {
            let prev_w = ws[((csite - 4) / 4) as usize];
            let src = (prev_w >> 16) & 31;
            if (prev_w & 0xFFE0_FFE0) == 0xAA00_03E0 && (prev_w & 31) == arg_reg && src <= 7 {
                arg_reg = src;
                cur_target = csite - 4;
                continue;
            }
        }
        let Some(cfn) = fn_of(csite) else {
            va_err = Some(format!(
                "RE Engine VA caller at {csite:#x} is outside unwind functions"
            ));
            break;
        };
        let cend = functions[&cfn];
        let cfws = &ws[(cfn / 4) as usize..((cend / 4) as usize).min(ws.len())];
        let ci = ((csite - cfn) / 4) as usize;
        let win_lo = ci.saturating_sub(16);
        let mut found_next = false;
        for k in (win_lo..ci).rev() {
            let w = cfws[k];
            if is_relative(w) || is_ret(w) {
                break;
            }
            if matches!(w & !0x1F, 0xD2C0_0100 | 0xB25D_03E0) && (w & 31) == arg_reg {
                va_site = Some((cfn + (k * 4) as i64, arg_reg));
                break;
            }
            let src = (w >> 16) & 31;
            if (w & 0xFFE0_FFE0) == 0xAA00_03E0 && (w & 31) == arg_reg && src <= 7 {
                arg_reg = src;
                cur_target = cfn;
                found_next = true;
                break;
            }
        }
        if va_site.is_some() {
            break;
        }
        if !found_next {
            va_err = Some(format!(
                "RE Engine VA caller {cfn:#x} does not load 32 GiB or forward x{arg_reg}"
            ));
            break;
        }
    }
    if va_site.is_none() && va_err.is_none() {
        va_err = Some("RE Engine 32 GiB virtual-allocator caller not found within 4 hops".into());
    }

    // 2. Both QueryMemoryInfo GPU budget functions clamping min(avail, 16 GiB) & 0x7ffc00000
    let mut qmi_pre_hits: Vec<(i64, u32)> = Vec::new();
    let mut qmi_ret_hits: Vec<(i64, u32)> = Vec::new();
    for &fn_addr in query_callers {
        let Some(&end) = functions.get(&fn_addr) else {
            continue;
        };
        let fws = &ws[(fn_addr / 4) as usize..((end / 4) as usize).min(ws.len())];
        for (k, &w) in fws.iter().enumerate() {
            if (w & 0xFFFF_FC00) != 0x926A_3000 {
                continue;
            }
            let r_dst = w & 31;
            let r_val = (w >> 5) & 31;
            let j_csel = (k.saturating_sub(4)..k).rfind(|&j| {
                (fws[j] & 0xFFE0_FC1F) == (0x9A80_3000 | r_val) && ((fws[j] >> 5) & 31) == r_val
            });
            let Some(j_csel) = j_csel else {
                continue;
            };
            let r_cap = (fws[j_csel] >> 16) & 31;
            if !valid_gate_reg(r_cap) {
                continue;
            }
            let cmp_word = 0xEB00_001F | (r_val << 5) | (r_cap << 16);
            let j_cmp = (j_csel.saturating_sub(4)..j_csel).rfind(|&j| fws[j] == cmp_word);
            let Some(j_cmp) = j_cmp else {
                continue;
            };
            let mut k16: Option<usize> = None;
            for j in (j_cmp.saturating_sub(16)..j_cmp).rev() {
                let u = fws[j];
                if is_relative(u) || is_ret(u) {
                    break;
                }
                if matches!(u & !0x1F, 0xD2C0_0080 | 0xB25E_03E0) && (u & 31) == r_cap {
                    k16 = Some(j);
                    break;
                }
            }
            let Some(k16) = k16 else {
                continue;
            };
            let ret_slice = &fws[(k + 1).min(fws.len())..(k + 4).min(fws.len())];
            if r_dst == 0
                && ret_slice
                    .iter()
                    .any(|&u| matches!(u, 0xD65F_03C0 | 0xD65F_0FFF))
            {
                qmi_ret_hits.push((fn_addr + (k16 * 4) as i64, r_cap));
            } else {
                let store_slice = &fws[(k + 1).min(fws.len())..(k + 3).min(fws.len())];
                let mov_slice = &fws[k.saturating_sub(10)..(k + 6).min(fws.len())];
                let has_store = store_slice.iter().any(|&u| {
                    (u & 0xFFC0_001F) == (0xF900_0000 | r_dst)
                        || (u & 0xFFC0_001F) == (0xA900_0000 | r_dst)
                });
                let has_256m = mov_slice.iter().any(|&u| (u & !0x1F) == 0x52A2_0000);
                if has_store && has_256m {
                    qmi_pre_hits.push((fn_addr + (k16 * 4) as i64, r_cap));
                }
            }
        }
    }

    if va_site.is_none() && qmi_pre_hits.is_empty() && qmi_ret_hits.is_empty() {
        return (None, "no Switch 2 RE Engine 32 GiB / 16 GiB layout".into());
    }
    let Some((va_off, va_reg)) = va_site else {
        return (None, format!("[RED] {}", va_err.unwrap_or_default()));
    };
    if qmi_pre_hits.len() != 1 || qmi_ret_hits.len() != 1 {
        return (
            None,
            format!(
                "[RED] expected 1 RE Engine startup GPU budget and 1 GPU pool sizer, found {} and {}",
                qmi_pre_hits.len(),
                qmi_ret_hits.len()
            ),
        );
    }
    let (pre_off, pre_reg) = qmi_pre_hits[0];
    let (ret_off, ret_reg) = qmi_ret_hits[0];
    let distinct: HashSet<i64> = [va_off, pre_off, ret_off].into_iter().collect();
    if distinct.len() != 3
        || !valid_gate_reg(va_reg)
        || !valid_gate_reg(pre_reg)
        || !valid_gate_reg(ret_reg)
    {
        return (
            None,
            format!(
                "[RED] RE Engine Switch 2 sites invalid: VA {va_off:#x} (x{va_reg}), QMI pre {pre_off:#x} (x{pre_reg}), QMI ret {ret_off:#x} (x{ret_reg})"
            ),
        );
    }
    let sites = ReEngineSites {
        va: (va_off, va_reg),
        qmi_pre: (pre_off, pre_reg),
        qmi_ret: (ret_off, ret_reg),
    };
    let why = format!(
        "RE Engine Switch 2 allocator: VA 32 GiB at {va_off:#x} (x{va_reg}), GPU budget 16 GiB at {pre_off:#x} (x{pre_reg}) and {ret_off:#x} (x{ret_reg})"
    );
    (Some(sites), why)
}

/// Locate the three RE Engine Switch 2 reservation/budget sites in a `matching::Image`.
pub fn locate(module: &mut Image) -> (Option<ReEngineSites>, String) {
    let alloc_callers = module.callers(ALLOC_REGION);
    let map_callers: HashMap<i64, Vec<i64>> = module.callers(ALLOC_PAGES).into_iter().collect();
    if alloc_callers.is_empty() || map_callers.is_empty() {
        return (
            None,
            "no Switch 2 RE Engine virtual allocator imports".into(),
        );
    }
    let query_callers: Vec<i64> = module
        .callers(QUERY_MEM)
        .into_iter()
        .map(|(fn_addr, _)| fn_addr)
        .collect();
    let te = (module.text_end.max(0) as usize).min(module.image.len()) & !3;
    let ws: Vec<u32> = module.image[..te]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect();
    locate_raw(
        &ws,
        &module.functions,
        &alloc_callers,
        &map_callers,
        &query_callers,
    )
}

/// Locate the three RE Engine Switch 2 sites in raw image bytes.
pub fn find_re_engine_region(img: &[u8], text_end: i64) -> (Option<ReEngineSites>, String) {
    let mut module = match Image::new(img, text_end) {
        Ok(m) => m,
        Err(e) => return (None, e.0),
    };
    locate(&mut module)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bl_to(from: i64, to: i64) -> u32 {
        let d = ((to - from) / 4) as u32;
        0x9400_0000 | (d & 0x03FF_FFFF)
    }

    #[test]
    fn locates_va_and_both_qmi_budget_sites() {
        // Synthetic code buffer:
        // fn 0x000..0x040: VA init (takes size in x1, saves to x20, calls alloc1, map1, zeroes 0x2e8, aligns, calls alloc2)
        // fn 0x040..0x060: caller loading mov x1, #0x800000000; bl 0x000; ret
        // fn 0x080..0x0c0: QMI fn 1 (precomputed budget: mov x8, #0x400000000; cmp x9, x8; csel x9, x9, x8, lo; and x9, x9, #0x7ffc00000; str x9, [x20]; mov w10, #0x10000000; ret)
        // fn 0x0c0..0x0f0: QMI fn 2 (pool sizer: mov x8, #0x400000000; cmp x9, x8; csel x9, x9, x8, lo; and x0, x9, #0x7ffc00000; ret)
        let mut ws = vec![0xD503_201Fu32; 0x100 / 4];

        // VA init at 0x000
        let va_fn = 0x000i64;
        ws[0] = 0xAA01_03F4; // mov x20, x1
        ws[1] = 0x52A0_0C21; // mov w1, #0x610000
        ws[2] = bl_to(8, 0x0f0); // alloc1 (site offset 8)
        ws[3] = 0x52A0_0C21; // mov w1, #0x610000
        ws[4] = bl_to(16, 0x0f4); // map1 (site offset 16)
        ws[5] = 0x5280_5D02; // mov w2, #0x2e8
        ws[6] = 0x529F_FFE8; // mov w8, #0xffff
        ws[7] = 0x8B08_0289; // add x9, x20, x8
        ws[8] = 0x9270_BD2A; // and x10, x9, #~0xffff
        ws[9] = 0xAA0A_03E1; // mov x1, x10
        ws[10] = bl_to(40, 0x0f0); // alloc2 (site offset 40)
        ws[11] = 0xD65F_03C0; // ret

        // Caller at 0x040
        let caller_fn = 0x040i64;
        ws[0x40 / 4] = 0xD2C0_0101; // mov x1, #0x800000000
        ws[0x44 / 4] = bl_to(0x44, va_fn);
        ws[0x48 / 4] = 0xD65F_03C0;

        // QMI pre at 0x080
        let qmi_pre_fn = 0x080i64;
        ws[0x80 / 4] = 0xD2C0_0088; // mov x8, #0x400000000
        ws[0x84 / 4] = 0xEB08_013F; // cmp x9, x8
        ws[0x88 / 4] = 0x9A88_3129; // csel x9, x9, x8, lo
        ws[0x8c / 4] = 0x926A_3129; // and x9, x9, #0x7ffc00000
        ws[0x90 / 4] = 0xF900_0289; // str x9, [x20]
        ws[0x94 / 4] = 0x52A2_000A; // mov w10, #0x10000000
        ws[0x98 / 4] = 0xD65F_03C0;

        // QMI ret at 0x0c0
        let qmi_ret_fn = 0x0c0i64;
        ws[0xc0 / 4] = 0xB25E_03E8; // orr x8, xzr, #0x400000000
        ws[0xc4 / 4] = 0xEB08_013F; // cmp x9, x8
        ws[0xc8 / 4] = 0x9A88_3129; // csel x9, x9, x8, lo
        ws[0xcc / 4] = 0x926A_3120; // and x0, x9, #0x7ffc00000
        ws[0xd0 / 4] = 0xD65F_03C0; // ret

        let functions: HashMap<i64, i64> = [
            (va_fn, 0x040),
            (caller_fn, 0x060),
            (qmi_pre_fn, 0x0b0),
            (qmi_ret_fn, 0x0e0),
        ]
        .into_iter()
        .collect();
        let alloc_callers = vec![(va_fn, vec![8, 40])];
        let map_callers: HashMap<i64, Vec<i64>> = [(va_fn, vec![16])].into_iter().collect();
        let query_callers = vec![qmi_pre_fn, qmi_ret_fn];

        let (sites, why) = locate_raw(
            &ws,
            &functions,
            &alloc_callers,
            &map_callers,
            &query_callers,
        );
        assert_eq!(
            sites,
            Some(ReEngineSites {
                va: (0x040, 1),
                qmi_pre: (0x080, 8),
                qmi_ret: (0x0c0, 8),
            }),
            "{why}"
        );
    }

    #[test]
    fn walks_across_adrp_and_literal_load_but_stops_at_branch() {
        // Real Switch 2 RE Engine codegen (e.g. Resident Evil Requiem) schedules `adrp` / `str`
        // between `mov x_cap, #0x400000000` and `cmp` in QMI fn 1, and may schedule `adrp` or a
        // literal `ldr` before `bl va_init`. Only direct branches (`nso_match._relative`) and
        // returns may stop the backward straight-line walk.
        let mut ws = vec![0xD503_201Fu32; 0x180 / 4];

        // VA init at 0x000
        let va_fn = 0x000i64;
        ws[0] = 0xAA04_03F5; // mov x21, x4
        ws[1] = 0x52A0_0C21; // mov w1, #0x610000
        ws[2] = bl_to(8, 0x160); // alloc1
        ws[3] = 0x52A0_0C21; // mov w1, #0x610000
        ws[4] = bl_to(16, 0x164); // map1
        ws[5] = 0x5280_5D02; // mov w2, #0x2e8
        ws[6] = 0x529F_FFE8; // mov w8, #0xffff
        ws[7] = 0x8B08_02A9; // add x9, x21, x8
        ws[8] = 0x9270_BD2A; // and x10, x9, #~0xffff
        ws[9] = 0xAA0A_03E1; // mov x1, x10
        ws[10] = bl_to(40, 0x160); // alloc2
        ws[11] = 0xD65F_03C0; // ret

        // VA caller at 0x040 with `adrp` and literal `ldr` between `mov x4, #0x800000000` and `bl`
        let caller_fn = 0x040i64;
        ws[0x40 / 4] = 0xD2C0_0104; // mov x4, #0x800000000
        ws[0x44 / 4] = 0x9000_000C; // adrp x12, #0
        ws[0x48 / 4] = 0x5800_008D; // ldr x13, #0x10 (literal)
        ws[0x4c / 4] = bl_to(0x4c, va_fn);
        ws[0x50 / 4] = 0xD65F_03C0;

        // QMI pre at 0x080 with `adrp` and `str` scheduled between `mov x10, #0x400000000` and `cmp`
        let qmi_pre_fn = 0x080i64;
        ws[0x80 / 4] = 0xD2C0_008A; // mov x10, #0x400000000
        ws[0x84 / 4] = 0x9000_0014; // adrp x20, #0
        ws[0x88 / 4] = 0xF900_0288; // str x8, [x20]
        ws[0x8c / 4] = 0xEB0A_011F; // cmp x8, x10
        ws[0x90 / 4] = 0x9A8A_3108; // csel x8, x8, x10, lo
        ws[0x94 / 4] = 0x926A_3108; // and x8, x8, #0x7ffc00000
        ws[0x98 / 4] = 0xF900_0688; // str x8, [x20, #8]
        ws[0x9c / 4] = 0x52A2_000B; // mov w11, #0x10000000
        ws[0xa0 / 4] = 0xD65F_03C0;

        // QMI ret at 0x0c0
        let qmi_ret_fn = 0x0c0i64;
        ws[0xc0 / 4] = 0xD2C0_0089; // mov x9, #0x400000000
        ws[0xc4 / 4] = 0xEB09_011F; // cmp x8, x9
        ws[0xc8 / 4] = 0x9A89_3108; // csel x8, x8, x9, lo
        ws[0xcc / 4] = 0x926A_3100; // and x0, x8, #0x7ffc00000
        ws[0xd0 / 4] = 0xD65F_03C0;

        let functions: HashMap<i64, i64> = [
            (va_fn, 0x040),
            (caller_fn, 0x060),
            (qmi_pre_fn, 0x0b0),
            (qmi_ret_fn, 0x0e0),
        ]
        .into_iter()
        .collect();
        let alloc_callers = vec![(va_fn, vec![8, 40])];
        let map_callers: HashMap<i64, Vec<i64>> = [(va_fn, vec![16])].into_iter().collect();
        let query_callers = vec![qmi_pre_fn, qmi_ret_fn];

        let (sites, why) = locate_raw(
            &ws,
            &functions,
            &alloc_callers,
            &map_callers,
            &query_callers,
        );
        assert_eq!(
            sites,
            Some(ReEngineSites {
                va: (0x040, 4),
                qmi_pre: (0x080, 10),
                qmi_ret: (0x0c0, 9),
            }),
            "{why}"
        );

        // A direct branch (`cbz`) between `mov x10, #0x400000000` and `cmp` MUST still break the walk.
        ws[0x84 / 4] = 0xB400_0048; // cbz x8, +8
        let (blocked, blocked_why) = locate_raw(
            &ws,
            &functions,
            &alloc_callers,
            &map_callers,
            &query_callers,
        );
        assert_eq!(blocked, None);
        assert!(blocked_why.starts_with("[RED] "), "{blocked_why}");
    }
}
