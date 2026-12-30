//! A target frame rate the game steps by, found in main by the code that reads and sets it (`fps_target.py`).
//!
//! The field is an int32 frame rate in an object a global points to. Its readers load it into a float register,
//! convert it and divide 60.0 by it; the game sets it with an immediate 30 or 60. A field with at least MIN_READERS
//! such readers and a store of 30 is the target; exactly one must be, or nothing is written.

use super::word;
use crate::fde::{Rel, got_values};
use ibuilder_a64::bits::{adrp_page, is_adrp};

const MIN_READERS: usize = 8;
const SIXTY: u32 = 0x42700000;

/// `movz wD, #imm{, lsl #16}`: (d, value)
fn movz_w(w: u32) -> Option<(u32, u32)> {
    if w & 0xFF800000 != 0x52800000 {
        return None;
    }
    Some((w & 31, ((w >> 5) & 0xFFFF) << (16 * ((w >> 21) & 1))))
}

/// The general register an instruction writes, roughly: Rd of anything but stores, branches and FP / SIMD loads (None)
pub fn writes(u: u32) -> Option<u32> {
    if u & 0x0A000000 == 0x08000000 {
        if (u >> 22) & 1 == 0 || (u >> 26) & 1 != 0 {
            return None;
        }
        return Some(u & 31);
    }
    if u & 0x1C000000 == 0x14000000 {
        return None;
    }
    if u & 0x1F000000 == 0x1E000000
        && (u >> 29) & 1 == 0
        && !matches!(u & 0xFFFFFC00, 0x1E260000 | 0x9E660000)
    {
        return None;
    }
    Some(u & 31)
}

/// `globals_of(img)`: the global whose value register xB holds at word offset i (also used by `ue_fixed_rate`)
pub struct Globals<'a> {
    img: &'a [u8],
    rel: Option<Rel>,
}

