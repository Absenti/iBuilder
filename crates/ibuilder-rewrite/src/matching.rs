//! Conservative function matching for opt-in patches across game updates: a port of `dm/tools/nso_match.py`.
//!
//! Fingerprints cover an entire unwind function, its internal branches, constants and registers, and the bodies (or
//! imported names) of its direct callees. Only relocation addresses are normalised. No fuzzy matching or guessed
//! function boundaries; every locator finds exactly one place with its assumptions checked, or none.

use crate::fde::fde_ranges;
use crate::patches::{CalledBy, DynamicRule, FnRule, Rule};
use ibuilder_a64::bits::{rd32, rd64};
use ibuilder_a64::cs;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchError(pub String);
impl std::fmt::Display for MatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
type Res<T> = Result<T, MatchError>;

/// the word some compilers leave after a call that does not return, which Capstone cannot decode; brk #0
const TRAP_WORD: u32 = 0xe7ffdefe;
const BRK: u32 = 0xd4200000;

/// The `size` bytes `struct.unpack_from(fmt, img, off)` reads, or None where it raises: a negative `off` counts from the
/// end (`struct.error` below `-len`), the bytes must lie inside the image (`struct.error`), and an `off` of 2^63 or more
/// does not fit a C ssize_t (`OverflowError`).
fn unpack_from(img: &[u8], off: i128, size: usize) -> Option<&[u8]> {
    if off >= 1 << 63 {
        return None;
    }
    let o = if off < 0 {
        off + img.len() as i128
    } else {
        off
    };
    let o = usize::try_from(o).ok()?;
    img.get(o..o.checked_add(size)?)
}

