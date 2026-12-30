//! Find Monolith's integer frame interval structurally from engine invariants (`monolith_fps.py`).
//!
//! No whole-function hashes, build IDs, or title IDs are used; a missing or ambiguous invariant leaves the engine
//! untouched.

use crate::fde::{Rel, try_got_values};
use crate::matching::{Image, MatchError};
use ibuilder_a64::bits::{adrp_page, rd32};
use ibuilder_a64::cs;
use std::collections::{BTreeSet, HashMap};

const RET: u32 = 0xd65f03c0;
const PERIOD: u32 = 0x3c888889;
const MARGIN: u32 = 0x3f7f3b64;

type Res<T> = Result<T, MatchError>;
fn me<T>(s: &str) -> Res<T> {
    Err(MatchError(s.to_string()))
}

/// loader_census.adrp: (rd, page)
fn adrp(w: u32, pc: i64) -> Option<(u32, i64)> {
    if w & 0x9f000000 != 0x90000000 {
        None
    } else {
        Some((w & 31, adrp_page(w, pc)))
    }
}
/// loader_census.ldr64: (d, n, imm * 8)
fn ldr64(w: u32) -> Option<(u32, u32, i64)> {
    if w & 0xffc00000 == 0xf9400000 {
        Some((w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) * 8) as i64))
    } else {
        None
    }
}

/// Relative-relocation targets loaded through ADRP/LDR in one function.
fn got_refs(module: &Image, start: i64, relocations: &Rel) -> BTreeSet<i64> {
    let mut pages: HashMap<u32, i64> = HashMap::new();
    let mut refs = BTreeSet::new();
    let end = module.functions[&start];
    for ins in cs::disasm(&module.image[start as usize..end as usize], start) {
        let word = ins.word;
        let (page, load) = (adrp(word, ins.address), ldr64(word));
        let mut target = None;
        if let Some(l) = load
            && let Some(p) = pages.get(&l.1)
        {
            target = relocations.get(p + l.2);
        }
        if let Some((_, w)) = &ins.regs {
            for &reg in w {
                let name = cs::reg_name(reg);
                if (name.starts_with('x') || name.starts_with('w'))
                    && name.len() > 1
                    && name[1..].bytes().all(|c| c.is_ascii_digit())
                {
                    pages.remove(&name[1..].parse().unwrap());
                }
            }
        }
        if let Some(p) = page {
            pages.insert(p.0, p.1);
        }
        if let Some(t) = target {
            refs.insert(t);
        }
        match ins.mn() {
            "bl" | "blr" => {
                for r in 0..19 {
                    pages.remove(&r);
                }
            }
            "b" | "br" | "ret" => pages.clear(),
            _ => {}
        }
    }
    refs
}

#[derive(Clone, PartialEq)]
enum Val {
    Page(i64),
    Address(i64),
    Read(i64),
    Input,
}

/// Execute only the setter's address loads, integer load and two stores.
fn setter_fields(module: &Image, start: i64, relocations: &Rel) -> Res<(i64, i64)> {
    let mut values: HashMap<u32, Val> = HashMap::new();
    let mut writes: Vec<(i64, Option<Val>)> = Vec::new();
    let end = module.functions[&start];
    let mut at = start;
    while at < end {
        let word = rd32(module.image, at as usize);
        let here = at;
        at += 4;
        if let Some((d, p)) = adrp(word, here) {
            values.insert(d, Val::Page(p));
            continue;
        }
        if let Some((d, n, imm)) = ldr64(word) {
            match values.get(&n) {
                Some(Val::Page(p)) => {
                    let Some(t) = relocations.get(p + imm) else {
                        return me("setter GOT slot has no relative relocation");
                    };
                    values.insert(d, Val::Address(t));
                }
                _ => return me("setter has no GOT address"),
            }
            continue;
        }
        if word & 0xffc00000 == 0xb9400000 {
            // ldr wD,[xB,#offset]
            match values.get(&((word >> 5) & 31)) {
                Some(Val::Address(a)) if (word >> 10) & 0xfff == 0 => {
                    let a = *a;
                    values.insert(word & 31, Val::Read(a));
                }
                _ => return me("setter does not read the interval directly"),
            }
            continue;
        }
        if word & 0xffc00000 == 0xb9000000 {
            // str wS,[xB,#offset]
            let base = match values.get(&((word >> 5) & 31)) {
                Some(Val::Address(a)) if (word >> 10) & 0xfff == 0 => *a,
                _ => return me("setter does not write the interval directly"),
            };
            let source = if word & 31 == 0 {
                Some(Val::Input)
            } else {
                values.get(&(word & 31)).cloned()
            };
            writes.push((base, source));
            continue;
        }
        if word == RET && here == end - 4 {
            continue;
        }
        return me("setter contains an unreviewed operation");
    }
    if writes.len() != 2
        || writes[0].1 != Some(Val::Input)
        || writes[1].1 != Some(Val::Read(writes[0].0))
    {
        return me("setter does not save the old interval");
    }
    let (current, previous) = (writes[0].0, writes[1].0);
    if previous != current + 4 {
        return me("previous interval is not beside the current one");
    }
    Ok((current, previous))
}

