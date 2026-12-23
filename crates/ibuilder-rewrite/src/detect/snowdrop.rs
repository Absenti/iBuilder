//! Snowdrop's three-pool page allocator in main, found by the engine's own code, without a build ID
//! (`snowdrop_pools.py`): patch_nso.py puts observation gates `OBS_SNOWDROP_POOLS` and
//! `OBS_SNOWDROP_PAGES` on its constructor so the host decides the pool sizes at run time from the
//! alias region's room.

use super::find;
use ibuilder_a64::bits::rd32;

const G4: u64 = 0x1_0000_0000;
const G12: u64 = 0x3_0000_0000;
const W5_64K: [u32; 2] = [0x52A00025, 0x321003E5]; // mov w5, #0x10000: movz, or orr w5, wzr, #0x10000
const WINDOW: i64 = 48;

/// the text as a sequence of little-endian words, read in place (no copy of a 120 MB text)
pub struct W<'a> {
    img: &'a [u8],
    len: usize,
}
impl W<'_> {
    #[inline]
    fn at(&self, i: usize) -> u32 {
        rd32(self.img, i * 4)
    }
}

/// (rd, value) of a 64-bit register loaded from zero by one instruction, for the two encodings of these constants
fn load_imm(w: u32) -> Option<(u32, u64)> {
    if w & 0xFFE00000 == 0xD2C00000 {
        return Some((w & 31, (((w >> 5) & 0xFFFF) as u64) << 32)); // movz x, #imm, lsl #32
    }
    if w & 0xFFC003E0 == 0xB24003E0 {
        // orr x, xzr, #bitmask with a 64-bit element
        let (immr, imms) = ((w >> 16) & 63, (w >> 10) & 63);
        let v: u128 = if imms < 63 {
            (1u128 << (imms + 1)) - 1
        } else {
            (1u128 << 64) - 1
        };
        let r = ((v >> immr) | (v << (64 - immr))) & ((1u128 << 64) - 1);
        return Some((w & 31, r as u64));
    }
    None
}
fn loaded(w: u32, value: u64) -> bool {
    load_imm(w).map(|x| x.1) == Some(value)
}
fn is_bl(w: u32) -> bool {
    w & 0xFC000000 == 0x94000000
}
fn bl_target(w: u32, pc: i64) -> i64 {
    let imm = (w & 0x3FFFFFF) as i64;
    pc + (if imm & (1 << 25) != 0 {
        imm - (1 << 26)
    } else {
        imm
    }) * 4
}

/// (base register, [offsets]) of `str xT, [xN, #o]` or `stp xT, xT, [xN, #o]`, for rt = T
fn str_fields(w: u32, rt: u32) -> Option<(u32, Vec<i64>)> {
    if w & 0xFFC00000 == 0xF9000000 && w & 31 == rt {
        return Some(((w >> 5) & 31, vec![(((w >> 10) & 0xFFF) * 8) as i64]));
    }
    if w & 0xFFC00000 == 0xA9000000 && w & 31 == rt && (w >> 10) & 31 == rt {
        let imm = ((w >> 15) & 0x7F) as i64;
        let o = (if imm & 0x40 != 0 { imm - 0x80 } else { imm }) * 8;
        return Some(((w >> 5) & 31, vec![o, o + 8]));
    }
    None
}

/// `stp x?, x?, [xN, #off]`
fn stores_pair_at(w: u32, rn: u32, off: i64) -> bool {
    if w & 0xFFC00000 != 0xA9000000 || (w >> 5) & 31 != rn {
        return false;
    }
    let imm = ((w >> 15) & 0x7F) as i64;
    (if imm & 0x40 != 0 { imm - 0x80 } else { imm }) * 8 == off
}

/// the instruction indices of the constructor's parts (the Python dict, in word units until `find_sites` scales them)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sites {
    pub sizes: i64,
    pub end: i64,
    pub total: i64,
    pub pages: i64,
    pub field: i64,
    pub xs: u32,
    pub xb: u32,
}