fn signed(n: i64, bits: u32) -> i64 {
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

/// (immediate-bit mask, signed byte displacement) for direct branches.
fn relative(w: u32) -> Option<(u32, i64)> {
    if w & 0x7c000000 == 0x14000000 {
        return Some((0x03ffffff, signed((w & 0x3ffffff) as i64, 26) * 4));
    }
    if w & 0xff000010 == 0x54000000 || w & 0x7e000000 == 0x34000000 {
        return Some((0x00ffffe0, signed(((w >> 5) & 0x7ffff) as i64, 19) * 4));
    }
    if w & 0x7e000000 == 0x36000000 {
        return Some((0x0007ffe0, signed(((w >> 5) & 0x3fff) as i64, 14) * 4));
    }
    None
}

fn pc_relative(w: u32) -> bool {
    relative(w).is_some() || w & 0x1f00_0000 == 0x1000_0000 || w & 0x3b00_0000 == 0x1800_0000
}

fn unhex_checked(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in 0..s.len() / 2 {
        out.push(u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?);
    }
    Some(out)
}

/// `nso_match._validate_cuts`: validate function-relative cuts against `size` and PC-relative replacement rules.
fn validate_cuts(raw_cuts: &[RawCut], size: i64, position_independent: bool) -> Res<()> {
    if raw_cuts.is_empty() {
        return Err(MatchError("function patch has no cuts".into()));
    }
    let mut used: HashSet<i64> = HashSet::new();
    for (delta, old, new, reason) in raw_cuts {
        let Some(ob) = unhex_checked(old) else {
            return Err(MatchError("invalid function-relative cut".into()));
        };
        let Some(nb) = unhex_checked(new) else {
            return Err(MatchError("invalid function-relative cut".into()));
        };
        let ob_len = ob.len() as i64;
        if reason.is_empty()
            || ob.is_empty()
            || nb.is_empty()
            || !ob.len().is_multiple_of(4)
            || !nb.len().is_multiple_of(4)
            || delta % 4 != 0
            || (!position_independent && ob.len() != nb.len())
            || *delta < 0
            || *delta > size - ob_len
        {
            return Err(MatchError("invalid function-relative cut".into()));
        }
        for pos in *delta..(*delta + ob_len) {
            if !used.insert(pos) {
                return Err(MatchError("overlapping cuts".into()));
            }
        }
        if position_independent {
            for (side, raw) in [("original", &ob), ("replacement", &nb)] {
                for chunk in raw.as_chunks::<4>().0 {
                    if pc_relative(u32::from_le_bytes(*chunk)) {
                        return Err(MatchError(format!(
                            "fps_60 {side} must not contain PC-relative instructions"
                        )));
                    }
                }
            }
        } else {
            for (i, chunk) in nb.as_chunks::<4>().0.iter().enumerate() {
                let w = u32::from_le_bytes(*chunk);
                let in_fn = relative(w).is_some_and(|(_, disp)| {
                    let target = *delta + i as i64 * 4 + disp;
                    0 <= target && target < size
                });
                if pc_relative(w) && !in_fn {
                    return Err(MatchError(
                        "replacement must not contain PC-relative instructions, except branches inside the matched function"
                            .into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
enum Callee {
    Import(String),
    Svc(u32),
    Function(i64, String),
}

/// `json.dumps(s)` of a string (ensure_ascii)
fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A function's body: the digest of its normalised words and its branches out of it (offset in it, target)
type Body = (String, Vec<(i64, i64)>);

/// `Image._body`: the [`Body`] of the function `start..end`. A function of the image bytes alone (and the bounds it is
/// given).
fn body_of(image: &[u8], start: i64, end: i64) -> Res<Body> {
    let code = &image[start as usize..end as usize];
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    // decoded as brk so that the rest of the function can be read; the digest still covers the word itself
    let dec: Vec<u8> = words
        .iter()
        .flat_map(|&w| (if w == TRAP_WORD { BRK } else { w }).to_le_bytes())
        .collect();
    let ins = cs::disasm(&dec, start);
    if ins.len() * 4 != code.len() {
        return Err(MatchError(format!("undecodable function at {start:#x}")));
    }
    let mut normalized = words.clone();
    let mut branches = Vec::new();
    for (i, (&w, op)) in words.iter().zip(&ins).enumerate() {
        if let Some((mask, delta)) = relative(w) {
            let target = op.address + delta;
            if !(start <= target && target < end) {
                normalized[i] &= !mask;
                branches.push((i as i64 * 4, target));
            }
        } else if w & 0x1f000000 == 0x10000000 {
            // ADR / ADRP
            let d = signed((((w >> 29) & 3) | ((w >> 5) & 0x7ffff) << 2) as i64, 21);
            if w & 0x80000000 != 0 || !(start <= op.address + d && op.address + d < end) {
                normalized[i] &= 0x9f00001f;
            }
        } else if w & 0x3b000000 == 0x18000000 {
            // literal load
            let target = op.address + signed(((w >> 5) & 0x7ffff) as i64, 19) * 4;
            if !(start <= target && target < end) {
                normalized[i] &= 0xff00001f;
            }
        }
        if w & 0x9f000000 != 0x90000000 {
            continue;
        }
        let rd = w & 31;
        let alias = match rd {
            29 => "fp",
            30 => "lr",
            _ => "",
        };
        let (xs, ws) = (format!("x{rd}"), format!("w{rd}"));
        for j in (i + 1)..(i + 9).min(words.len()) {
            let u = words[j];
            // the low part of an ADRP address, not an ordinary member offset
            if (u & 0xffc00000 == 0x91000000 || u & 0x3b000000 == 0x39000000) && (u >> 5) & 31 == rd
            {
                normalized[j] &= !0x3ffc00u32;
                break;
            }
            if relative(u).is_some() || matches!(ins[j].mn(), "br" | "blr" | "ret") {
                break;
            }
            let writes: &[u16] = ins[j].regs.as_ref().map(|r| &r.1[..]).unwrap_or(&[]);
            if writes.iter().any(|&r| {
                let n = cs::reg_name(r);
                n == xs || n == ws || n == alias
            }) {
                break;
            }
        }
    }
    let bytes: Vec<u8> = normalized.iter().flat_map(|w| w.to_le_bytes()).collect();
    let digest = hex(&Sha256::digest(&bytes));
    Ok((digest, branches))
}

pub struct Image<'a> {
    pub image: &'a [u8],
    pub text_end: i64,
    /// function start -> end, in the order of the sorted FDE ranges (the dict order of the Python)
    pub function_list: Vec<(i64, i64)>,
    pub functions: HashMap<i64, i64>,
    bodies: HashMap<i64, (String, Vec<(i64, i64)>)>,
    fingerprints: HashMap<i64, String>,
    imports: Option<HashMap<i64, String>>,
}

impl<'a> Image<'a> {
    #[cfg(test)]
    pub(crate) fn from_functions(
        image: &'a [u8],
        text_end: i64,
        fns: Vec<(i64, i64)>,
    ) -> Image<'a> {
        let functions: HashMap<i64, i64> = fns.iter().copied().collect();
        Image {
            image,
            text_end,
            function_list: fns,
            functions,
            bodies: HashMap::new(),
            fingerprints: HashMap::new(),
            imports: None,
        }
    }

    pub fn new(image: &'a [u8], text_end: i64) -> Res<Image<'a>> {
        let ranges = fde_ranges(image)
            .map_err(|e| MatchError(format!("cannot read function boundaries: {e}")))?;
        let mut functions = HashMap::new();
        let mut function_list = Vec::new();
        for (start, end) in ranges {
            if !(0 <= start && start < end && end <= text_end.min(image.len() as i64))
                || start % 4 != 0
                || end % 4 != 0
            {
                continue;
            }
            if let Some(&e) = functions.get(&start) {
                if e != end {
                    return Err(MatchError(format!(
                        "conflicting function boundaries at {start:#x}"
                    )));
                }
                continue;
            }
            functions.insert(start, end);
            function_list.push((start, end));
        }
        Ok(Image {
            image,
            text_end,
            function_list,
            functions,
            bodies: HashMap::new(),
            fingerprints: HashMap::new(),
            imports: None,
        })
    }

    fn body(&mut self, start: i64) -> Res<&Body> {
        if !self.bodies.contains_key(&start) {
            let b = body_of(self.image, start, self.functions[&start])?;
            self.bodies.insert(start, b);
        }
        Ok(&self.bodies[&start])
    }

    /// With more than one worker: the bodies of the functions of `size` bytes and of their direct callees, decoded in
    /// parallel and put in the cache that `body` reads. `body_of` is a function of the image bytes alone, so a body
    /// found here is the one `body` would compute when asked; one that fails is left out (and fails again there, with the
    /// same message). The fingerprints are then computed one by one in function order as before; with one worker
    /// nothing is done here.
    pub fn prefetch_size(&mut self, size: usize) {
        if rayon::current_num_threads() < 2 {
            return;
        }
        let cands: Vec<i64> = self
            .function_list
            .iter()
            .filter(|&&(s, e)| (e - s) as usize == size)
            .map(|&(s, _)| s)
            .collect();
        self.prefetch(&cands);
        let mut callees: Vec<i64> = cands
            .iter()
            .filter_map(|s| self.bodies.get(s))
            .flat_map(|(_, br)| br.iter().map(|&(_, t)| t))
            .filter(|t| self.functions.contains_key(t))
            .collect();
        callees.sort_unstable();
        callees.dedup();
        self.prefetch(&callees);
    }

    fn prefetch(&mut self, starts: &[i64]) {
        use rayon::prelude::*;
        let todo: Vec<(i64, i64)> = starts
            .iter()
            .filter(|s| !self.bodies.contains_key(s))
            .filter_map(|&s| self.functions.get(&s).map(|&e| (s, e)))
            .collect();
        let image = self.image;
        let got: Vec<(i64, Res<Body>)> = todo
            .par_iter()
            .map(|&(s, e)| (s, body_of(image, s, e)))
            .collect();
        for (s, b) in got {
            if let Ok(b) = b {
                self.bodies.insert(s, b);
            }
        }
    }

    /// GOT slot -> symbol name from DT_JMPREL; unknown formats cannot match.
    fn import_slots(&mut self) -> &HashMap<i64, String> {
        if self.imports.is_none() {
            self.imports = Some(self.read_import_slots().unwrap_or_default());
        }
        self.imports.as_ref().unwrap()
    }

    /// Every value read here is the file's word. The Python wraps the whole body in
    /// `except (KeyError, ValueError, IndexError, struct.error): self.imports = {}`, so any read out of range, missing
    /// tag or bad name gives an EMPTY map (not the entries read so far); here each of those is a `None` (made empty by
    /// `import_slots`). Offsets are `i128` (Python ints) and every read goes through `unpack_from`, which has the bounds
    /// of `struct.unpack_from`, including a negative offset counting from the end (the dynamic section of a module whose
    /// MOD0 offset is negative). One case cannot be the same: an offset of 2^63 or more makes `struct.unpack_from` raise
    /// `OverflowError`, which the Python does not catch (the whole patch_nso.py run stops); here it is an empty map too.
    fn read_import_slots(&self) -> Option<HashMap<i64, String>> {
        let img = self.image;
        let mut out = HashMap::new();
        let mod_ = u32::from_le_bytes(unpack_from(img, 4, 4)?.try_into().ok()?) as i128;
        let dynp =
            mod_ + i32::from_le_bytes(unpack_from(img, mod_ + 4, 4)?.try_into().ok()?) as i128;
        let mut tags: HashMap<i64, u64> = HashMap::new();
        // range(dyn, min(len(img) - 15, dyn + 4096 * 16), 16)
        let lim = (img.len() as i128 - 15).min(dynp + 4096 * 16);
        let mut pos = dynp;
        while pos < lim {
            let e = unpack_from(img, pos, 16)?; // '<qQ'
            let tag = rd64(e, 0) as i64;
            let value = rd64(e, 8);
            if tag == 0 {
                break;
            }
            tags.insert(tag, value); // last one wins, as `tags[tag] = value`
            pos += 16;
        }
        if tags.get(&20) != Some(&7) {
            return Some(out); // DT_PLTREL must be DT_RELA
        }
        // range(tags[23], tags[23] + tags[2], 24): a size past the end of the image ends in struct.error (empty map)
        let (j, sz) = (*tags.get(&23)? as i128, *tags.get(&2)? as i128);
        let mut pos = j;
        while pos < j + sz {
            let e = unpack_from(img, pos, 24)?; // '<QQq'
            let (slot, info) = (rd64(e, 0), rd64(e, 8));
            pos += 24;
            if info & 0xffff_ffff != 1026 {
                continue; // R_AARCH64_JUMP_SLOT
            }
            let at = *tags.get(&6)? as i128 + (info >> 32) as i128 * 24;
            let name = rd32(unpack_from(img, at, 4)?, 0) as i128 + *tags.get(&5)? as i128;
            // img[name:img.index(0, name)].decode('utf-8'): no NUL at or after `name` is a ValueError, as is bad UTF-8
            let name = usize::try_from(name).ok()?;
            let e = img.get(name..)?.iter().position(|&c| c == 0)?;
            let s = String::from_utf8(img[name..name + e].to_vec()).ok()?;
            // the Python key is the unsigned slot; one of 2^63 or more can never equal the address `plt_import` looks up
            // (an i64), so it is left out instead of being wrapped onto a negative one
            if let Ok(slot) = i64::try_from(slot) {
                out.insert(slot, s);
            }
        }
        Some(out)
    }

    /// The imported symbol whose PLT entry is at `target`, else None. AArch64 PLT: adrp x16, page; ldr x17,[x16,#lo];
    /// add x16,x16,#lo; br x17
    pub(crate) fn plt_import(&mut self, target: i64) -> Option<String> {
        let lim = self.text_end.min(self.image.len() as i64) - 16;
        if 0 <= target && target <= lim {
            let t = target as usize;
            let (a, b, c, d) = (
                rd32(self.image, t),
                rd32(self.image, t + 4),
                rd32(self.image, t + 8),
                rd32(self.image, t + 12),
            );
            if a & 0x9f00001f == 0x90000010
                && b & 0xffc003ff == 0xf9400211
                && c & 0xffc003ff == 0x91000210
                && d == 0xd61f0220
            {
                let page = (target & !0xfff)
                    + (signed((((a >> 29) & 3) | ((a >> 5) & 0x7ffff) << 2) as i64, 21) << 12);
                let lo = (((b >> 10) & 0xfff) * 8) as i64;
                if (c >> 10) & 0xfff == lo as u32 {
                    return self.import_slots().get(&(page + lo)).cloned();
                }
            }
        }
        None
    }

    /// {function start: [offsets in it of each bl to the imported symbol `name`]}: the complete unwind functions that
    /// call it directly, in function order
    pub fn callers(&mut self, name: &str) -> Vec<(i64, Vec<i64>)> {
        let mut out: Vec<(i64, Vec<i64>)> = Vec::new();
        let mut plt: HashMap<i64, bool> = HashMap::new();
        let lim = (self.text_end.min(self.image.len() as i64) / 4 * 4) as usize;
        // by index: `plt_import` needs `self` mutably (its import map), and the list never changes
        for k in 0..self.function_list.len() {
            let (start, end) = self.function_list[k];
            for i in (start / 4)..(end / 4) {
                if (i as usize + 1) * 4 > lim {
                    break;
                }
                let w = rd32(self.image, i as usize * 4);
                if w & 0xfc000000 != 0x94000000 {
                    continue;
                }
                let target = 4 * i + signed((w & 0x3ffffff) as i64, 26) * 4;
                let hit = match plt.get(&target) {
                    Some(&h) => h,
                    None => {
                        let h = self.plt_import(target).as_deref() == Some(name);
                        plt.insert(target, h);
                        h
                    }
                };
                if hit {
                    match out.last_mut() {
                        Some((s, v)) if *s == start => v.push(4 * i - start),
                        _ => out.push((start, vec![4 * i - start])),
                    }
                }
            }
        }
        out
    }

    fn callee(&mut self, target: i64) -> Res<Callee> {
        let lim = self.text_end.min(self.image.len() as i64) - 16;
        if 0 <= target && target <= lim {
            let (a, b) = (
                rd32(self.image, target as usize),
                rd32(self.image, target as usize + 4),
            );
            if let Some(name) = self.plt_import(target) {
                return Ok(Callee::Import(name));
            }
            // the SDK's system call wrappers are assembly without unwind entries; `svc #n; ret` is identified by its number
            if a & 0xffe0001f == 0xd4000001
                && b == 0xd65f03c0
                && !self.functions.contains_key(&target)
            {
                return Ok(Callee::Svc((a >> 5) & 0xffff));
            }
        }
        let Some(&end) = self.functions.get(&target) else {
            return Err(MatchError(format!(
                "callee has no verified boundary or import at {target:#x}"
            )));
        };
        Ok(Callee::Function(end - target, self.body(target)?.0.clone()))
    }

    pub fn fingerprint(&mut self, start: i64) -> Res<String> {
        if let Some(f) = self.fingerprints.get(&start) {
            return Ok(f.clone());
        }
        let (body, branches) = self.body(start)?.clone();
        let mut refs = Vec::new();
        for (off, target) in branches {
            refs.push((off, self.callee(target)?));
        }
        // json.dumps([body, refs], separators=(',', ':'))
        let mut j = String::from("[");
        json_str(&body, &mut j);
        j.push_str(",[");
        for (k, (off, c)) in refs.iter().enumerate() {
            if k > 0 {
                j.push(',');
            }
            j.push_str(&format!("[{off},"));
            match c {
                Callee::Import(n) => {
                    j.push_str("[\"import\",");
                    json_str(n, &mut j);
                    j.push(']');
                }
                Callee::Svc(n) => j.push_str(&format!("[\"svc\",{n}]")),
                Callee::Function(sz, d) => {
                    j.push_str(&format!("[\"function\",{sz},"));
                    json_str(d, &mut j);
                    j.push(']');
                }
            }
            j.push(']');
        }
        j.push_str("]]");
        let fp = hex(&Sha256::digest(j.as_bytes()));
        self.fingerprints.insert(start, fp.clone());
        Ok(fp)
    }

    /// The start of the one function of this size with one of these fingerprints; MatchError unless exactly one matches
    pub fn locate(&mut self, size: usize, fingerprints: &[&str]) -> Res<i64> {
        self.prefetch_size(size);
        let mut matches = Vec::new();
        // by index: `fingerprint` needs `self` mutably (its caches), and the list never changes
        for k in 0..self.function_list.len() {
            let (start, end) = self.function_list[k];
            if (end - start) as usize != size {
                continue;
            }
            let Ok(digest) = self.fingerprint(start) else {
                continue;
            };
            if fingerprints.contains(&digest.as_str()) {
                matches.push(start);
            }
        }
        if matches.len() != 1 {
            return Err(MatchError(format!(
                "{} matching functions (need exactly one)",
                matches.len()
            )));
        }
        Ok(matches[0])
    }

    /// `locate_rule`: the start of a rule's function, directly by fingerprint or through its unique `called_by` direct call (the callee must then be a verified
    /// function of the rule's size with one of its fingerprints)
    pub fn locate_rule(
        &mut self,
        size: usize,
        fingerprints: &[&str],
        called_by: Option<(usize, &[&str], i64)>,
    ) -> Res<i64> {
        let Some((csize, cfps, call)) = called_by else {
            return self.locate(size, fingerprints);
        };
        let site = self.locate(csize, cfps)? + call;
        let word = self
            .image
            .get(site as usize..site as usize + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .ok_or_else(|| MatchError(format!("expected a direct call at {site:#x}")))?;
        if word & 0xfc000000 != 0x94000000 {
            return Err(MatchError(format!("expected a direct call at {site:#x}")));
        }
        let start = site + 4 * signed((word & 0x3ffffff) as i64, 26);
        if self.functions.get(&start) != Some(&(start + size as i64))
            || !fingerprints.contains(&self.fingerprint(start)?.as_str())
        {
            return Err(MatchError(format!("callee at {start:#x} does not match")));
        }
        Ok(start)
    }

    /// the cuts of one function rule: `(off, old, new, reason + " [function match]")`
    fn match_fn(&mut self, f: &FnRule) -> Res<Vec<(i64, String, String, String)>> {
        // the differential test's synthetic fingerprints (`stubs::TEST_FINGERPRINTS`) stand for the registered ones here too: the Python replaces them in the patch file's
        // text, so a MATCH_CUTS function that is also a stub rule's function (Ocarina of Time's movie draw) is found by both
        let fps = crate::stubs::effective(f.fingerprints);
        let fps: Vec<&str> = fps.iter().map(|s| s.as_str()).collect();
        let cfps = f.called_by.map(|c| crate::stubs::effective(c.fingerprints));
        let cfps: Option<Vec<&str>> = cfps
            .as_ref()
            .map(|v| v.iter().map(|s| s.as_str()).collect());
        let start = self.locate_rule(
            f.size,
            &fps,
            f.called_by
                .zip(cfps.as_deref())
                .map(|(c, cf): (CalledBy, &[&str])| (c.size, cf, c.call)),
        )?;
        if let Some((name, digest)) = f.check {
            let Some((_, _, check)) = CHECKS.iter().find(|(n, d, _)| *n == name && *d == digest)
            else {
                return Err(MatchError(format!(
                    "its check {name} ({digest}) is not ported to this version of the rewriter"
                )));
            };
            check(self, start)?;
        }
        let mut cuts = Vec::new();
        for c in f.cuts {
            let off = start + c.off;
            let ob = unhex(c.old);
            let cur = self.image.get(off as usize..off as usize + ob.len());
            if cur != Some(&ob[..]) {
                return Err(MatchError(format!("original bytes differ at {off:#x}")));
            }
            cuts.push((
                off,
                c.old.to_string(),
                c.new.to_string(),
                format!("{} [function match]", c.why),
            ));
        }
        Ok(cuts)
    }

    /// `nso_match._locate_callers`: unique unwind function calling every imported symbol in `calls`; returns
    /// `(start, call offsets of calls[0])`.
    pub(crate) fn locate_callers(&mut self, calls: &[&str]) -> Res<(i64, Vec<i64>)> {
        if calls.is_empty() || calls.iter().any(|s| s.is_empty()) {
            return Err(MatchError("invalid calls anchor".into()));
        }
        let mut found = self.callers(calls[0]);
        for &sym in &calls[1..] {
            let other: HashSet<i64> = self.callers(sym).into_iter().map(|(s, _)| s).collect();
            found.retain(|(s, _)| other.contains(s));
        }
        if found.len() != 1 {
            let label = if calls.len() == 1 {
                calls[0].to_string()
            } else {
                calls.join(" and ")
            };
            return Err(MatchError(format!(
                "{} functions call {label} (need exactly one)",
                found.len()
            )));
        }
        Ok(found.pop().unwrap())
    }

    /// `nso_match.Image._apply_cuts`: verify original bytes (and interior branch targets for multi-word `fps_60` cuts)
    /// and convert function-relative cuts into image-relative cuts with `" [function match]"`.
    fn apply_cuts(
        &self,
        start: i64,
        raw_cuts: &[RawCut],
        fps_60: bool,
    ) -> Res<Vec<(i64, String, String, String)>> {
        let targets = if fps_60 && raw_cuts.iter().any(|(_, old, _, _)| old.len() / 2 > 4) {
            self.function(start, Vec::new()).branch_targets()
        } else {
            BTreeSet::new()
        };
        let mut cuts = Vec::with_capacity(raw_cuts.len());
        for (delta, old, new, reason) in raw_cuts {
            let off = start + *delta;
            let ob = unhex(old);
            if !targets.is_empty() {
                let mut inner = off + 4;
                while inner < off + ob.len() as i64 {
                    if targets.contains(&inner) {
                        return Err(MatchError(format!(
                            "branch targets interior of fps_60 cut at {off:#x}"
                        )));
                    }
                    inner += 4;
                }
            }
            let cur = usize::try_from(off)
                .ok()
                .and_then(|o| self.image.get(o..o.checked_add(ob.len())?));
            if cur != Some(&ob[..]) {
                return Err(MatchError(format!("original bytes differ at {off:#x}")));
            }
            cuts.push((
                off,
                old.clone(),
                new.clone(),
                format!("{reason} [function match]"),
            ));
        }
        Ok(cuts)
    }

    /// The cuts of a rule of one or several functions (or a dynamic `calls`/`find` or `locate` rule): every function
    /// must match exactly once, at distinct places, or there are none. A miss names every function that did not match.
    pub fn match_patch(&mut self, rule: &Rule) -> Res<Vec<(i64, String, String, String)>> {
        if let Some(dyn_rule) = rule.dynamic {
            return match dyn_rule {
                DynamicRule::Located {
                    locate: (name, digest),
                } => {
                    let Some((_, _, locator)) = CUT_LOCATORS
                        .iter()
                        .find(|(n, d, _)| *n == name && *d == digest)
                    else {
                        return Err(MatchError(format!(
                            "its locator {name} ({digest}) is not ported to this version of the rewriter"
                        )));
                    };
                    let entries = locator(self)?;
                    if entries.is_empty() {
                        return Err(MatchError(
                            "image-anchored cut rule must return (start, cuts) or [(start, cuts), ...]"
                                .into(),
                        ));
                    }
                    let mut cuts = Vec::new();
                    let mut starts = HashSet::new();
                    for (start, raw_cuts) in entries {
                        let Some(&end) = self.functions.get(&start) else {
                            return Err(MatchError(format!(
                                "located start {start:#x} is not a verified unwind function"
                            )));
                        };
                        if !starts.insert(start) {
                            return Err(MatchError(format!(
                                "located function {start:#x} matched more than once"
                            )));
                        }
                        validate_cuts(&raw_cuts, end - start, rule.fps_60)?;
                        cuts.extend(self.apply_cuts(start, &raw_cuts, rule.fps_60)?);
                    }
                    Ok(cuts)
                }
                DynamicRule::Anchored {
                    calls,
                    find: (name, digest),
                } => {
                    let Some((_, _, finder)) = CUT_FINDERS
                        .iter()
                        .find(|(n, d, _)| *n == name && *d == digest)
                    else {
                        return Err(MatchError(format!(
                            "its finder {name} ({digest}) is not ported to this version of the rewriter"
                        )));
                    };
                    let (start, call_offs) = self.locate_callers(calls)?;
                    let fn_ = self.function(start, call_offs);
                    let raw_cuts = finder(&fn_)?;
                    validate_cuts(&raw_cuts, fn_.end - fn_.start, rule.fps_60)?;
                    self.apply_cuts(start, &raw_cuts, rule.fps_60)
                }
            };
        }
        if !rule.multi {
            return self.match_fn(&rule.functions[0]);
        }
        let n = rule.functions.len();
        let (mut cuts, mut starts, mut misses) = (Vec::new(), Vec::new(), Vec::new());
        for (i, f) in rule.functions.iter().enumerate() {
            let got = match self.match_fn(f) {
                Ok(g) => g,
                Err(e) => {
                    misses.push(format!("function {} of {n} ({} bytes): {e}", i + 1, f.size));
                    continue;
                }
            };
            let start = got[0].0 - f.cuts[0].off;
            if starts.contains(&start) {
                misses.push(format!(
                    "function {} of {n} matched a function another one did",
                    i + 1
                ));
            }
            starts.push(start);
            cuts.extend(got);
        }
        if !misses.is_empty() {
            let mut m = misses.join("; ");
            if misses.len() < n {
                m.push_str(&format!("; the other {} matched", n - misses.len()));
            }
            return Err(MatchError(m));
        }
        Ok(cuts)
    }
}

/// Function-relative cut returned by a dynamic `MATCH_CUTS` finder or locator: `(delta, old_hex, new_hex, reason)`.
pub type RawCut = (i64, String, String, String);

/// `find(fn)` of an import-anchored `MATCH_CUTS` rule (`calls` + `find`).
pub type CutFinderFn = fn(&Function) -> Res<Vec<RawCut>>;

#[path = "matching_locators.rs"]
mod locators;

/// `locate(module)` of an image-anchored `MATCH_CUTS` rule (`locate`).
pub type CutLocatorFn = fn(&mut Image) -> Res<Vec<(i64, Vec<RawCut>)>>;

/// The ported `MATCH_CUTS` finders: `(name, 16-hex-digit sha256 of Python source, port)`.
pub static CUT_FINDERS: &[(&str, &str, CutFinderFn)] = &[
    (
        "find_sora_allocator_multiplier",
        "145258d081e07527",
        find_sora_allocator_multiplier,
    ),
    (
        "find_half_rate_check",
        "f240f42ee18b8610",
        find_half_rate_check,
    ),
    (
        "_find_frame_step_floor",
        "2f7985d7f5ab44aa",
        locators::find_frame_step_floor,
    ),
];

/// The ported `MATCH_CUTS` locators: `(name, 16-hex-digit sha256 of Python source, port)`.
pub static CUT_LOCATORS: &[(&str, &str, CutLocatorFn)] = &[
    (
        "locate_monolith_region_lock",
        "f66e5ee29b08b691",
        locate_monolith_region_lock,
    ),
    (
        "locate_monolith_region_lock_s2",
        "ae23e9dab9ea79e3",
        locate_monolith_region_lock_s2,
    ),
    ("_locate_placement", "8e6d1b7528711dc1", _locate_placement),
    (
        "_locate_old_vamm",
        "34d0882fd350a12c",
        locators::locate_old_vamm,
    ),
    (
        "_locate_node_area",
        "87e1b001ad8adb74",
        locators::locate_node_area,
    ),
    (
        "_locate_allocate_alignment",
        "e845d7462ea2c03e",
        locators::locate_allocate_alignment,
    ),
    (
        "locate_unity_2018_threaded_stream_buffer",
        "0ae05e4b8f6b6e22",
        locators::locate_unity_2018_threaded_stream_buffer,
    ),
    (
        "_locate_redengine_va_reserve",
        "47fe42db4c8d1172",
        locators::locate_redengine_va_reserve,
    ),
    (
        "_locate_snowdrop_unused_slot_pool",
        "5398b79ddd09a987",
        locators::locate_snowdrop_unused_slot_pool,
    ),
    (
        "_locate_dxvk_feature_predicates",
        "52b7dc497827c42e",
        locators::locate_dxvk_feature_predicates,
    ),
    (
        "_locate_boot_sysload_hold",
        "08091cbbe22153cb",
        locators::locate_boot_sysload_hold,
    ),
    (
        "_locate_frame_limiter_spin",
        "ef3cda228ddde3c4",
        locators::locate_frame_limiter_spin,
    ),
    (
        "locate_compact_region_and_arena",
        "a5aa65c589eced15",
        locators::locate_compact_region_and_arena,
    ),
    (
        "_locate_frame_limiter_target",
        "5fe6218cff8cb1b6",
        locators::locate_frame_limiter_target,
    ),
    (
        "_locate_frame_update_step",
        "b8a2f0bf794d1808",
        locators::locate_frame_update_step,
    ),
    (
        "_locate_native_interval",
        "5b1699333f751503",
        locators::locate_native_interval,
    ),
    (
        "_locate_table_readers",
        "397e22d3d426faf4",
        locators::locate_table_readers,
    ),
    (
        "_locate_rate_startup",
        "627443840eb676d8",
        locators::locate_rate_startup,
    ),
    (
        "_locate_pose_manager_locks",
        "a18f442abfa0b284",
        locators::locate_pose_manager_locks,
    ),
    (
        "_locate_nu_allocator_region",
        "70a998f3e89c83bc",
        locators::locate_nu_allocator_region,
    ),
    (
        "_locate_physx_completion_release",
        "423922b733e77bf5",
        locators::locate_physx_completion_release,
    ),
    (
        "_locate_strikers_60hz",
        "18be6b5557f1bf25",
        locators::locate_strikers_60hz,
    ),
    (
        "_locate_peace_walker_60_fps",
        "0705f599ffb1e177",
        locators::locate_peace_walker_60_fps,
    ),
    (
        "_locate_gmalloc_setup",
        "dd4516d2cd84e42f",
        locators::locate_gmalloc_setup,
    ),
    (
        "_locate_task_ring_barriers",
        "88b3db36f2a5f84a",
        locators::locate_task_ring_barriers,
    ),
    (
        "_locate_default_frame_lock",
        "88652c26bff76741",
        locators::locate_default_frame_lock,
    ),
    (
        "_locate_lunar_control_buffer",
        "33eb2b2339ac371a",
        locators::locate_lunar_control_buffer,
    ),
    (
        "_locate_za_60fps",
        "7f8d50750d37c6a6",
        locators::locate_za_60fps,
    ),
    (
        "_locate_movie_pictures",
        "28bfabfaf8ef0953",
        locators::locate_movie_pictures,
    ),
    (
        "_locate_movie_cap",
        "46b31fec197554e1",
        locators::locate_movie_cap,
    ),
    (
        "_locate_movie_frame",
        "0600739bc3a8716e",
        locators::locate_movie_frame,
    ),
    (
        "_locate_physx_dispatchers",
        "03bf7a44a7634f3f",
        locators::locate_physx_dispatchers,
    ),
    (
        "_locate_frostbite_2g_arenas",
        "0100c56010fd8000",
        locators::locate_frostbite_2g_arenas,
    ),
];

/// `check(module, start)` of a MATCH_CUTS function: refuses the function (a `MatchError`) when data its cuts assume differs
pub type CheckFn = fn(&mut Image, i64) -> Res<()>;

/// The ported checks: (name, sha256 of the Python function's source (16 hex digits, `tools/gen_patch_tables.py`), port). A rule whose check is not here with
/// its digest does not match, so a changed check in the engine stops its patch until the port is redone.
pub static CHECKS: &[(&str, &str, CheckFn)] = &[
    (
        "check_redengine_va_reserve",
        "4c4a389ea225c119",
        check_redengine_va_reserve,
    ),
    (
        "check_lets_go_period_table",
        "c9e9161e7b711f51",
        check_lets_go_period_table,
    ),
    ("check_elapsed_step", "b7424e6f7270c367", check_elapsed_step),
    (
        "check_refresh_reader",
        "dc04f4f90eee99d8",
        check_refresh_reader,
    ),
    (
        "check_sword_shield_period_table",
        "468fcc53598a62ea",
        check_sword_shield_period_table,
    ),
    (
        "check_frame_rates(mode_load=19600)",
        "fc20acc5edbc1aa2",
        check_frame_rates_4c90,
    ),
    (
        "check_frame_rates(mode_load=19616)",
        "c66121d6d189719f",
        check_frame_rates_4ca0,
    ),
];

fn word_at(img: &[u8], off: i64) -> Res<u32> {
    usize::try_from(off)
        .ok()
        .and_then(|o| img.get(o..o.checked_add(4)?))
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| MatchError(format!("cannot read the word at {off:#x}")))
}

/// `loader_census.adrp`: (rd, page)
fn adrp_of(w: u32, pc: i64) -> Option<(u32, i64)> {
    if w & 0x9f000000 != 0x90000000 {
        return None;
    }
    let mut imm = (((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) as i64) << 12;
    if imm & (1 << 32) != 0 {
        imm -= 1 << 33;
    }
    Some((w & 31, (pc & !0xfff) + imm))
}

/// `loader_census.ldr64`: (rt, rn, byte offset)
fn ldr64_of(w: u32) -> Option<(u32, u32, i64)> {
    (w & 0xffc00000 == 0xf9400000)
        .then(|| (w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) * 8) as i64))
}

/// `engine_patches.check_redengine_va_reserve`: the bl at +0x14 goes to a standard PLT stub whose GOT slot's JMPREL entry names
/// `nn::os::AllocateAddressRegion(uintptr_t*, size_t)`. (The Python's reads raise `struct.error` / `ValueError` on a damaged module, which stops the whole
/// run; here they refuse the rule.)
fn check_redengine_va_reserve(module: &mut Image, start: i64) -> Res<()> {
    let img = module.image;
    let call_pc = start + 0x14;
    let w = word_at(img, call_pc)?;
    if w & 0xfc000000 != 0x94000000 {
        return Err(MatchError(
            "virtual-address initializer does not call at +0x14".into(),
        ));
    }
    let plt = call_pc + signed((w & 0x3ffffff) as i64, 26) * 4;
    if !(0 <= plt && plt <= module.text_end - 16) {
        return Err(MatchError(
            "virtual-address initializer call target is outside text".into(),
        ));
    }
    let (w0, w1, w3) = (
        word_at(img, plt)?,
        word_at(img, plt + 4)?,
        word_at(img, plt + 12)?,
    );
    let (page, load) = (adrp_of(w0, plt), ldr64_of(w1));
    let (Some(page), Some(load)) = (page, load) else {
        return Err(MatchError(
            "virtual-address initializer does not target a standard PLT stub".into(),
        ));
    };
    if page.0 != 16 || (load.0, load.1) != (17, 16) || w3 != 0xd61f0220 {
        return Err(MatchError(
            "virtual-address initializer does not target a standard PLT stub".into(),
        ));
    }
    let got = page.1 + load.2;
    let mod0 = word_at(img, 4)? as i64;
    if img.get(mod0 as usize..mod0 as usize + 4) != Some(b"MOD0") {
        return Err(MatchError("missing MOD0 header".into()));
    }
    let dynp = mod0 + word_at(img, mod0 + 4)? as i32 as i64;
    let rd64 = |off: i64| -> Res<u64> {
        usize::try_from(off)
            .ok()
            .and_then(|o| img.get(o..o.checked_add(8)?))
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .ok_or_else(|| MatchError(format!("cannot read the dynamic table at {off:#x}")))
    };
    let mut tags: HashMap<i64, u64> = HashMap::new();
    for k in 0..4096 {
        let t = rd64(dynp + k * 16)? as i64;
        let v = rd64(dynp + k * 16 + 8)?;
        if t == 0 {
            break;
        }
        tags.entry(t).or_insert(v);
    }
    if ![2, 5, 6, 23].iter().all(|t| tags.contains_key(t)) {
        return Err(MatchError("missing dynamic relocation tables".into()));
    }
    let (symtab, strtab, jmprel, pltrelsz) = (
        tags[&6] as i64,
        tags[&5] as i64,
        tags[&23] as i64,
        tags[&2] as i64,
    );
    let mut off = jmprel;
    while off < jmprel + pltrelsz {
        let (r_off, r_info) = (rd64(off)? as i64, rd64(off + 8)?);
        rd64(off + 16)?;
        if r_off == got {
            let name_off = word_at(img, symtab + (r_info >> 32) as i64 * 24)? as i64;
            let from = (strtab + name_off) as usize;
            let end = img
                .get(from..)
                .and_then(|t| t.iter().position(|&b| b == 0))
                .ok_or_else(|| MatchError("unterminated symbol name".into()))?;
            // decode('latin1'): one char per byte
            let sym: String = img[from..from + end].iter().map(|&b| b as char).collect();
            if sym != "_ZN2nn2os21AllocateAddressRegionEPmm" {
                return Err(MatchError(format!(
                    "virtual-address initializer calls {sym}, not nn::os::AllocateAddressRegion"
                )));
            }
            return Ok(());
        }
        off += 24;
    }
    Err(MatchError(
        "virtual-address initializer PLT slot has no JMPREL entry".into(),
    ))
}

/// `engine_patches.check_lets_go_period_table`: the relocated table behind the constructor's ADRP/LDR at +0xc0 starts with the periods 16,666,667 and
/// 33,333,334 ns (the fingerprint normalizes its address across builds). A module whose relocations cannot be read refuses the rule (the Python raises there).
fn check_lets_go_period_table(module: &mut Image, start: i64) -> Res<()> {
    let (page_word, load_word) = (
        word_at(module.image, start + 0xc0)?,
        word_at(module.image, start + 0xc4)?,
    );
    let page = adrp_of(page_word, start + 0xc0);
    let load = ldr64_of(load_word);
    let (Some(page), Some(load)) = (page, load) else {
        return Err(MatchError(
            "the frame-period table load does not match".into(),
        ));
    };
    if page.0 != load.1 {
        return Err(MatchError(
            "the frame-period table load does not match".into(),
        ));
    }
    let got = crate::fde::try_got_values(module.image).map_err(MatchError)?;
    let table = got.get(page.1 + load.2);
    let mut periods = 16_666_667u64.to_le_bytes().to_vec();
    periods.extend(33_333_334u64.to_le_bytes());
    let ok = table.is_some_and(|t| {
        t >= module.text_end
            && module.image.get(t as usize..t as usize + periods.len()) == Some(&periods[..])
    });
    if !ok {
        return Err(MatchError(
            "the first two frame periods are not 16,666,667 and 33,333,334 ns".into(),
        ));
    }
    Ok(())
}

/// `010036E00FB20000` (The Great Ace Attorney Chronicles): confirm the frame limiter's elapsed step function exists.
fn check_elapsed_step(module: &mut Image, _start: i64) -> Res<()> {
    module.locate(
        0x494,
        &["c329ad55be9be1f6e9341da0e49079012394f2c0cf3297e3610b9940ea88ce57"],
    )?;
    Ok(())
}

/// `0100544020572000` (Atelier Yumia): confirm the neighboring refresh-rate reader precedes the interval reader.
fn check_refresh_reader(module: &mut Image, start: i64) -> Res<()> {
    const REFRESH_READER: [u8; 12] = [
        0x08, 0x80, 0x42, 0xb9, 0x28, 0x00, 0x00, 0xb9, 0xc0, 0x03, 0x5f, 0xd6,
    ];
    let ok = usize::try_from(start).ok().and_then(|s| {
        s.checked_sub(REFRESH_READER.len())
            .and_then(|lo| module.image.get(lo..s))
    }) == Some(&REFRESH_READER[..]);
    if !ok {
        return Err(MatchError(
            "expected the native refresh-rate reader before the interval reader".into(),
        ));
    }
    Ok(())
}

/// `engine_patches.check_sword_shield_period_table` (Pokémon Sword & Shield): verify the scheduler vtable, setter, store,
/// and the 16,666,667 / 33,333,334 ns period table.
fn check_sword_shield_period_table(module: &mut Image, start: i64) -> Res<()> {
    let image = module.image;
    let pointers = crate::fde::try_got_values(image).map_err(MatchError)?;
    let relocated_load = |pc: i64, register: u32| -> Res<i64> {
        let (page_word, load_word) = (word_at(image, pc)?, word_at(image, pc + 4)?);
        let (Some(page), Some(load)) = (adrp_of(page_word, pc), ldr64_of(load_word)) else {
            return Ok(0);
        };
        if page.0 != register || (load.0, load.1) != (register, register) {
            return Ok(0);
        }
        Ok(pointers.get(page.1 + load.2).unwrap_or(0))
    };
    let vtable = relocated_load(start + 0x140, 9)?;
    let setter = pointers.get(vtable + 0x18).unwrap_or(0);
    let store = pointers.get(vtable + 0x20).unwrap_or(0);
    const SETTER_BYTES: [u8; 16] = [
        0x02, 0xd9, 0x62, 0xf8, 0x08, 0x00, 0x40, 0xf9, 0x03, 0x09, 0x40, 0xf9, 0x60, 0x00, 0x1f,
        0xd6,
    ];
    const STORE_BYTES: [u8; 12] = [
        0x08, 0xd0, 0x21, 0x8b, 0x02, 0x09, 0x00, 0xf9, 0xc0, 0x03, 0x5f, 0xd6,
    ];
    let img_len = image.len() as i64;
    if !(module.text_end <= vtable && vtable <= img_len - 0x28)
        || !(0 < setter && setter <= module.text_end - 24)
        || !(0 < store && store <= module.text_end - 12)
        || image.get((setter + 8) as usize..(setter + 24) as usize) != Some(&SETTER_BYTES[..])
        || image.get(store as usize..(store + 12) as usize) != Some(&STORE_BYTES[..])
    {
        return Err(MatchError(
            "the scheduler period setter or its store does not match".into(),
        ));
    }
    let table = relocated_load(setter, 8)?;
    let mut periods = 16_666_667u64.to_le_bytes().to_vec();
    periods.extend(33_333_334u64.to_le_bytes());
    let ok = table >= module.text_end
        && usize::try_from(table)
            .ok()
            .and_then(|t| image.get(t..t.checked_add(periods.len())?))
            == Some(&periods[..]);
    if !ok {
        return Err(MatchError(
            "the first two scheduler periods are not 16,666,667 and 33,333,334 ns".into(),
        ));
    }
    Ok(())
}

/// `0100C2A01A730000` (`partial(check_frame_rates, mode_load=...)`): confirm the relocated frame-rate table holds 30 and 60.
fn check_frame_rates_at(module: &Image, start: i64, mode_load: i64) -> Res<()> {
    let table_page = start + mode_load - 8;
    let (page_word, low_word) = (
        word_at(module.image, table_page)?,
        word_at(module.image, table_page + 4)?,
    );
    let Some((_, page)) = adrp_of(page_word, table_page) else {
        return Err(MatchError(
            "the native frame-rate table does not contain 30 and 60".into(),
        ));
    };
    let table = page + ((low_word >> 10) & 0xfff) as i64;
    const RATES: [u8; 8] = [0x1e, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x00];
    let ok = table >= module.text_end
        && usize::try_from(table)
            .ok()
            .and_then(|t| module.image.get(t..t.checked_add(8)?))
            == Some(&RATES[..]);
    if !ok {
        return Err(MatchError(
            "the native frame-rate table does not contain 30 and 60".into(),
        ));
    }
    Ok(())
}

fn check_frame_rates_4c90(module: &mut Image, start: i64) -> Res<()> {
    check_frame_rates_at(module, start, 0x4c90)
}

fn check_frame_rates_4ca0(module: &mut Image, start: i64) -> Res<()> {
    check_frame_rates_at(module, start, 0x4ca0)
}

/// `engine_patches.find_sora_allocator_multiplier` (used by `01001E9023920000` and `01002C9022770000`):
/// locate the SORA allocator's 10.0x reservation multiplier before `nn::os::AllocateAddressRegion`
/// and lower it to 2.75x (`alias_only`).
fn find_sora_allocator_multiplier(fn_: &Function) -> Res<Vec<RawCut>> {
    if fn_.calls.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 AllocateAddressRegion call in initializer, got {}",
            fn_.calls.len()
        )));
    }
    let call_off = fn_.calls[0];
    if call_off < 0 || call_off % 4 != 0 || (call_off / 4) as usize >= fn_.words.len() {
        return Err(MatchError(
            "AllocateAddressRegion call offset out of range".into(),
        ));
    }
    let call_idx = (call_off / 4) as usize;
    let ins = fn_.decoded()?;
    let targets = fn_.branch_targets();

    fn base_reg(name: &str) -> String {
        match name {
            "fp" | "x29" | "w29" => "x29".to_string(),
            "lr" | "x30" | "w30" => "x30".to_string(),
            _ => {
                if let Some(tail) = name.strip_prefix(['w', 'x'])
                    && !tail.is_empty()
                    && tail.bytes().all(|c| c.is_ascii_digit())
                {
                    return format!("x{tail}");
                }
                if let Some(tail) = name.strip_prefix(['b', 'h', 's', 'd', 'q', 'v'])
                    && !tail.is_empty()
                    && tail.bytes().all(|c| c.is_ascii_digit())
                {
                    return format!("v{tail}");
                }
                name.to_string()
            }
        }
    }

    fn reg_num(op: &cs::Ins, idx: usize, prefix: &str) -> Option<u32> {
        let o = op.ops.get(idx)?;
        if o.ty != cs::OP_REG {
            return None;
        }
        let name = cs::reg_name(o.reg);
        let tail = name.strip_prefix(prefix)?;
        if !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_digit()) {
            tail.parse::<u32>().ok()
        } else {
            None
        }
    }

    fn last_write(ins: &[cs::Ins], reg: &str, before: usize, start: usize) -> Option<usize> {
        let want = base_reg(reg);
        for i in (start..before).rev() {
            let writes: &[u16] = ins[i].regs.as_ref().map(|r| &r.1[..]).unwrap_or(&[]);
            if writes.iter().any(|&r| base_reg(cs::reg_name(r)) == want) {
                return Some(i);
            }
        }
        None
    }

    fn is_sp_restore(op: &cs::Ins) -> bool {
        if !matches!(op.mn(), "ldr" | "ldp") {
            return false;
        }
        op.ops
            .last()
            .is_some_and(|mem| mem.ty == cs::OP_MEM && cs::reg_name(mem.base) == "sp")
    }

    let mut blk_start = call_idx;
    while blk_start > call_idx.saturating_sub(16) {
        if targets.contains(&(fn_.start + 4 * blk_start as i64)) {
            break;
        }
        let prev = &ins[blk_start - 1];
        let mn = prev.mn();
        if mn.starts_with('b') || mn.starts_with("cb") || mn.starts_with("tb") || mn == "ret" {
            break;
        }
        blk_start -= 1;
    }

    // arg0: &out_base on stack (add x0, sp, #imm)
    let x0_idx = last_write(&ins, "x0", call_idx, blk_start);
    let Some(x0_idx) = x0_idx else {
        return Err(MatchError(
            "AllocateAddressRegion arg0 is not a stack slot address".into(),
        ));
    };
    let x0_op = &ins[x0_idx];
    if x0_op.mn() != "add"
        || x0_op.ops.len() != 3
        || reg_num(x0_op, 0, "x") != Some(0)
        || x0_op.ops[1].ty != cs::OP_REG
        || cs::reg_name(x0_op.ops[1].reg) != "sp"
        || x0_op.ops[2].ty != cs::OP_IMM
    {
        return Err(MatchError(
            "AllocateAddressRegion arg0 is not a stack slot address".into(),
        ));
    }
    let out_slot = x0_op.ops[2].imm;

    // arg1: mov x1, xSize (callee-saved x19..x28)
    let x1_idx = last_write(&ins, "x1", call_idx, blk_start);
    let Some(x1_idx) = x1_idx else {
        return Err(MatchError(
            "AllocateAddressRegion arg1 is not mov x1, xSize".into(),
        ));
    };
    if ins[x1_idx].mn() != "mov" || reg_num(&ins[x1_idx], 0, "x") != Some(1) {
        return Err(MatchError(
            "AllocateAddressRegion arg1 is not mov x1, xSize".into(),
        ));
    }
    let Some(size_reg) = reg_num(&ins[x1_idx], 1, "x") else {
        return Err(MatchError(
            "AllocateAddressRegion size is not held in a callee-saved register".into(),
        ));
    };
    if !(19..=28).contains(&size_reg) {
        return Err(MatchError(
            "AllocateAddressRegion size is not held in a callee-saved register".into(),
        ));
    }
    let size_base = format!("x{size_reg}");
    if last_write(&ins, &size_base, call_idx, x1_idx + 1).is_some() {
        return Err(MatchError(
            "reservation size register overwritten before AllocateAddressRegion".into(),
        ));
    }

    // xSize = xTmp & ~0x1fffff (2 MiB alignment)
    let Some(align_idx) = last_write(&ins, &size_base, x1_idx, blk_start) else {
        return Err(MatchError(
            "reservation size is not aligned to 2 MiB".into(),
        ));
    };
    let align_op = &ins[align_idx];
    if align_op.mn() != "and"
        || align_op.ops.len() != 3
        || reg_num(align_op, 0, "x") != Some(size_reg)
        || align_op.ops[2].ty != cs::OP_IMM
        || (align_op.ops[2].imm as u64) != 0xffff_ffff_ffe0_0000
    {
        return Err(MatchError(
            "reservation size is not aligned to 2 MiB".into(),
        ));
    }
    let Some(tmp_reg) = reg_num(align_op, 1, "x") else {
        return Err(MatchError(
            "unexpected source register for 2 MiB alignment".into(),
        ));
    };

    // xTmp = xCvt + xMask, with wMask = 0x1fffff
    let tmp_name = format!("x{tmp_reg}");
    let Some(add_idx) = last_write(&ins, &tmp_name, align_idx, blk_start) else {
        return Err(MatchError("2 MiB round-up add not found".into()));
    };
    let add_op = &ins[add_idx];
    if add_op.mn() != "add"
        || add_op.ops.len() != 3
        || reg_num(add_op, 0, "x") != Some(tmp_reg)
        || add_op.ops[2].shift_value != 0
        || add_op.ops[2].ext() != 0
    {
        return Err(MatchError("2 MiB round-up add not found".into()));
    }
    let (Some(lhs), Some(rhs)) = (reg_num(add_op, 1, "x"), reg_num(add_op, 2, "x")) else {
        return Err(MatchError(
            "2 MiB round-up add operands are not registers".into(),
        ));
    };

    let mut cvt_idx = None;
    for (a, b) in [(lhs, rhs), (rhs, lhs)] {
        let ia = last_write(&ins, &format!("x{a}"), add_idx, blk_start);
        let ib = last_write(&ins, &format!("x{b}"), add_idx, blk_start);
        if let (Some(ia), Some(ib)) = (ia, ib)
            && ins[ia].mn() == "fcvtzu"
            && reg_num(&ins[ia], 0, "x") == Some(a)
            && ins[ib].mn() == "mov"
            && reg_num(&ins[ib], 0, "w") == Some(b)
            && ins[ib]
                .ops
                .get(1)
                .is_some_and(|o| o.ty == cs::OP_IMM && o.imm == 0x1fffff)
        {
            cvt_idx = Some(ia);
            break;
        }
    }
    let Some(cvt_idx) = cvt_idx else {
        return Err(MatchError(
            "expected fcvtzu + 0x1fffff round-up before 2 MiB alignment".into(),
        ));
    };

    let Some(prod_fp) = reg_num(&ins[cvt_idx], 1, "d") else {
        return Err(MatchError("fcvtzu input is not a double register".into()));
    };

    // dProd = dCap * dMul, with fmov dMul, #10.0 and ucvtf dCap, xCap
    let Some(fmul_idx) = last_write(&ins, &format!("d{prod_fp}"), cvt_idx, blk_start) else {
        return Err(MatchError("expected fmul feeding fcvtzu".into()));
    };
    let fmul_op = &ins[fmul_idx];
    if fmul_op.mn() != "fmul" || reg_num(fmul_op, 0, "d") != Some(prod_fp) {
        return Err(MatchError("expected fmul feeding fcvtzu".into()));
    }
    let (Some(fa), Some(fb)) = (reg_num(fmul_op, 1, "d"), reg_num(fmul_op, 2, "d")) else {
        return Err(MatchError("fmul operands are not double registers".into()));
    };

    let mut found_fmov_ucvtf = None;
    for (ma, ca) in [(fa, fb), (fb, fa)] {
        let im = last_write(&ins, &format!("d{ma}"), fmul_idx, blk_start);
        let ic = last_write(&ins, &format!("d{ca}"), fmul_idx, blk_start);
        if let (Some(im), Some(ic)) = (im, ic)
            && (fn_.words[im] & 0xffff_ffe0) == 0x1e64_9000
            && (fn_.words[im] & 31) == ma
            && ins[ic].mn() == "ucvtf"
            && reg_num(&ins[ic], 0, "d") == Some(ca)
        {
            found_fmov_ucvtf = Some((im, ic));
            break;
        }
    }
    let Some((fmov_idx, ucvtf_idx)) = found_fmov_ucvtf else {
        return Err(MatchError(
            "expected fmov d*, #10.0 and ucvtf d*, xCap feeding fmul".into(),
        ));
    };
    let fmov_count = (blk_start..call_idx)
        .filter(|&i| (fn_.words[i] & 0xffff_ffe0) == 0x1e64_9000)
        .count();
    if fmov_count != 1 {
        return Err(MatchError(
            "multiple fmov d*, #10.0 instructions in pre-call block".into(),
        ));
    }

    let Some(cap_reg) = reg_num(&ins[ucvtf_idx], 1, "x") else {
        return Err(MatchError(
            "allocator capacity is not in a distinct callee-saved register".into(),
        ));
    };
    if !(19..=28).contains(&cap_reg) || cap_reg == size_reg {
        return Err(MatchError(
            "allocator capacity is not in a distinct callee-saved register".into(),
        ));
    }
    let cap_base = format!("x{cap_reg}");
    let Some(cap_align) = last_write(&ins, &cap_base, ucvtf_idx, blk_start) else {
        return Err(MatchError(
            "allocator capacity is not 64 KiB aligned before ucvtf".into(),
        ));
    };
    let cap_op = &ins[cap_align];
    if cap_op.mn() != "and"
        || cap_op.ops.len() != 3
        || reg_num(cap_op, 0, "x") != Some(cap_reg)
        || reg_num(cap_op, 1, "x") != Some(cap_reg)
        || cap_op.ops[2].ty != cs::OP_IMM
        || (cap_op.ops[2].imm as u64) != 0xffff_ffff_ffff_0000
    {
        return Err(MatchError(
            "allocator capacity is not 64 KiB aligned before ucvtf".into(),
        ));
    }
    if last_write(&ins, &cap_base, call_idx, cap_align + 1).is_some() {
        return Err(MatchError(
            "allocator capacity register modified before AllocateAddressRegion".into(),
        ));
    }

    // Post-call check: cbz w0, ok; ok loads out_base from [sp, #out_slot]; xSize is only read by one
    // `sub x2, xSize, xCap` feeding a call.
    if call_idx + 1 >= ins.len() {
        return Err(MatchError(
            "expected cbz w0 after AllocateAddressRegion".into(),
        ));
    }
    let cbz_op = &ins[call_idx + 1];
    if cbz_op.mn() != "cbz"
        || reg_num(cbz_op, 0, "w") != Some(0)
        || cbz_op.ops.len() != 2
        || cbz_op.ops[1].ty != cs::OP_IMM
    {
        return Err(MatchError(
            "expected cbz w0 after AllocateAddressRegion".into(),
        ));
    }
    let ok_addr = cbz_op.ops[1].imm;
    if !(fn_.start + 4 * (call_idx as i64 + 1) < ok_addr && ok_addr < fn_.end)
        || (ok_addr - fn_.start) % 4 != 0
    {
        return Err(MatchError(
            "cbz w0 success target is outside the function".into(),
        ));
    }
    let ok_idx = ((ok_addr - fn_.start) / 4) as usize;
    let ok_op = &ins[ok_idx];
    if ok_op.mn() != "ldr"
        || ok_op.ops.len() != 2
        || reg_num(ok_op, 0, "x").is_none()
        || ok_op.ops[1].ty != cs::OP_MEM
        || cs::reg_name(ok_op.ops[1].base) != "sp"
        || ok_op.ops[1].disp as i64 != out_slot
    {
        return Err(MatchError(
            "AllocateAddressRegion success path does not load returned base from stack slot".into(),
        ));
    }

    let mut sub_idx = None;
    for (i, op) in ins.iter().enumerate().skip(call_idx + 1) {
        let (reads, writes): (&[u16], &[u16]) = op
            .regs
            .as_ref()
            .map(|r| (&r.0[..], &r.1[..]))
            .unwrap_or((&[], &[]));
        let reads_size = reads
            .iter()
            .any(|&r| base_reg(cs::reg_name(r)) == size_base);
        let writes_size = writes
            .iter()
            .any(|&r| base_reg(cs::reg_name(r)) == size_base);
        if writes_size && !is_sp_restore(op) {
            return Err(MatchError(format!(
                "unexpected write to {size_base} at +{:#x}",
                i * 4
            )));
        }
        if reads_size {
            if sub_idx.is_some()
                || i <= ok_idx
                || op.mn() != "sub"
                || op.ops.len() != 3
                || reg_num(op, 0, "x") != Some(2)
                || reg_num(op, 1, "x") != Some(size_reg)
                || reg_num(op, 2, "x") != Some(cap_reg)
                || op.ops[2].shift_value != 0
                || op.ops[2].ext() != 0
            {
                return Err(MatchError(format!(
                    "unexpected use of {size_base} at +{:#x}",
                    i * 4
                )));
            }
            sub_idx = Some(i);
        }
    }
    let Some(sub_idx) = sub_idx else {
        return Err(MatchError(format!(
            "tail range sub x2, {size_base}, {cap_base} not found after AllocateAddressRegion"
        )));
    };
    for (i, op) in ins.iter().enumerate().take(sub_idx).skip(ok_idx) {
        let writes: &[u16] = op.regs.as_ref().map(|r| &r.1[..]).unwrap_or(&[]);
        if writes
            .iter()
            .any(|&r| base_reg(cs::reg_name(r)) == cap_base)
        {
            return Err(MatchError(format!(
                "capacity register {cap_base} overwritten before tail range calculation at +{:#x}",
                i * 4
            )));
        }
    }
    let mut fed_call = false;
    for op in ins
        .iter()
        .take((sub_idx + 7).min(ins.len()))
        .skip(sub_idx + 1)
    {
        let mn = op.mn();
        if mn == "bl" {
            fed_call = true;
            break;
        }
        if mn.starts_with('b') || mn.starts_with("cb") || mn.starts_with("tb") || mn == "ret" {
            break;
        }
        let writes: &[u16] = op.regs.as_ref().map(|r| &r.1[..]).unwrap_or(&[]);
        if writes.iter().any(|&r| base_reg(cs::reg_name(r)) == "x2") {
            break;
        }
    }
    if !fed_call {
        return Err(MatchError(
            "tail range size in x2 does not feed a direct call".into(),
        ));
    }

    let old_word = fn_.words[fmov_idx];
    let rd = old_word & 31;
    let new_word = 0x1e60_d000 | rd; // fmov d<rd>, #2.75
    Ok(vec![(
        (fmov_idx * 4) as i64,
        hex(&old_word.to_le_bytes()),
        hex(&new_word.to_le_bytes()),
        format!("SORA allocator: fmov d{rd},#10.0 → fmov d{rd},#2.75"),
    )])
}

/// `0100BDE00862A000/patches.py:find_half_rate_check`: locate the Adventure map half-rate render-skip check
/// in Mario Tennis Aces's frame scheduler (`fps_60`).
fn find_half_rate_check(fn_: &Function) -> Res<Vec<RawCut>> {
    fn rel_target(word: u32, off: i64) -> Option<i64> {
        if word & 0xfc00_0000 == 0x1400_0000 {
            return Some(off + signed((word & 0x3ffffff) as i64, 26) * 4);
        }
        if word & 0x7e00_0000 == 0x3400_0000 {
            return Some(off + signed(((word >> 5) & 0x7ffff) as i64, 19) * 4);
        }
        if word & 0x7e00_0000 == 0x3600_0000 {
            return Some(off + signed(((word >> 5) & 0x3fff) as i64, 14) * 4);
        }
        None
    }

    fn got_slot(words: &[u32], base: i64, off: i64, reg: u32) -> Option<i64> {
        if off < 0 || off % 4 != 0 {
            return None;
        }
        let i = (off / 4) as usize;
        if i + 1 >= words.len() {
            return None;
        }
        let page = adrp_of(words[i], base + off)?;
        let load = ldr64_of(words[i + 1])?;
        if page.0 != reg || load.0 != reg || load.1 != reg {
            return None;
        }
        Some(page.1 + load.2)
    }

    if fn_.calls.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 GetCurrentFocusState call, found {}",
            fn_.calls.len()
        )));
    }
    let call_off = fn_.calls[0];
    let words = &fn_.words;
    let size = (words.len() * 4) as i64;
    let word = |off: i64| -> Option<u32> {
        if off < 0 || off % 4 != 0 {
            return None;
        }
        words.get((off / 4) as usize).copied()
    };

    // When focus returns, the check branches back to the half-rate flag load.
    let back_off = call_off + 0x20;
    if call_off < 0 || back_off + 4 > size {
        return Err(MatchError(
            "focus-return branch is past function end".into(),
        ));
    }
    if word(call_off + 4) != Some(0x7100_041f) // cmp w0, #1
        || word(call_off + 8) != Some(0x1a9f_17e8) // cset w8, eq
        || word(call_off + 12) != Some(0x3900_0288)
    // strb w8, [x20]
    {
        return Err(MatchError(
            "unexpected focus-state check after GetCurrentFocusState".into(),
        ));
    }
    let Some(half_off) = word(back_off).and_then(|w| rel_target(w, back_off)) else {
        return Err(MatchError(
            "focus-return branch does not target the half-rate block".into(),
        ));
    };
    if !(0x24 <= half_off && half_off < call_off - 0x28) || half_off % 4 != 0 {
        return Err(MatchError(
            "focus-return branch does not target the half-rate block".into(),
        ));
    }

    // Verify the default 60 fps store, focus branch, half-rate guard and parity toggle.
    let load_off = half_off + 8;
    let Some(cbz_half) = word(half_off + 12) else {
        return Err(MatchError("half-rate control flow does not match".into()));
    };
    let Some(tbnz_skip) = word(half_off + 16) else {
        return Err(MatchError("half-rate control flow does not match".into()));
    };
    let Some(branch_store) = word(half_off + 40) else {
        return Err(MatchError("half-rate control flow does not match".into()));
    };
    let done_off = rel_target(cbz_half, half_off + 12);
    let store_off = rel_target(branch_store, half_off + 40);
    let focus_off = word(half_off - 8).and_then(|w| rel_target(w, half_off - 8));
    let (Some(done_off), Some(store_off), Some(focus_off)) = (done_off, store_off, focus_off)
    else {
        return Err(MatchError("half-rate control flow does not match".into()));
    };
    if store_off != done_off - 4
        || rel_target(tbnz_skip, half_off + 16) != Some(done_off)
        || !(half_off + 44 <= focus_off
            && focus_off < call_off
            && call_off < store_off
            && store_off < size)
    {
        return Err(MatchError("half-rate control flow does not match".into()));
    }

    if word(half_off - 28) != Some(0x3200_03e8) // mov w8, #1
        || word(half_off - 24) != Some(0x3900_0268) // strb w8, [x19]
        || word(half_off - 12) != Some(0x3940_0288) // ldrb w8, [x20]
        || word(half_off - 4) != Some(0x2a1f_03e8) // mov w8, wzr
        || word(load_off) != Some(0x3940_0129) // ldrb w9, [x9]
        || word(half_off + 28) != Some(0xb940_0108) // ldr w8, [x8]
        || word(half_off + 32) != Some(0x2a28_03e8) // mvn w8, w8
        || word(half_off + 36) != Some(0x1200_0108) // and w8, w8, #1
        || word(store_off) != Some(0x3900_0268)
    // strb w8, [x19]
    {
        return Err(MatchError(
            "half-rate instruction sequence does not match".into(),
        ));
    }

    let half_got = got_slot(words, fn_.start, half_off, 9);
    let frame_got_half = got_slot(words, fn_.start, half_off + 20, 8);
    let frame_got_focus = got_slot(words, fn_.start, focus_off, 21);
    if half_got.is_none() || frame_got_half.is_none() || frame_got_half != frame_got_focus {
        return Err(MatchError(
            "half-rate or frame-counter GOT loads do not match".into(),
        ));
    }

    Ok(vec![(
        load_off,
        hex(&0x3940_0129u32.to_le_bytes()), // ldrb w9, [x9]
        hex(&0x2a1f_03e9u32.to_le_bytes()), // mov w9, wzr
        "ignore the Adventure map half-rate flag at 60 fps".to_string(),
    )])
}

