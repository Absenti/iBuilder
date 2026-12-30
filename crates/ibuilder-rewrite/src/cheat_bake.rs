//! Offline Atmosphère cheat trampoline baker (Rust port of `nxnative` `dm/tools/cheat_bake.py`).
//!
//! Used by [`crate::rewriter`] when baking cheats into `main` so unjailbroken iOS
//! (where `.text` pages are signed RX without JIT) can toggle both unconditional static
//! code cheats and key/memory-conditional code cheats at runtime via a dedicated 16 KB
//! writable `cheat_state_page`:
//! - `+0x0000 .. +0x0FFF`: `uint8_t slot[4096]` (0 = original insn, nonzero = variant mask)
//! - `+0x1000 .. +0x3FFF`: 12 KB Code Cave mirror area
//!
//! All generated trampolines strictly preserve NZCV condition flags (using only
//! `cbz`/`cbnz`/`tbz`/`tbnz` for dispatch, never `cmp`/`subs`/`adds`/`ands`) and all
//! guest registers including `sp`.

use crate::{Fail, Res};
use ibuilder_a64::asm::{self, NOP};
use ibuilder_a64::cs;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const CHEAT_STATE_PAGE_SIZE: i64 = 0x4000;
pub const CHEAT_SLOTS_SIZE: usize = 0x1000;
pub const MAX_SLOTS: usize = CHEAT_SLOTS_SIZE;
pub const MAX_VARIANTS_PER_SITE: usize = 32;
const FILE_MAX: usize = 4 << 20;
const INS_MAX: usize = 0x2000;

// ---- AArch64 encodings (all NZCV-preserving) ----

fn str_x_pre(rt: u32, rn: u32, off: i32) -> u32 {
    debug_assert!((-256..=255).contains(&off));
    0xF800_0C00 | (((off as u32) & 0x1FF) << 12) | (rn << 5) | rt
}

fn ldr_x_post(rt: u32, rn: u32, off: i32) -> u32 {
    debug_assert!((-256..=255).contains(&off));
    0xF840_0400 | (((off as u32) & 0x1FF) << 12) | (rn << 5) | rt
}

fn ldrb_uimm(rt: u32, rn: u32, imm12: u32) -> u32 {
    debug_assert!(imm12 <= 0xFFF);
    0x3940_0000 | (imm12 << 10) | (rn << 5) | rt
}

fn ldrw_uimm(rt: u32, rn: u32, imm12: u32) -> u32 {
    debug_assert!(imm12 <= 0xFFF);
    0xB940_0000 | (imm12 << 10) | (rn << 5) | rt
}

fn ldrsw_uimm(rt: u32, rn: u32, imm12: u32) -> u32 {
    debug_assert!(imm12 <= 0xFFF);
    0xB980_0000 | (imm12 << 10) | (rn << 5) | rt
}

fn ldr_fp_uimm(opc: u32, rt: u32, rn: u32, imm12: u32) -> u32 {
    debug_assert!(imm12 <= 0xFFF);
    let base = match opc {
        0 => 0xBD40_0000,
        1 => 0xFD40_0000,
        _ => 0x3DC0_0000,
    };
    base | (imm12 << 10) | (rn << 5) | rt
}

fn cbzw(rt: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    if !(-(1 << 20)..(1 << 20)).contains(&off) || (off & 3) != 0 {
        return Err(Fail::new(format!("cbzw out of range: {frm:#x} -> {to:#x}")));
    }
    Ok(0x3400_0000 | ((((off >> 2) as u32) & 0x7_FFFF) << 5) | rt)
}

fn tbnzw(rt: u32, bit: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    if bit >= 32 || !(-(1 << 15)..(1 << 15)).contains(&off) || (off & 3) != 0 {
        return Err(Fail::new(format!(
            "tbnzw out of range: {frm:#x} -> {to:#x} bit {bit}"
        )));
    }
    Ok(0x3700_0000 | (bit << 19) | ((((off >> 2) as u32) & 0x3FFF) << 5) | rt)
}

fn sext(val: u32, bits: u32) -> i64 {
    let sign = 1i64 << (bits - 1);
    ((val as i64) ^ sign) - sign
}

fn width_ok(t: u32) -> bool {
    matches!(t, 1 | 2 | 4 | 8)
}

fn width_mask(t: u32) -> u64 {
    if t == 8 {
        u64::MAX
    } else {
        (1u64 << (8 * t)) - 1
    }
}

fn section_marker(name: &str) -> (u8, String) {
    if name.len() >= 4 && name.ends_with("--") {
        if let Some(rest) = name.strip_prefix("--SectionStart:") {
            return (1, rest[..rest.len() - 2].to_string());
        }
        if let Some(rest) = name.strip_prefix("--SectionEnd:") {
            return (2, rest[..rest.len() - 2].to_string());
        }
    }
    (0, String::new())
}

// ---- Data model ----

#[derive(Debug, Clone)]
pub struct StaticWrite {
    pub offset: u64,
    pub width: u32,
    pub value: u64,
    pub conditional: bool,
    pub key_mask: u64,
}