fn check(w: &W, a: usize, k: usize) -> Result<Sites, String> {
    let calls: Vec<usize> = (a..(k + 8).min(w.len))
        .filter(|&j| is_bl(w.at(j)))
        .collect();
    if calls.len() < 4 || !(calls[2] < k && k < calls[3]) {
        return Err("not four calls with the page count before the last".into());
    }
    let (b0, b1, b2, b3) = (calls[0], calls[1], calls[2], calls[3]);
    let xa = w.at(a) & 31;
    let g12: Vec<usize> = (b1..b2).filter(|&j| loaded(w.at(j), G12)).collect();
    if g12.len() != 2 || w.at(g12[1]) & 31 != 0 {
        return Err("the second reservation is not 12 GB from x0".into());
    }
    let xb = w.at(g12[0]) & 31;
    if !(19..=28).contains(&xb) {
        return Err("the 12 GB end is not in a saved register".into());
    }
    // the object's register: mov xS, x0, before the first call
    let movs: Vec<u32> = (a.saturating_sub(8)..b0)
        .filter(|&j| w.at(j) & 0xFFFFFFE0 == 0xAA0003E0 && (19..=28).contains(&(w.at(j) & 31)))
        .map(|j| w.at(j) & 31)
        .collect();
    if movs.len() != 1 {
        return Err(format!(
            "{} moves of the object to a saved register",
            movs.len()
        ));
    }
    let xs = movs[0];
    // the three size fields
    let mut fields: Vec<i64> = Vec::new();
    for j in a + 1..b0 {
        if let Some((base, offs)) = str_fields(w.at(j), xa)
            && (base == 0 || base == xs)
        {
            for o in offs {
                if !fields.contains(&o) {
                    fields.push(o);
                }
            }
        }
    }
    let f = fields.iter().copied().min().unwrap_or(0);
    let mut sorted = fields.clone();
    sorted.sort();
    if sorted != vec![f, f + 8, f + 0x10] || !((0..0x8000).contains(&f) && f % 8 == 0) {
        let mut l: Vec<String> = sorted
            .iter()
            .map(|&x| format!("'{}'", crate::hx(x)))
            .collect();
        l.sort(); // sorted(hex(x) for x in fields): the strings sort as text
        return Err(format!("the 4 GB goes to fields [{}]", l.join(", ")));
    }
    // the two reservations call the same wrapper and store both [base, end] pairs beside the fields
    let t1 = bl_target(w.at(b1), b1 as i64 * 4);
    let t2 = bl_target(w.at(b2), b2 as i64 * 4);
    if t1 != t2 {
        return Err("the two reservations call different functions".into());
    }
    if !(b1..b2).any(|j| stores_pair_at(w.at(j), xs, f + 0x28)) {
        return Err("the metadata's base does not go beside the fields".into());
    }
    if !(b2..b3).any(|j| stores_pair_at(w.at(j), xs, f + 0x18)) {
        return Err("the region's base does not go beside the fields".into());
    }
    if !(b2..b3).any(|j| w.at(j) & 0xFFE0FC00 == 0x8B000000 && (w.at(j) >> 16) & 31 == xb) {
        return Err("the region's end is not an add of the 12 GB register".into());
    }
    Ok(Sites {
        sizes: a as i64,
        end: g12[0] as i64,
        total: g12[1] as i64,
        pages: k as i64,
        field: f,
        xs,
        xb,
    })
}