/// Unique offset of NUL-terminated ASCII string `text` at or after `text_end` (`engine_patches._find_cstring`).
fn find_cstring(image: &[u8], text_end: i64, text: &[u8]) -> Res<i64> {
    let mut needle = Vec::with_capacity(text.len() + 1);
    needle.extend_from_slice(text);
    needle.push(0);
    let mut hits = Vec::new();
    let start = usize::try_from(text_end)
        .unwrap_or(image.len())
        .min(image.len());
    let mut pos = start;
    while pos + needle.len() <= image.len() {
        let Some(rel) = image[pos..]
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
        else {
            break;
        };
        let idx = pos + rel;
        if idx == start || image[idx - 1] == 0 {
            hits.push(idx as i64);
        }
        pos = idx + 1;
    }
    if hits.len() != 1 {
        let label = String::from_utf8_lossy(text);
        return Err(MatchError(format!(
            "{} '{}' strings (need exactly one)",
            hits.len(),
            label
        )));
    }
    Ok(hits[0])
}

fn bl_target(w: u32, pc: i64) -> Option<i64> {
    if (w & 0xfc00_0000) != 0x9400_0000 {
        return None;
    }
    Some(pc + signed((w & 0x3ffffff) as i64, 26) * 4)
}

fn is_branch_or_ret(w: u32) -> bool {
    if (w & 0x7c00_0000) == 0x1400_0000 {
        return true; // b / bl
    }
    if (w & 0xff00_0010) == 0x5400_0000 {
        return true; // b.cond
    }
    if matches!(w & 0x7e00_0000, 0x3400_0000 | 0x3600_0000) {
        return true; // cbz/cbnz/tbz/tbnz
    }
    if matches!(w, 0xd65f_03c0 | 0xd65f_0bff | 0xd65f_0fff) {
        return true; // ret / retaa / retab
    }
    matches!(w & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000) // br / blr
}