#[derive(Debug, Clone)]
pub struct CheatEntry {
    pub name: String,
    pub cheat_key: String,
    pub master: bool,
    pub label: bool,
    pub sec_mark: u8,
    pub section: String,
    pub broken: bool,
    pub broken_why: String,
    pub words: Vec<u32>,
    pub writes: Vec<StaticWrite>,
    pub has_dynamic_text_write: bool,
    pub has_non_main_write: bool,
    pub key_mask: u64,
    pub kind: &'static str, // data | baked_static | baked_conditional | unbaked_code
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct BakedSite {
    pub cheat_key: String,
    pub name: String,
    pub kind: &'static str,
    pub slot_id: usize,
    pub variant_mask: u32,
    pub target_off: i64,
    pub patched_word: u32,
    pub key_mask: u64,
    pub orig_word: u32,
    pub group_base: usize,
    pub group_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct BakePlan {
    pub build_id: String,
    pub full_build_id: String,
    pub text_end: i64,
    pub rx_end: i64,
    pub entries: Vec<CheatEntry>,
    pub patch_sites: BTreeMap<i64, Vec<u32>>,
    pub cave_noops: BTreeMap<i64, (u32, String)>,
    pub baked_sites: Vec<BakedSite>,
    pub slots_used: usize,
    pub cheat_state_off: i64,
    pub skipped: Vec<(String, String)>,
}

impl BakePlan {
    pub fn needs_state_page(&self) -> bool {
        !self.patch_sites.is_empty()
    }
}

// ---- File resolution & Atmosphère parser ----

/// Locate the cheat file for `build_id` (matching `hle_cheats.c` search order).
pub fn resolve_cheat_file(
    build_id: &str,
    cheat_file: Option<&Path>,
    cheat_dir: Option<&Path>,
    title_id: Option<&str>,
) -> Option<PathBuf> {
    if let Some(p) = cheat_file {
        return p.is_file().then(|| p.to_path_buf());
    }
    let dir = cheat_dir?;
    if build_id.len() < 16 {
        return None;
    }
    let want = format!("{}.txt", build_id[..16].to_ascii_lowercase());
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(tid) = title_id {
        let tid_u = tid.to_ascii_uppercase();
        dirs.push(
            dir.join("atmosphere")
                .join("contents")
                .join(&tid_u)
                .join("cheats"),
        );
        dirs.push(dir.join("contents").join(&tid_u).join("cheats"));
    }
    for d in dirs {
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        let mut items: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
        items.sort();
        for item in items {
            if !item.is_file() {
                continue;
            }
            if let Some(nm) = item.file_name().and_then(|s| s.to_str())
                && nm.to_ascii_lowercase() == want
            {
                return Some(item);
            }
        }
    }
    None
}

fn split_glued_headers(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    for (i, ch) in raw.char_indices() {
        if (ch == '[' || ch == '{') && i >= 8 {
            let prev8 = &bytes[i - 8..i];
            if prev8.iter().all(|b| b.is_ascii_hexdigit())
                && (i == 8 || matches!(bytes[i - 9], b' ' | b'\t' | b'\n' | b'\r'))
            {
                out.push('\x0b');
            }
        }
        out.push(ch);
    }
    out
}

fn truncate_utf8_name(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    let mut keep = max_bytes;
    while keep > 0 && !name.is_char_boundary(keep) {
        keep -= 1;
    }
    name[..keep].to_string()
}

/// Parse Atmosphère cheat text, supporting EdiZon and Zing section markers.
pub fn parse_cheat_text(text: &str) -> Vec<CheatEntry> {
    let expanded = split_glued_headers(text);
    let mut entries: Vec<CheatEntry> = Vec::new();
    let mut cur: Option<usize> = None;
    let mut section = String::new();
    let mut name_counts: HashMap<String, usize> = HashMap::new();

    let finalize_prev =
        |entries: &mut Vec<CheatEntry>, cur: Option<usize>, section: &mut String| {
            let Some(idx) = cur else { return };
            let ent = &mut entries[idx];
            if ent.broken || ent.master {
                return;
            }
            if ent.words.len() == 1 && matches!(ent.words[0], 0x2000_0000 | 0x2000_0001) {
                let is_start = ent.words[0] == 0x2000_0000;
                ent.words.clear();
                ent.label = true;
                ent.sec_mark = if is_start { 1 } else { 2 };
                if is_start {
                    *section = ent.name.clone();
                    ent.section = section.clone();
                } else {
                    ent.section = section.clone();
                    section.clear();
                }
            }
        };

    for piece in expanded.split(['\n', '\x0b']) {
        let mut p = piece.trim_start_matches([' ', '\t']);
        if p.starts_with('[') || p.starts_with('{') {
            let end_ch = if p.starts_with('[') { ']' } else { '}' };
            if let Some(rel_q) = p[1..].find(end_ch) {
                let q = rel_q + 1;
                if q > 1 {
                    finalize_prev(&mut entries, cur, &mut section);
                    let nm = truncate_utf8_name(&p[1..q], 127);
                    let dup = *name_counts.get(&nm).unwrap_or(&0);
                    name_counts.insert(nm.clone(), dup + 1);
                    let ckey = if dup > 0 {
                        format!("{nm} #{}", dup + 1)
                    } else {
                        nm.clone()
                    };
                    let master = end_ch == '}';
                    let (mark, sec) = section_marker(&nm);
                    if mark == 1 {
                        section = sec.clone();
                    }
                    let ent = CheatEntry {
                        name: nm,
                        cheat_key: ckey,
                        master,
                        label: false,
                        sec_mark: mark,
                        section: if mark == 1 { sec } else { section.clone() },
                        broken: false,
                        broken_why: String::new(),
                        words: Vec::new(),
                        writes: Vec::new(),
                        has_dynamic_text_write: false,
                        has_non_main_write: false,
                        key_mask: 0,
                        kind: "data",
                        detail: String::new(),
                    };
                    if mark == 2 {
                        section.clear();
                    }
                    entries.push(ent);
                    cur = Some(entries.len() - 1);
                    p = p[q + 1..].trim_start_matches([' ', '\t', '\r']);
                    if p.is_empty() {
                        continue;
                    }
                } else {
                    finalize_prev(&mut entries, cur, &mut section);
                    cur = None;
                    continue;
                }
            } else {
                finalize_prev(&mut entries, cur, &mut section);
                cur = None;
                continue;
            }
        }
        let Some(idx) = cur else { continue };
        let tokens: Vec<&str> = p.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let mut got: Vec<u32> = Vec::new();
        let mut prose = false;
        let mut oddhex = false;
        for tok in tokens {
            if !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                prose = true;
                continue;
            }
            if tok.len() % 8 != 0 {
                oddhex = true;
                continue;
            }
            for k in (0..tok.len()).step_by(8) {
                if let Ok(v) = u32::from_str_radix(&tok[k..k + 8], 16) {
                    got.push(v);
                }
            }
        }
        if prose && got.is_empty() && !oddhex {
            continue;
        }
        let ent = &mut entries[idx];
        if prose || oddhex {
            if !ent.broken {
                ent.broken = true;
                ent.broken_why = "malformed line".to_string();
            }
            continue;
        }
        if ent.words.len() + got.len() <= INS_MAX {
            ent.words.extend(got);
        }
    }

    finalize_prev(&mut entries, cur, &mut section);
    for ent in &mut entries {
        if !ent.broken && ent.words.is_empty() {
            ent.label = true;
        }
    }
    entries
}

pub fn parse_cheat_file(path: &Path) -> Res<Vec<CheatEntry>> {
    let data = fs::read(path)
        .map_err(|e| Fail::new(format!("read cheat file {}: {e}", path.display())))?;
    if data.len() > FILE_MAX {
        return Err(Fail::new(format!(
            "cheat file {} exceeds {} bytes",
            path.display(),
            FILE_MAX
        )));
    }
    Ok(parse_cheat_text(&String::from_utf8_lossy(&data)))
}

// ---- Atmosphère VM opcode decoder & entry analyzer ----

enum DecodedOp {
    WriteStatic {
        m: u32,
        t: u32,
        r: u32,
        rel: u64,
        val: u64,
    },
    CondMem,
    EndCond {
        is_else: bool,
    },
    Loop {
        r: u32,
    },
    LoadConst {
        r: u32,
        val: u64,
    },
    LoadMem {
        r: u32,
    },
    StoreReg {
        r: u32,
        inc: bool,
    },
    ArithLegacy {
        r: u32,
    },
    KeyCond {
        key_mask: u64,
    },
    Arith {
        r: u32,
    },
    StoreStatic {
        r: u32,
        inc: bool,
        o: u32,
        m: u32,
    },
    CondReg,
    RegOp {
        r: u32,
        c: u32,
    },
    MultiRegOp {
        c: u32,
        mask: u32,
    },
    StaticRegOp {
        x: u32,
        r: u32,
    },
}

fn decode_op(words: &[u32], idx: usize) -> Option<(usize, DecodedOp)> {
    let n = words.len().saturating_sub(idx);
    if n == 0 {
        return None;
    }
    let w = words[idx];
    let mut op = w >> 28;
    if op >= 0xC {
        op = (op << 4) | ((w >> 24) & 0xF);
    }
    if op >= 0xF0 {
        op = (op << 4) | ((w >> 20) & 0xF);
    }
    match op {
        0 => {
            let t = (w >> 24) & 0xF;
            let len = if t == 8 { 4 } else { 3 };
            if !width_ok(t) || n < len {
                return None;
            }
            let rel = (((w & 0xFF) as u64) << 32) | (words[idx + 1] as u64);
            let val = if t == 8 {
                ((words[idx + 2] as u64) << 32) | (words[idx + 3] as u64)
            } else {
                words[idx + 2] as u64
            };
            Some((
                len,
                DecodedOp::WriteStatic {
                    m: (w >> 20) & 0xF,
                    t,
                    r: (w >> 16) & 0xF,
                    rel,
                    val,
                },
            ))
        }
        1 => {
            let t = (w >> 24) & 0xF;
            let c = (w >> 16) & 0xF;
            let len = if t == 8 { 4 } else { 3 };
            if !width_ok(t) || !(1..=6).contains(&c) || n < len {
                return None;
            }
            Some((len, DecodedOp::CondMem))
        }
        2 => Some((
            1,
            DecodedOp::EndCond {
                is_else: ((w >> 24) & 0xF) == 1,
            },
        )),
        3 => {
            let is_end = ((w >> 24) & 0xF) != 0;
            let len = if is_end { 1 } else { 2 };
            if n < len {
                return None;
            }
            Some((len, DecodedOp::Loop { r: (w >> 16) & 0xF }))
        }
        4 => {
            if n < 3 {
                return None;
            }
            let val = ((words[idx + 1] as u64) << 32) | (words[idx + 2] as u64);
            Some((
                3,
                DecodedOp::LoadConst {
                    r: (w >> 16) & 0xF,
                    val,
                },
            ))
        }
        5 => {
            let t = (w >> 24) & 0xF;
            let flags = (w >> 12) & 0xF;
            if !width_ok(t) || flags > 3 || n < 2 {
                return None;
            }
            Some((2, DecodedOp::LoadMem { r: (w >> 16) & 0xF }))
        }
        6 => {
            let t = (w >> 24) & 0xF;
            if !width_ok(t) || n < 3 {
                return None;
            }
            Some((
                3,
                DecodedOp::StoreReg {
                    r: (w >> 16) & 0xF,
                    inc: ((w >> 12) & 0xF) != 0,
                },
            ))
        }
        7 => {
            let t = (w >> 24) & 0xF;
            let c = (w >> 12) & 0xF;
            if !width_ok(t) || c > 4 || n < 2 {
                return None;
            }
            Some((2, DecodedOp::ArithLegacy { r: (w >> 16) & 0xF }))
        }
        8 => Some((
            1,
            DecodedOp::KeyCond {
                key_mask: (w & 0x0FFF_FFFF) as u64,
            },
        )),
        9 => {
            let t = (w >> 24) & 0xF;
            if !width_ok(t) {
                return None;
            }
            let imm = ((w >> 8) & 0xF) != 0;
            let len = if imm { if t == 8 { 3 } else { 2 } } else { 1 };
            if n < len {
                return None;
            }
            Some((len, DecodedOp::Arith { r: (w >> 16) & 0xF }))
        }
        0xA => {
            let t = (w >> 24) & 0xF;
            let o = (w >> 8) & 0xF;
            if !width_ok(t) || o > 5 {
                return None;
            }
            let len = if matches!(o, 2 | 4 | 5) { 2 } else { 1 };
            if n < len {
                return None;
            }
            Some((
                len,
                DecodedOp::StoreStatic {
                    r: (w >> 16) & 0xF,
                    inc: ((w >> 12) & 0xF) != 0,
                    o,
                    m: (w >> 4) & 0xF,
                },
            ))
        }
        0xC0 => {
            let t = (w >> 20) & 0xF;
            let c = (w >> 16) & 0xF;
            let o = (w >> 8) & 0xF;
            if !width_ok(t) || !(1..=6).contains(&c) || o > 5 {
                return None;
            }
            let len = match o {
                0 | 2 => 2,
                4 => {
                    if t == 8 {
                        3
                    } else {
                        2
                    }
                }
                _ => 1,
            };
            if n < len {
                return None;
            }
            Some((len, DecodedOp::CondReg))
        }
        0xC1 => Some((
            1,
            DecodedOp::RegOp {
                r: (w >> 16) & 0xF,
                c: (w >> 4) & 0xF,
            },
        )),
        0xC2 => Some((
            1,
            DecodedOp::MultiRegOp {
                c: (w >> 20) & 0xF,
                mask: w & 0xFFFF,
            },
        )),
        0xC3 => Some((
            1,
            DecodedOp::StaticRegOp {
                x: (w >> 4) & 0xFF,
                r: w & 0xF,
            },
        )),
        0xC4 => {
            if n < 3 {
                return None;
            }
            let key_mask = ((words[idx + 1] as u64) << 32) | (words[idx + 2] as u64);
            Some((3, DecodedOp::KeyCond { key_mask }))
        }
        _ => None,
    }
}

pub fn analyze_entries(entries: &mut [CheatEntry], rx_end: u64) {
    let mut master_dirty: HashSet<u32> = HashSet::new();
    let mut master_wrap_dirty: HashSet<u32> = HashSet::new();
    for half in 0..2 {
        for ent in entries.iter_mut() {
            if ent.label || ent.broken || (ent.master != (half == 0)) {
                continue;
            }
            let mut dirty = master_dirty.clone();
            let mut wrap_dirty = master_wrap_dirty.clone();
            let mut ent_dirty: HashSet<u32> = HashSet::new();
            let mut ent_wrap_dirty: HashSet<u32> = HashSet::new();
            let mut cond_stack: Vec<u64> = Vec::new();
            let mut idx = 0;
            while idx < ent.words.len() {
                let Some((len, op)) = decode_op(&ent.words, idx) else {
                    ent.broken = true;
                    ent.broken_why = format!("unsupported or truncated opcode at word {idx}");
                    break;
                };
                match op {
                    DecodedOp::WriteStatic { m, t, r, rel, val } => {
                        let is_main = m == 0 || m >= 5;
                        if is_main && !dirty.contains(&r) {
                            if rel < rx_end {
                                let km = cond_stack.iter().fold(0u64, |a, &b| a | b);
                                ent.writes.push(StaticWrite {
                                    offset: rel,
                                    width: t,
                                    value: val & width_mask(t),
                                    conditional: !cond_stack.is_empty(),
                                    key_mask: km,
                                });
                            }
                        } else if is_main && dirty.contains(&r) {
                            if rel < rx_end || wrap_dirty.contains(&r) {
                                ent.has_dynamic_text_write = true;
                            }
                        } else {
                            ent.has_non_main_write = true;
                        }
                    }
                    DecodedOp::CondMem | DecodedOp::CondReg => cond_stack.push(0),
                    DecodedOp::KeyCond { key_mask } => {
                        ent.key_mask |= key_mask;
                        cond_stack.push(key_mask);
                    }
                    DecodedOp::EndCond { is_else } => {
                        if !is_else {
                            cond_stack.pop();
                        }
                    }
                    DecodedOp::Loop { r } | DecodedOp::LoadMem { r } => {
                        dirty.insert(r);
                        ent_dirty.insert(r);
                    }
                    DecodedOp::LoadConst { r, val } => {
                        if val == 0 && cond_stack.is_empty() {
                            dirty.remove(&r);
                            wrap_dirty.remove(&r);
                        } else {
                            dirty.insert(r);
                            ent_dirty.insert(r);
                            if val >= 0x8000_0000_0000_0000 {
                                wrap_dirty.insert(r);
                                ent_wrap_dirty.insert(r);
                            }
                        }
                    }
                    DecodedOp::ArithLegacy { r } | DecodedOp::Arith { r } => {
                        dirty.insert(r);
                        ent_dirty.insert(r);
                        wrap_dirty.insert(r);
                        ent_wrap_dirty.insert(r);
                    }
                    DecodedOp::StoreReg { r, inc } => {
                        if inc {
                            dirty.insert(r);
                            ent_dirty.insert(r);
                        }
                    }
                    DecodedOp::StoreStatic { r, inc, o, m } => {
                        if inc {
                            dirty.insert(r);
                            ent_dirty.insert(r);
                        }
                        if matches!(o, 3..=5) && (m == 0 || m >= 5) {
                            ent.has_dynamic_text_write = true;
                        }
                    }
                    DecodedOp::RegOp { r, c } => {
                        if c == 3 {
                            if cond_stack.is_empty() {
                                dirty.remove(&r);
                                wrap_dirty.remove(&r);
                            }
                        } else if !matches!(c, 1 | 2) {
                            dirty.insert(r);
                            ent_dirty.insert(r);
                            wrap_dirty.insert(r);
                            ent_wrap_dirty.insert(r);
                        }
                    }
                    DecodedOp::MultiRegOp { c, mask } => {
                        if c == 3 {
                            if cond_stack.is_empty() {
                                for bit in 0..16u32 {
                                    if (mask & (1 << bit)) != 0 {
                                        dirty.remove(&bit);
                                        wrap_dirty.remove(&bit);
                                    }
                                }
                            }
                        } else if !matches!(c, 1 | 2) {
                            for bit in 0..16u32 {
                                if (mask & (1 << bit)) != 0 {
                                    dirty.insert(bit);
                                    ent_dirty.insert(bit);
                                    wrap_dirty.insert(bit);
                                    ent_wrap_dirty.insert(bit);
                                }
                            }
                        }
                    }
                    DecodedOp::StaticRegOp { x, r } => {
                        if x < 0x80 {
                            dirty.insert(r);
                            ent_dirty.insert(r);
                            wrap_dirty.insert(r);
                            ent_wrap_dirty.insert(r);
                        }
                    }
                }
                idx += len;
            }
            if !ent.broken && half == 0 {
                master_dirty.extend(ent_dirty);
                master_wrap_dirty.extend(ent_wrap_dirty);
            }
        }
    }
}

fn expand_word_writes(w: &StaticWrite, orig_text: &[u8]) -> Option<Vec<(i64, u32)>> {
    let off = usize::try_from(w.offset).ok()?;
    let width = w.width as usize;
    if off.checked_add(width)? > orig_text.len() {
        return None;
    }
    match w.width {
        4 => {
            if (off & 3) != 0 {
                return None;
            }
            Some(vec![(off as i64, (w.value & 0xFFFF_FFFF) as u32)])
        }
        8 => {
            if (off & 3) != 0 {
                return None;
            }
            Some(vec![
                (off as i64, (w.value & 0xFFFF_FFFF) as u32),
                ((off + 4) as i64, ((w.value >> 32) & 0xFFFF_FFFF) as u32),
            ])
        }
        1 | 2 => {
            let aligned = off & !3;
            let shift = (off & 3) * 8;
            if shift + width * 8 > 32 || aligned + 4 > orig_text.len() {
                return None;
            }
            let orig_w = u32::from_le_bytes(orig_text[aligned..aligned + 4].try_into().unwrap());
            Some(vec![(aligned as i64, merge_narrow(orig_w, w))])
        }
        _ => None,
    }
}

/// `word` with a 1- or 2-byte write laid over it (the write does not cross the instruction).
fn merge_narrow(word: u32, w: &StaticWrite) -> u32 {
    let shift = (w.offset & 3) as u32 * 8;
    let mask = ((1u32 << (w.width * 8)) - 1) << shift;
    (word & !mask) | (((w.value as u32) << shift) & mask)
}

/// Where a patched branch goes (B, BL, B.cond, CBZ/CBNZ, TBZ/TBNZ); `None` for any other instruction.
fn branch_target(word: u32, pc: i64) -> Option<i64> {
    let imm = if (word & 0x7C00_0000) == 0x1400_0000 {
        sext(word & 0x03FF_FFFF, 26)
    } else if (word & 0xFF00_0010) == 0x5400_0000 || (word & 0x7E00_0000) == 0x3400_0000 {
        sext((word >> 5) & 0x7_FFFF, 19)
    } else if (word & 0x7E00_0000) == 0x3600_0000 {
        sext((word >> 5) & 0x3FFF, 14)
    } else {
        return None;
    };
    Some(pc + imm * 4)
}

// ---- AArch64 instruction relocatability & NZCV-preserving relocation ----

const FORBIDDEN_MNEMONICS: &[&str] = &[
    "svc", "hvc", "smc", "mrs", "msr", "ldxr", "ldaxr", "ldxp", "ldaxp", "ldxrb", "ldaxrb",
    "ldxrh", "ldaxrh", "stxr", "stlxr", "stxp", "stlxp", "stxrb", "stlxrb", "stxrh", "stlxrh",
    "clrex",
];

pub fn is_relocatable_insn(dec: &mut cs::Decoder, word: u32, orig_pc: i64) -> Result<(), String> {
    let mut err: Option<String> = None;
    let ok = dec.decode_lite(word, orig_pc, |mnem, ops| {
        if FORBIDDEN_MNEMONICS.contains(&mnem) {
            err = Some(format!("host-rewritten instruction {mnem}"));
            return;
        }
        if mnem == "blr" && matches!(ops.trim(), "x30" | "lr") {
            err = Some("blr x30 cannot safely preserve return address".to_string());
        }
    });
    if !ok {
        return Err(format!("undecodable instruction {word:#010x}"));
    }
    if let Some(e) = err {
        return Err(e);
    }
    if dec.names_x18(word, orig_pc) == Some(true) {
        return Err("uses platform register x18".to_string());
    }
    Ok(())
}

pub fn relocate_insn(
    dec: &mut cs::Decoder,
    word: u32,
    orig_pc: i64,
    sink: &mut dyn TrampolineSink,
) -> Res<()> {
    is_relocatable_insn(dec, word, orig_pc).map_err(Fail::new)?;
    let fallthrough = orig_pc + 4;

    // B imm26
    if (word & 0xFC00_0000) == 0x1400_0000 {
        let tgt = orig_pc + sext(word & 0x03FF_FFFF, 26) * 4;
        let pc = sink.here();
        {
            let w = sink.bx(pc, tgt)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // BL imm26 -> x30 = orig_pc + 4; B target
    if (word & 0xFC00_0000) == 0x9400_0000 {
        let tgt = orig_pc + sext(word & 0x03FF_FFFF, 26) * 4;
        let pc = sink.here();
        sink.emit(asm::adrp(30, pc, fallthrough)?);
        sink.emit(asm::addi(30, 30, (fallthrough & 0xFFF) as u32, 0));
        let pc = sink.here();
        {
            let w = sink.bx(pc, tgt)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // BLR Xn (Xn != x30) -> x30 = orig_pc + 4; BR Xn
    if (word & 0xFFFF_FC1F) == 0xD63F_0000 {
        let rn = (word >> 5) & 31;
        let pc = sink.here();
        sink.emit(asm::adrp(30, pc, fallthrough)?);
        sink.emit(asm::addi(30, 30, (fallthrough & 0xFFF) as u32, 0));
        sink.emit(asm::br(rn));
        return Ok(());
    }
    // BR Xn / RET Xn
    if matches!(word & 0xFFFF_FC1F, 0xD61F_0000 | 0xD65F_0000) {
        sink.emit(word);
        return Ok(());
    }
    // B.cond imm19
    if (word & 0xFF00_0010) == 0x5400_0000 {
        let cond = word & 0xF;
        let tgt = orig_pc + sext((word >> 5) & 0x7_FFFF, 19) * 4;
        sink.emit(0x5400_0040 | cond);
        let pc = sink.here();
        {
            let w = sink.bx(pc, fallthrough)?;
            sink.emit(w);
        }
        let pc = sink.here();
        {
            let w = sink.bx(pc, tgt)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // CBZ / CBNZ imm19
    if (word & 0x7E00_0000) == 0x3400_0000 {
        let tgt = orig_pc + sext((word >> 5) & 0x7_FFFF, 19) * 4;
        sink.emit((word & 0xFF00_001F) | (2 << 5));
        let pc = sink.here();
        {
            let w = sink.bx(pc, fallthrough)?;
            sink.emit(w);
        }
        let pc = sink.here();
        {
            let w = sink.bx(pc, tgt)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // TBZ / TBNZ imm14
    if (word & 0x7E00_0000) == 0x3600_0000 {
        let tgt = orig_pc + sext((word >> 5) & 0x3FFF, 14) * 4;
        sink.emit((word & 0xFFF8_001F) | (2 << 5));
        let pc = sink.here();
        {
            let w = sink.bx(pc, fallthrough)?;
            sink.emit(w);
        }
        let pc = sink.here();
        {
            let w = sink.bx(pc, tgt)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // ADRP Xd, page
    if (word & 0x9F00_0000) == 0x9000_0000 {
        let rd = word & 0x1F;
        let imm21 = (((word >> 5) & 0x7_FFFF) << 2) | ((word >> 29) & 3);
        let page = (orig_pc & !0xFFF) + (sext(imm21, 21) << 12);
        if rd == 31 {
            sink.emit(NOP);
        } else {
            let pc = sink.here();
            sink.emit(asm::adrp(rd, pc, page)?);
        }
        let pc = sink.here();
        {
            let w = sink.bx(pc, fallthrough)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // ADR Xd, target
    if (word & 0x9F00_0000) == 0x1000_0000 {
        let rd = word & 0x1F;
        let imm21 = (((word >> 5) & 0x7_FFFF) << 2) | ((word >> 29) & 3);
        let tgt = orig_pc + sext(imm21, 21);
        if rd == 31 {
            sink.emit(NOP);
        } else {
            let pc = sink.here();
            sink.emit(asm::adrp(rd, pc, tgt)?);
            sink.emit(asm::addi(rd, rd, (tgt & 0xFFF) as u32, 0));
        }
        let pc = sink.here();
        {
            let w = sink.bx(pc, fallthrough)?;
            sink.emit(w);
        }
        return Ok(());
    }
    // LDR (literal): Wt, Xt, LDRSW Xt, PRFM, SIMD/FP St/Dt/Qt
    if (word & 0x3B00_0000) == 0x1800_0000 {
        let opc = (word >> 30) & 3;
        let is_fp = ((word >> 26) & 1) == 1;
        let rt = word & 0x1F;
        let tgt = orig_pc + sext((word >> 5) & 0x7_FFFF, 19) * 4;
        if !is_fp {
            if opc == 3 || rt == 31 {
                sink.emit(NOP);
            } else {
                let pc = sink.here();
                sink.emit(asm::adrp(rt, pc, tgt)?);
                match opc {
                    0 => sink.emit(ldrw_uimm(rt, rt, ((tgt & 0xFFF) / 4) as u32)),
                    1 => {
                        if (tgt & 7) == 0 {
                            sink.emit(asm::ldrx(rt, rt, ((tgt & 0xFFF) / 8) as u32));
                        } else {
                            sink.emit(asm::addi(rt, rt, (tgt & 0xFFF) as u32, 0));
                            sink.emit(asm::ldrx(rt, rt, 0));
                        }
                    }
                    _ => sink.emit(ldrsw_uimm(rt, rt, ((tgt & 0xFFF) / 4) as u32)),
                }
            }
            let pc = sink.here();
            {
                let w = sink.bx(pc, fallthrough)?;
                sink.emit(w);
            }
            return Ok(());
        } else {
            if opc == 3 {
                return Err(Fail::new(format!("invalid FP literal ldr {word:#010x}")));
            }
            sink.emit(str_x_pre(16, 31, -16));
            let pc = sink.here();
            sink.emit(asm::adrp(16, pc, tgt)?);
            sink.emit(asm::addi(16, 16, (tgt & 0xFFF) as u32, 0));
            sink.emit(ldr_fp_uimm(opc, rt, 16, 0));
            sink.emit(ldr_x_post(16, 31, 16));
            let pc = sink.here();
            {
                let w = sink.bx(pc, fallthrough)?;
                sink.emit(w);
            }
            return Ok(());
        }
    }

    // Plain position-independent instruction
    sink.emit(word);
    let pc = sink.here();
    {
        let w = sink.bx(pc, fallthrough)?;
        sink.emit(w);
    }
    Ok(())
}

// ---- Plan builder ----

pub fn build_plan(
    mut entries: Vec<CheatEntry>,
    orig_text: &[u8],
    build_id: &str,
    text_end: i64,
    protected: &HashSet<i64>,
) -> BakePlan {
    let rx_end = (text_end + 0x3FFF) & !0x3FFF;
    analyze_entries(&mut entries, rx_end as u64);
    let mut dec = cs::Decoder::new(false);

    let mut plan = BakePlan {
        build_id: build_id[..build_id.len().min(16)].to_ascii_uppercase(),
        full_build_id: build_id.to_ascii_lowercase(),
        text_end,
        rx_end,
        entries: Vec::new(),
        patch_sites: BTreeMap::new(),
        cave_noops: BTreeMap::new(),
        baked_sites: Vec::new(),
        slots_used: 0,
        cheat_state_off: 0,
        skipped: Vec::new(),
    };

    let mut site_variants: BTreeMap<i64, Vec<u32>> = BTreeMap::new();

    for ent in &mut entries {
        if ent.label {
            ent.kind = "data";
            continue;
        }
        if ent.broken {
            ent.kind = if ent.writes.is_empty() {
                "data"
            } else {
                "unbaked_code"
            };
            ent.detail = ent.broken_why.clone();
            continue;
        }
        if ent.writes.is_empty() {
            if ent.has_dynamic_text_write {
                ent.kind = "unbaked_code";
                ent.detail = "dynamic register offset cannot be baked statically".to_string();
                plan.skipped
                    .push((ent.cheat_key.clone(), ent.detail.clone()));
            } else {
                ent.kind = "data";
            }
            continue;
        }
        if ent.has_dynamic_text_write {
            ent.kind = "unbaked_code";
            ent.detail = "mixes static and dynamic register .text writes".to_string();
            plan.skipped
                .push((ent.cheat_key.clone(), ent.detail.clone()));
            continue;
        }

        let mut expanded: Vec<(i64, u32, bool)> = Vec::new();
        let mut bad_reason = String::new();
        for sw in &ent.writes {
            let Some(pairs) = expand_word_writes(sw, orig_text) else {
                bad_reason = format!("unaligned or out-of-range .text write at {:#x}", sw.offset);
                break;
            };
            for (off, word) in pairs {
                if protected.contains(&off) {
                    bad_reason = format!("conflict with rewriter site at {off:#x}");
                    break;
                }
                // a narrow write is a variant of the original instruction, not of what the entry wrote before it: when it would lose some of that,
                // the game runs the last write alone
                if sw.width < 4
                    && expanded
                        .iter()
                        .any(|&(o, earlier, _)| o == off && merge_narrow(earlier, sw) != word)
                {
                    bad_reason = format!(
                        "two partial writes of one instruction at {off:#x}: only the last one would apply"
                    );
                    break;
                }
                expanded.push((off, word, sw.conditional));
            }
            if !bad_reason.is_empty() {
                break;
            }
        }
        if !bad_reason.is_empty() {
            ent.kind = "unbaked_code";
            ent.detail = bad_reason.clone();
            plan.skipped.push((ent.cheat_key.clone(), bad_reason));
            continue;
        }

        let any_cond = expanded.iter().any(|&(_, _, c)| c);
        let mut ent_patch_sites: Vec<(i64, u32)> = Vec::new();
        let mut ent_noop_sites: Vec<(i64, u32)> = Vec::new();
        for &(off, word, _) in &expanded {
            let orig_w = u32::from_le_bytes(
                orig_text[off as usize..off as usize + 4]
                    .try_into()
                    .unwrap(),
            );
            if word == orig_w {
                ent_noop_sites.push((off, orig_w));
                continue;
            }
            if orig_w == 0 {
                bad_reason = format!("code cave padding write at {off:#x} not yet supported");
                break;
            }
            // a branch into a cave (zero padding, or past .text): no cave is baked, so the game would jump into nothing.  A target another
            // baked site changes is real code already.
            if let Some(tgt) = branch_target(word, off) {
                let code = usize::try_from(tgt)
                    .ok()
                    .filter(|_| tgt < text_end)
                    .and_then(|t| orig_text.get(t..t.checked_add(4)?))
                    .is_some_and(|w| w != [0; 4]);
                if !code {
                    bad_reason = format!(
                        "branch at {off:#x} into a code cave ({tgt:#x}): not yet supported"
                    );
                    break;
                }
            }
            if let Err(why) = is_relocatable_insn(&mut dec, orig_w, off) {
                bad_reason = format!("original insn at {off:#x} not relocatable: {why}");
                break;
            }
            if let Err(why) = is_relocatable_insn(&mut dec, word, off) {
                bad_reason = format!("patched insn at {off:#x} not relocatable: {why}");
                break;
            }
            ent_patch_sites.push((off, word));
        }
        if !bad_reason.is_empty() {
            ent.kind = "unbaked_code";
            ent.detail = bad_reason.clone();
            plan.skipped.push((ent.cheat_key.clone(), bad_reason));
            continue;
        }

        // Check variant limit per site before committing
        for &(off, word) in &ent_patch_sites {
            if let Some(cur) = site_variants.get(&off)
                && !cur.contains(&word)
                && cur.len() >= MAX_VARIANTS_PER_SITE
            {
                bad_reason = format!("over {MAX_VARIANTS_PER_SITE} variants at {off:#x}");
                break;
            }
        }
        if !bad_reason.is_empty() {
            ent.kind = "unbaked_code";
            ent.detail = bad_reason.clone();
            plan.skipped.push((ent.cheat_key.clone(), bad_reason));
            continue;
        }

        for (off, word) in ent_patch_sites {
            let vlist = site_variants.entry(off).or_default();
            if !vlist.contains(&word) {
                vlist.push(word);
            }
        }
        for (off, orig_w) in ent_noop_sites {
            plan.cave_noops
                .entry(off)
                .or_insert_with(|| (orig_w, ent.cheat_key.clone()));
        }
        ent.kind = if any_cond {
            "baked_conditional"
        } else {
            "baked_static"
        };
    }

    plan.entries = entries;
    plan.patch_sites = site_variants;
    plan
}

// ---- Trampoline emission ----

pub trait TrampolineSink {
    fn use_area(&mut self, site_off: i64);
    fn here(&self) -> i64;
    fn emit(&mut self, word: u32);
    fn bx(&mut self, frm: i64, to: i64) -> Res<u32>;
    fn put_branch(&mut self, site_off: i64, tramp_start: i64) -> Res<()>;
    fn patch_word_at(&mut self, pc: i64, word: u32);
}

pub fn emit_trampolines(
    plan: &mut BakePlan,
    orig_text: &[u8],
    cheat_state_off: i64,
    sink: &mut dyn TrampolineSink,
) -> Res<()> {
    if (cheat_state_off & 0x3FFF) != 0 {
        return Err(Fail::new(format!(
            "cheat_state_off {cheat_state_off:#x} is not 16 KB aligned"
        )));
    }
    plan.cheat_state_off = cheat_state_off;
    let mut dec = cs::Decoder::new(false);

    // Map (off, word) -> owning entry indices
    let mut site_owners: HashMap<(i64, u32), Vec<usize>> = HashMap::new();
    for (idx, ent) in plan.entries.iter().enumerate() {
        if !matches!(ent.kind, "baked_static" | "baked_conditional") {
            continue;
        }
        for sw in &ent.writes {
            if let Some(pairs) = expand_word_writes(sw, orig_text) {
                for (off, word) in pairs {
                    if plan
                        .patch_sites
                        .get(&off)
                        .is_some_and(|v| v.contains(&word))
                    {
                        site_owners.entry((off, word)).or_default().push(idx);
                    }
                }
            }
        }
    }

    let mut next_slot: usize = 0;
    let mut shared_single_slot: HashMap<Vec<String>, usize> = HashMap::new();
    let mut site_slot_info: BTreeMap<i64, (usize, usize, Vec<u32>)> = BTreeMap::new();

    for (&off, variants) in &plan.patch_sites {
        let nvar = variants.len();
        if nvar == 1 {
            let empty = Vec::new();
            let owner_idxs = site_owners.get(&(off, variants[0])).unwrap_or(&empty);
            let owners: Vec<String> = owner_idxs
                .iter()
                .map(|&i| plan.entries[i].cheat_key.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let all_static = owner_idxs
                .iter()
                .all(|&i| plan.entries[i].kind == "baked_static");
            let slot = if !owners.is_empty() && all_static {
                if let Some(&s) = shared_single_slot.get(&owners) {
                    s
                } else {
                    if next_slot >= MAX_SLOTS {
                        plan.skipped.push((
                            format!("{off:#x}"),
                            format!("exceeded {MAX_SLOTS} cheat slots"),
                        ));
                        continue;
                    }
                    let s = next_slot;
                    next_slot += 1;
                    shared_single_slot.insert(owners, s);
                    s
                }
            } else {
                if next_slot >= MAX_SLOTS {
                    plan.skipped.push((
                        format!("{off:#x}"),
                        format!("exceeded {MAX_SLOTS} cheat slots"),
                    ));
                    continue;
                }
                let s = next_slot;
                next_slot += 1;
                s
            };
            site_slot_info.insert(off, (slot, 1, variants.clone()));
        } else if nvar <= 8 {
            if next_slot >= MAX_SLOTS {
                plan.skipped.push((
                    format!("{off:#x}"),
                    format!("exceeded {MAX_SLOTS} cheat slots"),
                ));
                continue;
            }
            let slot = next_slot;
            next_slot += 1;
            site_slot_info.insert(off, (slot, 1, variants.clone()));
        } else {
            let aligned = (next_slot + 3) & !3;
            if aligned + 4 > MAX_SLOTS {
                plan.skipped.push((
                    format!("{off:#x}"),
                    format!("exceeded {MAX_SLOTS} cheat slots"),
                ));
                continue;
            }
            site_slot_info.insert(off, (aligned, 4, variants.clone()));
            next_slot = aligned + 4;
        }
    }

    plan.slots_used = next_slot;

    for (off, (base_slot, nbytes, variants)) in site_slot_info {
        let orig_w = u32::from_le_bytes(
            orig_text[off as usize..off as usize + 4]
                .try_into()
                .unwrap(),
        );
        sink.use_area(off);
        let tramp_start = sink.here();

        // Prologue: save x16 on stack, load state slot without touching NZCV
        sink.emit(str_x_pre(16, 31, -16));
        let adrp_pc = sink.here();
        sink.emit(asm::adrp(16, adrp_pc, cheat_state_off)?);
        if nbytes == 1 {
            sink.emit(ldrb_uimm(16, 16, base_slot as u32));
        } else {
            sink.emit(ldrw_uimm(16, 16, (base_slot >> 2) as u32));
        }

        if variants.len() == 1 {
            let branch_pc = sink.here();
            sink.emit(NOP); // placeholder for CBNZW
            sink.emit(ldr_x_post(16, 31, 16));
            relocate_insn(&mut dec, orig_w, off, sink)?;
            let patch0_pc = sink.here();
            sink.patch_word_at(branch_pc, asm::cbnzw(16, branch_pc, patch0_pc)?);
            sink.emit(ldr_x_post(16, 31, 16));
            relocate_insn(&mut dec, variants[0], off, sink)?;
        } else {
            let cbz_pc = sink.here();
            sink.emit(NOP);
            let mut tbnz_pcs = Vec::with_capacity(variants.len());
            for _ in 0..variants.len() {
                tbnz_pcs.push(sink.here());
                sink.emit(NOP);
            }
            let orig_tramp_pc = sink.here();
            sink.patch_word_at(cbz_pc, cbzw(16, cbz_pc, orig_tramp_pc)?);
            sink.emit(ldr_x_post(16, 31, 16));
            relocate_insn(&mut dec, orig_w, off, sink)?;
            for (bit, &vword) in variants.iter().enumerate() {
                let v_pc = sink.here();
                let tpc = tbnz_pcs[bit];
                sink.patch_word_at(tpc, tbnzw(16, bit as u32, tpc, v_pc)?);
                sink.emit(ldr_x_post(16, 31, 16));
                relocate_insn(&mut dec, vword, off, sink)?;
            }
        }

        sink.put_branch(off, tramp_start)?;

        for (bit, &vword) in variants.iter().enumerate() {
            let byte_slot = base_slot + (bit / 8);
            let vmask = 1u32 << (bit % 8);
            if let Some(owners) = site_owners.get(&(off, vword)) {
                for &idx in owners {
                    let ent = &plan.entries[idx];
                    plan.baked_sites.push(BakedSite {
                        cheat_key: ent.cheat_key.clone(),
                        name: ent.name.clone(),
                        kind: ent.kind,
                        slot_id: byte_slot,
                        variant_mask: vmask,
                        target_off: off,
                        patched_word: vword,
                        key_mask: ent.key_mask,
                        orig_word: orig_w,
                        group_base: base_slot,
                        group_bytes: nbytes,
                    });
                }
            }
        }
    }

    Ok(())
}

// ---- Serialization: dm/cheat_trampolines.tsv ----

fn clean_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

pub fn format_trampolines_tsv(plan: &BakePlan) -> String {
    let mut lines = vec![
        format!("# BUILD_ID\t{}", plan.build_id),
        format!("# FULL_BUILD_ID\t{}", plan.full_build_id),
        format!("# MAIN_RX_END\t{:#x}", plan.rx_end),
        format!("# CHEAT_STATE_OFF\t{:#x}", plan.cheat_state_off),
        format!("# SLOTS_USED\t{}", plan.slots_used),
        "# MIRROR_BYTES\t0".to_string(),
        "row_type\tname\tcheat_key\tkind\tslot_id\tvariant_mask\ttarget_off\tpatched_word\tkey_mask\tdetail".to_string(),
    ];

    let mut first_site_by_key: HashMap<&str, &BakedSite> = HashMap::new();
    for bs in &plan.baked_sites {
        first_site_by_key.entry(&bs.cheat_key).or_insert(bs);
    }

    for ent in &plan.entries {
        if ent.label {
            continue;
        }
        let fs = first_site_by_key.get(ent.cheat_key.as_str()).copied();
        let slot_id = fs.map(|s| s.slot_id as isize).unwrap_or(-1);
        let vmask = fs.map(|s| s.variant_mask).unwrap_or(0);
        let toff = fs
            .map(|s| s.target_off as u64)
            .unwrap_or_else(|| ent.writes.first().map(|w| w.offset).unwrap_or(0));
        let pword = fs.map(|s| s.patched_word).unwrap_or_else(|| {
            ent.writes
                .first()
                .map(|w| (w.value & 0xFFFF_FFFF) as u32)
                .unwrap_or(0)
        });
        lines.push(format!(
            "entry\t{}\t{}\t{}\t{}\t{:#x}\t{:#x}\t{:#x}\t{:#x}\t{}",
            clean_tsv(&ent.name),
            clean_tsv(&ent.cheat_key),
            ent.kind,
            slot_id,
            vmask,
            toff,
            pword,
            ent.key_mask,
            clean_tsv(&ent.detail),
        ));
    }

    for bs in &plan.baked_sites {
        let mut detail = format!("orig={:#010x}", bs.orig_word);
        if bs.group_bytes > 1 {
            detail.push_str(&format!(" group={}:{}", bs.group_base, bs.group_bytes));
        }
        lines.push(format!(
            "site\t{}\t{}\t{}\t{}\t{:#x}\t{:#x}\t{:#x}\t{:#x}\t{}",
            clean_tsv(&bs.name),
            clean_tsv(&bs.cheat_key),
            bs.kind,
            bs.slot_id,
            bs.variant_mask,
            bs.target_off,
            bs.patched_word,
            bs.key_mask,
            detail,
        ));
    }

    for (&off, (orig_w, ckey)) in &plan.cave_noops {
        if plan.patch_sites.contains_key(&off) {
            continue;
        }
        lines.push(format!(
            "cave\t{}\t{}\tbaked_static\t-1\t0x0\t{:#x}\t{:#x}\t0x0\torig={:#010x}",
            clean_tsv(ckey),
            clean_tsv(ckey),
            off,
            orig_w,
            orig_w,
        ));
    }

    lines.join("\n") + "\n"
}

pub fn write_trampolines_tsv(plan: &BakePlan, path: &Path) -> Res<()> {
    fs::write(path, format_trampolines_tsv(plan))
        .map_err(|e| Fail::new(format!("write {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestSink {
        base: i64,
        buf: Vec<u32>,
        branches: Vec<(i64, i64)>,
    }

    impl TrampolineSink for TestSink {
        fn use_area(&mut self, _site_off: i64) {}
        fn here(&self) -> i64 {
            self.base + (self.buf.len() as i64) * 4
        }
        fn emit(&mut self, word: u32) {
            self.buf.push(word);
        }
        fn bx(&mut self, frm: i64, to: i64) -> Res<u32> {
            Ok(asm::b(frm, to)?)
        }
        fn put_branch(&mut self, site_off: i64, tramp_start: i64) -> Res<()> {
            self.branches.push((site_off, tramp_start));
            Ok(())
        }
        fn patch_word_at(&mut self, pc: i64, word: u32) {
            let idx = ((pc - self.base) / 4) as usize;
            self.buf[idx] = word;
        }
    }

    #[test]
    fn parses_static_and_conditional_cheats_and_emits_trampolines() {
        let txt = "\
[60 FPS]
04000000 00000010 52800780
[30 FPS]
04000000 00000010 528003C0
[Hold L for Moon Jump]
80000040
04000000 00000020 D503201F
20000000
";
        let entries = parse_cheat_text(txt);
        assert_eq!(entries.len(), 3);

        // Synthetic .text with plain movable instructions at +0x10 and +0x20
        let mut orig = vec![0u8; 0x100];
        for off in (0..orig.len()).step_by(4) {
            orig[off..off + 4].copy_from_slice(&NOP.to_le_bytes());
        }
        // mov w0, #1 at +0x10 and mov w1, #2 at +0x20
        orig[0x10..0x14].copy_from_slice(&0x5280_0020u32.to_le_bytes());
        orig[0x20..0x24].copy_from_slice(&0x5280_0041u32.to_le_bytes());

        let mut plan = build_plan(
            entries,
            &orig,
            "0123456789abcdef0000",
            0x100,
            &HashSet::new(),
        );
        assert!(plan.needs_state_page());
        assert_eq!(plan.patch_sites.len(), 2);
        assert_eq!(plan.patch_sites[&0x10].len(), 2); // 2 variants at +0x10
        assert_eq!(plan.patch_sites[&0x20].len(), 1); // 1 variant at +0x20

        let mut sink = TestSink {
            base: 0x20000,
            buf: Vec::new(),
            branches: Vec::new(),
        };
        emit_trampolines(&mut plan, &orig, 0x10000, &mut sink).unwrap();
        assert_eq!(plan.slots_used, 2);
        assert_eq!(sink.branches.len(), 2);
        assert_eq!(plan.baked_sites.len(), 3);

        let tsv = format_trampolines_tsv(&plan);
        assert!(tsv.contains("# CHEAT_STATE_OFF\t0x10000"));
        assert!(tsv.contains("entry\t60 FPS\t60 FPS\tbaked_static"));
        assert!(
            tsv.contains("entry\tHold L for Moon Jump\tHold L for Moon Jump\tbaked_conditional")
        );
        assert!(tsv.contains("0x40")); // key_mask for L button
    }

    /// NOPs, then a `mov`, with zero words from 0x80 on: the padding a cave lives in.
    fn text_with_padding() -> Vec<u8> {
        let mut orig = vec![0u8; 0x100];
        for off in (0..0x80).step_by(4) {
            orig[off..off + 4].copy_from_slice(&NOP.to_le_bytes());
        }
        orig[0x10..0x14].copy_from_slice(&0x5280_0020u32.to_le_bytes());
        orig
    }

    fn kinds_of(cheats: &str) -> Vec<(&'static str, String)> {
        let plan = build_plan(
            parse_cheat_text(cheats),
            &text_with_padding(),
            "0123456789abcdef",
            0x100,
            &HashSet::new(),
        );
        plan.entries
            .into_iter()
            .map(|e| (e.kind, e.detail))
            .collect()
    }

    #[test]
    fn a_branch_into_a_code_cave_is_not_baked() {
        // from 0x10: b / bl / b.eq / cbz / tbz to 0x90 (zero padding), then b past .text and b before it
        for word in [
            0x1400_0020u32,
            0x9400_0020,
            0x5400_0400,
            0x3400_0400,
            0x3600_0400,
            0x1400_1000,
            0x17FF_FF00,
        ] {
            let k = kinds_of(&format!("[c]\n04000000 00000010 {word:08X}\n"));
            assert_eq!(k[0].0, "unbaked_code", "{word:08x}");
            assert!(k[0].1.contains("code cave"), "{word:08x}: {}", k[0].1);
        }
        // the same branches to real code (0x20) are baked
        for word in [
            0x1400_0004u32,
            0x9400_0004,
            0x5400_0080,
            0x3400_0080,
            0x3600_0080,
        ] {
            let k = kinds_of(&format!("[c]\n04000000 00000010 {word:08X}\n"));
            assert_eq!(k[0].0, "baked_static", "{word:08x}: {}", k[0].1);
        }
    }

    #[test]
    fn two_partial_writes_of_one_instruction_are_not_baked() {
        // the two halves of one instruction, both changed; and one half changed, the other then written back as it was
        for cheats in [
            "[c]\n02000000 00000010 00000040\n02000000 00000012 00005281\n",
            "[c]\n02000000 00000010 00000040\n02000000 00000012 00005280\n",
        ] {
            let k = kinds_of(cheats);
            assert_eq!(k[0].0, "unbaked_code", "{cheats}");
            assert!(
                k[0].1.starts_with("two partial writes of one instruction"),
                "{}",
                k[0].1
            );
        }
        // the same bytes twice (the same value or not), a half left as it was before the changed one, a byte then the halfword over it
        for cheats in [
            "[c]\n02000000 00000010 00000040\n02000000 00000010 00000040\n",
            "[c]\n02000000 00000010 00000040\n02000000 00000010 00000060\n",
            "[c]\n02000000 00000012 00005280\n02000000 00000010 00000040\n",
            "[c]\n01000000 00000010 00000040\n02000000 00000010 00000060\n",
        ] {
            let k = kinds_of(cheats);
            assert_eq!(k[0].0, "baked_static", "{cheats}: {}", k[0].1);
        }
    }
}