fn literal(img: &[u8], page_at: i64, load_at: i64) -> Res<i64> {
    let page = adrp(rd32(img, page_at as usize), page_at);
    let word = rd32(img, load_at as usize);
    match page {
        Some((d, p)) if word & 0xffc00000 == 0xbd400000 && (word >> 5) & 31 == d => {
            Ok(p + (((word >> 10) & 0xfff) * 4) as i64)
        }
        _ => me("float literal has no reviewed ADRP/LDR address"),
    }
}

/// The context method must return exactly 1/60, including literal data.
fn period(module: &Image, start: i64, ro_off: i64, data_off: i64) -> bool {
    let size = module.functions.get(&start).map(|e| e - start).unwrap_or(0); // functions.get(start, start) - start
    let img = module.image;
    if size == 16 {
        let (a, b, c, d) = (
            rd32(img, start as usize),
            rd32(img, start as usize + 4),
            rd32(img, start as usize + 8),
            rd32(img, start as usize + 12),
        );
        if a & 0xffe00000 == 0x52800000
            && b & 0xffe00000 == 0x72a00000
            && a & 31 == b & 31
            && c == (0x1e270000 | (a & 31) << 5)
            && d == RET
        {
            return ((a >> 5) & 0xffff) | ((b >> 5) & 0xffff) << 16 == PERIOD;
        }
    }
    if size == 12 {
        let (b, c) = (rd32(img, start as usize + 4), rd32(img, start as usize + 8));
        if b & 31 == 0 && c == RET {
            let Ok(l) = literal(img, start, start + 4) else {
                return false;
            };
            return ro_off <= l && l <= data_off - 4 && rd32(img, l as usize) == PERIOD;
        }
    }
    false
}

/// 32-byte functions whose instructions match ADRP/LDR setup + `ldr w` + `str w0` + `str w` + `ret`.
fn raw_setter_candidates(module: &Image) -> Vec<i64> {
    let mut fns: Vec<(i64, i64)> = module.functions.iter().map(|(&s, &e)| (s, e)).collect();
    fns.sort_unstable_by_key(|x| x.0);
    let mut out = Vec::new();
    for (s, e) in fns {
        if e - s != 32 {
            continue;
        }
        let w = |k: i64| rd32(module.image, (s + k * 4) as usize);
        if w(7) == RET
            && (w(4) & 0xffc0_0000) == 0xb940_0000
            && (w(5) & 0xffc0_001f) == 0xb900_0000
            && (w(6) & 0xffc0_0000) == 0xb900_0000
        {
            let adrps = (0..4).filter(|&k| adrp(w(k), s + k * 4).is_some()).count();
            let ldrs = (0..4).filter(|&k| ldr64(w(k)).is_some()).count();
            if adrps == 2 && ldrs == 2 {
                out.push(s);
            }
        }
    }
    out
}

/// Locate the unique 32-byte Monolith interval setter saving `previous` beside `current`.
pub fn locate_interval_setter(module: &Image, expected_current: Option<i64>) -> Res<i64> {
    let cands = raw_setter_candidates(module);
    let relocs = if cands.is_empty() {
        Rel::default()
    } else {
        try_got_values(module.image)
            .map_err(|e| MatchError(format!("the module's relocations cannot be read ({e})")))?
    };
    let mut hits = Vec::new();
    for s in cands {
        if let Ok((current, _)) = setter_fields(module, s, &relocs)
            && (expected_current.is_none() || expected_current == Some(current))
        {
            hits.push(s);
        }
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Monolith interval setter, found {}",
            hits.len()
        )));
    }
    Ok(hits[0])
}