/// `[(start_pc, end_pc), ...]` loading `target_va` via `adrp+add` or `adr` (`engine_patches._find_string_refs`).
fn find_string_refs(
    words: &[u32],
    start_word: usize,
    end_word: usize,
    target_va: i64,
    dst_reg: Option<u32>,
) -> Vec<(i64, i64)> {
    let end_word = end_word.min(words.len());
    let start_word = start_word.min(end_word);
    let page = target_va & !0xfff;
    let lo = (target_va & 0xfff) as u32;
    let mut refs = Vec::new();
    for i in start_word..end_word {
        let w = words[i];
        let pc = (i as i64) * 4;
        if (w & 0x9f00_0000) == 0x1000_0000 {
            // adr xD, imm
            let immlo = (w >> 29) & 3;
            let immhi = (w >> 5) & 0x7ffff;
            let imm = signed(((immhi << 2) | immlo) as i64, 21);
            if pc + imm == target_va && dst_reg.is_none_or(|d| (w & 31) == d) {
                refs.push((pc, pc));
            }
            continue;
        }
        let Some((rd, p)) = adrp_of(w, pc) else {
            continue;
        };
        if p != page {
            continue;
        }
        for (j, &u) in words
            .iter()
            .enumerate()
            .take((i + 9).min(end_word))
            .skip(i + 1)
        {
            if (u & 0xffc0_0000) == 0x9100_0000
                && ((u >> 5) & 31) == rd
                && ((u >> 10) & 0xfff) == lo
                && dst_reg.is_none_or(|d| (u & 31) == d)
            {
                refs.push((pc, (j as i64) * 4));
                break;
            }
            if is_branch_or_ret(u) {
                break;
            }
            if adrp_of(u, (j as i64) * 4).is_some() && (u & 31) == rd {
                break;
            }
        }
    }
    refs
}