impl<'a> Globals<'a> {
    pub fn new(img: &'a [u8]) -> Globals<'a> {
        Globals { img, rel: None }
    }

    /// The page adrp xA made a few words before word offset i, with xA written by nothing in between, or None
    fn page_of(&self, i: i64, a: u32) -> Option<i64> {
        let mut k = i - 4;
        let lo = 0.max(i - 24);
        while k > lo {
            let u = word(self.img, k);
            if is_adrp(u) && u & 31 == a {
                return Some(adrp_page(u, k));
            }
            if writes(u) == Some(a) {
                return None;
            }
            k -= 4;
        }
        None
    }

    /// The global whose value xB holds at word offset i (ldr xB, [xA] a few words before, xA the global's address)
    pub fn global_of(&mut self, i: i64, b: u32) -> Option<i64> {
        let mut k = i - 4;
        let lo = 0.max(i - 40);
        while k > lo {
            let u = word(self.img, k);
            if u & 31 == b && u & 0xFFC00000 == 0xF9400000 {
                // ldr xB, [xA, #imm]
                if (u >> 10) & 0xFFF != 0 {
                    return None;
                }
                let a = (u >> 5) & 31;
                let mut k2 = k - 4;
                let lo2 = 0.max(k - 32);
                while k2 > lo2 {
                    let v = word(self.img, k2);
                    if v & 31 != a {
                        k2 -= 4;
                        continue;
                    }
                    if v & 0xFFC00000 == 0x91000000 && (v >> 5) & 31 == a {
                        // add xA, xA, #lo
                        return self.page_of(k2, a).map(|p| p + ((v >> 10) & 0xFFF) as i64);
                    }
                    if v & 0xFFC00000 == 0xF9400000 && (v >> 5) & 31 == a {
                        // ldr xA, [xA, #got]: the GOT slot
                        let page = self.page_of(k2, a)?;
                        if self.rel.is_none() {
                            self.rel = Some(got_values(self.img));
                        }
                        return self
                            .rel
                            .as_ref()
                            .unwrap()
                            .get(page + (((v >> 10) & 0xFFF) * 8) as i64);
                    }
                    return None;
                }
                return None;
            }
            if writes(u) == Some(b) {
                return None; // xB written by something else
            }
            k -= 4;
        }
        None
    }
}

type Key = (i64, i64);

/// (offset of the global pointer, offset of the field, reason), or (None, None, why not); why starts "[RED] " when more
/// than one field qualifies
pub fn find(
    img: &[u8],
    text_end: i64,
    _ro_off: i64,
    data_off: i64,
) -> (Option<i64>, Option<i64>, String) {
    let mut gl = Globals::new(img);
    let mut readers: Vec<(Key, Vec<i64>)> = Vec::new();
    let mut stores: Vec<(Key, Vec<(i64, u32)>)> = Vec::new();
    fn push<T>(v: &mut Vec<(Key, Vec<T>)>, k: Key, x: T) {
        match v.iter_mut().find(|(kk, _)| *kk == k) {
            Some((_, l)) => l.push(x),
            None => v.push((k, vec![x])),
        }
    }
    let mut i = 0i64;
    while i < text_end {
        let u = word(img, i);
        if u & 0xFFC00000 == 0xBD400000 {
            // ldr sT, [xB, #F]
            let (t, b, f) = (u & 31, (u >> 5) & 31, (((u >> 10) & 0xFFF) * 4) as i64);
            let conv = (i + 4..text_end.min(i + 24))
                .step_by(4)
                .find(|&k| word(img, k) & 0xFFFFFFE0 == (0x5E21D800 | t << 5));
            if let Some(conv) = conv {
                let c = word(img, conv) & 31;
                let div = (conv + 4..text_end.min(conv + 20)).step_by(4).find(|&k| {
                    word(img, k) & 0xFFE0FC00 == 0x1E201800 && (word(img, k) >> 16) & 31 == c
                });
                if let Some(div) = div {
                    let m = (word(img, div) >> 5) & 31;
                    // fmov sM, wK, searching down from div - 4 to max(0, div - 48)
                    let mut fm = None;
                    let mut k = div - 4;
                    while k > 0.max(div - 48) {
                        if word(img, k) & 0xFFFFFC1F == (0x1E270000 | m) {
                            fm = Some(k);
                            break;
                        }
                        k -= 4;
                    }
                    if let Some(fm) = fm {
                        let mut ok = false;
                        let mut k = fm - 4;
                        while k > 0.max(fm - 32) {
                            if let Some(z) = movz_w(word(img, k))
                                && z == ((word(img, fm) >> 5) & 31, SIXTY)
                            {
                                ok = true;
                                break;
                            }
                            k -= 4;
                        }
                        if ok
                            && let Some(g) = gl.global_of(i, b)
                            && g >= data_off
                        {
                            push(&mut readers, (g, f), i);
                        }
                    }
                }
            }
        } else if u & 0xFFC00000 == 0xB9000000 {
            // str wK, [xB, #F]
            let (k_, b, f) = (u & 31, (u >> 5) & 31, (((u >> 10) & 0xFFF) * 4) as i64);
            let mut val = None;
            let mut k = i - 4;
            while k > 0.max(i - 32) {
                if let Some(z) = movz_w(word(img, k))
                    && z.0 == k_
                {
                    val = Some(z.1);
                    break;
                }
                k -= 4;
            }
            if matches!(val, Some(30) | Some(60))
                && let Some(g) = gl.global_of(i, b)
                && g >= data_off
            {
                push(&mut stores, (g, f), (i, val.unwrap()));
            }
        }
        i += 4;
    }
    let stores_of = |k: &Key| {
        stores
            .iter()
            .find(|(kk, _)| kk == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let found: Vec<Key> = readers
        .iter()
        .filter(|(k, r)| r.len() >= MIN_READERS && stores_of(k).iter().any(|(_, v)| *v == 30))
        .map(|(k, _)| *k)
        .collect();
    if found.is_empty() {
        // max(readers.items(), key=len): the first of the longest
        let mut best: Option<&(Key, Vec<i64>)> = None;
        for r in &readers {
            if best.is_none_or(|b| r.1.len() > b.1.len()) {
                best = Some(r);
            }
        }
        let mut why = String::from("no target frame rate");
        if let Some(b) = best {
            let vs: Vec<String> = stores_of(&b.0).iter().map(|(_, v)| v.to_string()).collect();
            why.push_str(&format!(
                " (most readers: {} of [{:#x}]+{:#x}, stores [{}])",
                b.1.len(),
                b.0.0,
                b.0.1,
                vs.join(", ")
            ));
        }
        return (None, None, why);
    }
    if found.len() > 1 {
        let l: Vec<String> = found
            .iter()
            .map(|(g, f)| format!("[{g:#x}]+{f:#x}"))
            .collect();
        return (
            None,
            None,
            format!("[RED] target frame rate: {} qualify", l.join(", ")),
        );
    }
    let (g, f) = found[0];
    let st = stores_of(&(g, f));
    let rn = readers.iter().find(|(k, _)| *k == (g, f)).unwrap().1.len();
    let sets: Vec<String> = st.iter().map(|(a, v)| format!("{v} at {a:#x}")).collect();
    (
        Some(g),
        Some(f),
        format!(
            "target frame rate at [{g:#x}]+{f:#x}: {rn} readers of 60 / target, set to {}",
            sets.join(", ")
        ),
    )
}

/// `_sites(img, pattern, end)`: the word-aligned starts of `pattern` (overlapping ones included) inside `img[:end]`
fn sites(img: &[u8], pattern: &[u8], end: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let mut at = super::find(img, pattern, 0, end);
    while let Some(a) = at {
        if a % 4 == 0 {
            out.push(a as i64);
        }
        at = super::find(img, pattern, a as i64 + 1, end);
    }
    out
}

fn pack(ws: &[u32]) -> Vec<u8> {
    ws.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// (pointer slot, field, reason): (None, None, "") when this is not RE Engine's via.Application, a "[RED] " reason
/// when more than one MaxFps qualifies
pub fn find_re_engine(
    img: &[u8],
    text_end: i64,
    data_off: i64,
) -> (Option<i64>, Option<i64>, String) {
    let has = |n: &[u8]| memchr::memmem::find(img, n).is_some();
    if !(has(b"via.Application\0") && has(b"get_MaxFps\0") && has(b"set_MaxFps\0")) {
        return (None, None, String::new());
    }
    // The reviewed GameThread loop compares elapsed frame units (stored to [x19, #0x41c]
    // immediately before or after the compare) with BaseFps / MaxFps. Its fixed-step
    // branch divides the same pair of fields inside the same FDE without changing BaseFps.
    // a module whose FDEs cannot be read raises in the Python (and is refused by the rewrite's own reading of them)
    let ranges = crate::fde::fde_ranges(img).unwrap_or_default();
    let elapsed_store: u32 = 0xbd041e60; // str s0,[x19,#0x41c]
    let store_bytes = pack(&[elapsed_store]);
    let mut fields: Vec<i64> = Vec::new();
    for at in sites(img, &store_bytes, text_end) {
        for (pos, expect_store_first) in [(at - 8, true), (at - 12, false)] {
            if pos < 4 || pos + 16 > text_end {
                continue;
            }
            let cap = word(img, pos);
            let div_w = word(img, pos + 4);
            let w2 = word(img, pos + 8);
            let w3 = word(img, pos + 12);
            if cap & 0xffc003ff != 0xbd400261 {
                continue; // ldr s1,[x19,#MaxFps]
            }
            if (div_w & 0xffe0fc00) != 0x1e201800 || ((div_w >> 16) & 31) != 1 {
                continue; // fdiv sD,sB,s1
            }
            let d = div_w & 31;
            let b = (div_w >> 5) & 31;
            let fcmp = 0x1e202000 | (d << 5); // fcmp sD,s0
            let want = if expect_store_first {
                (elapsed_store, fcmp)
            } else {
                (fcmp, elapsed_store)
            };
            if (w2, w3) != want {
                continue;
            }
            let limit = ((cap >> 10) & 0xfff) as i64 * 4;
            if limit < 4 {
                continue;
            }
            // bisect.bisect_right(starts, pos) - 1
            let i = ranges.partition_point(|r| r.0 <= pos);
            if i == 0 {
                continue;
            }
            let (start, end) = ranges[i - 1];
            if pos < start || pos + 16 > end {
                continue;
            }
            let base_load = ((cap & 0x003ffc00) - 0x400) | 0xbd400260 | b; // ldr sB,[x19,#BaseFps]
            if !((start..pos).step_by(4).any(|k| word(img, k) == base_load)) {
                continue;
            }
            let fixed_load = cap - 1; // ldr s0,[x19,#MaxFps]
            let fdiv_fixed0 = 0x1e201800 | (b << 5); // fdiv s0,sB,s0
            let fdiv_fixed1 = 0x1e201801 | (b << 5); // fdiv s1,sB,s0
            let mut matched_fixed = false;
            let mut k = pos + 16;
            while k < end - 8 {
                if word(img, k) == fixed_load {
                    let n0 = word(img, k + 4);
                    let n1 = word(img, k + 8);
                    if n0 == 0xf9000bf9 && n1 == fdiv_fixed1 {
                        matched_fixed = true;
                        break;
                    }
                    let n2_matches = k + 16 <= end && word(img, k + 12) == elapsed_store;
                    if n0 == fdiv_fixed0 && (n1 == elapsed_store || n2_matches) {
                        matched_fixed = true;
                        break;
                    }
                }
                k += 4;
            }
            if matched_fixed && !fields.contains(&limit) {
                fields.push(limit);
            }
        }
    }
    if fields.is_empty() {
        return (None, None, String::new());
    }

    // Four neighboring accessors get/set the base and get/set MaxFps through
    // the same singleton. Their GOT relocations yield the pointer slot.
    let rel = got_values(img);
    let mut candidates: Vec<(i64, i64)> = Vec::new();
    for &limit in &fields {
        let base = limit - 4;
        let getter = pack(&[0xf9400108, 0xbd400100 | (base as u32) << 8, 0xd65f03c0]);
        for at in sites(img, &getter, text_end) {
            let first = at - 8;
            if first < 0 || first + 80 > text_end {
                continue;
            }
            let mut slots: Vec<Option<i64>> = Vec::new();
            let mut whole = true;
            for (j, field) in [base, base, limit, limit].into_iter().enumerate() {
                let pc = first + j as i64 * 20;
                let (page, got, obj, access, ret) = (
                    word(img, pc),
                    word(img, pc + 4),
                    word(img, pc + 8),
                    word(img, pc + 12),
                    word(img, pc + 16),
                );
                let op: u32 = if j % 2 == 0 { 0xbd400100 } else { 0xbd000100 };
                if page & 0x9f00001f != 0x90000008
                    || got & 0xffc003ff != 0xf9400108
                    || obj != 0xf9400108
                    || access != op | (field as u32) << 8
                    || ret != 0xd65f03c0
                {
                    whole = false;
                    break;
                }
                let s = rel.get(adrp_page(page, pc) + ((got >> 10) & 0xfff) as i64 * 8);
                if !slots.contains(&s) {
                    slots.push(s);
                }
            }
            if !whole || slots.len() != 1 {
                continue;
            }
            if let Some(ptr) = slots[0]
                && data_off <= ptr
                && ptr % 8 == 0
                && !candidates.contains(&(ptr, limit))
            {
                candidates.push((ptr, limit));
            }
        }
    }
    if candidates.len() > 1 {
        return (
            None,
            None,
            "[RED] multiple via.Application MaxFps candidates".into(),
        );
    }
    let Some(&(ptr, field)) = candidates.first() else {
        return (None, None, String::new());
    };
    (
        Some(ptr),
        Some(field),
        format!("RE Engine MaxFps at [{ptr:#x}]+{field:#x}"),
    )
}

/// (settings pointer, field, reason) of Hedgehog Engine 2's frame clock: (None, None, "") when there is none, a
/// "[RED] " reason when more than one qualifies
pub fn find_hedgehog_engine(
    img: &[u8],
    text_end: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<i64>, Option<i64>, String) {
    let mut gl = Globals::new(img);
    // The frame-clock reset copies its mode and FPS from the settings object, then starts a new timing sample.
    let resets: [(Vec<u8>, u32, u32, u32); 2] = [
        (
            pack(&[0x39407008, 0x39004268, 0xb9401808]),
            19,
            0xb9000268,
            0xb9014668,
        ), // copy FPS bits through w8
        (
            pack(&[0x39407268, 0x39004288, 0xbd401a60]),
            20,
            0xbd000280,
            0xbd014680,
        ), // copy FPS through s0
    ];
    let mut settings: Vec<(i64, i64)> = Vec::new();
    for (reset, base, store_fps, store_sample) in &resets {
        for at in sites(img, reset, text_end) {
            let store = at + reset.len() as i64;
            if store + 8 > text_end {
                continue;
            }
            let (rate, measured) = (word(img, store), word(img, store + 4));
            if rate & 0xffc003ff != *store_fps || measured != *store_sample {
                continue;
            }
            if let Some(ptr) = gl.global_of(store, *base)
                && data_off <= ptr
                && ptr <= data_end - 8
                && ptr % 8 == 0
            {
                let k = (ptr, ((rate >> 10) & 0xfff) as i64 * 4);
                if !settings.contains(&k) {
                    settings.push(k);
                }
            }
        }
    }
    // Dynamic resolution uses 1000 * (1 / FPS) from the same clock. The scheduler uses 1 / FPS for its wait and simulation step.
    // The compiler schedules the reciprocal, multiply and zero comparison differently in the two observed forms.
    let budgets = [
        pack(&[
            0x1e2e1002, 0x1e231844, 0x52a88f48, 0x1e270105, 0x528aaac8, 0x72a830a8, 0x1e250884,
            0x1e202068,
        ]),
        pack(&[
            0x52a88f48, 0x1e270105, 0x528aaac8, 0x72a830a8, 0x1e231844, 0x1e202068, 0x1e270103,
            0x1e250884, 0x1e23cc83,
        ]),
    ];
    let mut candidates: Vec<(i64, i64)> = Vec::new();
    if !settings.is_empty() {
        for budget in &budgets {
            for at in sites(img, budget, text_end) {
                let load_at = at - 4;
                if load_at < 0 {
                    continue;
                }
                let load = word(img, load_at);
                if load & 0xffc003ff != 0xbd400103 {
                    continue; // ldr s3,[x8,#FPS]
                }
                if let Some(g) = gl.global_of(load_at, 8) {
                    let clock = (g, ((load >> 10) & 0xfff) as i64 * 4);
                    if settings.contains(&clock) && !candidates.contains(&clock) {
                        candidates.push(clock);
                    }
                }
            }
        }
    }
    if candidates.len() > 1 {
        return (
            None,
            None,
            "[RED] multiple Hedgehog Engine 2 frame clocks".into(),
        );
    }
    let Some(&(ptr, field)) = candidates.first() else {
        return (None, None, String::new());
    };
    (
        Some(ptr),
        Some(field),
        format!("Hedgehog Engine 2 frame clock at [{ptr:#x}]+{field:#x}"),
    )
}

/// MT Framework's `sMain::move` waits for `base_rate / cap` elapsed ticks.
pub fn find_mt_framework(
    img: &[u8],
    text_end: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<i64>, Option<i64>, String) {
    const INSTANCE: &str = "_ZN5sMain10mpInstanceE";
    const MOVE: &str = "_ZN5sMain4moveEv";
    if memchr::memmem::find(img, b"_ZN5sMain10mpInstanceE\0").is_none()
        || memchr::memmem::find(img, b"_ZN5sMain4moveEv\0").is_none()
    {
        return (None, None, String::new());
    }
    let symbols = crate::fde::defined(img);
    let (ptr, width) = symbols.get(INSTANCE).copied().unwrap_or((0, 0));
    let (start, size) = symbols.get(MOVE).copied().unwrap_or((0, 0));
    if width != 8
        || ptr % 8 != 0
        || !(data_off <= ptr && ptr <= data_end - 8)
        || start % 4 != 0
        || size % 4 != 0
        || start < 0
        || size <= 0
        || start.checked_add(size).is_none_or(|e| e > text_end)
    {
        return (None, None, String::new());
    }
    let n = (size / 4) as usize;
    let code: Vec<u32> = (0..n).map(|i| word(img, start + (i * 4) as i64)).collect();
    let mut candidates: Vec<i64> = Vec::new();
    for i in 2..code.len().saturating_sub(8) {
        if code[i] != 0x1e21_180a {
            continue;
        }
        let load = code[i - 2];
        if (load & 0xffc0_03ff) != 0xbd40_0261 {
            continue;
        }
        let cap = (((load >> 10) & 0xfff) as i64) * 4;
        if cap < 12 {
            continue;
        }
        let base_load = 0xbd40_0260u32 | (((cap - 4) as u32) << 8);
        if !code[..i - 2].contains(&base_load) {
            continue;
        }
        if code[i + 4] != 0x1e28_3942 {
            continue;
        }
        let step = code[i + 7];
        if (step & 0xffc0_03ff) != 0xbd00_0268 || (((step >> 10) & 0xfff) as i64) * 4 <= cap {
            continue;
        }
        let Some(check) = code[i + 8..]
            .iter()
            .position(|&w| w == 0x1e2a_2100)
            .map(|p| p + i + 8)
        else {
            continue;
        };
        let Some(reload) = code[check + 1..]
            .iter()
            .position(|&w| w == base_load + 1)
            .map(|p| p + check + 1)
        else {
            continue;
        };
        let Some(retry) = code[reload + 1..]
            .iter()
            .position(|&w| w == 0x1e28_2140)
            .map(|p| p + reload + 1)
        else {
            continue;
        };
        if retry + 3 >= code.len() || code[retry + 2] != step {
            continue;
        }
        let branch = code[retry + 3];
        if (branch & 0xff80_001f) != 0x5480_000c {
            continue;
        }
        let loop_idx = (retry + 3) as i64 + (((branch >> 5) & 0x7ffff) as i64) - 0x80000;
        if (check as i64) < loop_idx && loop_idx <= (reload as i64) {
            candidates.push(cap);
        }
    }
    if candidates.is_empty() {
        return (None, None, String::new());
    }
    if candidates.len() != 1 {
        return (None, None, "[RED] multiple MT Framework frame caps".into());
    }
    let field = candidates[0];
    (
        Some(ptr),
        Some(field),
        format!("MT Framework sMain frame cap at [{ptr:#x}]+{field:#x}"),
    )
}

/// `find_float`: a float frame rate (RE Engine, MT Framework, else Hedgehog Engine 2):
/// `(pointer, field, reason)`, the reason empty when none of those engines is there.
pub fn find_float(
    img: &[u8],
    text_end: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<i64>, Option<i64>, String) {
    let (ptr, field, why) = find_re_engine(img, text_end, data_off);
    if !why.is_empty() {
        return (ptr, field, why);
    }
    let (ptr, field, why) = find_mt_framework(img, text_end, data_off, data_end);
    if !why.is_empty() {
        return (ptr, field, why);
    }
    find_hedgehog_engine(img, text_end, data_off, data_end)
}

fn aligned_sites(buf: &[u8], pat: &[u8], end: usize) -> Vec<usize> {
    let lim = end.min(buf.len());
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < lim {
        let Some(rel) = memchr::memmem::find(&buf[pos..lim], pat) else {
            break;
        };
        let at = pos + rel;
        if at.is_multiple_of(4) {
            out.push(at);
        }
        pos = at + 1;
    }
    out
}

fn words_pat(ws: &[u32]) -> Vec<u8> {
    ws.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn bl_targets_map(img: &[u8], text_end: i64) -> std::collections::HashMap<i64, Vec<i64>> {
    let mut out: std::collections::HashMap<i64, Vec<i64>> = std::collections::HashMap::new();
    let te = (text_end.max(0) as usize).min(img.len()) & !3;
    for at in (0..te).step_by(4) {
        let w = word(img, at as i64);
        if (w >> 26) == 0x25 {
            let imm = ((w & 0x03ff_ffff) as i64) - (((w & 0x0200_0000) as i64) << 1);
            out.entry(at as i64 + imm * 4).or_default().push(at as i64);
        }
    }
    out
}

fn adrp_add_target(img: &[u8], at: i64) -> Option<i64> {
    if at < 0 || (at as usize) + 8 > img.len() {
        return None;
    }
    let w0 = word(img, at);
    let w1 = word(img, at + 4);
    if (w0 & 0x9f00_0000) != 0x9000_0000 || (w1 & 0xff80_0000) != 0x9100_0000 {
        return None;
    }
    let rd = w0 & 0x1f;
    if (w1 & 0x1f) != rd || ((w1 >> 5) & 0x1f) != rd {
        return None;
    }
    let page = adrp_page(w0, at);
    let mut off = ((w1 >> 10) & 0xfff) as i64;
    if ((w1 >> 22) & 1) != 0 {
        off <<= 12;
    }
    Some(page + off)
}

/// Find the paired L.A. Noire render-skip flag and NTSC clock field: `((clock, field, skip), reason)`.
pub fn lanoire_clock(
    img: &[u8],
    text_end: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<(i64, i64, i64)>, String) {
    const SKIP_NAME: &str = "g_LANoireEnableRenderSkip";
    const CLOCK_NAME: &str = "_ZN9SingletonI9I3DEngineE10m_InstanceE";
    if memchr::memmem::find(img, b"g_LANoireEnableRenderSkip\0").is_none()
        || memchr::memmem::find(img, b"_ZN9SingletonI9I3DEngineE10m_InstanceE\0").is_none()
    {
        return (None, String::new());
    }
    let symbols = crate::fde::defined(img);
    let (skip, skip_size) = symbols.get(SKIP_NAME).copied().unwrap_or((0, 0));
    let (clock, clock_size) = symbols.get(CLOCK_NAME).copied().unwrap_or((0, 0));
    if skip_size != 1
        || !(data_off <= skip && skip < data_end)
        || clock_size != 8
        || clock % 8 != 0
        || !(data_off <= clock && clock <= data_end - 8)
    {
        return (
            None,
            "[RED] L.A. Noire timing globals do not have the reviewed layout".into(),
        );
    }
    let rel = got_values(img);
    let x8_address = |at: i64, load: u32, scale: i64| -> Option<i64> {
        let page = word(img, at);
        let lo = word(img, at + 4);
        if (page & 0x9f00_001f) == 0x9000_0008 && (lo & 0xffc0_03ff) == load {
            Some(adrp_page(page, at) + (((lo >> 10) & 0xfff) as i64) * scale)
        } else {
            None
        }
    };
    let check = words_pat(&[
        0x3940_0108,
        0x3400_01a8,
        0x3940_6668,
        0x3500_0168,
        0xbd40_a268,
        0xaa13_03e0,
    ]);
    let mut rates: Vec<i64> = Vec::new();
    for at_u in aligned_sites(img, &check, text_end as usize) {
        let at = at_u as i64;
        if at < 8 || at + 32 > text_end {
            continue;
        }
        if x8_address(at - 8, 0xf940_0108, 8).and_then(|a| rel.get(a)) != Some(skip) {
            continue;
        }
        let call = at + check.len() as i64;
        let branch = word(img, call);
        let compare = word(img, call + 4);
        if (branch & 0xfc00_0000) != 0x9400_0000 || compare != 0x1e20_2100 {
            continue;
        }
        let getter = call + 4 * (((branch & 0x01ff_ffff) as i64) - ((branch & 0x0200_0000) as i64));
        if !(0 <= getter && getter <= text_end - 56) {
            continue;
        }
        if x8_address(getter, 0xf940_0108, 8).and_then(|a| rel.get(a)) != Some(clock) {
            continue;
        }
        let (deref, null, load, one, div, done) = (
            word(img, getter + 8),
            word(img, getter + 12),
            word(img, getter + 16),
            word(img, getter + 20),
            word(img, getter + 24),
            word(img, getter + 28),
        );
        if (deref, null, one, div, done)
            != (
                0xf940_0108,
                0xb400_00a8,
                0x1e2e_1001,
                0x1e20_1820,
                0x1400_0003,
            )
            || (load & 0xffc0_03ff) != 0xbd40_0100
        {
            continue;
        }
        let Some(fallback) = x8_address(getter + 32, 0xbd40_0100, 4) else {
            continue;
        };
        if !(text_end <= fallback && fallback <= data_off - 4) || word(img, fallback) != 0x3c88_ab86
        {
            continue;
        }
        if (
            word(img, getter + 40),
            word(img, getter + 44),
            word(img, getter + 48),
            word(img, getter + 52),
        ) == (0xbd40_0801, 0x7e21_d821, 0x1e21_0800, 0xd65f_03c0)
        {
            rates.push((((load >> 10) & 0xfff) as i64) * 4);
        }
    }
    if rates.len() != 1 {
        return (
            None,
            format!(
                "[RED] L.A. Noire timing: {} matching render-debt checks (need exactly one)",
                rates.len()
            ),
        );
    }
    let field = rates[0];
    (
        Some((clock, field, skip)),
        format!("L.A. Noire clock at [{clock:#x}]+{field:#x}, render skip at {skip:#x}"),
    )
}

/// Find Liquid Engine's two immediate loads of the same pre-present period: `Some((site0, site1))`.
pub fn liquid_render_limit(img: &[u8], text_end: i64) -> Option<(i64, i64)> {
    let wait = words_pat(&[
        0x528a_aaa8,
        0x72a8_40a8,
        0x1e62_4000,
        0x1e21_0800,
        0x1e27_0101,
        0x1e21_2000,
        0x5400_012a,
        0x528a_aaa9,
        0x72a8_40a9,
        0x1e27_0121,
        0x5280_7d08,
        0x1e20_3820,
        0x1e39_0009,
        0x1b08_7d20,
    ]);
    let te = (text_end.max(0) as usize).min(img.len());
    memchr::memmem::find(&img[..te], &wait)?;
    let symbols = crate::fde::defined(img);
    let (start, size) = symbols
        .get("_ZN14LiquidRenderer17_OnProcessMessageEP13MessageHeader")
        .copied()
        .unwrap_or((0, 0));
    let (present, present_size) = symbols
        .get("_ZN18RenderingDeviceNvn7PresentEP8RDWindow")
        .copied()
        .unwrap_or((0, 0));
    if ((start | present) & 3) != 0
        || !(0 < start
            && 0 < size
            && start.checked_add(size).is_some_and(|e| e <= text_end)
            && 0 < present
            && 0 <= present_size
            && present
                .checked_add(present_size)
                .is_some_and(|e| e <= text_end))
    {
        return None;
    }
    let sites = aligned_sites(
        &img[start as usize..(start + size) as usize],
        &wait,
        size as usize,
    );
    if sites.len() != 1 {
        return None;
    }
    let at = start + sites[0] as i64;
    let sleep = at + wait.len() as i64;
    if sleep + 12 > start + size {
        return None;
    }
    let (sleep_call, load_window, present_call) =
        (word(img, sleep), word(img, sleep + 4), word(img, sleep + 8));
    let called_from = |pc: i64, w: u32| -> Option<i64> {
        if (w & 0xfc00_0000) == 0x9400_0000 {
            Some(pc + 4 * (((w & 0x01ff_ffff) as i64) - ((w & 0x0200_0000) as i64)))
        } else {
            None
        }
    };
    let sleep_target = called_from(sleep, sleep_call)?;
    if (load_window & 0xffc0_001f) != 0xf940_0000
        || called_from(sleep + 8, present_call) != Some(present)
    {
        return None;
    }
    let mut module = crate::matching::Image::new(img, text_end).ok()?;
    if module.plt_import(sleep_target).as_deref() == Some("usleep") {
        Some((at, at + 0x1c))
    } else {
        None
    }
}

/// Find the live byte that controls Level-5's frame wait and NVN present interval.
pub fn level5_live_interval(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    image_end: i64,
) -> Option<i64> {
    let wait = words_pat(&[
        0xb900_8fe9,
        0x3400_0448,
        0x4eac_1d8a,
        0x3400_0409,
        0x5100_0528,
        0x1e23_0100,
        0x2d4d_07e2,
        0x1e21_0801,
        0x1e2b_3920,
        0x1e22_2821,
        0x1e21_2000,
        0x4eac_1d8a,
        0x5400_02e5,
        0x1e20_3820,
        0x1e22_c00a,
        0xfd40_13e0,
        0x1e60_0940,
        0x1e79_0008,
        0x3400_00c8,
        0x2a08_03e8,
        0x5288_4809,
        0x72a0_01e9,
        0x9b09_7d00,
        0x1400_0002,
        0xaa16_03e0,
    ]);
    let te = (text_end.max(0) as usize).min(img.len());
    memchr::memmem::find(&img[..te], &wait)?;
    let (start, size) = crate::fde::defined(img)
        .get("nnMain")
        .copied()
        .unwrap_or((0, 0));
    let end = start + size;
    if !(0 < start && start < end && end <= text_end) {
        return None;
    }
    let address = |at: i64, low: i64, opcode: u32, scale: i64| -> Option<i64> {
        let (hi, lo) = (word(img, at), word(img, low));
        if (hi & 0x9f00_001f) == 0x9000_0008 && (lo & 0xffc0_03ff) == opcode {
            Some(adrp_page(hi, at) + (((lo >> 10) & 0xfff) as i64) * scale)
        } else {
            None
        }
    };
    let sites: Vec<i64> = aligned_sites(&img[start as usize..end as usize], &wait, size as usize)
        .into_iter()
        .map(|at| start + at as i64)
        .collect();
    if sites.len() != 1 {
        return None;
    }
    let live = sites[0] - 0x3c;
    if live < start || sites[0] + 0x8c > end {
        return None;
    }
    let interval = address(live, live + 4, 0x9100_0108, 1)?;
    if !(data_off <= interval && interval < (image_end - 1).min(1i64 << 32)) {
        return None;
    }
    let expected5 = [
        0x1e62_4009u32,
        0xfd00_0920,
        0xaa08_03e9,
        0x3940_0508,
        0x3940_0129,
    ];
    for (i, &ex) in expected5.iter().enumerate() {
        if word(img, live + 8 + (i * 4) as i64) != ex {
            return None;
        }
    }
    let masks8 = [
        0xffff_ffffu32,
        0x9f00_001f,
        0x9f00_001f,
        0xffc0_03ff,
        0xffff_ffff,
        0x9f00_001f,
        0x9f00_001f,
        0xffc0_03ff,
    ];
    let exp8 = [
        0x4eac_1d8au32,
        0x9000_0013,
        0x9000_0015,
        0x9100_02b5,
        0x1280_0017,
        0x9000_0018,
        0x9000_001b,
        0x9100_037b,
    ];
    for i in 0..8 {
        if (word(img, live + 0x1c + (i * 4) as i64) & masks8[i]) != exp8[i] {
            return None;
        }
    }
    let offsets = |opcodes: &[u32]| -> Vec<i64> {
        let raw = words_pat(opcodes);
        aligned_sites(
            &img[start as usize..live as usize],
            &raw,
            (live - start) as usize,
        )
        .into_iter()
        .map(|at| start + at as i64)
        .collect()
    };
    let initial = offsets(&[0xb900_8fe8]);
    let present = offsets(&[0xf940_4508, 0x2a13_03e1, 0xd63f_0100]);
    if initial.len() != 1
        || initial[0] < start + 8
        || address(initial[0] - 8, initial[0] - 4, 0x3940_0108, 1) != Some(interval)
        || present.len() != 1
        || present[0] < start + 0x38
    {
        return None;
    }
    let masks14 = [
        0xffff_ffffu32,
        0xffc0_03ff,
        0xffff_ffff,
        0xfc00_0000,
        0xffc0_03ff,
        0xffff_ffff,
        0xffc0_03ff,
        0xffff_ffff,
        0xffc0_03ff,
        0xffff_ffff,
        0xffc0_03ff,
        0xffc0_03ff,
        0xffff_ffff,
        0xffc0_03ff,
    ];
    let exp14 = [
        0xb940_8fe8u32,
        0xf940_02d5,
        0x1200_1d13,
        0x9400_0000,
        0xf940_02a8,
        0xcb08_0008,
        0xf900_02a0,
        0x9e63_0100,
        0xfd40_0301,
        0x1e60_0820,
        0xfd00_02a0,
        0xf940_02c0,
        0xf940_0008,
        0xfd00_0000,
    ];
    for i in 0..14 {
        if (word(img, present[0] - 0x38 + (i * 4) as i64) & masks14[i]) != exp14[i] {
            return None;
        }
    }
    for (store, back, load, lit) in [
        (0xbd00_6be0u32, 12i64, 0xbd40_0100u32, 0x3c75_c290u32),
        (0xbd00_6fe9, 0xa4, 0xbd40_0109, 0x3c88_8889),
    ] {
        let loc = offsets(&[store]);
        if loc.len() != 1 || loc[0] < start + back {
            return None;
        }
        let addr = address(loc[0] - back, loc[0] - back + 4, load, 4)?;
        if !(ro_off <= addr && addr <= data_off - 4) || word(img, addr) != lit {
            return None;
        }
    }
    let sleep = sites[0] + wait.len() as i64;
    let mut module = crate::matching::Image::new(img, text_end).ok()?;
    let tick = "_ZN2nn2os13GetSystemTickEv";
    for (at, name) in [
        (sleep, "_ZN2nn2os11SleepThreadENS_8TimeSpanE"),
        (sleep + 4, tick),
        (present[0] - 0x2c, tick),
    ] {
        let inst = word(img, at);
        if (inst & 0xfc00_0000) != 0x9400_0000 {
            return None;
        }
        let target = at + 4 * (((inst & 0x01ff_ffff) as i64) - ((inst & 0x0200_0000) as i64));
        if module.plt_import(target).as_deref() != Some(name) {
            return None;
        }
    }
    Some(interval)
}

/// Locate the startup read for Level-5 loops that cache their interval: `Some((load_off, interval_va))`.
pub fn level5_startup_interval(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    image_end: i64,
) -> Option<(i64, i64)> {
    let (start, size) = crate::fde::defined(img)
        .get("nnMain")
        .copied()
        .unwrap_or((0, 0));
    let end = start + size;
    if !(0 < start && start < end && end <= text_end) {
        return None;
    }
    let addr = |at: i64, reg: u32, load_at: i64, opcode: u32, scale: i64| -> Option<i64> {
        let (hi, lo) = (word(img, at), word(img, load_at));
        if (hi & 0x9f00_001f) != (0x9000_0000 | reg) || (lo & 0xffc0_03ff) != opcode {
            return None;
        }
        Some(adrp_page(hi, at) + (((lo >> 10) & 0xfff) as i64) * scale)
    };
    let target = |at: i64, bits: u32, shift: u32| -> i64 {
        let mask = (1i64 << bits) - 1;
        let imm = ((word(img, at) >> shift) as i64) & mask;
        at + 4 * (imm - ((imm << 1) & (1i64 << bits)))
    };
    let sites = |ws: &[u32], lo: i64, hi: i64| -> Vec<i64> {
        let pat = words_pat(ws);
        aligned_sites(&img[lo as usize..hi as usize], &pat, (hi - lo) as usize)
            .into_iter()
            .map(|at| lo + at as i64)
            .collect()
    };
    let literal = |adrp_at: i64, reg: u32, load_at: i64, opcode: u32, value: u32| -> bool {
        addr(adrp_at, reg, load_at, opcode, 4)
            .is_some_and(|at| ro_off <= at && at <= data_off - 4 && word(img, at) == value)
    };

    let arith = sites(&[0x5100_0688, 0x1e23_0100], start, end);
    if arith.len() != 1 {
        return None;
    }
    let calc = arith[0];
    let load = calc - 0x20;
    let cache = calc + 0xc8;
    if load - 12 < start || cache + 8 > end {
        return None;
    }
    let interval = addr(load, 8, load + 4, 0x3940_0114, 1)?;
    if !(data_off <= interval && interval < image_end - 1) {
        return None;
    }
    if (word(img, load + 8) & 0x9f00_001f) != 0x9000_0008
        || (word(img, load + 12) & 0xffc0_03ff) != 0xf940_0100
        || (
            word(img, load + 16),
            word(img, load + 20),
            word(img, load + 24),
        ) != (0xf940_0008, 0xf940_2508, 0xd63f_0100)
        || (word(img, calc + 16), word(img, calc + 20)) != (0x3400_00b4, 0x1e23_0281)
        || (word(img, calc + 28), word(img, calc + 32)) != (0x1e21_1841, 0x1400_0002)
        || !literal(calc + 12, 9, calc + 24, 0xbd40_0122, SIXTY)
        || !literal(calc + 12, 9, calc + 36, 0xbd40_0121, SIXTY)
        || !literal(calc + 48, 8, calc + 64, 0xbd40_0108, 0x3c88_8889)
        || !literal(calc + 60, 9, calc + 80, 0xbd40_0121, 0x3c75_c290)
        || word(img, calc + 72) != 0x1e28_0800
    {
        return None;
    }
    let (add_w, store, jump) = (word(img, calc + 84), word(img, cache), word(img, cache + 4));
    let budget = add_w & 31;
    if (add_w & 0xffff_ffe0) != 0x1e21_2800
        || !matches!(budget, 11 | 12)
        || (store & 0xffc0_03ff) != 0xb900_03f4
        || (jump & 0xfc00_0000) != 0x1400_0000
    {
        return None;
    }
    let loop_at = target(cache + 4, 26, 0);
    if !(cache + 8 <= loop_at && loop_at < end) {
        return None;
    }
    let waits = sites(&[0x1e2d_3900, 0x1e20_2000 | (budget << 16)], loop_at, end);
    if waits.len() != 1 {
        return None;
    }
    let wait = waits[0];
    let sleep = wait + 0x3c;
    if wait - 0x14 < loop_at
        || sleep + 8 > end
        || addr(wait - 16, 8, wait - 12, 0x3940_0108, 1) != Some(interval + 1)
        || (word(img, wait - 20) & 0xff00_0000) != 0x3400_0000
        || word(img, wait + 16) != (0x1e20_3800 | (budget << 5))
        || (
            word(img, sleep - 20),
            word(img, sleep - 16),
            word(img, sleep - 12),
        ) != (0x5288_4809, 0x72a0_01e9, 0x9ba9_7d00)
    {
        return None;
    }
    let backs: Vec<i64> = ((sleep + 8)..end)
        .step_by(4)
        .filter(|&at| (word(img, at) & 0xfff8_001f) == 0x3700_0000 && target(at, 14, 5) == loop_at)
        .collect();
    if backs.len() != 1 {
        return None;
    }
    let present = sites(&[0xf940_0008, 0xfd00_3800, 0xf940_4508], loop_at, wait);
    if present.len() != 1 {
        return None;
    }
    let call = present[0];
    let mv = word(img, call + 12);
    let reg = (mv >> 16) & 31;
    let stack_load = 0xb940_0000 | (store & 0x003f_ffe0);
    let wait_reg = word(img, wait - 20) & 31;
    if call - 36 < loop_at
        || (mv & 0xffe0_ffff) != 0x2a00_03e1
        || !(19..=28).contains(&reg)
        || word(img, call + 16) != 0xd63f_0100
        || sites(&[stack_load | reg], loop_at, call).is_empty()
        || (wait_reg != reg && sites(&[stack_load | wait_reg], call, wait - 20).is_empty())
        || (loop_at..end)
            .step_by(4)
            .any(|at| (word(img, at) & !31) == (store & !31))
    {
        return None;
    }
    let get_tick = "_ZN2nn2os13GetSystemTickEv";
    let mut module = crate::matching::Image::new(img, text_end).ok()?;
    for (at, name) in [
        (load - 12, get_tick),
        (call - 36, get_tick),
        (sleep, "_ZN2nn2os11SleepThreadENS_8TimeSpanE"),
        (sleep + 4, get_tick),
    ] {
        if (word(img, at) & 0xfc00_0000) != 0x9400_0000
            || module.plt_import(target(at, 26, 0)).as_deref() != Some(name)
        {
            return None;
        }
    }
    Some((load, interval))
}

/// Find FromSoftware's `CSFlipper` target frame-time table in `.rodata` without a build ID:
/// `(Some(table_off), count, why)` or `(None, 0, why)`.
pub fn fromsoft_flipper_table(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
) -> (Option<i64>, i64, String) {
    let flip_utf16: Vec<u8> = "Game.FlipMode\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let vfr_utf16: Vec<u8> = "Game.IsVFRMode\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    if memchr::memmem::find(img, b"CSFlipper\0").is_none()
        || memchr::memmem::find(img, &flip_utf16).is_none()
        || memchr::memmem::find(img, &vfr_utf16).is_none()
    {
        return (None, 0, String::new());
    }
    const COUNT: usize = 10;
    const SPAN: i64 = (COUNT * 4) as i64;
    const DT30: u32 = 0x3d08_8889;
    const DT60: u32 = 0x3c88_8889;
    const DT120: u32 = 0x3c08_8889;
    let head = words_pat(&[DT30, DT60]);
    let mut cands: Vec<i64> = Vec::new();
    let mut pos = ro_off.max(0) as usize;
    let hi = (data_off.max(0) as usize).min(img.len());
    while pos + SPAN as usize <= hi {
        let end_search = hi - SPAN as usize + head.len();
        let Some(rel) = memchr::memmem::find(&img[pos..end_search], &head) else {
            break;
        };
        let at = pos + rel;
        pos = at + 1;
        if (at & 3) != 0 {
            continue;
        }
        let ws: Vec<u32> = (0..COUNT).map(|k| word(img, (at + k * 4) as i64)).collect();
        if ws[8] == DT120
            && ws
                .iter()
                .all(|&w| (0.008f32..=0.05f32).contains(&f32::from_bits(w)))
        {
            cands.push(at as i64);
        }
    }
    if cands.is_empty() {
        return (None, 0, String::new());
    }
    let cand_set: std::collections::HashSet<i64> = cands.iter().copied().collect();
    let cand_pages: std::collections::HashSet<i64> = cands.iter().map(|&c| c & !0xfff).collect();
    let te = (text_end.max(0) as usize).min(img.len()) & !3;
    let insns: Vec<u32> = img[..te]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect();
    let w_at = |pc: i64| insns[(pc >> 2) as usize];

    let resolve_adrp_add = |start_pc: i64, end_pc: i64, reg: u32| -> Option<i64> {
        let mut k = end_pc - 4;
        while k >= start_pc.max(0) {
            let u = w_at(k);
            if (u & 0xffc0_0000) == 0x9100_0000 && (u & 31) == reg {
                let rn = (u >> 5) & 31;
                let lo = ((u >> 10) & 0xfff) as i64;
                let mut k2 = k - 4;
                while k2 >= start_pc.max(0) {
                    let v = w_at(k2);
                    if is_adrp(v) && (v & 31) == rn {
                        return Some(adrp_page(v, k2) + lo);
                    }
                    if writes(v) == Some(rn) {
                        return None;
                    }
                    k2 -= 4;
                }
                return None;
            }
            if writes(u) == Some(reg) {
                return None;
            }
            k -= 4;
        }
        None
    };

    let mut refs: std::collections::HashMap<i64, Vec<(i64, u32)>> =
        cands.iter().map(|&c| (c, Vec::new())).collect();
    for (idx, &u) in insns.iter().enumerate() {
        if !is_adrp(u) {
            continue;
        }
        let pc = (idx * 4) as i64;
        let page = adrp_page(u, pc);
        if !cand_pages.contains(&page) {
            continue;
        }
        let rd = u & 31;
        for j in 1..8usize {
            if idx + j >= insns.len() {
                break;
            }
            let v = insns[idx + j];
            if (v & 0xffc0_0000) == 0x9100_0000 && ((v >> 5) & 31) == rd {
                let tgt = page + ((v >> 10) & 0xfff) as i64;
                if cand_set.contains(&tgt) {
                    refs.get_mut(&tgt)
                        .unwrap()
                        .push((pc + (j * 4) as i64, v & 31));
                    break;
                }
            }
            if writes(v) == Some(rd) {
                break;
            }
        }
    }

    let Ok(ranges) = crate::fde::fde_ranges(img) else {
        return (None, 0, String::new());
    };
    let starts: Vec<i64> = ranges.iter().map(|&(s, _)| s).collect();
    let Ok(mut module) = crate::matching::Image::new(img, text_end) else {
        return (None, 0, String::new());
    };

    let mut verified: Vec<(i64, i64)> = Vec::new();
    for &tbl in &cands {
        let sites = &refs[&tbl];
        if sites.is_empty() {
            continue;
        }
        let mut ok_sites: Vec<i64> = Vec::new();
        let mut bad = false;
        for &(add_pc, reg_a) in sites {
            let mut ldr_s: Option<(i64, u32, u32)> = None;
            for pc in (add_pc + 4..text_end.min(add_pc + 36)).step_by(4) {
                let u = w_at(pc);
                if (u & 0xffe0_cc00) == 0xbc60_4800
                    && ((u >> 5) & 31) == reg_a
                    && ((u >> 12) & 1) != 0
                {
                    ldr_s = Some((pc, u & 31, (u >> 16) & 31));
                    break;
                }
                if writes(u) == Some(reg_a) {
                    break;
                }
            }
            let Some((ldr_pc, sreg, mreg)) = ldr_s else {
                bad = true;
                break;
            };
            let has_store = (ldr_pc + 4..text_end.min(ldr_pc + 36))
                .step_by(4)
                .any(|pc| (w_at(pc) & 0xffc0_001f) == (0xbd00_0000 | sreg));
            let mut has_itv = false;
            for pc in ((ldr_pc - 24).max(0)..text_end.min(ldr_pc + 28)).step_by(4) {
                let u = w_at(pc);
                if (u & 0xffe0_cc00) == 0xb860_4800
                    && ((u >> 16) & 31) == mreg
                    && ((u >> 12) & 1) != 0
                {
                    let reg_b = (u >> 5) & 31;
                    if let Some(itv_tbl) = resolve_adrp_add((pc - 40).max(0), pc, reg_b)
                        && ro_off <= itv_tbl
                        && itv_tbl + SPAN <= data_off
                        && (itv_tbl & 3) == 0
                    {
                        let itvs: Vec<u32> = (0..COUNT)
                            .map(|k| word(img, itv_tbl + (k * 4) as i64))
                            .collect();
                        if itvs.iter().all(|&v| v <= 4) && itvs[0] >= 1 && itvs[8] == 0 {
                            has_itv = true;
                            break;
                        }
                    }
                }
            }
            if !(has_store && has_itv) {
                bad = true;
                break;
            }
            let fi = starts.partition_point(|&s| s <= ldr_pc);
            if fi == 0 {
                bad = true;
                break;
            }
            let (fstart, fend) = ranges[fi - 1];
            if !(fstart <= ldr_pc && ldr_pc < fend) {
                bad = true;
                break;
            }
            let mut has_tick = false;
            for pc in (fstart..fend.min(text_end)).step_by(4) {
                let u = w_at(pc);
                if (u & 0xfc00_0000) == 0x9400_0000 {
                    let mut imm = (u & 0x03ff_ffff) as i64;
                    if (imm & 0x0200_0000) != 0 {
                        imm -= 0x0400_0000;
                    }
                    let tgt = pc + imm * 4;
                    if module.plt_import(tgt).as_deref() == Some("_ZN2nn2os13GetSystemTickEv") {
                        has_tick = true;
                        break;
                    }
                }
            }
            if !has_tick {
                bad = true;
                break;
            }
            ok_sites.push(ldr_pc);
        }
        if !bad && !ok_sites.is_empty() {
            verified.push((tbl, ok_sites[0]));
        }
    }
    if verified.is_empty() {
        return (None, 0, String::new());
    }
    if verified.len() > 1 {
        let desc: Vec<String> = verified
            .iter()
            .map(|(t, _)| format!("main+{t:#x}"))
            .collect();
        return (
            None,
            0,
            format!(
                "[RED] FromSoftware CSFlipper frame-time tables {} qualify",
                desc.join(", ")
            ),
        );
    }
    let (tbl, site) = verified[0];
    (
        Some(tbl),
        COUNT as i64,
        format!(
            "FromSoftware CSFlipper frame-time table at main+{tbl:#x} ({COUNT} slots, reader at main+{site:#x})"
        ),
    )
}

/// Find Next Level Games' 33.333332f ms frame-limiter target in `.rodata`.
pub fn find_nlg_limiter(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
) -> (Option<i64>, String) {
    let need = [
        b"_ZN2nn2os11SleepThreadENS_8TimeSpanE\0".as_slice(),
        b"_ZN2nn2os13GetSystemTickEv\0".as_slice(),
        b"_ZN2nn2os11GetTlsValueENS0_7TlsSlotE\0".as_slice(),
    ];
    if !need.iter().all(|s| memchr::memmem::find(img, s).is_some()) {
        return (None, String::new());
    }
    let Ok(mut module) = crate::matching::Image::new(img, text_end) else {
        return (None, String::new());
    };
    let s1: std::collections::BTreeSet<i64> = module
        .callers("_ZN2nn2os11SleepThreadENS_8TimeSpanE")
        .into_iter()
        .map(|(f, _)| f)
        .collect();
    let s2: std::collections::BTreeSet<i64> = module
        .callers("_ZN2nn2os13GetSystemTickEv")
        .into_iter()
        .map(|(f, _)| f)
        .collect();
    let s3: std::collections::BTreeSet<i64> = module
        .callers("_ZN2nn2os11GetTlsValueENS0_7TlsSlotE")
        .into_iter()
        .map(|(f, _)| f)
        .collect();
    let cands: Vec<i64> = s1
        .into_iter()
        .filter(|f| s2.contains(f) && s3.contains(f))
        .collect();
    if cands.is_empty() {
        return (None, String::new());
    }

    let mut hits: std::collections::BTreeMap<i64, (i64, i64)> = std::collections::BTreeMap::new();
    for start in cands {
        let end = module.functions[&start];
        if !(start..end)
            .step_by(4)
            .any(|pc| (word(img, pc) & 0xffff_fc1f) == 0x7101_041f)
        {
            continue;
        }
        let mut pages: std::collections::HashMap<u32, i64> = std::collections::HashMap::new();
        let mut addrs: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        for pc in (start..end).step_by(4) {
            let w = word(img, pc);
            if is_adrp(w) {
                pages.insert(w & 31, adrp_page(w, pc));
                continue;
            }
            if (w & 0xffc0_0000) == 0xbd40_0000 {
                let rn = (w >> 5) & 31;
                if let Some(&pg) = pages.get(&rn) {
                    let addr = pg + (((w >> 10) & 0xfff) as i64) * 4;
                    if ro_off <= addr && addr <= data_off - 4 && (addr & 3) == 0 {
                        let fval = f32::from_bits(word(img, addr));
                        if (fval - 1000.0f32 / 30.0f32).abs() < 0.001 {
                            addrs.insert(addr);
                        }
                    }
                }
            }
            if let Some(r) = writes(w) {
                pages.remove(&r);
            }
        }
        if addrs.len() == 1 {
            hits.insert(*addrs.iter().next().unwrap(), (start, end));
        } else if addrs.len() > 1 {
            return (
                None,
                format!(
                    "[RED] NLG frame limiter: {} targets inside {start:#x}",
                    addrs.len()
                ),
            );
        }
    }
    if hits.is_empty() {
        return (None, String::new());
    }
    if hits.len() != 1 {
        let desc: Vec<String> = hits.keys().map(|a| format!("main+{a:#x}")).collect();
        return (
            None,
            format!(
                "[RED] NLG frame limiter: ambiguous targets {}",
                desc.join(", ")
            ),
        );
    }
    let (&target, &(fn_start, fn_end)) = hits.iter().next().unwrap();

    let mut pages: std::collections::HashMap<u32, i64> = std::collections::HashMap::new();
    for pc in (0..text_end).step_by(4) {
        let w = word(img, pc);
        if is_adrp(w) {
            pages.insert(w & 31, adrp_page(w, pc));
            continue;
        }
        if (w & 0xffc0_0000) == 0xbd40_0000 {
            let rn = (w >> 5) & 31;
            if let Some(&pg) = pages.get(&rn)
                && pg + (((w >> 10) & 0xfff) as i64) * 4 == target
                && !(fn_start <= pc && pc < fn_end)
            {
                return (
                    None,
                    format!(
                        "[RED] NLG frame limiter: main+{target:#x} is also read at main+{pc:#x}"
                    ),
                );
            }
        }
        if let Some(r) = writes(w) {
            pages.remove(&r);
        }
    }
    (
        Some(target),
        format!("NLG frame limiter target at main+{target:#x} (in main+{fn_start:#x})"),
    )
}

/// Find Criterion's 60 fps mode flag, game step pointer, and frame ticks offset:
/// `(Some((mode_off, step_ptr, ticks_off)), reason)`.
pub fn find_criterion_timing(
    img: &[u8],
    text_end: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<(i64, i64, i64)>, String) {
    if memchr::memmem::find(img, b"_ZN2nn2os13GetSystemTickEv\0").is_none() {
        return (None, String::new());
    }
    let Ok(mut module) = crate::matching::Image::new(img, text_end) else {
        return (None, String::new());
    };
    let gt_callers: std::collections::BTreeMap<i64, Vec<i64>> = module
        .callers("_ZN2nn2os13GetSystemTickEv")
        .into_iter()
        .collect();
    if gt_callers.is_empty() {
        return (None, String::new());
    }

    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort_unstable();
    let fn_of = |pc: i64| -> Option<i64> {
        if module.functions.contains_key(&pc) {
            return Some(pc);
        }
        let i = starts.partition_point(|&s| s <= pc);
        if i > 0 {
            let s = starts[i - 1];
            if s <= pc && pc < module.functions[&s] {
                return Some(s);
            }
        }
        None
    };

    let mov_imm32 = |lo: u32, hi: u32, reg: u32| -> Option<i64> {
        if (hi & 0xffe0_001f) == (0x72a0_0000 | reg) && (lo & 0xffe0_001f) == (0x5280_0000 | reg) {
            return Some((((lo >> 5) & 0xffff) | (((hi >> 5) & 0xffff) << 16)) as i64);
        }
        if (hi & 0xffe0_001f) == (0x5280_0000 | reg) {
            return Some(((hi >> 5) & 0xffff) as i64);
        }
        None
    };

    let reg_plus_offset_into_x0 = |call_pc: i64, base_reg: u32| -> Option<i64> {
        for back in (4..48i64).step_by(4) {
            let pc = call_pc - back;
            if pc < 0 {
                break;
            }
            let w = word(img, pc);
            if (w & 0xff80_03ff) == (0x9100_0000 | (base_reg << 5)) {
                let sh = if ((w >> 22) & 1) != 0 { 12 } else { 0 };
                return Some((((w >> 10) & 0xfff) as i64) << sh);
            }
            if (w & 0xffe0_ffff) == (0x8b20_6000 | (base_reg << 5))
                || (w & 0xffe0_ffff) == (0x8b00_0000 | (base_reg << 5))
            {
                let mreg = (w >> 16) & 31;
                if pc >= 8
                    && let Some(v) = mov_imm32(word(img, pc - 8), word(img, pc - 4), mreg)
                {
                    return Some(v);
                }
            }
        }
        None
    };

    let mut spin_cands: Vec<i64> = Vec::new();
    for (&f, offs) in &gt_callers {
        if offs.len() < 2 {
            continue;
        }
        let end = module.functions[&f];
        let mut base_reg: Option<u32> = None;
        for pc in (f..(f + 64).min(end)).step_by(4) {
            let w = word(img, pc);
            if (w & 0xffff_ffe0) == 0xaa00_03e0 {
                base_reg = Some(w & 31);
            }
        }
        let Some(base_reg) = base_reg else {
            continue;
        };
        let has_20 = (f..end).step_by(4).any(|pc| {
            let w = word(img, pc);
            (w & 0xffc0_03e0) == (0xf940_0000 | (base_reg << 5))
                && (((w >> 10) & 0xfff) * 8) == 0x20
        });
        let has_28 = (f..end).step_by(4).any(|pc| {
            let w = word(img, pc);
            (w & 0xffc0_03e0) == (0x6940_0000 | (base_reg << 5)) && (((w >> 15) & 0x7f) * 4) == 0x28
        });
        let mut has_back_loop = false;
        'outer: for &off in offs {
            let bl_pc = f + off;
            for pc in ((bl_pc + 4)..(bl_pc + 48).min(end)).step_by(4) {
                let w = word(img, pc);
                if (w & 0xff00_0010) == 0x5400_0000 {
                    let mut imm = ((w >> 5) & 0x7ffff) as i64;
                    if (imm & 0x40000) != 0 {
                        imm -= 0x80000;
                    }
                    let tgt = pc + imm * 4;
                    if f <= tgt && tgt <= bl_pc {
                        has_back_loop = true;
                        break 'outer;
                    }
                }
            }
        }
        if has_20 && has_28 && has_back_loop {
            spin_cands.push(f);
        }
    }
    if spin_cands.is_empty() {
        return (None, String::new());
    }
    if spin_cands.len() != 1 {
        return (
            None,
            format!(
                "[RED] Criterion timing: expected 1 spin waiter, found {}",
                spin_cands.len()
            ),
        );
    }
    let spin_fn = spin_cands[0];

    let bls = bl_targets_map(img, text_end);
    let tick_sites = bls.get(&spin_fn).cloned().unwrap_or_default();
    let tick_fns: std::collections::BTreeSet<i64> =
        tick_sites.iter().filter_map(|&pc| fn_of(pc)).collect();
    if tick_fns.len() != 1 || tick_sites.len() != 1 {
        return (
            None,
            format!(
                "[RED] Criterion timing: expected 1 tick caller of {spin_fn:#x}, found {}",
                tick_fns.len()
            ),
        );
    }
    let tick_fn = *tick_fns.iter().next().unwrap();
    let spin_call = tick_sites[0];
    let tick_end = module.functions[&tick_fn];

    let self_regs: Vec<u32> = (tick_fn..(tick_fn + 48).min(tick_end))
        .step_by(4)
        .filter(|&pc| (word(img, pc) & 0xffff_ffe0) == 0xaa00_03e0)
        .map(|pc| word(img, pc) & 31)
        .collect();
    if self_regs.is_empty() {
        return (
            None,
            format!("[RED] Criterion timing: no self register in {tick_fn:#x}"),
        );
    }
    let mut found_timer: Option<(i64, u32)> = None;
    for &sr in self_regs.iter().rev() {
        if let Some(off) = reg_plus_offset_into_x0(spin_call, sr) {
            found_timer = Some((off, sr));
            break;
        }
    }
    let Some((timer_off, self_reg)) = found_timer else {
        return (
            None,
            format!("[RED] Criterion timing: cannot decode timer offset before {spin_call:#x}"),
        );
    };
    let has_step_read = ((spin_call + 4)..tick_end).step_by(4).any(|pc| {
        let w = word(img, pc);
        (w & 0xffc0_03e0) == (0x2d40_0000 | (self_reg << 5)) && (((w >> 15) & 0x7f) * 4) == 0x50
    });
    if !has_step_read {
        return (
            None,
            format!("[RED] Criterion timing: missing step pair load in {tick_fn:#x}"),
        );
    }

    let mut mode_fields: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for pc in (tick_fn..spin_call).step_by(4) {
        let w = word(img, pc);
        if (w >> 26) != 0x25 {
            continue;
        }
        let imm = ((w & 0x03ff_ffff) as i64) - (((w & 0x0200_0000) as i64) << 1);
        let callee = pc + imm * 4;
        if !(0 <= callee && callee <= text_end - 12) {
            continue;
        }
        let (g0, g1, g2) = (
            word(img, callee),
            word(img, callee + 4),
            word(img, callee + 8),
        );
        if g2 != 0xd65f_03c0 || g0 != 0xf940_0408 || (g1 & 0xffc0_03ff) != 0xf940_0100 {
            continue;
        }
        for q in ((pc + 4)..(pc + 32).min(spin_call)).step_by(4) {
            let u = word(img, q);
            if (u & 0xffc0_03e0) == 0xb940_0000 {
                let mreg = u & 31;
                let foff = (((u >> 10) & 0xfff) as i64) * 4;
                if ((q + 4)..(q + 24).min(spin_call))
                    .step_by(4)
                    .any(|r| word(img, r) == (0x7100_041f | (mreg << 5)))
                {
                    mode_fields.insert(foff);
                }
                break;
            }
        }
    }
    if mode_fields.len() != 1 {
        return (
            None,
            format!(
                "[RED] Criterion timing: expected 1 mode field in {tick_fn:#x}, found {}",
                mode_fields.len()
            ),
        );
    }
    let mode_field = *mode_fields.iter().next().unwrap();

    let main_calls = bls.get(&tick_fn).cloned().unwrap_or_default();
    let main_fns: std::collections::BTreeSet<i64> =
        main_calls.iter().filter_map(|&pc| fn_of(pc)).collect();
    if main_fns.len() != 1 {
        return (
            None,
            format!(
                "[RED] Criterion timing: expected 1 caller of {tick_fn:#x}, found {}",
                main_fns.len()
            ),
        );
    }
    let fn_main = *main_fns.iter().next().unwrap();
    let first_tick_call = *main_calls.iter().min().unwrap();

    let mut env_bases: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for pc in (fn_main..first_tick_call.saturating_sub(12)).step_by(4) {
        let Some(tgt) = adrp_add_target(img, pc) else {
            continue;
        };
        if tgt < data_off {
            continue;
        }
        let reg = word(img, pc) & 31;
        let (u0, b0, u1, b1) = (
            word(img, pc + 8),
            word(img, pc + 12),
            word(img, pc + 16),
            word(img, pc + 20),
        );
        if u0 == (0xaa00_03e0 | (reg << 16)) && (b0 >> 26) == 0x25 && u1 == u0 && (b1 >> 26) == 0x25
        {
            env_bases.insert(tgt);
        }
    }
    if env_bases.len() != 1 {
        return (
            None,
            format!(
                "[RED] Criterion timing: expected 1 env base in {fn_main:#x}, found {}",
                env_bases.len()
            ),
        );
    }
    let env_base = *env_bases.iter().next().unwrap();

    let mut step_ptrs: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for pc in (fn_main.max(first_tick_call - 32)..first_tick_call).step_by(4) {
        let w = word(img, pc);
        if (w >> 26) != 0x25 {
            continue;
        }
        let imm = ((w & 0x03ff_ffff) as i64) - (((w & 0x0200_0000) as i64) << 1);
        let setup_fn = pc + imm * 4;
        if !(0 <= setup_fn && setup_fn < text_end) {
            continue;
        }
        let Some(&setup_end) = module.functions.get(&setup_fn) else {
            continue;
        };
        let mut load_targets: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        for q in ((pc + 4)..first_tick_call).step_by(4) {
            let wq = word(img, q);
            if (wq & 0xffc0_001f) == 0xf940_0000 {
                let breg = (wq >> 5) & 31;
                let imm8 = (((wq >> 10) & 0xfff) as i64) * 8;
                let mut k = q - 4;
                while k >= fn_main.max(q - 36) {
                    let wk = word(img, k);
                    if is_adrp(wk) && (wk & 31) == breg {
                        load_targets.insert(adrp_page(wk, k) + imm8);
                        break;
                    }
                    if writes(wk) == Some(breg) {
                        break;
                    }
                    k -= 4;
                }
            }
        }
        for q in (setup_fn..setup_end.saturating_sub(8)).step_by(4) {
            let Some(cand) = adrp_add_target(img, q) else {
                continue;
            };
            if cand < data_off || !load_targets.contains(&(cand + 8)) {
                continue;
            }
            let r_ptr = word(img, q) & 31;
            let has_st0 = ((q + 8)..setup_end)
                .step_by(4)
                .any(|r| (word(img, r) & 0xffff_ffe0) == (0xf900_0000 | (r_ptr << 5)));
            let has_st8 = ((q + 8)..setup_end)
                .step_by(4)
                .any(|r| (word(img, r) & 0xffff_ffe0) == (0xf900_0400 | (r_ptr << 5)));
            let has_env = ((q + 8)..(q + 24).min(setup_end)).step_by(4).any(|r| {
                let wr = word(img, r);
                (wr & 0xffc0_03e0) == (0x9100_0000 | (r_ptr << 5))
                    && cand + (((wr >> 10) & 0xfff) as i64) == env_base
            });
            if has_st0 && has_st8 && has_env {
                step_ptrs.insert(cand);
            }
        }
    }
    if step_ptrs.len() != 1 {
        return (
            None,
            format!(
                "[RED] Criterion timing: expected 1 step pointer via {fn_main:#x}, found {}",
                step_ptrs.len()
            ),
        );
    }
    let step_ptr = *step_ptrs.iter().next().unwrap();
    let mode_off = env_base + mode_field;
    let ticks_off = timer_off + 0x18;
    if !(data_off <= mode_off
        && mode_off <= data_end - 4
        && data_off <= step_ptr
        && step_ptr <= data_end - 16)
    {
        return (
            None,
            format!(
                "[RED] Criterion timing: mode {mode_off:#x} or step_ptr {step_ptr:#x} outside writable data"
            ),
        );
    }
    (
        Some((mode_off, step_ptr, ticks_off)),
        format!(
            "Criterion timing: mode main+{mode_off:#x}, step [main+{step_ptr:#x}], ticks +{ticks_off:#x}"
        ),
    )
}

const SLEEP_THREAD: &str = "_ZN2nn2os11SleepThreadENS_8TimeSpanE";
const RET: u32 = 0xd65f_03c0;
const RETAA: u32 = 0xd65f_0fff;

fn is_br(u: u32) -> bool {
    u & 0xffff_fc1f == 0xd61f_0000
}
fn is_blr(u: u32) -> bool {
    u & 0xffff_fc1f == 0xd63f_0000
}
fn is_bl(u: u32) -> bool {
    u >> 26 == 0x25
}
/// `b` or `bl`
fn is_b_or_bl(u: u32) -> bool {
    u & 0x7c00_0000 == 0x1400_0000
}
/// `add xD, xN, #imm{, lsl #12}`: the immediate
fn add_imm(u: u32) -> i64 {
    (((u >> 10) & 0xfff) << (12 * ((u >> 22) & 1))) as i64
}
/// The word offsets before `pc`, nearest first, down to `lo`
fn before(pc: i64, lo: i64) -> impl Iterator<Item = i64> {
    (lo..=pc - 4).rev().step_by(4)
}

/// The address `adrp xR` (+ one `add xR, xR, #lo`) gives in the words before `k`, plus `extra`
fn adrp_add_before(
    img: &[u8],
    lo: i64,
    k: i64,
    reg: u32,
    extra: i64,
    allow_bl: bool,
) -> Option<i64> {
    let (mut off, mut r) = (extra, reg);
    for j in before(k, lo) {
        let u = word(img, j);
        if u == RET || u == RETAA || is_br(u) || (!allow_bl && (is_bl(u) || is_blr(u))) {
            return None;
        }
        if is_adrp(u) && u & 31 == r {
            return Some(adrp_page(u, j) + off);
        }
        if u & 0xff80_0000 == 0x9100_0000 && u & 31 == r && off == extra {
            off += add_imm(u);
            r = (u >> 5) & 31;
            continue;
        }
        if writes(u) == Some(r) {
            return None;
        }
    }
    None
}

/// CryEngine's `sys_MaxFPS` (the int32 its console variable keeps in main's data) and the shortest frame of Saber's render thread (a float, in seconds): `(Some((max_fps, period)), reason)`
/// (`find_cryengine_fps`, nxnative 34487b96: Kingdom Come: Deliverance)
///
/// The first is anchored on `IConsole::Register("sys_MaxFPS", &var, default, ...)`, the second on the wait `SleepThread((int64)((period - elapsed) * 1e6f) * 1000)`.
pub fn find_cryengine_fps(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    data_end: i64,
) -> (Option<(i64, Option<i64>)>, String) {
    let mut module = None;
    cryengine_fps(img, text_end, ro_off, data_off, data_end, &mut |target| {
        module
            .get_or_insert_with(|| crate::matching::Image::new(img, text_end).ok())
            .as_mut()
            .is_some_and(|m| m.plt_import(target).as_deref() == Some(SLEEP_THREAD))
    })
}

/// [`find_cryengine_fps`], `is_sleep` telling whether a `bl` target is `SleepThread`'s PLT entry
fn cryengine_fps(
    img: &[u8],
    text_end: i64,
    ro_off: i64,
    data_off: i64,
    data_end: i64,
    is_sleep: &mut dyn FnMut(i64) -> bool,
) -> (Option<(i64, Option<i64>)>, String) {
    const NAME: &[u8] = b"sys_MaxFPS\0";
    let mut names = Vec::new();
    let mut at = super::find(img, NAME, ro_off, data_off);
    while let Some(a) = at {
        if a as i64 == ro_off || img[a - 1] == 0 {
            names.push(a as i64);
        }
        at = super::find(img, NAME, a as i64 + 1, data_off);
    }
    if names.is_empty() {
        return (None, String::new());
    }
    let in_data = |va: i64| data_off <= va && va <= data_end - 4 && va & 3 == 0;

    // global → where its name is loaded
    let mut found = std::collections::BTreeMap::new();
    for pc in (0..text_end).step_by(4) {
        let u = word(img, pc);
        // add x1, xN, #lo
        if u & 0xffc0_001f != 0x9100_0001 || (u >> 5) & 31 == 31 {
            continue;
        }
        let lo = add_imm(u);
        if !names.iter().any(|n| n & 0xfff == lo) {
            continue;
        }
        let name = adrp_add_before(img, 0.max(pc - 32), pc, (u >> 5) & 31, lo, false);
        if name.is_some_and(|n| names.contains(&n))
            && let Some(var) = registered_int(img, pc, text_end, &in_data)
        {
            found.insert(var, pc);
        }
    }
    let Some((&max_fps, site)) = found.first_key_value() else {
        return (None, String::new());
    };
    if found.len() > 1 {
        return (
            None,
            "[RED] multiple CryEngine sys_MaxFPS globals qualify".into(),
        );
    }

    let mut periods = std::collections::BTreeMap::new();
    if memchr::memmem::find(img, format!("{SLEEP_THREAD}\0").as_bytes()).is_some() {
        for pc in (0..text_end).step_by(4) {
            // fcvtzs xD, sN
            if word(img, pc) & 0xffff_fc00 == 0x9e38_0000
                && let Some((va, k)) =
                    render_period(img, pc, text_end, (ro_off, data_off), &in_data, is_sleep)
            {
                periods.insert(va, k);
            }
        }
    }
    if periods.len() > 1 {
        return (
            None,
            "[RED] multiple CryEngine render-period globals qualify".into(),
        );
    }
    let mut why = format!("CryEngine sys_MaxFPS at main+{max_fps:#x} (reg {site:#x})");
    let period = periods.first_key_value();
    if let Some((va, k)) = period {
        why.push_str(&format!(", render period at main+{va:#x} (sleep {k:#x})"));
    }
    (Some((max_fps, period.map(|p| *p.0))), why)
}

/// The variable of the `IConsole::Register(name, &var, default, ...)` whose name is loaded into x1 at `pc`: a virtual call through [x0], an immediate in w3, a global of main's data in x2
fn registered_int(
    img: &[u8],
    pc: i64,
    text_end: i64,
    in_data: &dyn Fn(i64) -> bool,
) -> Option<i64> {
    let ends = |u: u32| u == RET || u == RETAA || is_b_or_bl(u) || is_br(u);
    let call = (pc + 4..text_end.min(pc + 64))
        .step_by(4)
        .take_while(|&k| !ends(word(img, k)))
        .find(|&k| is_blr(word(img, k)))?;
    let table = (word(img, call) >> 5) & 31;
    // the start of the call's own straight line of code
    let lo = 0.max(pc - 40);
    let lo = before(pc, lo)
        .find(|&k| {
            let u = word(img, k);
            ends(u)
                || is_blr(u)
                || u & 0x7e00_0000 == 0x3400_0000 // cbz, cbnz
                || u & 0x7e00_0000 == 0x3600_0000 // tbz, tbnz
                || u & 0xff00_0010 == 0x5400_0000 // b.cond
        })
        .map_or(lo, |k| k + 4);
    let (mut base, mut through_x0, mut default, mut var) = (None, false, false, None);
    for k in before(call, lo) {
        let u = word(img, k);
        match base {
            None if u & 0xffc0_001f == 0xf940_0000 | table => base = Some((u >> 5) & 31),
            Some(b) => through_x0 |= u == 0xf940_0000 | b, // ldr xB, [x0]
            None => {}
        }
        // mov w3, wzr; movz / movn w3, #imm
        default |= u == 0x2a1f_03e3 || matches!(u & 0xff80_001f, 0x5280_0003 | 0x1280_0003);
        if var.is_none() && u & 0xff80_001f == 0x9100_0002 {
            var = adrp_add_before(img, lo, k, (u >> 5) & 31, add_imm(u), false)
                .filter(|&va| in_data(va));
        }
    }
    var.filter(|_| through_x0 && default)
}

/// The global of the wait `if (period > elapsed) SleepThread((int64)((period - elapsed) * 1e6f) * 1000)` whose conversion is at `pc`, and where it is loaded
fn render_period(
    img: &[u8],
    pc: i64,
    text_end: i64,
    (ro_off, data_off): (i64, i64),
    in_data: &dyn Fn(i64) -> bool,
    is_sleep: &mut dyn FnMut(i64) -> bool,
) -> Option<(i64, i64)> {
    const MILLION: u32 = 0x4974_2400; // 1e6f
    let w = |k: i64| word(img, k);
    let (xd, sn) = (w(pc) & 31, (w(pc) >> 5) & 31);
    // mul x0, xD, xM; bl SleepThread
    let (mut thousand, mut sleep) = (None, None);
    for k in (pc + 4..text_end.min(pc + 24)).step_by(4) {
        let u = w(k);
        if u & 0xffe0_fc1f == 0x9b00_7c00 {
            let (a, b) = ((u >> 5) & 31, (u >> 16) & 31);
            if a == xd {
                thousand = Some(b);
            } else if b == xd {
                thousand = Some(a);
            }
        } else if is_bl(u) {
            let imm = (u & 0x3ff_ffff) as i64 - (((u & 0x200_0000) as i64) << 1);
            sleep = is_sleep(k + imm * 4).then_some(k);
            break;
        } else if u == RET || u == RETAA || is_b_or_bl(u) || is_br(u) {
            break;
        }
    }
    let (thousand, sleep) = (thousand?, sleep?);
    (0.max(pc - 24)..sleep)
        .step_by(4)
        .find(|&k| w(k) == 0x5280_0000 | (1000 << 5) | thousand)?;
    // fmul sN, sDiff, sScale, one of them 1e6f
    let mul = before(pc, 0.max(pc - 64)).find(|&k| w(k) & 0xffe0_fc1f == 0x1e20_0800 | sn)?;
    let (a, b) = ((w(mul) >> 5) & 31, (w(mul) >> 16) & 31);
    let is_million = |s: u32| {
        // where sS is last written: fmov sS, wT or ldr sS, [xR, #imm]
        let from_w = |u: u32| u & 0xffff_fc1f == 0x1e27_0000 | s;
        let from_mem = |u: u32| u & 0xffc0_001f == 0xbd40_0000 | s;
        let Some(m) = before(mul, 0.max(mul - 36)).find(|&m| from_w(w(m)) || from_mem(w(m))) else {
            return false;
        };
        let r = (w(m) >> 5) & 31;
        if from_mem(w(m)) {
            let imm = (((w(m) >> 10) & 0xfff) * 4) as i64;
            return adrp_add_before(img, 0.max(m - 24), m, r, imm, false)
                .is_some_and(|va| ro_off <= va && va <= data_off - 4 && w(va) == MILLION);
        }
        let half = |movw: u32| {
            before(m, 0.max(m - 24))
                .map(w)
                .filter(|u| u & 0xffe0_001f == movw | r)
                .last()
                .map(|u| (u >> 5) & 0xffff)
        };
        half(0x72a0_0000) == Some(MILLION >> 16) && half(0x5280_0000) == Some(MILLION & 0xffff)
    };
    let diff = [(b, a), (a, b)]
        .into_iter()
        .find_map(|(scale, diff)| is_million(scale).then_some(diff))?;
    // fsub sDiff, sPeriod, sElapsed
    let sub = before(mul, 0.max(mul - 24)).find(|&k| w(k) & 0xffe0_fc1f == 0x1e20_3800 | diff)?;
    let (period, elapsed) = ((w(sub) >> 5) & 31, (w(sub) >> 16) & 31);
    // b.le over the sleep
    let skip = before(sub, 0.max(sub - 24)).find(|&k| w(k) & 0xff00_001f == 0x5400_000d)?;
    let imm = ((w(skip) >> 5) & 0x7_ffff) as i64;
    let to = skip + (imm - ((imm & 0x4_0000) << 1)) * 4;
    if !(sleep + 4..=sleep + 16).contains(&to) {
        return None;
    }
    // fcmp sPeriod, sElapsed; ldr sPeriod, [xB, #imm]
    let cmp = before(skip, 0.max(skip - 16))
        .find(|&k| w(k) == 0x1e20_2000 | (elapsed << 16) | (period << 5))?;
    let load =
        before(cmp, 0.max(cmp - 20)).find(|&k| w(k) & 0xffc0_001f == 0xbd40_0000 | period)?;
    let (xb, imm) = ((w(load) >> 5) & 31, (((w(load) >> 10) & 0xfff) * 4) as i64);
    let va = adrp_add_before(img, 0.max(load - 96), load, xb, imm, xb >= 19)?;
    in_data(va).then_some((va, load))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_detectors_return_none_cleanly_on_empty_image() {
        let img = vec![0u8; 0x200];
        assert_eq!(find_mt_framework(&img, 0x100, 0x180, 0x200).0, None);
        assert_eq!(lanoire_clock(&img, 0x100, 0x180, 0x200).0, None);
        assert_eq!(liquid_render_limit(&img, 0x100), None);
        assert_eq!(level5_live_interval(&img, 0x100, 0x100, 0x180, 0x200), None);
        assert_eq!(
            level5_startup_interval(&img, 0x100, 0x100, 0x180, 0x200),
            None
        );
        assert_eq!(fromsoft_flipper_table(&img, 0x100, 0x100, 0x180).0, None);
        assert_eq!(find_nlg_limiter(&img, 0x100, 0x100, 0x180).0, None);
        assert_eq!(find_criterion_timing(&img, 0x100, 0x180, 0x200).0, None);
        assert_eq!(find_cryengine_fps(&img, 0x100, 0x100, 0x180, 0x200).0, None);
    }
    /// tools/gen_cryengine_fps.py: the engine's own tests of the detector, and changes of one or two instructions of their modules, against what its Python says of each
    #[test]
    fn cryengine_fps_answers_as_the_python_does() {
        const SLEEP: i64 = 0x7000;
        let hex = |s: &str| i64::from_str_radix(s, 16).unwrap();
        let (mut modules, mut cases, mut both) = (Vec::new(), 0, 0);
        for line in include_str!("../../tests/fixtures/cryengine_fps.tsv").lines() {
            let c: Vec<&str> = line.split('\t').collect();
            let pairs = |t: &'static str| t.split(' ').filter_map(|p| p.split_once(':'));
            if c[0] == "module" {
                let mut d = vec![0u8; 0xc000];
                for (at, bytes) in pairs(c[1]) {
                    for i in (0..bytes.len()).step_by(2) {
                        d[hex(at) as usize + i / 2] = hex(&bytes[i..i + 2]) as u8;
                    }
                }
                modules.push(d);
                continue;
            }
            let mut d = modules[c[1].parse::<usize>().unwrap()].clone();
            for (at, w) in pairs(c[2]) {
                d[hex(at) as usize..][..4].copy_from_slice(&(hex(w) as u32).to_le_bytes());
            }
            let cell = |s: &str| (s != "-").then(|| hex(s));
            let want = (cell(c[3]).map(|m| (m, cell(c[4]))), c[5].to_string());
            let got = cryengine_fps(&d, 0x8000, 0x8000, 0xa000, 0xc000, &mut |t| t == SLEEP);
            assert_eq!(got, want, "{line}");
            cases += 1;
            both += i32::from(want.0.is_some_and(|w| w.1.is_some()));
        }
        assert!(cases > 600 && both > 100, "{cases} cases, {both} with both");
        // cut anywhere, a module is no reason to panic
        for n in (0..modules[0].len()).step_by(61) {
            let d = &modules[0][..n];
            cryengine_fps(d, 0x8000, 0x8000, 0xa000, 0xc000, &mut |t| t == SLEEP);
        }
    }
}