/// (sites in bytes, why): the instruction offsets and registers of the one constructor in the text and a line for the log; (None, why)
/// otherwise, with why starting "[RED] " when the shape is there but something differs, or is there twice
pub fn find_sites(img: &[u8], text_end: i64) -> (Option<Sites>, String) {
    let n = (text_end / 4) as usize;
    let w = W { img, len: n };
    let mut cands: Vec<(usize, usize)> = Vec::new();
    for pat in W5_64K {
        let needle = pat.to_le_bytes();
        let mut at: i64 = -1;
        while let Some(p) = find(img, &needle, at + 1, text_end) {
            at = p as i64;
            if at % 4 != 0 {
                continue;
            }
            let k = (at / 4) as usize;
            // for a in range(k - 1, max(-1, k - WINDOW), -1)
            let mut a = k as i64 - 1;
            let stop = (-1i64).max(k as i64 - WINDOW);
            while a > stop {
                if loaded(w.at(a as usize), G4) {
                    let c = (a as usize..k).filter(|&j| loaded(w.at(j), G12)).count();
                    if c >= 2 {
                        cands.push((a as usize, k));
                    }
                    break;
                }
                a -= 1;
            }
        }
    }
    if cands.is_empty() {
        return (None, "no Snowdrop three-pool allocator".into());
    }
    let (mut good, mut bad): (Vec<Sites>, Vec<(i64, String)>) = (Vec::new(), Vec::new());
    for (a, k) in cands {
        match check(&w, a, k) {
            Ok(s) => good.push(s),
            Err(why) => bad.push((a as i64 * 4, why)),
        }
    }
    if good.len() > 1 {
        let l: Vec<String> = good.iter().map(|s| format!("{:#x}", s.sizes * 4)).collect();
        return (
            None,
            format!(
                "[RED] {} Snowdrop three-pool allocators: {}",
                good.len(),
                l.join(", ")
            ),
        );
    }
    if good.is_empty() {
        let l: Vec<String> = bad
            .iter()
            .map(|(o, why)| format!("{o:#x}: {why}"))
            .collect();
        return (
            None,
            format!(
                "[RED] Snowdrop three-pool allocator shape, but {}",
                l.join("; ")
            ),
        );
    }
    let g = &good[0];
    let why = format!(
        "Snowdrop three-pool allocator at {:#x}, size fields at +{:#x} (x{}, end x{})",
        g.sizes * 4,
        g.field,
        g.xs,
        g.xb
    );
    let s = Sites {
        sizes: g.sizes * 4,
        end: g.end * 4,
        total: g.total * 4,
        pages: g.pages * 4,
        field: g.field,
        xs: g.xs,
        xb: g.xb,
    };
    (Some(s), why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emit_bl(pc_word: usize, target_word: usize) -> u32 {
        let diff = (target_word as i64 - pc_word as i64) as i32;
        0x9400_0000 | ((diff as u32) & 0x03FF_FFFF)
    }

    #[test]
    fn finds_snowdrop_constructor_without_w1_x2_zero() {
        // Synthetic Snowdrop three-pool constructor without mov w1,wzr / mov x2,xzr
        // (matching upstream snowdrop_pools.py 9f59267e).
        let mut insns: Vec<u32> = vec![0xD503_201F; 64]; // NOPs
        let r_fn = 48usize;
        let meta_fn = 52usize;
        let init_fn = 56usize;
        // 0: mov x19, x0
        insns[0] = 0xAA00_03F3;
        // 1: movz x8, #1, lsl #32 (4 GB)
        insns[1] = 0xD2C0_0028;
        // 2: stp x8, x8, [x19, #0x40] (fields 0x40, 0x48)
        insns[2] = 0xA904_2268;
        // 3: str x8, [x19, #0x50] (field 0x50)
        insns[3] = 0xF900_2A68;
        // 4: bl meta_fn (b0)
        insns[4] = emit_bl(4, meta_fn);
        // 5: bl r_fn (b1)
        insns[5] = emit_bl(5, r_fn);
        // 6: stp x0, x1, [x19, #0x68] (f + 0x28)
        insns[6] = 0xA906_8660;
        // 7: movz x20, #3, lsl #32 (12 GB, xb = 20)
        insns[7] = 0xD2C0_0074;
        // 8: movz x0, #3, lsl #32 (12 GB, x0 = total gate)
        insns[8] = 0xD2C0_0060;
        // 9: bl r_fn (b2)
        insns[9] = emit_bl(9, r_fn);
        // 10: add x1, x0, x20
        insns[10] = 0x8B14_0001;
        // 11: stp x0, x1, [x19, #0x58] (f + 0x18)
        insns[11] = 0xA905_8660;
        // 12: movz w5, #0x1, lsl #16 (0x10000, pages gate)
        insns[12] = 0x52A0_0025;
        // 13: bl init_fn (b3)
        insns[13] = emit_bl(13, init_fn);

        let mut img = Vec::with_capacity(insns.len() * 4);
        for w in insns {
            img.extend_from_slice(&w.to_le_bytes());
        }
        let (sites, why) = find_sites(&img, img.len() as i64);
        let s = sites.expect("expected Snowdrop constructor to match");
        assert_eq!(s.sizes, 4);
        assert_eq!(s.end, 28);
        assert_eq!(s.total, 32);
        assert_eq!(s.pages, 48);
        assert_eq!(s.field, 0x40);
        assert_eq!(s.xs, 19);
        assert_eq!(s.xb, 20);
        assert!(why.contains("(x19, end x20)"), "unexpected why: {why}");
    }
}