fn text_words_vec(image: &[u8], text_end: i64) -> Vec<u32> {
    let lim = (text_end.min(image.len() as i64).max(0) / 4 * 4) as usize;
    image[..lim]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// `sdk_patches._locate_placement`: SDK 7–11 `AllocateAddressRegion` hole-search loop (bottom-up hole packing
/// without 4 KB guards, marked `alias_only` so 64 GB Mac hosts restore Nintendo's original bytes).
pub(crate) fn _locate_placement(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    const PLACEMENT: &str =
        "AllocateAddressRegion: the lowest hole that fits, with no guard between regions";
    const PLACE_LOOP: [u8; 160] = [
        0xeb, 0x03, 0x00, 0xaa, 0xe8, 0x03, 0x09, 0xaa, 0x69, 0x01, 0x40, 0xf9, 0x2b, 0x21, 0x00,
        0x91, 0xa9, 0xff, 0xff, 0xb5, 0x49, 0x2d, 0x40, 0xb2, 0xea, 0x03, 0x0a, 0xcb, 0xeb, 0xcf,
        0x74, 0xb2, 0x0d, 0x01, 0x40, 0xf9, 0x4d, 0x02, 0x00, 0xb4, 0xec, 0x03, 0x0d, 0xaa, 0xad,
        0x05, 0x40, 0xf9, 0xcd, 0xff, 0xff, 0xb5, 0x8d, 0x39, 0x42, 0xa9, 0x08, 0x11, 0x40, 0xf9,
        0xcd, 0x01, 0x0d, 0x8b, 0x08, 0x05, 0x40, 0xd1, 0x6e, 0x01, 0x0d, 0xcb, 0x2d, 0x01, 0x0d,
        0x8b, 0xce, 0x01, 0x08, 0x8b, 0xad, 0x01, 0x0a, 0x8a, 0xdf, 0x01, 0x14, 0xeb, 0xae, 0x01,
        0x14, 0x8b, 0xc2, 0x21, 0x48, 0xfa, 0xe8, 0x03, 0x0c, 0xaa, 0xe8, 0xfd, 0xff, 0x54, 0x13,
        0x00, 0x00, 0x14, 0x0c, 0x09, 0x40, 0xf9, 0x8c, 0x01, 0x00, 0xb4, 0x8d, 0x05, 0x40, 0xf9,
        0xbf, 0x01, 0x08, 0xeb, 0xc0, 0xfd, 0xff, 0x54, 0xed, 0x03, 0x08, 0xaa, 0x8e, 0x01, 0x40,
        0xf9, 0xbf, 0x01, 0x0e, 0xeb, 0x41, 0xfd, 0xff, 0x54, 0x8e, 0x09, 0x40, 0xf9, 0xed, 0x03,
        0x0c, 0xaa, 0xec, 0x03, 0x0e, 0xaa, 0x4e, 0xff, 0xff, 0xb5,
    ];
    const PLACE_EXIT: [u8; 8] = [0xe1, 0x03, 0x15, 0xaa, 0xad, 0x52, 0x02, 0xa9];
    const PLACE_CUTS: &[(i64, &str, &str, &str)] = &[
        (
            0x0c,
            "2b210091",
            "eb0309aa",
            "AllocateAddressRegion: start at the lowest region, add x11,x9,#8 → mov x11,x9",
        ),
        (
            0x14,
            "492d40b2",
            "490500d1",
            "AllocateAddressRegion: no 4 KB guard before a region, orr x9,x10,#0xfff → sub x9,x10,#1",
        ),
        (
            0x1c,
            "ebcf74b2",
            "0b0080d2",
            "AllocateAddressRegion: no guard in the size of a hole, mov x11,#-0x1000 → mov x11,#0",
        ),
        (
            0x20,
            "0d0140f9",
            "0d0540f9",
            "AllocateAddressRegion: the next region, not the one before, ldr x13,[x8] → ldr x13,[x8,#8]",
        ),
        (
            0x2c,
            "ad0540f9",
            "ad0140f9",
            "AllocateAddressRegion: its leftmost child, ldr x13,[x13,#8] → ldr x13,[x13]",
        ),
        (
            0x34,
            "8d3942a9",
            "0d3942a9",
            "AllocateAddressRegion: the hole starts after this region, ldp x13,x14,[x12,#0x20] → ldp x13,x14,[x8,#0x20]",
        ),
        (
            0x38,
            "081140f9",
            "881140f9",
            "AllocateAddressRegion: and ends at the next one, ldr x8,[x8,#0x20] → ldr x8,[x12,#0x20]",
        ),
        (
            0x40,
            "080540d1",
            "1f2003d5",
            "AllocateAddressRegion: no 4 KB guard after a region, sub x8,x8,#0x1000 → nop",
        ),
        (
            0x74,
            "8d0540f9",
            "8d0140f9",
            "AllocateAddressRegion: climb from a left child, ldr x13,[x12,#8] → ldr x13,[x12]",
        ),
        (
            0x84,
            "8e0140f9",
            "8e0540f9",
            "AllocateAddressRegion: climb past right children, ldr x14,[x12] → ldr x14,[x12,#8]",
        ),
    ];

    let img = module.image;
    let mut hits: Vec<(i64, i64)> = Vec::new();
    for (&s, &e) in &module.functions {
        let len = e - s;
        if !(200..=600).contains(&len) || e > module.text_end {
            continue;
        }
        let su = s as usize;
        let eu = e as usize;
        if let Some(rel) = memchr::memmem::find(&img[su..eu], &PLACE_LOOP) {
            let at = s + rel as i64;
            let atu = at as usize;
            if at + 0xc0 <= e
                && img[atu + 0xb4..atu + 0xbc] == PLACE_EXIT
                && (rd32(img, atu + 0xbc) & 0xfc000000) == 0x94000000
            {
                hits.push((s, at - s));
            }
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "{PLACEMENT}: expected 1 match, got {}",
            hits.len()
        )));
    }
    let (s, base) = hits[0];
    let cuts = PLACE_CUTS
        .iter()
        .map(|&(off, old, new, why)| (base + off, old.into(), new.into(), why.into()))
        .collect();
    Ok(vec![(s, cuts)])
}