/// `(adrp_off, ldr_off)` relative to `setter` of its `current` interval GOT load.
pub fn setter_current_got_offsets(module: &Image, setter: i64) -> Res<(i64, i64)> {
    let img = module.image;
    let mut pages: HashMap<u32, i64> = HashMap::new();
    let end = module.functions[&setter];
    let mut at = setter;
    while at < end {
        let w = rd32(img, at as usize);
        if let Some((rd, _)) = adrp(w, at) {
            pages.insert(rd, at - setter);
            at += 4;
            continue;
        }
        if let Some((rt, rn, _)) = ldr64(w)
            && let Some(&adrp_off) = pages.get(&rn)
        {
            let mut at2 = at + 4;
            while at2 < end {
                let w2 = rd32(img, at2 as usize);
                if (w2 & 0xffc0_001f) == 0xb900_0000 && ((w2 >> 5) & 31) == rt {
                    return Ok((adrp_off, at - setter));
                }
                at2 += 4;
            }
        }
        at += 4;
    }
    Err(MatchError(format!(
        "Monolith setter {setter:#x}: cannot resolve current GOT adrp/ldr offsets"
    )))
}

/// Return every 32-bit float literal loaded from rodata via `ADRP + LDR sD, [xB, #lo]` in `start`.
fn wait_rodata_float_literals(module: &Image, start: i64, ro_off: i64, data_off: i64) -> Vec<u32> {
    let mut pages: HashMap<u32, i64> = HashMap::new();
    let mut vals = Vec::new();
    let end = module.functions[&start];
    for ins in cs::disasm(&module.image[start as usize..end as usize], start) {
        let w = ins.word;
        let p = adrp(w, ins.address);
        if (w & 0xffc0_0000) == 0xbd40_0000 {
            let rn = (w >> 5) & 31;
            if let Some(&pg) = pages.get(&rn) {
                let va = pg + (((w >> 10) & 0xfff) * 4) as i64;
                if ro_off <= va && va <= data_off - 4 {
                    vals.push(rd32(module.image, va as usize));
                }
            }
        }
        if let Some((_, writes)) = &ins.regs {
            for &reg in writes {
                let name = cs::reg_name(reg);
                if (name.starts_with('x') || name.starts_with('w'))
                    && name.len() > 1
                    && name[1..].bytes().all(|c| c.is_ascii_digit())
                {
                    pages.remove(&name[1..].parse().unwrap());
                }
            }
        }
        if let Some((rd, pg)) = p {
            pages.insert(rd, pg);
        }
        match ins.mn() {
            "bl" | "blr" => {
                for r in 0..19 {
                    pages.remove(&r);
                }
            }
            "b" | "br" | "ret" => pages.clear(),
            _ => {}
        }
    }
    vals
}

/// Verify `start` computes `context->period() * (interval or 2)` without division.
fn is_duration_getter(module: &Image, start: i64) -> bool {
    let end = module.functions[&start];
    if !(0x24..=0x100).contains(&(end - start)) {
        return false;
    }
    let (mut has_blr, mut has_scvtf, mut has_fmul_s0, mut has_fdiv_or_ucvtf) =
        (false, false, false, false);
    let (mut has_fadd_s0, mut has_fmov_2, mut has_fcsel) = (false, false, false);
    let mut at = start;
    while at < end {
        let w = rd32(module.image, at as usize);
        if (w & 0xffff_fc1f) == 0xd63f_0000 {
            has_blr = true;
        }
        if matches!(w & 0xffff_fc00, 0x1e22_0000 | 0x5e21_d800) {
            has_scvtf = true;
        }
        if (w & 0xffe0_fc1f) == 0x1e20_0800 {
            has_fmul_s0 = true;
        }
        if (w & 0xffe0_fc00) == 0x1e20_1800 || (w & 0xffff_fc00) == 0x1e23_0000 {
            has_fdiv_or_ucvtf = true;
        }
        if w == 0x1e20_2800 {
            has_fadd_s0 = true;
        }
        if (w & 0xffff_ffe0) == 0x1e20_1000 {
            has_fmov_2 = true;
        }
        if (w & 0xffe0_0c00) == 0x1e20_0c00 {
            has_fcsel = true;
        }
        at += 4;
    }
    let has_two = has_fadd_s0 || (has_fmov_2 && has_fcsel);
    has_blr && has_scvtf && has_fmul_s0 && has_two && !has_fdiv_or_ucvtf
}

