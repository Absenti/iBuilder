//! Inline-data classification for ExeFS mod patches (IPS / IPS32 / `.pchtxt`) applied to `.text`
//! before stage 2 rewriting (`dm/tools/exefs_patch.py: code_words, data_ranges` and
//! `dm/tools/patch_nso.py: EXEFS_DATA_RANGES`).
//!
//! Words a mod writes inside `.text` that are not reached by fall-through or direct branches from
//! hook sites (non-zero/non-NOP original words) or function-entry prologues are inline data blocks
//! (constant pools, jump tables, strings) and are merged into `DATA_BLOCKS` so the rewriter leaves
//! them intact.

use std::collections::HashSet;

const NOP: u32 = 0xD503_201F;

#[inline]
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

/// `exefs_patch._is_prologue_seed`: PAC/BTI landing pad, `stp x29, x30, [sp, #-imm]!`, or
/// `sub sp, sp, #imm` followed within 6 instructions by `stp x29, x30, [sp, #imm]`.
fn is_prologue_seed(img: &[u8], pw: &HashSet<usize>, a: usize) -> bool {
    let w = read_u32(img, a);
    if matches!(w, 0xD503_237F | 0xD503_233F | 0xD503_245F | 0xD503_24DF) {
        return true;
    }
    if (w & 0xFFE0_7FFF) == 0xA9A0_7BFD {
        return true;
    }
    if (w & 0xFF80_03FF) == 0xD100_03FF {
        for step in (4..28).step_by(4) {
            let nxt = a + step;
            if !pw.contains(&nxt) {
                break;
            }
            let w2 = read_u32(img, nxt);
            if (w2 & 0xFFC0_7FFF) == 0xA900_7BFD {
                return true;
            }
        }
    }
    false
}

/// Classify patched 4-byte word offsets in `[0, text_end)` into `(code_offsets, data_offsets)`.
///
/// Mirrors `exefs_patch.code_words`.
pub fn code_words(
    img: &[u8],
    orig: &[u8],
    written: &HashSet<usize>,
    text_end: usize,
) -> (HashSet<usize>, HashSet<usize>) {
    let limit = text_end.min(img.len()).min(orig.len());
    let pw: HashSet<usize> = written
        .iter()
        .map(|&a| a & !3)
        .filter(|&a| a + 4 <= limit)
        .collect();
    if pw.is_empty() {
        return (HashSet::new(), HashSet::new());
    }

    let mut todo: Vec<usize> = Vec::new();
    for &a in &pw {
        let orig_w = read_u32(orig, a);
        if (orig_w != 0 && orig_w != NOP) || is_prologue_seed(img, &pw, a) {
            todo.push(a);
        }
    }

    const TERMINAL: &[&str] = &[
        "b", "br", "braa", "brab", "braaz", "brabz", "ret", "retaa", "retab", "brk", "udf", "eret",
        "hlt",
    ];

    let mut code: HashSet<usize> = HashSet::new();
    while let Some(a) = todo.pop() {
        if code.contains(&a) || !pw.contains(&a) {
            continue;
        }
        let decoded = ibuilder_a64::cs::disasm(&img[a..a + 4], a as i64);
        let Some(ins) = decoded.first() else {
            continue;
        };
        code.insert(a);
        let m = ins.mn();
        if (matches!(m, "b" | "bl" | "cbz" | "cbnz" | "tbz" | "tbnz") || m.starts_with("b."))
            && let Some((_, hex_str)) = ins.op_str.rsplit_once('#')
        {
            let s = hex_str.trim();
            let parsed = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .and_then(|h| usize::from_str_radix(h, 16).ok())
                .or_else(|| usize::from_str_radix(s, 16).ok());
            if let Some(target) = parsed {
                todo.push(target);
            }
        }
        if !TERMINAL.contains(&m)
            && let Some(next) = a.checked_add(4)
        {
            todo.push(next);
        }
    }

    let data: HashSet<usize> = pw.difference(&code).copied().collect();
    (code, data)
}

