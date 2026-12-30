//! Pokémon Sword (0100ABF008968000) and Shield (01008DB008C2C000): the three shared rules of `engine_patches.py` that keep 30 Hz code at its speed when the scheduler runs at
//! 60 fps, whichever the player picks at launch (each site reads the timing page: 30 runs the game's own instructions).
//!
//! * `_locate_sword_shield_scheduler` (`MATCH_CUTS`): the two scheduler periods, the `.bseq` cutscene clock and the material float tracks;
//! * `_locate_sword_shield_ui_and_curves` (`MATCH_CUTS`): the game's own 60 fps text speed tables, the auto-advance wait, the held input repeat and the task motion curves;
//! * `_locate_sword_shield_battle_timing` (`MATCH_STUBS`): the battle sequence reader and the three battle task lists.
//!
//! Everything is found by its code, in 1.0.0 and 1.3.2 of both games; a module where one place is missing keeps all of that rule's original code.

use crate::Res;
use crate::fde::{Rel, try_got_values};
use crate::matching::{
    Image, MatchError, RawCut, adrp_add_target, adrp_of, ldr64_of, pc_relative, text_words_vec,
};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{adrp, b, bl, cbnzw};
use ibuilder_a64::bits::{rd32, sx};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[RulePort {
        stub: battle_timing,
        find: None,
        locate: Some(locate_battle_timing),
    }],
)];

pub static PORT: GamePort = GamePort {
    profile: "0100ABF008968000",
    digest: "1c15158421deb10b",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

pub static PORT_SHIELD: GamePort = GamePort {
    profile: "01008DB008C2C000",
    ..PORT
};

type Located<T> = Result<T, MatchError>;
type Cuts = Vec<(i64, Vec<RawCut>)>;

const RET: u32 = 0xd65f03c0;

/// The one hit, or the refusal that counts them
fn one<T: Copy>(hits: &[T], what: &str) -> Located<T> {
    match hits {
        [hit] => Ok(*hit),
        _ => Err(MatchError(format!(
            "expected 1 {what}, found {}",
            hits.len()
        ))),
    }
}

fn words_hex(words: &[u32]) -> String {
    words.iter().map(|&w| word_hex(w)).collect()
}

fn cut(at: i64, old: &[u32], new: &[u32], why: &str) -> RawCut {
    (at, words_hex(old), words_hex(new), why.into())
}

/// A module's text words, functions and relocated pointers
struct Module<'a> {
    image: &'a [u8],
    text_end: i64,
    functions: &'a [(i64, i64)],
    ends: &'a HashMap<i64, i64>,
    words: Vec<u32>,
    pointers: Rel,
}