/// `engine_patches.locate_monolith_region_lock`: enable the recursive mutex on Monolith's Switch 1
/// `ml::Memory::Region` heaps (`and w3, w3, #1` → `mov w3, #1`).
fn locate_monolith_region_lock(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let (img, text_end) = (module.image, module.text_end);
    let data_va = find_cstring(img, text_end, b"CloudData")?;
    let top_va = find_cstring(img, text_end, b"CloudTop")?;
    let work_va = find_cstring(img, text_end, b"CloudWork")?;

    let words = text_words_vec(img, text_end);
    let data_refs = find_string_refs(&words, 0, words.len(), data_va, Some(2));
    if data_refs.len() != 1 {
        return Err(MatchError(format!(
            "{} x2 references to CloudData (need exactly one)",
            data_refs.len()
        )));
    }
    let (data_adrp, data_add) = data_refs[0];
    let owners: Vec<(i64, i64)> = module
        .function_list
        .iter()
        .copied()
        .filter(|&(s, e)| s <= data_adrp && data_add < e)
        .collect();
    if owners.len() != 1 {
        return Err(MatchError(format!(
            "{} unwind functions own CloudData reference at {data_adrp:#x}",
            owners.len()
        )));
    }
    let (start, end) = owners[0];

    let top_refs = find_string_refs(
        &words,
        (start / 4) as usize,
        (end / 4) as usize,
        top_va,
        Some(2),
    );
    let work_refs = find_string_refs(
        &words,
        (start / 4) as usize,
        (end / 4) as usize,
        work_va,
        Some(2),
    );
    if top_refs.len() != 1 || work_refs.len() != 1 {
        return Err(MatchError(format!(
            "expected unique CloudTop/CloudWork refs in {start:#x} (got {}/{})",
            top_refs.len(),
            work_refs.len()
        )));
    }
    if !(top_refs[0].1 < data_adrp && data_add < work_refs[0].0) {
        return Err(MatchError(format!(
            "CloudTop/CloudData/CloudWork order mismatch in {start:#x}"
        )));
    }

    let next_bl_after = |add_pc: i64| -> Res<(i64, i64)> {
        let limit = (add_pc + 68).min(end);
        let mut pc = add_pc + 4;
        while pc < limit {
            let Some(&w) = words.get((pc / 4) as usize) else {
                break;
            };
            if let Some(target) = bl_target(w, pc) {
                return Ok((pc, target));
            }
            if (w & 0xfc00_0000) == 0x1400_0000
                || (w & 0xff00_0010) == 0x5400_0000
                || matches!(w & 0x7e00_0000, 0x3400_0000 | 0x3600_0000)
                || w == 0xd65f_03c0
            {
                break;
            }
            pc += 4;
        }
        Err(MatchError(format!(
            "no straight-line bl after string load at {add_pc:#x}"
        )))
    };

    let (_, top_callee) = next_bl_after(top_refs[0].1)?;
    let (_, wrap) = next_bl_after(data_add)?;
    let (_, work_callee) = next_bl_after(work_refs[0].1)?;
    if !(top_callee == wrap && wrap == work_callee) {
        return Err(MatchError(format!(
            "CloudTop/CloudData/CloudWork call different functions ({top_callee:#x}, {wrap:#x}, {work_callee:#x})"
        )));
    }
    let Some(&wrap_end) = module.functions.get(&wrap) else {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} has no unwind entry"
        )));
    };
    let wrap_size = wrap_end - wrap;
    if !(0x20..=0x80).contains(&wrap_size) {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} has unexpected size {wrap_size:#x}"
        )));
    }
    let wrap_start_w = (wrap / 4) as usize;
    let wrap_end_w = (wrap_end / 4) as usize;
    if wrap_end_w > words.len() {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} is truncated"
        )));
    }
    let wrap_words = &words[wrap_start_w..wrap_end_w];
    let and_pcs: Vec<i64> = wrap_words
        .iter()
        .enumerate()
        .filter_map(|(k, &w)| (w == 0x1200_0063).then_some(wrap + (k as i64) * 4))
        .collect();
    if and_pcs.len() != 1 {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} has {} `and w3, w3, #1` instructions (need 1)",
            and_pcs.len()
        )));
    }
    if !wrap_words
        .iter()
        .any(|&w| matches!(w, 0x3200_03e4 | 0x5280_0024))
    {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} does not set w4=#1"
        )));
    }
    if !wrap_words
        .iter()
        .any(|&w| matches!(w, 0x321c_03e5 | 0x5280_0205))
    {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} does not set w5=#0x10"
        )));
    }
    let wrap_bls: Vec<(i64, i64)> = wrap_words
        .iter()
        .enumerate()
        .filter_map(|(k, &w)| {
            let pc = wrap + (k as i64) * 4;
            bl_target(w, pc).map(|t| (pc, t))
        })
        .collect();
    if wrap_bls.len() != 1 || !module.functions.contains_key(&wrap_bls[0].1) {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} does not call a single unwind function"
        )));
    }
    let (and_pc, bl_pc) = (and_pcs[0], wrap_bls[0].0);
    if and_pc >= bl_pc {
        return Err(MatchError(format!(
            "Region::create wrapper `and w3, w3, #1` at {and_pc:#x} is not before bl at {bl_pc:#x}"
        )));
    }

    // Confirm no branch or later write to w3/x3 occurs between `and w3, w3, #1` and `bl`.
    let between = img
        .get((and_pc + 4) as usize..bl_pc as usize)
        .ok_or_else(|| MatchError(format!("Region::create wrapper at {wrap:#x} is truncated")))?;
    let ins = cs::disasm(between, and_pc + 4);
    if ins.len() * 4 != between.len() {
        return Err(MatchError(format!(
            "undecodable instruction in Region::create wrapper at {wrap:#x}"
        )));
    }
    for op in &ins {
        let mn = op.mn();
        if matches!(
            mn,
            "b" | "bl" | "br" | "blr" | "ret" | "cbz" | "cbnz" | "tbz" | "tbnz"
        ) || mn.starts_with("b.")
        {
            return Err(MatchError(format!(
                "branch {mn} inside Region::create wrapper at {:#x}",
                op.address
            )));
        }
        let writes: &[u16] = op.regs.as_ref().map(|r| &r.1[..]).unwrap_or(&[]);
        if writes
            .iter()
            .any(|&r| matches!(cs::reg_name(r), "x3" | "w3"))
        {
            return Err(MatchError(format!(
                "w3 overwritten at {:#x} before Region::create bl",
                op.address
            )));
        }
    }

    Ok(vec![(
        wrap,
        vec![(
            and_pc - wrap,
            "63000012".to_string(), // and w3, w3, #1
            "23008052".to_string(), // mov w3, #1
            "Monolith ml::Memory::Region: enable recursive mutex (and w3, w3, #1 → mov w3, #1) for concurrent DevFileThread loads"
                .to_string(),
        )],
    )])
}