/// Sorted, merged `[(start, end)]` byte ranges covering 4-byte word offsets (`exefs_patch.data_ranges`).
pub fn data_ranges(words: &HashSet<usize>) -> Vec<(i64, i64)> {
    let mut sorted: Vec<usize> = words.iter().copied().collect();
    sorted.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for a in sorted {
        let s = a as i64;
        let e = (a + 4) as i64;
        if let Some(last) = out.last_mut()
            && last.1 == s
        {
            last.1 = e;
        } else {
            out.push((s, e));
        }
    }
    out
}

/// Compute `EXEFS_DATA_RANGES` by diffing a patched NSO image against its unpatched original in `[0, text_end)`.
pub fn data_ranges_from_diff(img: &[u8], orig: &[u8], text_end: usize) -> Vec<(i64, i64)> {
    let limit = text_end.min(img.len()).min(orig.len());
    let mut written: HashSet<usize> = HashSet::new();
    for i in 0..limit {
        if img[i] != orig[i] {
            written.insert(i);
        }
    }
    if written.is_empty() {
        return Vec::new();
    }
    let (_code, data) = code_words(img, orig, &written, limit);
    data_ranges(&data)
}

/// Merge `extra` data ranges into `blocks` in sorted, coalesced address order (`patch_nso.py:968-974`).
pub fn merge_data_blocks(mut blocks: Vec<(i64, i64)>, extra: &[(i64, i64)]) -> Vec<(i64, i64)> {
    if extra.is_empty() {
        return blocks;
    }
    blocks.extend_from_slice(extra);
    blocks.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(blocks.len());
    for (s, e) in blocks {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            if e > last.1 {
                last.1 = e;
            }
        } else {
            merged.push((s, e));
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(buf: &mut [u8], off: usize, w: u32) {
        buf[off..off + 4].copy_from_slice(&w.to_le_bytes());
    }

    #[test]
    fn inline_data_after_ret_is_classified_as_data_range() {
        let mut orig = vec![0u8; 0x60];
        // Original hook site at 0x00 has a real instruction (mov x0, #0)
        put_u32(&mut orig, 0x00, 0xD280_0000);
        // 0x20..0x40 is zero padding between functions
        let mut img = orig.clone();
        // Hook at 0x00 branches to cave at 0x20: `b +0x20` -> imm26 = 8 -> 0x1400_0008
        put_u32(&mut img, 0x00, 0x1400_0008);
        // Cave code at 0x20..0x2c: mov x0, #1; nop; ret
        put_u32(&mut img, 0x20, 0xD280_0020);
        put_u32(&mut img, 0x24, NOP);
        put_u32(&mut img, 0x28, 0xD65F_03C0); // ret
        // Inline data pool at 0x30..0x38 (not reached by fall-through or branch)
        put_u32(&mut img, 0x30, 0x3F80_0000);
        put_u32(&mut img, 0x34, 0x4040_0000);

        let ranges = data_ranges_from_diff(&img, &orig, 0x60);
        assert_eq!(ranges, vec![(0x30, 0x38)]);
    }

    #[test]
    fn prologue_seeded_cave_function_is_classified_as_code() {
        let orig = vec![0u8; 0x40];
        let mut img = orig.clone();
        // Standalone helper in cave starting with `stp x29, x30, [sp, #-16]!` + `ret`
        put_u32(&mut img, 0x10, 0xA9BF_7BFD);
        put_u32(&mut img, 0x14, 0xD65F_03C0);
        // Trailing constant word at 0x18
        put_u32(&mut img, 0x18, 0xDEAD_BEEF);

        let ranges = data_ranges_from_diff(&img, &orig, 0x40);
        assert_eq!(ranges, vec![(0x18, 0x1C)]);
    }

    #[test]
    fn merge_data_blocks_sorts_and_coalesces() {
        let merged = merge_data_blocks(
            vec![(0x10, 0x20), (0x40, 0x50)],
            &[(0x18, 0x30), (0x30, 0x40)],
        );
        assert_eq!(merged, vec![(0x10, 0x50)]);
    }
}