impl<'a> Module<'a> {
    fn new(module: &'a Image) -> Located<Module<'a>> {
        Ok(Module {
            image: module.image,
            text_end: module.text_end,
            functions: &module.function_list,
            ends: &module.functions,
            words: text_words_vec(module.image, module.text_end),
            pointers: try_got_values(module.image).map_err(MatchError)?,
        })
    }

    fn code(&self, start: i64, end: i64) -> &[u32] {
        &self.words[(start / 4) as usize..(end / 4) as usize]
    }

    /// the functions of a size in `sizes`: (start, their words)
    fn sized(&self, sizes: std::ops::RangeInclusive<i64>) -> impl Iterator<Item = (i64, &[u32])> {
        self.functions
            .iter()
            .filter(move |&&(s, e)| sizes.contains(&(e - s)))
            .map(|&(s, e)| (s, self.code(s, e)))
    }

    fn pointer(&self, at: i64) -> i64 {
        self.pointers.get(at).unwrap_or(0)
    }

    /// what the slot of `adrp xR; ldr xR, [xR, #lo]` at pc holds (0: not that pair, or no relocated slot)
    fn relocated_load(&self, pc: i64, reg: u32) -> i64 {
        if pc + 8 > self.text_end {
            return 0;
        }
        let i = (pc / 4) as usize;
        match (adrp_of(self.words[i], pc), ldr64_of(self.words[i + 1])) {
            (Some((d, page)), Some((t, n, lo))) if d == reg && t == reg && n == reg => {
                self.pointer(page + lo)
            }
            _ => 0,
        }
    }

    /// the target of the b / bl at a text offset
    fn branch(&self, at: i64) -> Option<i64> {
        let w = self.words[(at / 4) as usize];
        (w & 0x7c000000 == 0x14000000).then(|| at + sx(w & 0x3ffffff, 26) * 4)
    }
}

fn is_bl(w: u32) -> bool {
    w & 0xfc000000 == 0x94000000
}

/// The scheduler's constructor, if start is it: (the offset of its period constant, its register, the offset of the scheduler in the app)
fn scheduler_constructor(m: &Module, start: i64, ws: &[u32]) -> Option<(usize, u32, i64)> {
    for i in 0..ws.len() - 16 {
        let r = ws[i] & 31;
        // movz wR, #0xa056; movk wR, #0x1fc, lsl #16: 33,333,334 ns
        if ws[i] & 0xffffffe0 != 0x52940ac0 || r == 31 || ws[i + 1] != 0x72a03f80 | r {
            continue;
        }
        // stp xzr, xR, [xB, #slot0]; stp xzr, xR, [xB, #slot0+0x10]; add xR, xB, #(slot0-8); str xR, [xB, #scheduler]
        let store = (i + 2..(i + 20).min(ws.len() - 4)).find_map(|j| {
            let (base, slot) = ((ws[j] >> 5) & 31, (ws[j] >> 15) & 0x7f);
            (ws[j] & 0xffc07c1f == 0xa900001f | r << 10
                && base != 31
                && slot >= 2
                && ws[j + 1] == 0xa900001f | (slot + 2) << 15 | r << 10 | base << 5
                && ws[j + 2] == 0x91000000 | (slot * 8 - 8) << 10 | base << 5 | r
                && ws[j + 3] & 0xffc003ff == 0xf9000000 | base << 5 | r)
                .then(|| (j + 4, ((ws[j + 3] >> 10) & 0xfff) as i64 * 8))
        });
        let Some((from, scheduler)) = store else {
            continue;
        };
        // its vtable, then the period setter and the store it dispatches to: the setter indexes a relocated table whose first entries are 60 and 30 Hz
        let vtable = (from..(from + 8).min(ws.len() - 2))
            .filter(|&k| {
                let v = ws[k + 2] & 31;
                v < 31 && ws[k + 2] == 0x91004000 | v << 5 | v // add xV, xV, #0x10
            })
            .map(|k| m.relocated_load(start + 4 * k as i64, ws[k + 2] & 31))
            .find(|&v| v != 0)
            .unwrap_or(0);
        let (setter, put) = (m.pointer(vtable + 0x18), m.pointer(vtable + 0x20));
        if m.text_end <= vtable
            && vtable <= m.image.len() as i64 - 0x28
            && 0 < setter
            && setter <= m.text_end - 24
            && 0 < put
            && put <= m.text_end - 12
            && m.code(setter + 8, setter + 24) == [0xf862d902, 0xf9400008, 0xf9400903, 0xd61f0060]
            && m.code(put, put + 12) == [0x8b21d008, 0xf9000902, RET]
        {
            let table = m.relocated_load(setter, 8);
            let periods = [16_666_667u64, 33_333_334].map(u64::to_le_bytes).concat();
            if table >= m.text_end
                && m.image.get(table as usize..table as usize + 16) == Some(&periods[..])
            {
                return Some((i, r, scheduler));
            }
        }
    }
    None
}

/// The `.bseq` clock's `add wC, wC, #2`, if ws is that function: it compares five pause slots with the FNV-1a basis, resets a negative tick count, and otherwise adds two ticks
fn sequence_clock(ws: &[u32]) -> Option<(usize, u32)> {
    let hash = ws.windows(4).find_map(|w| {
        let h = w[0] & 31;
        (h < 31 && *w == [0xd284c8a0, 0xf2b08440, 0xf2d39c80, 0xf2f97e40].map(|x| x | h))
            .then_some(h)
    })?;
    // ldr xR, [x0, #slot]; cmp xR, xH; b.ne (the first slot has the four words of the constant between the two)
    let slots: Vec<i64> = (0..ws.len() - 2)
        .filter_map(|i| {
            let (r, base, off) = ldr64_of(ws[i])?;
            let compared = |k: usize| {
                k + 1 < ws.len()
                    && ws[k] == 0xeb00001f | hash << 16 | r << 5
                    && ws[k + 1] & 0xff00001f == 0x54000001
            };
            (base == 0 && r < 31 && r != hash && (compared(i + 1) || compared(i + 5)))
                .then_some(off)
        })
        .collect();
    if slots.len() != 5 || slots.windows(2).any(|w| w[1] != w[0] + 8) {
        return None;
    }
    (0..ws.len().saturating_sub(6)).find_map(|i| {
        let (c, count) = (ws[i] & 31, (ws[i] >> 10) & 0xfff);
        let reset = i as i64 + 1 + sx((ws[i + 1] >> 5) & 0x3fff, 14);
        (ws[i] & 0xffc003e0 == 0xb9400000 // ldr wC, [x0, #count]
            && c != 31
            && (count as i64) * 4 < slots[0]
            && ws[i + 1] & 0xfff8001f == 0x37f80000 | c // tbnz wC, #31, reset
            && ws[i + 2] == 0x11000800 | c << 5 | c // add wC, wC, #2
            && ws[i + 3] == 0xb9000000 | count << 10 | c
            && ws[i + 4] == RET
            && 0 <= reset
            && reset < ws.len() as i64 - 1
            && ws[reset as usize..reset as usize + 2] == [0xb900001f | count << 10, RET])
        .then_some((i + 2, c))
    })
}

/// The float track's `fcsel s0, s8, s9, eq` (fractional or whole frame), if ws is the material animation evaluator
fn material_evaluator(ws: &[u32]) -> Option<usize> {
    let whole = ws.iter().position(|&w| w == 0x1e25c109)?; // frintz s9, s8
    if !ws[..8].iter().any(|w| w & 0xff007fff == 0x6d0023e9) {
        return None; // stp d9, d8, [sp, ...]
    }
    let selects: Vec<usize> = (whole + 1..ws.len())
        .filter(|&i| {
            let before = &ws[whole.max(i.saturating_sub(4))..i];
            ws[i] == 0x1e290d00 && before.contains(&0x39414288) && before.contains(&0x7100011f)
        })
        .collect();
    let [float, vector] = selects[..] else {
        return None;
    };
    // blr x8, then str s0, [x20, #0x54] for the float track, str q0, [x20, #0x60] for the vector one
    let stores = |i: usize, store: u32| {
        let tail = &ws[i + 1..(i + 25).min(ws.len())];
        tail.contains(&0xd63f0100) && tail.contains(&store)
    };
    (stores(float, 0xbd005680) && stores(vector, 0x3d801a80)).then_some(float)
}

/// `_locate_sword_shield_scheduler`
pub(crate) fn locate_scheduler(module: &mut Image) -> Located<Cuts> {
    let m = &Module::new(module)?;

    // 1. The constructor puts 33,333,334 ns in both period slots.
    let constructors: Vec<_> = m
        .sized(0x160..=i64::MAX)
        .filter_map(|(s, ws)| scheduler_constructor(m, s, ws).map(|hit| (s, hit)))
        .collect();
    let (constructor, (i, r, scheduler)) =
        one(&constructors, "Sword/Shield scheduler constructor")?;
    let period = cut(
        4 * i as i64,
        &[0x52940ac0 | r, 0x72a03f80 | r],
        &[0x528a0560 | r, 0x72a01fc0 | r],
        "initialize both scheduler periods to 16,666,667 ns",
    );

    // 2. The app's two period setters, in adjacent vtable slots: ldr x0, [x0, #scheduler]; ldr x8, [x0]; ldr x3, [x8, #8]; the slot and the period's index; br x3.
    let mut slots: HashMap<i64, Vec<i64>> = HashMap::new();
    for (slot, target) in m.pointers.iter() {
        slots.entry(target).or_default().push(slot);
    }
    let (mut presents, mut updates) = (Vec::new(), Vec::new());
    for (s, ws) in m.sized(0x18..=0x18) {
        let load = 0xf9400000 | (scheduler as u32 / 8) << 10;
        if !slots.contains_key(&s)
            || ws[..3] != [load, 0xf9400008, 0xf9400503]
            || ws[5] != 0xd61f0060
        {
            continue;
        }
        let at = if ws[3] == 0x320003e2 { 0xc } else { 0x10 }; // mov w2, #1
        match (ws[3], ws[4]) {
            (0x320003e2, 0x2a1f03e1) | (0x2a1f03e1, 0x320003e2) => presents.push((s, at)),
            (0x320003e1, 0x320003e2) | (0x320003e2, 0x320003e1) => updates.push((s, at)),
            _ => {}
        }
    }
    let ([present], [update]) = (&presents[..], &updates[..]) else {
        return Err(MatchError(format!(
            "expected 1 presentation and 1 update period setter, found {} and {}",
            presents.len(),
            updates.len()
        )));
    };
    if !slots[&present.0]
        .iter()
        .any(|a| slots[&update.0].iter().any(|b| (a - b).abs() == 8))
    {
        return Err(MatchError(
            "presentation and update period setters are not adjacent vtable entries".into(),
        ));
    }
    let select = |at: i64, what: &str| {
        let why = format!("select the 60 Hz period for {what}");
        cut(at, &[0x320003e2], &[0x52800002], &why)
    };

    // 3. The .bseq clock adds two 60 Hz ticks per update.
    let clocks: Vec<_> = m
        .sized(0x58..=0x80)
        .filter_map(|(s, ws)| sequence_clock(ws).map(|hit| (s, hit)))
        .collect();
    let (clock, (i, c)) = one(&clocks, "Sword/Shield .bseq sequence clock")?;
    let tick = cut(
        4 * i as i64,
        &[0x11000800 | c << 5 | c],
        &[0x11000400 | c << 5 | c],
        "advance .bseq cutscenes by one 60 Hz tick per update at 60 fps",
    );

    // 4. Float tracks at half frames sample between two rows of a texture atlas: whole 30 Hz frames only.
    let evaluators: Vec<_> = m
        .sized(0x140..=0x280)
        .filter_map(|(s, ws)| material_evaluator(ws).map(|i| (s, i)))
        .collect();
    let (evaluator, i) = one(&evaluators, "Sword/Shield material evaluator")?;
    let sample = cut(
        4 * i as i64,
        &[0x1e290d00],
        &[0x1e204120], // fmov s0, s9
        "sample material float tracks on whole 30 Hz frames at 60 fps",
    );

    Ok(vec![
        (constructor, vec![period]),
        (present.0, vec![select(present.1, "presentation")]),
        (update.0, vec![select(update.1, "updates")]),
        (clock, vec![tick]),
        (evaluator, vec![sample]),
    ])
}

/// What `_find_sword_shield_tasks` finds
struct Tasks {
    constructor: i64,
    /// the offset in it of `stur xzr, [x19, #0x6d]`
    clear: i64,
    /// (function, the offset of its `scvtf s0, w9`) of each motion curve
    curves: Vec<(i64, i64)>,
    /// (function, its first word) of the tasks that count their calls and ignore the step
    counted: Vec<(i64, u32)>,
}

/// `_find_sword_shield_tasks`: the Task constructor, its subclasses' updates by the vtables its callers install, and among them the curves and the tasks that ignore w1
fn find_tasks(module: &Image, m: &Module) -> Located<Tasks> {
    let constructors: Vec<(i64, i64)> = m
        .sized(0x48..=0x48)
        .filter(|(_, ws)| ws.contains(&0xf9003e7f))
        .filter_map(|(s, ws)| {
            let i = ws.windows(2).position(|w| w == [0xf806d27f, 0xa9067e7f])?;
            Some((s, 4 * i as i64))
        })
        .collect();
    let (constructor, clear) = one(&constructors, "Sword/Shield Task constructor")?;

    let mut updates = BTreeSet::new();
    for at in (0..4 * m.words.len() as i64).step_by(4) {
        if m.branch(at) != Some(constructor) {
            continue;
        }
        let Some((s, e)) = module.fn_of(at) else {
            continue;
        };
        for p in (s..e - 8).step_by(4) {
            let i = (p / 4) as usize;
            if let (Some((d, page)), Some((_, n, lo))) =
                (adrp_of(m.words[i], p), ldr64_of(m.words[i + 1]))
                && d == n
            {
                let vtable = m.pointer(page + lo);
                let update = m.pointer(vtable + 0x48);
                if vtable >= m.text_end && 0 < update && m.ends.contains_key(&update) {
                    updates.insert(update);
                }
            }
        }
    }
    // KillTask: mov w8, #1; strb w8, [x0, #0x74]; ret
    let killers: BTreeSet<i64> = m
        .sized(0xc..=0xc)
        .filter(|(_, ws)| matches!(ws[0], 0x52800028 | 0x320003e8) && ws[1..] == [0x3901d008, RET])
        .map(|(s, _)| s)
        .collect();

    let (mut curves, mut kill_task) = (Vec::new(), BTreeSet::new());
    let mut others = Vec::new();
    for &update in &updates {
        let ws = m.code(update, m.ends[&update]);
        let calls = || (0..ws.len() as i64).filter_map(|k| m.branch(update + 4 * k));
        // elapsed += step (w1), held at the duration (w8) and stored, then scvtf s0, w9; scvtf s1, w8
        let curve = (1..ws.len().saturating_sub(6).min(24)).find(|&j| {
            let adds_step = |w: u32| matches!(w, 0x0b010109 | 0x0b010129);
            ws[j..j + 3] == [0x6b09011f, 0xaa0003f3, 0x1a89b109]
                && ws[j + 3] & 0xffc003ff == 0xb9000009
                && ws[j + 4] & 0xff00001f == 0x34000008
                && ws[j + 5..j + 7] == [0x1e220120, 0x1e220101]
                && (adds_step(ws[j - 1]) || j > 1 && adds_step(ws[j - 2]))
        });
        match curve {
            Some(j) => {
                curves.push((update, 4 * (j as i64 + 5)));
                kill_task.extend(calls().filter(|t| killers.contains(t)));
            }
            None => others.push((update, ws)),
        }
    }
    if curves.len() < 20 || kill_task.len() != 1 {
        return Err(MatchError(format!(
            "expected Sword/Shield curve tasks and unique KillTask, found {} curves and {} KillTask",
            curves.len(),
            kill_task.len()
        )));
    }

    let mut counted = Vec::new();
    for (update, ws) in others {
        // (the Python also looks for mov wD, w1, with a mask that can never match: the reviewed builds have their five tasks without that test)
        let reads_step = ws[..ws.len().min(25)].iter().any(|w| {
            matches!(w & 0xfffffc00, 0x0b010000 | 0x4b010000) // add / sub wD, wN, w1
                || w & 0x7e00001f == 0x34000001 // cbz / cbnz w1
                || w & 0xffc0001f == 0xb9000001 // str w1, [...]
        });
        let kills = (0..ws.len() as i64)
            .filter_map(|k| m.branch(update + 4 * k))
            .any(|t| kill_task.contains(&t));
        if reads_step || !kills || !ws.iter().any(|w| w & 0xfffffc00 == 0x11000400) {
            continue;
        }
        if pc_relative(ws[0]) {
            return Err(MatchError(format!(
                "w1-ignoring battle task {update:#x} starts with non-position-independent word {:#x}",
                ws[0]
            )));
        }
        counted.push((update, ws[0]));
    }
    if counted.len() != 5 {
        return Err(MatchError(format!(
            "expected 5 w1-ignoring frame-counted Sword/Shield battle tasks, found {}",
            counted.len()
        )));
    }
    Ok(Tasks {
        constructor,
        clear,
        curves,
        counted,
    })
}

/// `_locate_sword_shield_ui_and_curves`
pub(crate) fn locate_ui_and_curves(module: &mut Image) -> Located<Cuts> {
    let m = &Module::new(module)?;
    let exactly = |code: &[u32]| -> Vec<i64> {
        let size = 4 * code.len() as i64;
        m.sized(size..=size)
            .filter(|(_, ws)| *ws == code)
            .map(|(s, _)| s)
            .collect()
    };

    // 1. SetTextSpeed picks the game's own 30 or 60 fps tables by w2 (always 0) and ends in SetSpeed.
    const TABLES: [[u32; 4]; 6] = [
        [2, 1, 0, 0],   // 60 fps wait frames (Slow, Normal, Fast, Instant)
        [1, 0, 0, 0],   // 30 fps wait frames
        [2, 2, 2, 255], // 60 fps CJK characters per update
        [1, 1, 1, 255], // 60 fps Latin
        [2, 2, 4, 255], // 30 fps CJK
        [1, 1, 3, 255], // 30 fps Latin
    ];
    let speeds = exactly(&[0x39027401, 0x39029401, 0x39029002, 0x39029802, RET]);
    let set_speed = one(&speeds, "MsgPrint SetSpeed leaf")?;
    let selectors: Vec<(i64, i64)> = m
        .sized(0x80..=i64::MAX)
        .filter_map(|(s, ws)| {
            let end = s + 4 * ws.len() as i64;
            if m.branch(end - 4) != Some(set_speed) || !ws.contains(&0x79033808) {
                return None; // strh w8, [x0, #0x19c]
            }
            let pair = ws.windows(2).position(|w| w == [0x12000048, 0x2a0203f4])?; // and w8, w2, #1; mov w20, w2
            let tables: Vec<[u32; 4]> = (s..end - 4)
                .step_by(4)
                .filter_map(|at| adrp_add_target(m.image, at))
                .filter(|&t| m.text_end <= t && t <= m.image.len() as i64 - 16)
                .map(|t| [0, 4, 8, 12].map(|o| rd32(m.image, t as usize + o)))
                .collect();
            TABLES
                .iter()
                .all(|t| tables.contains(t))
                .then_some((s, 4 * pair as i64))
        })
        .collect();
    let (text_speed, pair) = one(&selectors, "Sword/Shield SetTextSpeed")?;

    // 2. SetAutoWait: twice the frames, in a byte (at most 254, so that the counter can pass it).
    let waits = exactly(&[
        0x71000c3f, 0x5400008c, 0xb9009001, 0x39028802, 0x39028c1f, RET,
    ]);
    let auto_wait = one(&waits, "MsgPrint SetAutoWait")?;
    let twice = [
        0x12001c49, // and w9, w2, #0xff
        0x0b090129, // add w9, w9, w9
        0x7103f93f, // cmp w9, #0xfe
        0x52801fca, // mov w10, #0xfe
        0x1a898149, // csel w9, w10, w9, hi
        0x39028809, // strb w9, [x0, #0xa2]
    ];

    // 3. The held input's repeat timer: a delay of 10 updates, then one every 3.
    let repeats: Vec<i64> = m
        .sized(0x24..=0x24)
        .filter(|(_, ws)| {
            ws[2..4] == [0xd2800149, 0xf2c00069]
                && ws[5..] == [0xa9002408, 0x52800148, 0xb9001008, RET]
        })
        .map(|(s, _)| s)
        .collect();
    let repeat = one(&repeats, "Sword/Shield input repeat constructor")?;

    // 4. A motion curve is drawn twice per tick: on the update without a step, half a tick ahead (and never past its end).
    let half_tick = [
        0x6b08013f, // cmp w9, w8          elapsed < duration?
        0x7a40b820, // ccmp w1, #0, #0, lt and no step
        0x0b090129, // add w9, w9, w9
        0x1a891529, // cinc w9, w9, eq
        0x1e02fd20, // scvtf s0, w9, #1
    ];

    let mut cuts = vec![
        (
            text_speed,
            vec![cut(
                pair,
                &[0x12000048, 0x2a0203f4],
                &[0x52800028, 0x52800034],
                "select the built-in 60 fps message speed tables and wait-timer rate",
            )],
        ),
        (
            auto_wait,
            vec![cut(
                0xc,
                &[0x39028802],
                &twice,
                "double auto-advance message wait frames at 60 fps (capped at 254)",
            )],
        ),
        (
            repeat,
            vec![
                cut(
                    0x8,
                    &[0xd2800149, 0xf2c00069],
                    &[0xd2800289, 0xf2c000c9],
                    "repeat held input after 20 updates, then every 6 at 60 fps",
                ),
                cut(
                    0x18,
                    &[0x52800148],
                    &[0x52800288],
                    "initialize the live input repeat countdown to 20 at 60 fps",
                ),
            ],
        ),
    ];
    cuts.extend(find_tasks(module, m)?.curves.into_iter().map(|(f, at)| {
        let why = "sample task motion curve at clamped half ticks on zero steps";
        (f, vec![cut(at, &[0x1e220120], &half_tick, why)])
    }));
    Ok(cuts)
}

/// `_locate_sword_shield_battle_timing`
fn locate_battle_timing(module: &mut Image) -> Located<(i64, Found)> {
    let m = &Module::new(module)?;

    // 1. The battle .bseq reader ticks its sequence twice: bl tick; ...; b tick.
    let mut readers = Vec::new();
    for (s, ws) in m.sized(0xb0..=0x120) {
        for i in 0..ws.len() - 5 {
            let at = s + 4 * i as i64;
            if is_bl(ws[i])
                && ws[i + 4] & 0xfc000000 == 0x14000000
                && ws[i + 1..i + 4] == [0xf9400e60, 0xa9417bfd, 0xf84207f3]
                && let Some(tick) = m.branch(at)
                && m.branch(at + 16) == Some(tick)
                && m.ends.contains_key(&tick)
                && m.words[(tick / 4) as usize..].starts_with(&[0x39462008, 0x34000048, RET])
            {
                readers.push((s, at - s, tick));
            }
        }
    }
    let (reader, reader_call, tick) = one(&readers, "Sword/Shield battle .bseq reader")?;

    // 2. The battle update, its one caller, runs the three battle task lists with a step of 1.
    let updates: Vec<(i64, i64)> = (0..4 * m.words.len() as i64)
        .step_by(4)
        .filter(|&at| is_bl(m.words[(at / 4) as usize]) && m.branch(at) == Some(reader))
        .filter_map(|at| module.fn_of(at))
        .collect();
    let (update, end) = one(&updates, "Sword/Shield battle update calling reader")?;
    let ws = m.code(update, end);
    let toggle = ws
        .windows(2)
        .take(10)
        .position(|w| w[0] == 0xaa0003f3 && is_bl(w[1])) // mov x19, x0; bl ...
        .ok_or_else(|| MatchError("battle update prologue mov x19, x0 not found".into()))?;
    let mut lists = BTreeMap::new();
    for (i, w) in ws.windows(3).enumerate() {
        if w[..2] == [0x320003e1, 0xaa1403e0] && is_bl(w[2]) {
            lists.insert(4 * i as i64, m.branch(update + 4 * (i as i64 + 2)));
        }
    }
    let run_list: BTreeSet<_> = lists.values().collect();
    if lists.len() != 3 || run_list.len() != 1 {
        return Err(MatchError(format!(
            "expected 3 battle UpdateTaskList dispatches to one target, found {} / {}",
            lists.len(),
            run_list.len()
        )));
    }

    // 3. The Task constructor and the five tasks that count their calls.
    let tasks = find_tasks(module, m)?;
    let mut others = vec![
        ("reader", reader),
        ("tick", tick),
        ("task_ctor", tasks.constructor),
    ];
    others.extend(COUNTED.into_iter().zip(tasks.counted.iter().map(|t| t.0)));
    Ok((
        update,
        Found {
            values: vec![
                ("toggle", vec![4 * toggle as i64]),
                ("lists", lists.into_keys().collect()),
                ("reader call", vec![reader_call]),
                ("task clear", vec![tasks.clear]),
                (
                    "counted words",
                    tasks.counted.iter().map(|t| t.1 as i64).collect(),
                ),
            ],
            others,
        },
    ))
}

const COUNTED: [&str; 5] = [
    "counted_0",
    "counted_1",
    "counted_2",
    "counted_3",
    "counted_4",
];

/// `_sword_shield_battle_timing_stub`: nothing when the 60 fps cuts did not go in (`ctx.fps_mode` is 0)
fn battle_timing(ctx: &mut StubCtx) -> Res<()> {
    let (mode, scratch) = (ctx.fps_mode, ctx.scratch);
    if mode == 0 {
        return Ok(());
    }
    let other = |ctx: &StubCtx, label: &str| {
        ctx.other(label)
            .ok_or_else(|| crate::Fail::new(format!("KeyError: {label:?}")))
    };
    let back = |ctx: &mut StubCtx, to: i64| -> Res<()> {
        let w = b(ctx.here(), to)?;
        ctx.emit(w);
        Ok(())
    };
    let page = |ctx: &mut StubCtx, reg: u32, at: i64| -> Res<()> {
        let w = adrp(reg, ctx.here(), at)?;
        ctx.emit(w);
        Ok(())
    };
    let low = |at: i64| ((at & 0xfff) as u32) << 10;
    let load_mode = 0x39400210 | low(mode); // ldrb w16, [x16, #mode]
    let store_step = 0x39000230 | low(scratch); // strb w16, [x17, #step]

    // 1. Task::Task leaves +0x75..+0x77 as they were: clear them, +0x75 says below that a task has run once.
    let site = other(ctx, "task_ctor")? + ctx.found_get("task clear")?[0];
    ctx.site(site, "7fd206f8")?; // stur xzr, [x19, #0x6d]
    ctx.put(
        site,
        &[0xf9003a7f], // str xzr, [x19, #0x70]
        "zero Task padding (+0x75..+0x77) for first-tick tracking",
    );

    // 2. The battle sequence: the first of the two ticks only at 30 fps.
    let tick = other(ctx, "tick")?;
    let site = other(ctx, "reader")? + ctx.found_get("reader call")?[0];
    ctx.site(site, &word_hex(bl(site, tick)?))?;
    let entry = ctx.here();
    page(ctx, 16, mode)?;
    ctx.emit(load_mode);
    ctx.emit(0x35000050); // cbnz w16, +8: 60 fps
    back(ctx, tick)?;
    ctx.emit(RET);
    let w = bl(site, entry)?;
    ctx.put(
        site,
        &[w],
        "advance battle .bseq sequence once per frame at 60 fps",
    );

    // 3. The step of this battle update: 1 and 0 in turn at 60 fps, always 1 at 30.
    let site = ctx.base + ctx.found_get("toggle")?[0];
    ctx.site(site, "f30300aa")?;
    let entry = ctx.here();
    ctx.emit(0xaa0003f3); // mov x19, x0 (original)
    page(ctx, 16, mode)?;
    ctx.emit(load_mode);
    ctx.emit(0x340000d0); // cbz w16, +24: 30 fps
    page(ctx, 17, scratch)?;
    ctx.emit(0x39400230 | low(scratch)); // ldrb w16, [x17, #step]
    ctx.emit(0x52000210); // eor w16, w16, #1
    ctx.emit(store_step);
    back(ctx, site + 4)?;
    page(ctx, 17, scratch)?;
    ctx.emit(0x52800030); // mov w16, #1
    ctx.emit(store_step);
    back(ctx, site + 4)?;
    let w = b(site, entry)?;
    ctx.put(
        site,
        &[w],
        "toggle alternating 0/1 battle task step at 60 fps",
    );

    // 4. The three battle task lists run with that step.
    for at in ctx.found_get("lists")?.to_vec() {
        let site = ctx.base + at;
        ctx.site(site, "e1030032")?; // mov w1, #1
        let entry = ctx.here();
        page(ctx, 16, scratch)?;
        ctx.emit(0x39400201 | low(scratch)); // ldrb w1, [x16, #step]
        back(ctx, site + 4)?;
        let w = b(site, entry)?;
        ctx.put(
            site,
            &[w],
            "pass alternating 0/1 step to battle task list at 60 fps",
        );
    }

    // 5. The tasks that ignore the step: their first update runs at once (no frame shows them half made), then only those with a step.
    for (label, word) in COUNTED
        .into_iter()
        .zip(ctx.found_get("counted words")?.to_vec())
    {
        let (site, word) = (other(ctx, label)?, word as u32);
        ctx.site(site, &word_hex(word))?;
        let entry = ctx.here();
        let (run, skip) = (entry + 12, entry + 28);
        let w = cbnzw(1, entry, run)?;
        ctx.emit(w);
        ctx.emit(0x3941d410); // ldrb w16, [x0, #0x75]
        let w = cbnzw(16, entry + 8, skip)?;
        ctx.emit(w);
        ctx.emit(0x52800030); // run: mov w16, #1
        ctx.emit(0x3901d410); // strb w16, [x0, #0x75]
        ctx.emit(word); // (original)
        back(ctx, site + 4)?;
        ctx.emit(RET); // skip:
        let w = b(site, entry)?;
        ctx.put(
            site,
            &[w],
            "pace w1-ignoring battle task to 30 Hz after its initial tick",
        );
    }
    Ok(())
}