/// `engine_patches._find_monolith_region_flag_cut`: locate the unique
/// `tst w*, #1; mov wF, #0x38; mov wT, #0x3a; ... csel; ... ldr/and #~2/orr/str [x*, #0xc8]` site.
fn find_monolith_region_flag_cut(
    module: &Image,
    words: &[u32],
    start: i64,
    label: &str,
) -> Res<(i64, i64, u32)> {
    let end = module.functions[&start];
    let img = module.image;
    let targets = module.function(start, Vec::new()).branch_targets();
    let mut matches: Vec<(i64, i64, u32)> = Vec::new();

    fn touches_reg(regs: &[u16], num: u32) -> bool {
        let w = format!("w{num}");
        let x = format!("x{num}");
        regs.iter().any(|&r| {
            let n = cs::reg_name(r);
            n == w || n == x
        })
    }

    fn writes_flags(op: &cs::Ins, writes: &[u16]) -> bool {
        writes.iter().any(|&r| cs::reg_name(r) == "nzcv")
            || matches!(
                op.mn(),
                "cmp"
                    | "cmn"
                    | "tst"
                    | "fcmp"
                    | "fcmpe"
                    | "ccmp"
                    | "ccmn"
                    | "msr"
                    | "adds"
                    | "subs"
                    | "ands"
                    | "bics"
                    | "adcs"
                    | "sbcs"
            )
    }

    let mut pc_38 = start;
    while pc_38 < end {
        let Some(&w_38) = words.get((pc_38 / 4) as usize) else {
            break;
        };
        if (w_38 & 0xffff_ffe0) != 0x5280_0700 {
            // mov wD, #0x38
            pc_38 += 4;
            continue;
        }
        let r_false = w_38 & 31;

        // Find the immediately preceding straight-line bl (region slot allocator).
        let mut slot_bl: Option<(i64, i64)> = None;
        let back_lim = start.max(pc_38 - 44);
        let mut back = pc_38 - 4;
        while back >= back_lim {
            let Some(&bw) = words.get((back / 4) as usize) else {
                break;
            };
            if let Some(target) = bl_target(bw, back) {
                slot_bl = Some((back, target));
                break;
            }
            if is_branch_or_ret(bw) {
                break;
            }
            back -= 4;
        }
        let Some((slot_bl_pc, slot_alloc)) = slot_bl else {
            pc_38 += 4;
            continue;
        };
        if !module.functions.contains_key(&slot_alloc) {
            pc_38 += 4;
            continue;
        }

        // Collect the straight-line block after bl slot_alloc (up to 24 instructions).
        let blk_start = slot_bl_pc + 4;
        let mut blk_end = end.min(blk_start + 96);
        let mut cur = blk_start;
        while cur < blk_end {
            let Some(&cw) = words.get((cur / 4) as usize) else {
                blk_end = cur;
                break;
            };
            if is_branch_or_ret(cw) {
                blk_end = cur;
                break;
            }
            cur += 4;
        }
        if pc_38 >= blk_end {
            pc_38 += 4;
            continue;
        }

        let blk_start_w = (blk_start / 4) as usize;
        let blk_end_w = (blk_end / 4) as usize;
        if blk_end_w > words.len() {
            pc_38 += 4;
            continue;
        }
        let blk_words = &words[blk_start_w..blk_end_w];
        let blk_pc = |k: usize| blk_start + (k as i64) * 4;

        let tst_pcs: Vec<i64> = blk_words
            .iter()
            .enumerate()
            .filter_map(|(k, &w)| ((w & 0xffff_fc1f) == 0x7200_001f).then_some(blk_pc(k)))
            .collect();
        let t3a_hits: Vec<(i64, u32)> = blk_words
            .iter()
            .enumerate()
            .filter_map(|(k, &w)| ((w & 0xffff_ffe0) == 0x5280_0740).then_some((blk_pc(k), w & 31)))
            .collect();
        if tst_pcs.len() != 1 || t3a_hits.len() != 1 {
            pc_38 += 4;
            continue;
        }
        let tst_pc = tst_pcs[0];
        let (pc_3a, r_true) = t3a_hits[0];
        if r_true == r_false {
            pc_38 += 4;
            continue;
        }

        let after_all = tst_pc.max(pc_38).max(pc_3a);
        let mut csel_hit = None;
        for (k, &w) in blk_words.iter().enumerate() {
            let p = blk_pc(k);
            if p <= after_all || (w & 0xffe0_0c00) != 0x1a80_0000 {
                continue;
            }
            let (rm, cond, rn, rd) = ((w >> 16) & 31, (w >> 12) & 15, (w >> 5) & 31, w & 31);
            if (cond == 1 && rn == r_true && rm == r_false)
                || (cond == 0 && rn == r_false && rm == r_true)
            {
                csel_hit = Some((p, rd));
                break;
            }
        }
        let Some((csel_pc, r_out)) = csel_hit else {
            pc_38 += 4;
            continue;
        };

        // Locate ldr w*, [xS, #0xc8]; ... and w*, w*, #~2; ... orr w*, w*, w_out; ... str w*, [xS, #0xc8].
        let mut flag_tail = None;
        for (idx, &w) in blk_words.iter().enumerate() {
            let p = blk_pc(idx);
            if p <= csel_pc || (w & 0xffff_fc00) != 0xb940_c800 {
                continue;
            }
            let (r_slot, r_ldr) = ((w >> 5) & 31, w & 31);
            let (mut and_hit, mut orr_hit, mut str_hit) = (None, None, None);
            for (k2, &w2) in blk_words.iter().enumerate().skip(idx + 1) {
                let p2 = blk_pc(k2);
                match (and_hit, orr_hit) {
                    (None, _) => {
                        if (w2 & 0xffff_fc00) == 0x121e_7800 && ((w2 >> 5) & 31) == r_ldr {
                            and_hit = Some((p2, w2 & 31));
                        }
                    }
                    (Some((_, a_reg)), None) => {
                        let (rn, rm) = ((w2 >> 5) & 31, (w2 >> 16) & 31);
                        if (w2 & 0xffe0_fc00) == 0x2a00_0000
                            && ((rn == a_reg && rm == r_out) || (rn == r_out && rm == a_reg))
                        {
                            orr_hit = Some((p2, w2 & 31));
                        }
                    }
                    (Some(_), Some((_, o_reg))) => {
                        if (w2 & 0xffff_fc00) == 0xb900_c800
                            && ((w2 >> 5) & 31) == r_slot
                            && (w2 & 31) == o_reg
                        {
                            str_hit = Some(p2);
                            break;
                        }
                    }
                }
            }
            if let (Some((and_pc, r_and)), Some((orr_pc, r_orr)), Some(str_pc)) =
                (and_hit, orr_hit, str_hit)
            {
                flag_tail = Some((p, r_slot, r_ldr, and_pc, r_and, orr_pc, r_orr, str_pc));
                break;
            }
        }
        let Some((ldr_pc, r_slot, r_ldr, and_pc, r_and, orr_pc, r_orr, str_pc)) = flag_tail else {
            pc_38 += 4;
            continue;
        };

        let mut interior_target = false;
        let mut tpc = blk_start + 4;
        while tpc <= str_pc {
            if targets.contains(&tpc) {
                interior_target = true;
                break;
            }
            tpc += 4;
        }
        if interior_target {
            pc_38 += 4;
            continue;
        }

        // Disassemble blk_start..str_pc+4 and check dataflow / flag preservation.
        let Some(raw) = img.get(blk_start as usize..(str_pc + 4) as usize) else {
            pc_38 += 4;
            continue;
        };
        let ins = cs::disasm(raw, blk_start);
        if ins.len() * 4 != raw.len() {
            pc_38 += 4;
            continue;
        }
        let mut ok = true;
        for op in &ins {
            let addr = op.address;
            let (reads, writes): (&[u16], &[u16]) = op
                .regs
                .as_ref()
                .map(|r| (&r.0[..], &r.1[..]))
                .unwrap_or((&[], &[]));
            if tst_pc < addr && addr < csel_pc && writes_flags(op, writes) {
                ok = false;
                break;
            }
            if pc_38 < addr
                && addr < csel_pc
                && (touches_reg(reads, r_false) || touches_reg(writes, r_false))
            {
                ok = false;
                break;
            }
            if pc_3a < addr && addr < csel_pc && touches_reg(writes, r_true) {
                ok = false;
                break;
            }
            if csel_pc < addr && addr < orr_pc && touches_reg(writes, r_out) {
                ok = false;
                break;
            }
            if ldr_pc < addr && addr < str_pc && touches_reg(writes, r_slot) {
                ok = false;
                break;
            }
            if ldr_pc < addr && addr < and_pc && touches_reg(writes, r_ldr) {
                ok = false;
                break;
            }
            if and_pc < addr && addr < orr_pc && touches_reg(writes, r_and) {
                ok = false;
                break;
            }
            if orr_pc < addr && addr < str_pc && touches_reg(writes, r_orr) {
                ok = false;
                break;
            }
        }
        if !ok {
            pc_38 += 4;
            continue;
        }

        if r_out != r_false {
            // Ensure r_false is dead after csel (written before any read in straight-line code).
            let mut dead = false;
            let mut check_pc = csel_pc + 4;
            while check_pc < blk_end {
                let Some(slice) = img.get(check_pc as usize..(check_pc + 4) as usize) else {
                    break;
                };
                let op_list = cs::disasm(slice, check_pc);
                if op_list.len() != 1 {
                    break;
                }
                let (reads, writes): (&[u16], &[u16]) = op_list[0]
                    .regs
                    .as_ref()
                    .map(|r| (&r.0[..], &r.1[..]))
                    .unwrap_or((&[], &[]));
                if touches_reg(reads, r_false) {
                    break;
                }
                if touches_reg(writes, r_false) {
                    dead = true;
                    break;
                }
                check_pc += 4;
            }
            if !dead {
                pc_38 += 4;
                continue;
            }
        }

        matches.push((slot_alloc, pc_38, r_false));
        pc_38 += 4;
    }

    if matches.len() != 1 {
        return Err(MatchError(format!(
            "{label} at {start:#x}: {} verified region-flag sequences (need 1)",
            matches.len()
        )));
    }
    Ok(matches[0])
}

/// `engine_patches.locate_monolith_region_lock_s2`: enable the recursive mutex on Monolith's Switch 2 /
/// stripped-name `ml::Memory::Region` heaps (`mov w*, #0x38` → `mov w*, #0x3a` in both `Region::create_impl`
/// and `Region::register` atomically).
fn locate_monolith_region_lock_s2(module: &mut Image) -> Res<Vec<(i64, Vec<RawCut>)>> {
    let (img, text_end) = (module.image, module.text_end);
    let shd_va = find_cstring(img, text_end, b"/monolib/shader/cloud/shd_cloud.wishp")?;

    let words = text_words_vec(img, text_end);
    let shd_refs = find_string_refs(&words, 0, words.len(), shd_va, None);
    if shd_refs.len() != 1 {
        return Err(MatchError(format!(
            "{} references to shd_cloud.wishp (need exactly one)",
            shd_refs.len()
        )));
    }
    let (ref_lo, ref_hi) = shd_refs[0];
    let holder_owners: Vec<(i64, i64)> = module
        .function_list
        .iter()
        .copied()
        .filter(|&(s, e)| s <= ref_lo && ref_hi < e)
        .collect();
    if holder_owners.len() != 1 {
        return Err(MatchError(format!(
            "{} unwind functions own shd_cloud.wishp reference at {ref_lo:#x}",
            holder_owners.len()
        )));
    }
    let holder_start = holder_owners[0].0;

    // CloudSystem::CloudSystem is the sole direct caller of CloudShaderHolder.
    let holder_callers: Vec<i64> = words
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| {
            let pc = (i as i64) * 4;
            (bl_target(w, pc) == Some(holder_start)).then_some(pc)
        })
        .collect();
    if holder_callers.len() != 1 {
        return Err(MatchError(format!(
            "{} direct callers of CloudShaderHolder at {holder_start:#x} (need 1)",
            holder_callers.len()
        )));
    }
    let holder_call_pc = holder_callers[0];
    let cloud_owners: Vec<(i64, i64)> = module
        .function_list
        .iter()
        .copied()
        .filter(|&(s, e)| s <= holder_call_pc && holder_call_pc < e)
        .collect();
    if cloud_owners.len() != 1 {
        return Err(MatchError(format!(
            "{} unwind functions own CloudShaderHolder call at {holder_call_pc:#x}",
            cloud_owners.len()
        )));
    }
    let cloud_start = cloud_owners[0].0;

    // CloudSystem creates CloudTop, CloudData, and CloudWork via three consecutive Region::create calls.
    let mut prior_bls = Vec::new();
    let mut pc = cloud_start;
    while pc < holder_call_pc {
        if let Some(&w) = words.get((pc / 4) as usize)
            && let Some(t) = bl_target(w, pc)
        {
            prior_bls.push(t);
        }
        pc += 4;
    }
    let mut triples: BTreeSet<i64> = BTreeSet::new();
    for win in prior_bls.windows(3) {
        if win[0] == win[1] && win[1] == win[2] {
            triples.insert(win[0]);
        }
    }
    if triples.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 callee called 3 times consecutively in CloudSystem at {cloud_start:#x} (got {})",
            triples.len()
        )));
    }
    let wrap = *triples.iter().next().unwrap();
    let Some(&wrap_end) = module.functions.get(&wrap) else {
        return Err(MatchError(format!(
            "Region::create wrapper at {wrap:#x} has no unwind entry"
        )));
    };

    // Strictly disjoint from the Switch 1 wrapper (0x20..=0x80): Switch 2 branches between w4=#3 and w4=#1.
    let wrap_size = wrap_end - wrap;
    if !(0x80 < wrap_size && wrap_size <= 0x180) {
        return Err(MatchError(format!(
            "Switch 2 Region::create wrapper at {wrap:#x} has unexpected size {wrap_size:#x}"
        )));
    }
    let wrap_start_w = (wrap / 4) as usize;
    let wrap_end_w = (wrap_end / 4) as usize;
    if wrap_end_w > words.len() {
        return Err(MatchError(format!(
            "Switch 2 Region::create wrapper at {wrap:#x} is truncated"
        )));
    }
    let wrap_words = &words[wrap_start_w..wrap_end_w];
    if !wrap_words
        .iter()
        .any(|&w| matches!(w, 0x5280_0064 | 0x3200_07e4))
    {
        return Err(MatchError(format!(
            "Switch 2 Region::create wrapper at {wrap:#x} does not set w4=#3"
        )));
    }
    if !wrap_words
        .iter()
        .any(|&w| matches!(w, 0x5280_0024 | 0x3200_03e4))
    {
        return Err(MatchError(format!(
            "Switch 2 Region::create wrapper at {wrap:#x} does not set w4=#1"
        )));
    }
    if !wrap_words
        .iter()
        .any(|&w| matches!(w, 0x321c_03e5 | 0x5280_0205))
    {
        return Err(MatchError(format!(
            "Switch 2 Region::create wrapper at {wrap:#x} does not set w5=#0x10"
        )));
    }
    let wrap_bls: Vec<i64> = wrap_words
        .iter()
        .enumerate()
        .filter_map(|(k, &w)| bl_target(w, wrap + (k as i64) * 4))
        .collect();
    if wrap_bls.len() != 1 || !module.functions.contains_key(&wrap_bls[0]) {
        return Err(MatchError(format!(
            "Switch 2 Region::create wrapper at {wrap:#x} does not call a single unwind function"
        )));
    }
    let impl_fn = wrap_bls[0];

    // Region::create_impl delegates non-virtual subregions to Region::register with `and w3, w*, #1`.
    let impl_end = module.functions[&impl_fn];
    let mut reg_targets: BTreeSet<i64> = BTreeSet::new();
    let mut pc = impl_fn;
    while pc < impl_end {
        let Some(&w) = words.get((pc / 4) as usize) else {
            break;
        };
        if (w & 0xffff_fc1f) != 0x1200_0003 {
            pc += 4;
            continue;
        }
        let nxt_lim = (pc + 36).min(impl_end);
        let mut nxt = pc + 4;
        while nxt < nxt_lim {
            let Some(&nw) = words.get((nxt / 4) as usize) else {
                break;
            };
            if let Some(target) = bl_target(nw, nxt) {
                if module.functions.contains_key(&target) && target != impl_fn {
                    reg_targets.insert(target);
                }
                break;
            }
            if is_branch_or_ret(nw) {
                break;
            }
            nxt += 4;
        }
        pc += 4;
    }
    if reg_targets.len() != 1 {
        return Err(MatchError(format!(
            "Region::create_impl at {impl_fn:#x}: {} Region::register callees after `and w3, w*, #1` (need 1)",
            reg_targets.len()
        )));
    }
    let reg_fn = *reg_targets.iter().next().unwrap();

    let (impl_alloc, impl_pc, impl_rd) =
        find_monolith_region_flag_cut(module, &words, impl_fn, "Region::create_impl")?;
    let (reg_alloc, reg_pc, reg_rd) =
        find_monolith_region_flag_cut(module, &words, reg_fn, "Region::register")?;
    if impl_alloc != reg_alloc {
        return Err(MatchError(format!(
            "Region::create_impl ({impl_alloc:#x}) and Region::register ({reg_alloc:#x}) use different slot allocators"
        )));
    }

    let cut_for = |fn_start: i64, cut_pc: i64, rd: u32, fn_label: &str| -> (i64, Vec<RawCut>) {
        let old_hex = hex(&(0x5280_0700u32 | rd).to_le_bytes());
        let new_hex = hex(&(0x5280_0740u32 | rd).to_le_bytes());
        (
            fn_start,
            vec![(
                cut_pc - fn_start,
                old_hex,
                new_hex,
                format!(
                    "Monolith ml::Memory::{fn_label}: enable recursive mutex (mov w{rd}, #0x38 → #0x3a)"
                ),
            )],
        )
    };

    Ok(vec![
        cut_for(impl_fn, impl_pc, impl_rd, "Region::create_impl"),
        cut_for(reg_fn, reg_pc, reg_rd, "Region::register"),
    ])
}

/// A function an anchored MATCH_FRAME_STEP rule located, for its `find` (`nso_match.Function`): start and end (module offsets), `calls` (offsets in it of its calls
/// to the anchor), `words` (its instruction words) and the module's text words, with checks that read the code (`uses`, `branch_targets`). They fail with a
/// `MatchError` on code they cannot read
pub struct Function<'a> {
    pub start: i64,
    pub end: i64,
    pub calls: Vec<i64>,
    pub words: Vec<u32>,
    /// the module's text, up to the last whole word (`text`)
    text: &'a [u8],
}

impl<'a> Image<'a> {
    /// `Function(module, start, calls)`
    pub fn function(&self, start: i64, calls: Vec<i64>) -> Function<'a> {
        let end = self.functions[&start];
        let words = self.image[start as usize..end as usize]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let lim = (self.text_end.min(self.image.len() as i64) / 4 * 4) as usize;
        Function {
            start,
            end,
            calls,
            words,
            text: &self.image[..lim],
        }
    }
}