/// (interval offset, evidence), or (None, why); a broken match is [RED].
pub fn find(img: &[u8], text_end: i64, ro_off: i64, data_off: i64) -> (Option<i64>, String) {
    let Ok(module) = Image::new(img, text_end) else {
        return (
            None,
            "no Monolith frame interval (no complete function boundaries)".into(),
        );
    };
    let raw_setters = raw_setter_candidates(&module);
    if raw_setters.is_empty() {
        return (None, "no Monolith frame interval".into());
    }
    let rel = match try_got_values(img) {
        Ok(r) => r,
        Err(e) => {
            return (
                None,
                format!(
                    "[RED] Monolith frame interval: the module's relocations cannot be read ({e})"
                ),
            );
        }
    };
    let period_fns: BTreeSet<i64> = module
        .functions
        .iter()
        .filter(|&(&s, &e)| (e - s == 12 || e - s == 16) && period(&module, s, ro_off, data_off))
        .map(|(&s, _)| s)
        .collect();
    let vtable_waits: Vec<i64> = {
        let mut s: BTreeSet<i64> = BTreeSet::new();
        for (slot, target) in rel.iter() {
            if slot >= ro_off + 24
                && module.functions.contains_key(&target)
                && rel.get(slot - 24).is_some_and(|p| period_fns.contains(&p))
            {
                s.insert(target);
            }
        }
        s.into_iter().collect()
    };

    let mut valid_setters: Vec<(i64, i64, i64)> = Vec::new();
    let mut setter_errors: Vec<String> = Vec::new();
    for s in raw_setters {
        match setter_fields(&module, s, &rel) {
            Ok((cur, prev)) => valid_setters.push((s, cur, prev)),
            Err(e) => setter_errors.push(e.0),
        }
    }
    if valid_setters.is_empty() {
        if !vtable_waits.is_empty() {
            return (
                None,
                format!(
                    "[RED] Monolith frame interval: {}",
                    setter_errors.join("; ")
                ),
            );
        }
        return (None, "no Monolith frame interval".into());
    }

    let r: Res<(i64, String)> = (|| {
        if valid_setters.len() != 1 {
            return Err(MatchError(format!(
                "{} interval setters",
                valid_setters.len()
            )));
        }
        let (setter, current, previous) = valid_setters[0];
        if current & 3 != 0 || !(data_off <= current && current <= img.len() as i64 - 8) {
            return me("interval pair is outside writable module data");
        }
        for off in [current, previous] {
            let v = rd32(img, off as usize) as i32;
            if !matches!(v, -1..=4) {
                return me("interval pair has unexpected initial values");
            }
        }
        if vtable_waits.is_empty() {
            return me("wait has no context vtable with a 1/60 period");
        }
        if vtable_waits.len() != 1 {
            return Err(MatchError(format!("{} matching waits", vtable_waits.len())));
        }
        let wait = vtable_waits[0];
        let wait_refs = got_refs(&module, wait, &rel);
        if !wait_refs.contains(&current) {
            return me("wait and duration getter do not share the interval and context");
        }
        for lit in wait_rodata_float_literals(&module, wait, ro_off, data_off) {
            if lit != MARGIN {
                return me("wait margin literal is not 0.997");
            }
        }
        let cur_pages: BTreeSet<i64> = rel
            .iter()
            .filter(|&(_, target)| target == current)
            .map(|(slot, _)| slot & !0xfff)
            .collect();
        let mut fns: Vec<(i64, i64)> = module.functions.iter().map(|(&s, &e)| (s, e)).collect();
        fns.sort_unstable_by_key(|x| x.0);
        let mut durations: Vec<(i64, i64)> = Vec::new();
        for (s, e) in fns {
            if s == wait || s == setter || !(0x24..=0x100).contains(&(e - s)) {
                continue;
            }
            let touches_cur = (s..e).step_by(4).any(|at| {
                adrp(rd32(img, at as usize), at).is_some_and(|(_, pg)| cur_pages.contains(&pg))
            });
            if !touches_cur || !is_duration_getter(&module, s) {
                continue;
            }
            let refs = got_refs(&module, s, &rel);
            if refs.len() != 2 || !refs.contains(&current) {
                continue;
            }
            let ctx_cand = *refs.iter().find(|&&x| x != current).unwrap();
            if wait_refs.contains(&ctx_cand) {
                durations.push((s, ctx_cand));
            }
        }
        if durations.len() != 1 {
            return Err(MatchError(format!("{} duration getters", durations.len())));
        }
        let (duration, context) = durations[0];
        if context & 7 != 0 || !(data_off <= context && context <= img.len() as i64 - 8) {
            return me("context pointer is outside writable module data");
        }
        Ok((
            current,
            format!(
                "Monolith frame interval at {current:#x}: setter {setter:#x}, duration {duration:#x}, wait {wait:#x}, context {context:#x}"
            ),
        ))
    })();
    match r {
        Ok((o, w)) => (Some(o), w),
        Err(e) => (None, format!("[RED] Monolith frame interval: {}", e.0)),
    }
}
