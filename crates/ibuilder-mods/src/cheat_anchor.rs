//! Atmosphère dmnt `.txt` cheat auto-anchoring across game updates.
//!
//! Parses Atmosphère cheat files, preserves `NO_ADDRESS_FORMS` opcodes verbatim, builds
//! PC-relative-masked AArch64 instruction fingerprints around static `Main`-relative sites, and
//! relocates a site to a new NSO image in a single `O(N)` pass when the fingerprint matches
//! uniquely.

use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheatSiteKind {
    /// Type `0` or `1` with `mem_type == 0` (`Main` NSO-relative 40-bit offset) and clean register state.
    MainRelative { offset: u64 },
    /// `NO_ADDRESS_FORMS`: heap, alias, register-indexed, loop, keypress, or arithmetic opcodes.
    NonAddressForm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheatLine {
    Section(String),
    Master(String),
    Code { words: Vec<u32>, raw: String },
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheatFile {
    pub lines: Vec<CheatLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorFingerprint {
    /// Offset of the target instruction relative to the start of the window (in bytes).
    pub target_in_window: usize,
    /// `(expected_masked_word, mask)` per 4-byte AArch64 instruction in the window.
    pub pattern: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteOutcome {
    Relocated { old_offset: u64, new_offset: u64 },
    Ambiguous { old_offset: u64, matches: usize },
    NotFound { old_offset: u64 },
    SkippedNonAddressForm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocateReport {
    pub build_id: String,
    pub relocated_text: String,
    pub outcomes: Vec<SiteOutcome>,
    /// Number of opcodes that address `Main` (`mem_type == 0`) in a form we cannot safely
    /// relocate (e.g. Type 5 pointer-chain head, Type 0 with `R != 0` or dirty `reg[0]`,
    /// Type A `O in 3..=5` or Type C0 `O in 0..=1` targeting `Main`).
    pub unrelocatable_main: usize,
}

fn parse_delimited_header(line: &str, open: char, close: char) -> Option<String> {
    let rest = line.trim_start_matches([' ', '\t']);
    let inner = rest.strip_prefix(open)?;
    let close_idx = inner.find(close)?;
    let name = inner[..close_idx].trim();
    let trail = &inner[close_idx + 1..];
    if name.is_empty() || !trail.chars().all(|c| c == ' ' || c == '\t') {
        return None;
    }
    Some(name.to_string())
}

pub fn parse_cheat_file(text: &str) -> CheatFile {
    let text = crate::boot::normalize_cheat_text(text);
    let mut lines = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if let Some(name) = parse_delimited_header(raw_line, '[', ']') {
            lines.push(CheatLine::Section(name));
        } else if let Some(name) = parse_delimited_header(raw_line, '{', '}') {
            lines.push(CheatLine::Master(name));
        } else if let Some(words) = parse_hex_words(trimmed) {
            lines.push(CheatLine::Code {
                words,
                raw: raw_line.to_string(),
            });
        } else {
            lines.push(CheatLine::Other(raw_line.to_string()));
        }
    }
    CheatFile { lines }
}

/// True when a section contains at least one real cheat opcode (not just a header, comment, or
/// all-zero EdiZon separator line like `00000000 00000000 00000000`; C2-G-1.17 / C2-C-2.34).
pub(crate) fn section_has_code(sec: &str) -> bool {
    parse_cheat_file(sec).lines.into_iter().any(|l| match l {
        CheatLine::Code { words, .. } => words.iter().any(|&w| w != 0),
        _ => false,
    })
}

fn parse_hex_words(trimmed: &str) -> Option<Vec<u32>> {
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    let mut words = Vec::with_capacity(parts.len());
    for p in parts {
        if p.len() != 8 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        words.push(u32::from_str_radix(p, 16).ok()?);
    }
    Some(words)
}

/// Classify a single dmnt opcode line; only `Type 0` (`0TMR00AA`, `R == 0` and `reg[0]` clean)
/// and `Type 1` (`1TM000AA`) with `mem_type == 0` (`Main`) and valid width `T ∈ {1,2,4,8}`
/// matching exact word counts are relocatable. All other forms (`NO_ADDRESS_FORMS`) stay untouched.
pub fn classify_opcode_with_regs(words: &[u32], dirty_regs: u16) -> CheatSiteKind {
    if words.is_empty() {
        return CheatSiteKind::NonAddressForm;
    }
    let op_type = (words[0] >> 28) & 0xF;
    let bit_width = (words[0] >> 24) & 0xF;
    let mem_type = (words[0] >> 20) & 0xF;
    let offset_reg = ((words[0] >> 16) & 0xF) as usize;
    let want_words = match bit_width {
        1 | 2 | 4 => 3,
        8 => 4,
        _ => return CheatSiteKind::NonAddressForm,
    };
    if words.len() != want_words || mem_type != 0 {
        return CheatSiteKind::NonAddressForm;
    }
    match op_type {
        0 => {
            if offset_reg != 0 || (dirty_regs & 1) != 0 {
                return CheatSiteKind::NonAddressForm;
            }
            let off = (((words[0] & 0xFF) as u64) << 32) | (words[1] as u64);
            CheatSiteKind::MainRelative { offset: off }
        }
        1 => {
            let off = (((words[0] & 0xFF) as u64) << 32) | (words[1] as u64);
            CheatSiteKind::MainRelative { offset: off }
        }
        _ => CheatSiteKind::NonAddressForm,
    }
}

/// True if a dmnt opcode addresses the `Main` NSO (`mem_type == 0`).
/// Any such opcode that `classify_opcode_with_regs` did not accept as `MainRelative` carries a
/// build-specific `Main` offset that cannot be safely relocated across game updates.
pub fn addresses_main(words: &[u32]) -> bool {
    let Some(&w0) = words.first() else {
        return false;
    };
    let op_type = (w0 >> 28) & 0xF;
    match op_type {
        // Type 0 (`0TMR00AA ...`) and Type 1 (`1TMX00AA ...`): mem_type is bits 20..23, and valid
        // width `T` (bits 24..27) is 1, 2, 4 or 8 (C2-C-2.34: separator lines like
        // `00000000 00000000 00000000` have width 0 and are not Main opcodes).
        0 | 1 => {
            let bit_width = (w0 >> 24) & 0xF;
            matches!(bit_width, 1 | 2 | 4 | 8) && ((w0 >> 20) & 0xF) == 0
        }
        // Type 5 (`5TMRO0AA ...`): O == 0 (`[MemType + A]`) or O == 2 (`[MemType + reg[R] + A]`).
        5 => {
            let bit_width = (w0 >> 24) & 0xF;
            let mem_type = (w0 >> 20) & 0xF;
            let load_from_reg = (w0 >> 12) & 0xF;
            matches!(bit_width, 1 | 2 | 4 | 8) && mem_type == 0 && matches!(load_from_reg, 0 | 2)
        }
        // Type A (`ATSRIOXa ...`): O in 3..=5 uses X (bits 4..7) as mem_type.
        0xA => {
            let offset_type = (w0 >> 8) & 0xF;
            let mem_type = (w0 >> 4) & 0xF;
            matches!(offset_type, 3..=5) && mem_type == 0
        }
        // Type C0 (`C0TCSOma ...`): operand_type O in 0..=1 uses m (bits 4..7) as mem_type.
        0xC => {
            let sub = (w0 >> 24) & 0xF;
            if sub == 0 {
                let operand_type = (w0 >> 8) & 0xF;
                let mem_type = (w0 >> 4) & 0xF;
                matches!(operand_type, 0 | 1) && mem_type == 0
            } else {
                false
            }
        }
        _ => false,
    }
}

fn update_dirty_regs(words: &[u32], dirty_regs: &mut u16) {
    let Some(&w0) = words.first() else {
        return;
    };
    let op_type = (w0 >> 28) & 0xF;
    match op_type {
        // Types 3 (loop), 4 (load static), 5 (load mem), 7 (legacy arith), 9 (arith): write reg[R].
        3 | 4 | 5 | 7 | 9 => {
            let r = (w0 >> 16) & 0xF;
            *dirty_regs |= 1u16 << r;
        }
        // Types 6 (`6T0RIor0`) and A (`ATSRIOXa`): only modify reg[R] when increment flag I != 0.
        6 | 0xA => {
            let inc = (w0 >> 12) & 0xF;
            if inc != 0 {
                let r = (w0 >> 16) & 0xF;
                *dirty_regs |= 1u16 << r;
            }
        }
        // Extended opcodes (`C*`):
        // - C1 (`C10D0Sx0`): x == 0 restores saved->reg[D]; x == 1/2 only write saved[];
        //   x == 3 clears reg[D] to 0 (cannot make a clean reg non-zero, nor safely clear dirty
        //   inside a conditional block).
        // - C2 (`C2x0MMMM`): x == 0 restores every bit in 16-bit mask MMMM.
        // - C3 (`C3000XXx`): XX < 0x80 reads static register XX into reg[x].
        0xC => {
            let sub = (w0 >> 24) & 0xF;
            match sub {
                1 => {
                    let op = (w0 >> 4) & 0xF;
                    if op == 0 {
                        let d = (w0 >> 16) & 0xF;
                        *dirty_regs |= 1u16 << d;
                    }
                }
                2 => {
                    let op = (w0 >> 20) & 0xF;
                    if op == 0 {
                        *dirty_regs |= (w0 & 0xFFFF) as u16;
                    }
                }
                3 => {
                    let idx = (w0 >> 4) & 0xFF;
                    if idx < 0x80 {
                        let x = w0 & 0xF;
                        *dirty_regs |= 1u16 << x;
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// A module image and where its `.text` ends
#[derive(Clone, Copy)]
struct Text<'a> {
    img: &'a [u8],
    end: usize,
}

impl Text<'_> {
    fn word(&self, off: usize) -> Option<u32> {
        (off.checked_add(4)? <= self.end)
            .then(|| read_u32_le(self.img, off))
            .flatten()
    }
}

/// Instructions whose meaning depends on where they are: B / BL, B.cond, CBZ / CBNZ, TBZ / TBNZ, ADR / ADRP, LDR (literal).
fn pc_relative(w: u32) -> bool {
    short_branch_disp(w).is_some()
        || (w & 0xFC00_0000) == 0x9400_0000
        || (w & 0x1F00_0000) == 0x1000_0000
        || ((w & 0x3B00_0000) == 0x1800_0000 && (w & 0xFF00_0000) != 0xDC00_0000)
}

/// Byte displacement of a jump that does not link (B, B.cond, CBZ / CBNZ, TBZ / TBNZ).
fn short_branch_disp(w: u32) -> Option<i64> {
    let signed = |v: u32, bits: u32| i64::from(((v << (32 - bits)) as i32) >> (32 - bits)) * 4;
    if (w & 0xFC00_0000) == 0x1400_0000 {
        Some(signed(w, 26))
    } else if (w & 0xFF00_0010) == 0x5400_0000 || (w & 0x7E00_0000) == 0x3400_0000 {
        Some(signed(w >> 5, 19))
    } else if (w & 0x7E00_0000) == 0x3600_0000 {
        Some(signed(w >> 5, 14))
    } else {
        None
    }
}

/// Whether a word the cheat writes means the same at the new site: not PC-relative, or a short jump that stays in its function
/// (no `ret` on the way) and lands on the same instruction in both builds.
fn keeps_meaning(w: u32, old: Text, old_off: usize, new: Text, new_off: usize) -> bool {
    if !pc_relative(w) {
        return true;
    }
    let Some(disp) = short_branch_disp(w).filter(|d| d.abs() <= 0x100) else {
        return false;
    };
    let (Some(to_old), Some(to_new)) = (
        old_off.checked_add_signed(disp as isize),
        new_off.checked_add_signed(disp as isize),
    ) else {
        return false;
    };
    let crosses_ret = (old_off.min(to_old)..old_off.max(to_old))
        .step_by(4)
        .any(|p| {
            old.word(p)
                .is_none_or(|i| i & 0xFFFF_FC1F == 0xD65F_0000 || i | 0x400 == 0xD65F_0FFF)
        });
    let masked = |i: u32| mask_a64_insn_live(i, &mut 0).0;
    !crosses_ret
        && matches!(
            (old.word(to_old), new.word(to_new)),
            (Some(a), Some(b)) if masked(a) == masked(b)
        )
}

/// The words of a relocated site with its value adapted to the new build: the old build's original instruction becomes the new
/// one, and anything else that would keep an old distance makes the site unusable (`None`). Writes outside `.text` are data.
fn adapt_value(
    words: &[u32],
    old: Text,
    old_off: usize,
    new: Text,
    new_off: usize,
) -> Option<Vec<u32>> {
    let mut out = words.to_vec();
    match (old_off < old.end, new_off < new.end) {
        (false, false) => return Some(out),
        (true, true) => {}
        _ => return None,
    }
    let compare = words[0] >> 28 == 1;
    let width = (words[0] >> 24) & 0xF;
    // (word of the line, byte offset from the site): 8 bytes come high word first
    let halves: &[(usize, usize)] = if width == 8 {
        &[(3, 0), (2, 4)]
    } else {
        &[(2, 0)]
    };
    for &(i, d) in halves {
        let (o, n) = (old.word(old_off + d)?, new.word(new_off + d)?);
        let v = words[i];
        // the bits a 1 or 2 byte opcode covers (sites are 4-byte aligned)
        let mask = if width >= 4 {
            u32::MAX
        } else {
            (1 << (width * 8)) - 1
        };
        if (o & !mask) | (v & mask) == o {
            out[i] = (v & !mask) | (n & mask);
            continue;
        }
        let written = (n & !mask) | (v & mask);
        let safe = if compare || width < 4 {
            written == n || !pc_relative(written)
        } else {
            keeps_meaning(written, old, old_off + d, new, new_off + d)
        };
        if !safe {
            return None;
        }
    }
    Some(out)
}

fn rewrite_main_offset(words: &[u32], new_off: u64) -> String {
    let mut out = String::new();
    let w0 = (words[0] & 0xFFFF_FF00) | (((new_off >> 32) as u32) & 0xFF);
    let w1 = (new_off & 0xFFFF_FFFF) as u32;
    let _ = write!(out, "{w0:08X} {w1:08X}");
    for w in &words[2..] {
        let _ = write!(out, " {w:08X}");
    }
    out
}

/// Mask PC-relative immediate fields and `ADRP`-paired `:lo12:` page-offset immediates using a
/// 31-bit live `ADRP` register mask so interleaved/scheduled instructions stay resilient.
pub fn mask_a64_insn_live(insn: u32, adrp_live: &mut u32) -> (u32, u32) {
    let rd = (insn & 0x1F) as usize;
    let rn = ((insn >> 5) & 0x1F) as usize;

    let is_adrp = (insn & 0x9F00_0000) == 0x9000_0000;
    let is_adr = (insn & 0x9F00_0000) == 0x1000_0000;
    let is_ldr_lit = (insn & 0x3B00_0000) == 0x1800_0000 && (insn & 0xFF00_0000) != 0xDC00_0000;
    let is_add_lo12 = (insn & 0xFFC0_0000) == 0x9100_0000;
    let is_ldst_uimm = (insn & 0x3B00_0000) == 0x3900_0000;

    let rn_has_adrp = rn < 31 && ((*adrp_live & (1u32 << rn)) != 0);

    // One arm per instruction family, even where two families share a mask: the list reads as the A64 encoding table.
    #[allow(clippy::if_same_then_else)]
    let mask = if (insn & 0x7C00_0000) == 0x1400_0000 {
        0xFC00_0000 // B / BL
    } else if (insn & 0xFF00_0010) == 0x5400_0000 {
        0xFF00_001F // B.cond
    } else if (insn & 0x7E00_0000) == 0x3400_0000 {
        0xFF00_001F // CBZ / CBNZ
    } else if (insn & 0x7E00_0000) == 0x3600_0000 {
        0xFFF8_001F // TBZ / TBNZ
    } else if is_adrp || is_adr {
        0x9F00_001F // ADRP / ADR
    } else if is_ldr_lit {
        0xFF00_001F // LDR (literal, GP & SIMD/FP)
    } else if rn_has_adrp && (is_add_lo12 || is_ldst_uimm) {
        0xFFC0_03FF // 64-bit unshifted ADD imm12 / LDR|STR unsigned imm12 paired with ADRP
    } else {
        0xFFFF_FFFF
    };

    if is_adrp || (rn_has_adrp && is_add_lo12) {
        if rd < 31 {
            *adrp_live |= 1u32 << rd;
        }
    } else {
        // Clear destination GP register if instruction writes a GP register (exclude branches, stores, FP ops)
        let is_branch = (insn & 0x7C00_0000) == 0x1400_0000
            || (insn & 0xFE00_0000) == 0xD600_0000
            || (insn & 0xFE00_0000) == 0x5400_0000
            || (insn & 0x7E00_0000) == 0x3400_0000
            || (insn & 0x7E00_0000) == 0x3600_0000;
        let is_fp = (insn & 0x1E00_0000) == 0x1E00_0000
            || (insn & 0x3F00_0000) == 0x3C00_0000
            || (insn & 0x3F00_0000) == 0x3D00_0000
            || (insn & 0xFF00_0000) == 0x1C00_0000
            || (insn & 0xFF00_0000) == 0x5C00_0000;
        let is_gp_store = (insn & 0x3BC0_0000) == 0x3900_0000;
        if !is_branch && !is_fp && !is_gp_store && rd < 31 {
            *adrp_live &= !(1u32 << rd);
        }
    }

    (insn & mask, mask)
}

fn read_u32_le(img: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = img.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub fn build_anchor(image: &[u8], offset: usize, window_insns: usize) -> Option<AnchorFingerprint> {
    let aligned_len = image.len() & !3;
    let end_target = offset.checked_add(4)?;
    if !offset.is_multiple_of(4) || end_target > aligned_len || window_insns == 0 {
        return None;
    }
    let window_bytes = window_insns.checked_mul(4)?;
    let half_bytes = (window_insns / 2).checked_mul(4)?;
    let mut start = offset.saturating_sub(half_bytes);
    let end = start.saturating_add(window_bytes).min(aligned_len);
    if end == aligned_len {
        start = end.saturating_sub(window_bytes);
    }
    if end <= offset || end - start < 4 {
        return None;
    }

    // Seed ADRP live mask from up to 8 instructions preceding `start`.
    let mut adrp_live: u32 = 0;
    let seed_start = start.saturating_sub(8 * 4);
    let mut p = seed_start;
    while p < start {
        if let Some(insn) = read_u32_le(image, p) {
            let _ = mask_a64_insn_live(insn, &mut adrp_live);
        }
        p += 4;
    }

    let mut pattern = Vec::with_capacity((end - start) / 4);
    let mut cur = start;
    while cur < end {
        let insn = read_u32_le(image, cur)?;
        pattern.push(mask_a64_insn_live(insn, &mut adrp_live));
        cur += 4;
    }
    Some(AnchorFingerprint {
        target_in_window: offset - start,
        pattern,
    })
}

fn pick_pivot_index(pattern: &[(u32, u32)]) -> Option<usize> {
    // Prefer an unmasked instruction that is not a trivial NOP/RET/prologue.
    let mut best: Option<usize> = None;
    for (i, &(expected, mask)) in pattern.iter().enumerate() {
        if mask != 0xFFFF_FFFF {
            continue;
        }
        if expected != 0xD503_201F && expected != 0xD65F_03C0 {
            return Some(i);
        }
        if best.is_none() {
            best = Some(i);
        }
    }
    best
}

#[inline]
fn word_at(chunks: &[[u8; 4]], idx: usize) -> u32 {
    u32::from_le_bytes(chunks[idx])
}

fn matches_at_chunks(chunks: &[[u8; 4]], base_idx: usize, fp: &AnchorFingerprint) -> bool {
    fp.pattern
        .iter()
        .enumerate()
        .all(|(i, &(expected, mask))| (word_at(chunks, base_idx + i) & mask) == expected)
}

/// Relocate multiple cheat sections against `old_image` -> `new_image` in a single `O(N)` pass
/// over `new_image.as_chunks::<4>().0`, without duplicating `new_image` into a `Vec<u32>`.
pub fn relocate_cheat_sections<S: AsRef<str>>(
    sections: &[S],
    old_image: &[u8],
    new_image: &[u8],
    new_build_id: &str,
    // where each image's `.text` ends
    (old_text_end, new_text_end): (usize, usize),
) -> Vec<RelocateReport> {
    struct Pending {
        line_idx: usize,
        old_offset: u64,
        words: Vec<u32>,
        fp: AnchorFingerprint,
        matches: Vec<usize>,
    }

    struct SectionState {
        ends_with_newline: bool,
        out_lines: Vec<String>,
        site_slots: Vec<Option<usize>>,
        outcomes: Vec<SiteOutcome>,
        unrelocatable_main: usize,
    }

    let mut sec_states = Vec::with_capacity(sections.len());
    let mut pendings: Vec<Pending> = Vec::new();

    for sec in sections {
        let text = sec.as_ref();
        let parsed = parse_cheat_file(text);
        let mut dirty_regs: u16 = 0;
        let mut out_lines = Vec::with_capacity(parsed.lines.len());
        let mut site_slots: Vec<Option<usize>> = Vec::new();
        let mut outcomes = Vec::new();
        let mut unrelocatable_main = 0usize;

        for line in parsed.lines {
            match line {
                CheatLine::Section(s) => {
                    dirty_regs = 0;
                    out_lines.push(format!("[{s}]"));
                }
                CheatLine::Master(m) => {
                    dirty_regs = 0;
                    out_lines.push(format!("{{{m}}}"));
                }
                CheatLine::Other(o) => out_lines.push(o),
                CheatLine::Code { words, raw } => {
                    let kind = classify_opcode_with_regs(&words, dirty_regs);
                    update_dirty_regs(&words, &mut dirty_regs);
                    match kind {
                        CheatSiteKind::NonAddressForm => {
                            if addresses_main(&words) {
                                unrelocatable_main += 1;
                            }
                            site_slots.push(None);
                            outcomes.push(SiteOutcome::SkippedNonAddressForm);
                            out_lines.push(raw);
                        }
                        CheatSiteKind::MainRelative { offset } => {
                            let fp_opt = usize::try_from(offset)
                                .ok()
                                .and_then(|off| build_anchor(old_image, off, 8));
                            if let Some(fp) = fp_opt {
                                let p_idx = pendings.len();
                                let line_idx = out_lines.len();
                                out_lines.push(raw);
                                site_slots.push(Some(p_idx));
                                outcomes.push(SiteOutcome::NotFound { old_offset: offset });
                                pendings.push(Pending {
                                    line_idx,
                                    old_offset: offset,
                                    words,
                                    fp,
                                    matches: Vec::new(),
                                });
                            } else {
                                site_slots.push(None);
                                outcomes.push(SiteOutcome::NotFound { old_offset: offset });
                                out_lines.push(raw);
                            }
                        }
                    }
                }
            }
        }

        sec_states.push(SectionState {
            ends_with_newline: text.ends_with('\n'),
            out_lines,
            site_slots,
            outcomes,
            unrelocatable_main,
        });
    }

    // Single O(N) scan of `new_image` across all pending anchors of all sections, zero-copy.
    let chunks = new_image.as_chunks::<4>().0;
    if !pendings.is_empty() && !chunks.is_empty() {
        let mut by_pivot: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
        let mut fallback: Vec<usize> = Vec::new();
        for (p_idx, p) in pendings.iter().enumerate() {
            if p.fp.pattern.is_empty() || chunks.len() < p.fp.pattern.len() {
                continue;
            }
            if let Some(piv) = pick_pivot_index(&p.fp.pattern) {
                by_pivot
                    .entry(p.fp.pattern[piv].0)
                    .or_default()
                    .push((p_idx, piv));
            } else {
                fallback.push(p_idx);
            }
        }
        for (idx, &chunk) in chunks.iter().enumerate() {
            let w = u32::from_le_bytes(chunk);
            if let Some(cands) = by_pivot.get(&w) {
                for &(p_idx, piv) in cands {
                    let p = &mut pendings[p_idx];
                    if idx >= piv {
                        let base = idx - piv;
                        if base + p.fp.pattern.len() <= chunks.len()
                            && matches_at_chunks(chunks, base, &p.fp)
                        {
                            let target_off = base * 4 + p.fp.target_in_window;
                            p.matches.push(target_off);
                        }
                    }
                }
            }
            for &p_idx in &fallback {
                let p = &mut pendings[p_idx];
                if idx + p.fp.pattern.len() <= chunks.len() && matches_at_chunks(chunks, idx, &p.fp)
                {
                    let target_off = idx * 4 + p.fp.target_in_window;
                    p.matches.push(target_off);
                }
            }
        }
    }

    let mut reports = Vec::with_capacity(sec_states.len());
    for mut st in sec_states {
        for (out_idx, slot) in st.site_slots.into_iter().enumerate() {
            let Some(p_idx) = slot else { continue };
            let p = &pendings[p_idx];
            if p.matches.len() == 1 {
                let new_off = p.matches[0] as u64;
                let old = Text {
                    img: old_image,
                    end: old_text_end,
                };
                let new = Text {
                    img: new_image,
                    end: new_text_end,
                };
                // a value that cannot be adapted leaves the site `NotFound`, which sets its section aside
                if let Some(words) =
                    adapt_value(&p.words, old, p.old_offset as usize, new, p.matches[0])
                {
                    st.outcomes[out_idx] = SiteOutcome::Relocated {
                        old_offset: p.old_offset,
                        new_offset: new_off,
                    };
                    st.out_lines[p.line_idx] = rewrite_main_offset(&words, new_off);
                }
            } else if p.matches.len() > 1 {
                st.outcomes[out_idx] = SiteOutcome::Ambiguous {
                    old_offset: p.old_offset,
                    matches: p.matches.len(),
                };
            }
        }

        let mut relocated_text = st.out_lines.join("\n");
        if st.ends_with_newline {
            relocated_text.push('\n');
        }
        reports.push(RelocateReport {
            build_id: new_build_id.to_string(),
            relocated_text,
            outcomes: st.outcomes,
            unrelocatable_main: st.unrelocatable_main,
        });
    }
    reports
}

pub fn relocate_cheats(
    text: &str,
    old_image: &[u8],
    new_image: &[u8],
    new_build_id: &str,
) -> RelocateReport {
    let ends = (old_image.len(), new_image.len()); // bare `.text` images
    relocate_cheat_sections(&[text], old_image, new_image, new_build_id, ends)
        .pop()
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_words(insns: &[u32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(insns.len() * 4);
        for w in insns {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    #[test]
    fn relocates_unique_main_site_across_shift_and_interleaved_adrp() {
        // Interleaved ADRP X8; MOV W1, #1; ADD X8, X8, #0x10 (tests 31-bit adrp_live mask)
        let old_fn = [
            0xD100_43FF, // sub sp, sp, #0x10
            0x9000_0088, // adrp x8, +...
            0x5280_0021, // mov w1, #1 (interleaved!)
            0x9100_4108, // add x8, x8, #0x10
            0x5280_03C0, // mov w0, #30   <-- target at +0x10 (0x30)
            0x3400_0040, // cbz w0, +...
            0xA8C1_7BFD, // ldp x29, x30, [sp], #0x10
            0xD65F_03C0, // ret
        ];
        let mut old_img = vec![0u8; 0x20];
        old_img.extend_from_slice(&enc_words(&old_fn));

        let new_fn = [
            0xD100_43FF,
            0x9000_1208, // different ADRP page
            0x5280_0021,
            0x9108_0108, // different ADD pageoff
            0x5280_03C0, // target at +0x10 -> 0x50
            0x3400_0120, // different CBZ offset
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut new_img = vec![0u8; 0x40];
        new_img.extend_from_slice(&enc_words(&new_fn));
        new_img.resize(0x100, 0);

        let cheat = "[60 FPS]\n04000000 00000030 52800780\n";
        let report = relocate_cheats(cheat, &old_img, &new_img, "DEAD0001");
        assert_eq!(
            report.outcomes,
            vec![SiteOutcome::Relocated {
                old_offset: 0x30,
                new_offset: 0x50
            }]
        );
        assert_eq!(
            report.relocated_text,
            "[60 FPS]\n04000000 00000050 52800780\n"
        );
    }

    #[test]
    fn refuses_ambiguous_register_indexed_and_preserves_no_address_forms() {
        let fn_words = [
            0xD100_43FF,
            0x5280_0020,
            0x5280_03C0, // target at +8
            0xD65F_03C0,
            0xD503_201F,
            0xD503_201F,
            0xD503_201F,
            0xD503_201F,
        ];
        let old_img = enc_words(&fn_words);
        let mut new_img = enc_words(&fn_words);
        new_img.extend_from_slice(&enc_words(&fn_words)); // duplicate!

        let cheat = concat!(
            "{Master}\n",
            "04000000 00000008 52800780\n",
            "04010000 00000008 52800780\n", // R=1 register-indexed: NO_ADDRESS_FORMS
            "04100000 00000008 00000063\n", // mem_type=1 (Heap): NO_ADDRESS_FORMS
            "30000000 00000004\n",          // loop: NO_ADDRESS_FORMS
            "80000001\n",                   // keypress: NO_ADDRESS_FORMS
        );
        let report = relocate_cheats(cheat, &old_img, &new_img, "DEAD0002");
        assert_eq!(
            report.outcomes,
            vec![
                SiteOutcome::Ambiguous {
                    old_offset: 0x08,
                    matches: 2
                },
                SiteOutcome::SkippedNonAddressForm,
                SiteOutcome::SkippedNonAddressForm,
                SiteOutcome::SkippedNonAddressForm,
                SiteOutcome::SkippedNonAddressForm,
            ]
        );
        assert_eq!(report.relocated_text, cheat);
    }

    #[test]
    fn dirty_reg_tracking_matches_dmnt_opcodes_6_a_c1_c2_c3() {
        // Type 6 (`6T0RIor0`): I=0 must NOT dirty reg[0]; I=1 must dirty R (bits 16..19), not I.
        let mut dirty = 0u16;
        update_dirty_regs(&[0x640F_0000, 0, 1], &mut dirty);
        assert_eq!(dirty, 0, "type 6 with I=0 must leave all regs clean");

        update_dirty_regs(&[0x6400_1000, 0, 1], &mut dirty);
        assert_eq!(dirty, 1 << 0, "type 6 with R=0, I=1 must dirty reg[0]");

        // Type A (`ATSRIOXa`): I=0 must NOT dirty R; I=1 must dirty R.
        dirty = 0;
        update_dirty_regs(&[0xA410_0000], &mut dirty);
        assert_eq!(dirty, 0, "type A with R=0, I=0 must leave reg[0] clean");

        update_dirty_regs(&[0xA410_1000], &mut dirty);
        assert_eq!(dirty, 1 << 0, "type A with R=0, I=1 must dirty reg[0]");

        // Type C1 (`C10D0Sx0`): op=1 (save) and op=2 (clear saved) leave reg[D] clean; op=0 restores reg[D].
        dirty = 0;
        update_dirty_regs(&[0xC100_0010], &mut dirty);
        update_dirty_regs(&[0xC100_0020], &mut dirty);
        update_dirty_regs(&[0xC100_0030], &mut dirty);
        assert_eq!(dirty, 0, "C1 save/clear ops must not dirty reg[0]");

        update_dirty_regs(&[0xC100_0000], &mut dirty);
        assert_eq!(dirty, 1 << 0, "C1 restore must dirty reg[D=0]");

        // Type C2 (`C2x0MMMM`): op=1/2/3 leave regs clean; op=0 dirties the 16-bit mask MMMM.
        dirty = 0;
        update_dirty_regs(&[0xC210_0001], &mut dirty);
        update_dirty_regs(&[0xC220_0001], &mut dirty);
        update_dirty_regs(&[0xC230_0001], &mut dirty);
        assert_eq!(dirty, 0, "C2 save/clear ops must not dirty regs");

        update_dirty_regs(&[0xC200_0005], &mut dirty);
        assert_eq!(dirty, 0x0005, "C2 restore must dirty mask bits 0 and 2");

        // Type C3 (`C3000XXx`): XX >= 0x80 writes static reg (no dirty); XX < 0x80 writes reg[x].
        dirty = 0;
        update_dirty_regs(&[0xC300_0800], &mut dirty);
        assert_eq!(dirty, 0, "C3 write-to-static (0x80) must not dirty reg[0]");

        update_dirty_regs(&[0xC300_0010], &mut dirty);
        assert_eq!(
            dirty,
            1 << 0,
            "C3 read-from-static (0x01) must dirty reg[0]"
        );

        // End-to-end check: a preceding `640F0000` (I=0) must NOT block relocating a following Type 0 R=0,
        // whereas `C2000001` (restore reg[0]) and `C3000000` (load static 0 into reg[0]) MUST block it.
        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0,
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut old_img = vec![0u8; 0x20];
        old_img.extend_from_slice(&enc_words(&old_fn));
        let mut new_img = vec![0u8; 0x40];
        new_img.extend_from_slice(&enc_words(&old_fn));

        let clean_after_type6 = "[Clean]\n640F0000 00000000 00000001\n04000000 00000030 52800780\n";
        let rep = relocate_cheats(clean_after_type6, &old_img, &new_img, "DEAD0003");
        assert_eq!(
            rep.outcomes[1],
            SiteOutcome::Relocated {
                old_offset: 0x30,
                new_offset: 0x50,
            }
        );

        let dirty_after_c2 = "[DirtyC2]\nC2000001\n04000000 00000030 52800780\n";
        let rep = relocate_cheats(dirty_after_c2, &old_img, &new_img, "DEAD0003");
        assert_eq!(rep.outcomes[1], SiteOutcome::SkippedNonAddressForm);

        let dirty_after_c3 = "[DirtyC3]\nC3000000\n04000000 00000030 52800780\n";
        let rep = relocate_cheats(dirty_after_c3, &old_img, &new_img, "DEAD0003");
        assert_eq!(rep.outcomes[1], SiteOutcome::SkippedNonAddressForm);
        assert_eq!(
            rep.unrelocatable_main, 1,
            "Type 0 with dirty reg[0] still addresses Main and must be counted unrelocatable"
        );
    }

    #[test]
    fn addresses_main_flags_unrelocatable_main_opcodes_and_allows_heap_and_reg_deref() {
        // Type 5: O=0/2 with M=0 address Main; O=1 (reg deref) and M=1 (Heap) do not.
        assert!(addresses_main(&[0x580F_0000, 0x0000_0030]));
        assert!(addresses_main(&[0x580F_2000, 0x0000_0030]));
        assert!(!addresses_main(&[0x580F_1000, 0x0000_0010]));
        assert!(!addresses_main(&[0x581F_0000, 0x0000_0030]));

        // Type A: O in 3..=5 uses bits 4..7 as mem_type.
        assert!(addresses_main(&[0xA41F_0300]));
        assert!(addresses_main(&[0xA41F_0400, 0x0000_0030]));
        assert!(addresses_main(&[0xA41F_0500, 0x0000_0030]));
        assert!(!addresses_main(&[0xA41F_0410, 0x0000_0030])); // Heap
        assert!(!addresses_main(&[0xA41F_0200, 0x0000_0030])); // [reg[R] + A]

        // Type C0: O in 0..=1 uses bits 4..7 as mem_type.
        assert!(addresses_main(&[0xC041_0000, 0x0000_0030]));
        assert!(addresses_main(&[0xC041_0100]));
        assert!(!addresses_main(&[0xC041_0010, 0x0000_0030])); // Heap
        assert!(!addresses_main(&[0xC041_0400, 0x0000_0001])); // static value

        // C2-C-2.34: zero-width separator lines must NOT be counted as Main-addressing opcodes.
        assert!(!addresses_main(&[0x0000_0000, 0x0000_0000, 0x0000_0000]));
        assert!(!addresses_main(&[0x1000_0000, 0x0000_0000]));
        assert!(addresses_main(&[0x0400_0000, 0x0000_0030, 0x5280_0780]));
    }
}