impl Function<'_> {
    /// `Function._decoded`: decode every word of the function (mapping `TRAP_WORD` to `BRK`).
    pub fn decoded(&self) -> Res<Vec<cs::Ins>> {
        let code: Vec<u8> = self
            .words
            .iter()
            .flat_map(|&w| (if w == TRAP_WORD { BRK } else { w }).to_le_bytes())
            .collect();
        let ins = cs::disasm(&code, self.start);
        if ins.len() != self.words.len() {
            return Err(MatchError(format!(
                "undecodable function at {:#x}",
                self.start
            )));
        }
        Ok(ins)
    }

    /// the module's text words (`text`)
    pub fn text_words(&self) -> impl Iterator<Item = u32> + '_ {
        self.text
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
    }

    /// The registers of `regs` (x16, v16, ...: w and x name one, b / h / s / d / q / v one) any instruction of the function reads or writes
    pub fn uses(&self, regs: &[&str]) -> Res<std::collections::BTreeSet<String>> {
        fn base(r: &str) -> String {
            if r.is_empty() {
                return String::new();
            }
            let (head, tail) = r.split_at(1);
            if !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_digit()) {
                match head {
                    "w" => return format!("x{tail}"),
                    "b" | "h" | "s" | "d" | "q" | "v" => return format!("v{tail}"),
                    _ => {}
                }
            }
            r.to_string()
        }
        let code: Vec<u8> = self
            .words
            .iter()
            .flat_map(|&w| (if w == TRAP_WORD { BRK } else { w }).to_le_bytes())
            .collect();
        let ins = cs::disasm(&code, self.start);
        if ins.len() != self.words.len() {
            return Err(MatchError(format!(
                "undecodable function at {:#x}",
                self.start
            )));
        }
        let mut got = std::collections::BTreeSet::new();
        for op in &ins {
            let Some((read, written)) = &op.regs else {
                return Err(MatchError(format!(
                    "cannot read the registers of {} at {:#x}",
                    op.mn(),
                    op.address
                )));
            };
            for &r in read.iter().chain(written) {
                let b = base(cs::reg_name(r));
                if regs.contains(&b.as_str()) {
                    got.insert(b);
                }
            }
        }
        Ok(got)
    }

    /// The module offsets inside the function that a direct branch in it goes to
    pub fn branch_targets(&self) -> std::collections::BTreeSet<i64> {
        let mut out = std::collections::BTreeSet::new();
        for (i, &w) in self.words.iter().enumerate() {
            if let Some((_, delta)) = relative(w) {
                let t = self.start + 4 * i as i64 + delta;
                if self.start <= t && t < self.end {
                    out.insert(t);
                }
            }
        }
        out
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// Python's `repr()` of a str (quote choice and escapes)
pub fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut o = String::new();
    o.push(q);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c == q => {
                o.push('\\');
                o.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                o.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => o.push(c),
        }
    }
    o.push(q);
    o
}

/// One outcome row of `resolve` (for `<name>.match.tsv`): (patch name, cut offsets or None, why / which implementation)
pub type Outcome = (String, Option<Vec<i64>>, String);

/// An [`Image`] built on first use and shared by several [`resolve_in`] calls over the same image bytes. Everything an
/// `Image` keeps besides the bytes (function bounds, bodies, fingerprints, import slots) is a function of those bytes,
/// and the borrow keeps them unchanged while it lives, so a later call gets exactly what a fresh `Image` would give it,
/// without decoding the functions an earlier call fingerprinted again.
pub struct LazyImage<'a> {
    image: &'a [u8],
    text_end: i64,
    built: Option<Result<Image<'a>, MatchError>>,
}

impl<'a> LazyImage<'a> {
    pub fn new(image: &'a [u8], text_end: i64) -> LazyImage<'a> {
        LazyImage {
            image,
            text_end,
            built: None,
        }
    }
    fn get(&mut self) -> Result<&mut Image<'a>, &MatchError> {
        let (image, text_end) = (self.image, self.text_end);
        self.built
            .get_or_insert_with(|| Image::new(image, text_end))
            .as_mut()
            .map_err(|e| &*e)
    }
}

/// Verified cuts without mutating the image; refuse missing/ambiguous rules. `report` receives the log lines.
/// `red == false` logs a patch that does not apply as a plain line (SDK-wide patches, which a module may not need).
/// `alias_only` receives the offsets of the cuts of matched rules with `alias_only` set.
pub fn resolve(
    image: &[u8],
    text_end: i64,
    rules: &[Rule],
    report: &mut dyn FnMut(String),
    outcomes: Option<&mut Vec<Outcome>>,
    red: bool,
    alias_only: Option<&mut Vec<i64>>,
) -> Res<Vec<(i64, String, String, String)>> {
    resolve_in(
        &mut LazyImage::new(image, text_end),
        rules,
        report,
        outcomes,
        red,
        alias_only,
        None,
    )
}

/// [`resolve`] on a shared [`LazyImage`] (built at the first call with rules; a damaged image gives every call the same
/// refusal it would give alone)
#[allow(clippy::too_many_arguments)]
pub fn resolve_in(
    shared: &mut LazyImage,
    rules: &[Rule],
    report: &mut dyn FnMut(String),
    outcomes: Option<&mut Vec<Outcome>>,
    red: bool,
    mut alias_only: Option<&mut Vec<i64>>,
    mut fps_60: Option<&mut Vec<i64>>,
) -> Res<Vec<(i64, String, String, String)>> {
    if rules.is_empty() {
        return Ok(vec![]);
    }
    let mut local = Vec::new();
    let outcomes = outcomes.unwrap_or(&mut local);
    // rules with the same name are one patch's reviewed implementations: exactly one of them must match
    let mut groups: Vec<(&str, Vec<&Rule>)> = Vec::new();
    for r in rules {
        match groups.iter_mut().find(|(n, _)| *n == r.name) {
            Some((_, v)) => v.push(r),
            None => groups.push((r.name, vec![r])),
        }
    }
    fn missed(
        report: &mut dyn FnMut(String),
        red: bool,
        name: &str,
        why: &str,
        outcomes: &mut Vec<Outcome>,
    ) {
        report(format!(
            "{}function patch {} skipped: {}",
            if red { "[RED] " } else { "" },
            py_repr(name),
            why
        ));
        outcomes.push((name.to_string(), None, why.to_string()));
    }
    let module = match shared.get() {
        Ok(m) => m,
        Err(e) => {
            for (name, _) in &groups {
                missed(report, red, name, &e.0, outcomes);
            }
            return Ok(vec![]);
        }
    };
    let mut cuts = Vec::new();
    for (name, alternatives) in &groups {
        let (mut found, mut misses) = (Vec::new(), Vec::new());
        for (i, rule) in alternatives.iter().enumerate() {
            match module.match_patch(rule) {
                Ok(g) => found.push((i + 1, rule.alias_only, rule.fps_60, g)),
                Err(e) => misses.push(e.0),
            }
        }
        if found.len() != 1 {
            let why = if !found.is_empty() {
                format!("{} implementations match (need exactly one)", found.len())
            } else {
                misses.join("; ")
            };
            missed(report, red, name, &why, outcomes);
            continue;
        }
        let (i, alias, is_fps60, got) = found.pop().unwrap();
        if alias && let Some(a) = alias_only.as_deref_mut() {
            for c in &got {
                if !a.contains(&c.0) {
                    a.push(c.0);
                }
            }
        }
        if is_fps60 && let Some(f) = fps_60.as_deref_mut() {
            for c in &got {
                if !f.contains(&c.0) {
                    f.push(c.0);
                }
            }
        }
        let offs: Vec<String> = got.iter().map(|c| format!("{:#x}", c.0)).collect();
        let mut line = format!(
            "function patch {}: matched at {}",
            py_repr(name),
            offs.join(", ")
        );
        if alternatives.len() > 1 {
            line.push_str(&format!(" (implementation {i} of {})", alternatives.len()));
        }
        report(line);
        outcomes.push((
            name.to_string(),
            Some(got.iter().map(|c| c.0).collect()),
            format!("implementation {i} of {}", alternatives.len()),
        ));
        cuts.extend(got);
    }
    let mut occupied: Vec<(i64, i64)> = Vec::new();
    for (off, old, _, _) in &cuts {
        let span = (*off, *off + (old.len() / 2) as i64);
        if occupied.iter().any(|&(a, b)| span.0 < b && a < span.1) {
            return Err(MatchError("function patches overlap".into()));
        }
        occupied.push(span);
    }
    Ok(cuts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 0x200-byte image with a MOD0 at 0x10, its dynamic section at 0x10 + `mod_rel`, DT_JMPREL = `j` (two
    /// R_AARCH64_JUMP_SLOT entries at 0x100: slot 0x1000 -> symbol 1 "foo", slot 0x1008 -> symbol `sym2`), DT_PLTRELSZ =
    /// `sz`, DT_SYMTAB 0x140, DT_STRTAB 0x180. The same builder, run through the shipped engine's `_import_slots`
    /// (extracted verbatim from `dm/tools/nso_match.py`), gives the maps asserted below.
    fn table(mod_rel: i32, j: u64, sz: u64, sym2: u64) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        let put = |b: &mut Vec<u8>, o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
        put(&mut b, 4, &0x10u32.to_le_bytes());
        put(&mut b, 0x10, b"MOD0");
        put(&mut b, 0x14, &mod_rel.to_le_bytes());
        for (i, (t, v)) in [
            (20i64, 7u64),
            (23, j),
            (2, sz),
            (6, 0x140),
            (5, 0x180),
            (0, 0),
        ]
        .into_iter()
        .enumerate()
        {
            put(&mut b, 0x30 + 16 * i, &t.to_le_bytes());
            put(&mut b, 0x38 + 16 * i, &v.to_le_bytes());
        }
        for (o, slot, sym) in [(0x100, 0x1000u64, 1u64), (0x118, 0x1008, sym2)] {
            put(&mut b, o, &slot.to_le_bytes());
            put(&mut b, o + 8, &((sym << 32) | 1026).to_le_bytes());
        }
        put(&mut b, 0x140 + 24, &1u32.to_le_bytes());
        put(&mut b, 0x140 + 48, &5u32.to_le_bytes());
        put(&mut b, 0x180, b"\0foo\0bar\0");
        b
    }

    fn slots(img: &[u8]) -> Vec<(i64, String)> {
        let mut m = Image {
            image: img,
            text_end: 0,
            function_list: Vec::new(),
            functions: HashMap::new(),
            bodies: HashMap::new(),
            fingerprints: HashMap::new(),
            imports: None,
        };
        let mut v: Vec<(i64, String)> = m
            .import_slots()
            .iter()
            .map(|(k, s)| (*k, s.clone()))
            .collect();
        v.sort();
        v
    }

    /// The damaged tables below each panicked (an out-of-range `rd64`/`rd32`, or `j + sz` overflowing) before the reads
    /// were bounded; the Python gives an empty map for all of them.
    #[test]
    fn a_damaged_dynamic_table_gives_an_empty_import_map_like_the_python() {
        let both = vec![(0x1000, "foo".to_string()), (0x1008, "bar".to_string())];
        assert_eq!(slots(&table(0x20, 0x100, 48, 2)), both, "the honest table");
        // DT_JMPREL 12 bytes before the end: the entry's info word is past it (was: rd64 out of range)
        assert_eq!(slots(&table(0x20, 0x200 - 12, 24, 2)), vec![]);
        // DT_PLTRELSZ = 2^64 - 1: the walk runs off the end (was: `j + sz` overflow, a panic in a debug build)
        assert_eq!(slots(&table(0x20, 0x100, u64::MAX, 2)), vec![]);
        // a symbol index far past the symbol table (was: rd32 out of range)
        assert_eq!(slots(&table(0x20, 0x100, 48, 0xffff_ffff)), vec![]);
        // a MOD0 dynamic offset before the start of the image: struct.unpack_from counts a negative offset from the end,
        // so the Python reads the same table here (was: a negative offset cast to usize, out of range)
        assert_eq!(slots(&table(0x30 - 0x10 - 0x200, 0x100, 48, 2)), both);
        // ... and further back than the image is long: struct.error
        assert_eq!(slots(&table(-0x400, 0x100, 48, 2)), vec![]);
        // DT_JMPREL >= 2^63: the Python raises an uncaught OverflowError (the whole run stops); here the map is empty
        assert_eq!(slots(&table(0x20, 1 << 63, 48, 2)), vec![]);
        // every truncation of the honest table: never a panic
        let honest = table(0x20, 0x100, 48, 2);
        for n in 0..honest.len() {
            let _ = slots(&honest[..n]);
        }
    }

    #[test]
    fn locate_placement_matches_sdk_7_11_loop_and_verifies_exit() {
        let loop_bytes = unhex(
            "eb0300aae80309aa690140f92b210091a9ffffb5492d40b2ea030acbebcf74b2\
             0d0140f94d0200b4ec030daaad0540f9cdffffb58d3942a9081140f9cd010d8b\
             080540d16e010dcb2d010d8bce01088bad010a8adf0114ebae01148bc22148fa\
             e8030caae8fdff54130000140c0940f98c0100b48d0540f9bf0108ebc0fdff54\
             ed0308aa8e0140f9bf010eeb41fdff548e0940f9ed030caaec030eaa4effffb5",
        );
        let exit_bytes = unhex("e10315aaad5202a9");
        let mut img = vec![0u8; 0x300];
        let fn_start = 0x40i64;
        let fn_end = 0x1c0i64; // 0x180 = 384 bytes (in 200..=600)
        let loop_at = 0x80usize;
        img[loop_at..loop_at + loop_bytes.len()].copy_from_slice(&loop_bytes);
        img[loop_at + 0xb4..loop_at + 0xbc].copy_from_slice(&exit_bytes);
        img[loop_at + 0xbc..loop_at + 0xc0].copy_from_slice(&0x9400_0010u32.to_le_bytes()); // bl rb_insert

        let mut functions = HashMap::new();
        functions.insert(fn_start, fn_end);
        let mut m = Image {
            image: &img,
            text_end: 0x300,
            function_list: vec![(fn_start, fn_end)],
            functions,
            bodies: HashMap::new(),
            fingerprints: HashMap::new(),
            imports: None,
        };
        let got = _locate_placement(&mut m).expect("_locate_placement should match");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, fn_start);
        assert_eq!(got[0].1.len(), 10);
        assert_eq!(got[0].1[0].0, (loop_at as i64 - fn_start) + 0x0c);

        // Corrupt the bl at +0xbc -> must reject
        let mut bad_img = img.clone();
        bad_img[loop_at + 0xbc..loop_at + 0xc0].copy_from_slice(&0xD503_201Fu32.to_le_bytes());
        let mut m_bad = Image {
            image: &bad_img,
            text_end: 0x300,
            function_list: vec![(fn_start, fn_end)],
            functions: [(fn_start, fn_end)].into_iter().collect(),
            bodies: HashMap::new(),
            fingerprints: HashMap::new(),
            imports: None,
        };
        assert!(_locate_placement(&mut m_bad).is_err());
    }
}
