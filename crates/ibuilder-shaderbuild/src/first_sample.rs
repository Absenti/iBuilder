//! `shader_first_sample_kill<TAB>drop` in a game's `game.tsv`: the discard « sample 0 is not covered » leaves the pixel shaders that force the early depth test.
//!
//! Plants vs. Zombies: Battle for Neighborville (Frostbite 2018) draws its scene with two depth samples and one colour sample a pixel, and 13,316 of its 15,508 pixel shaders hold
//! `if ((coverage & 1) == 0) discard;` under the early depth test. The depth is right without it: the discard only keeps a triangle that covers the second sample alone from writing its colour.
//! But an Apple GPU cannot skip what lies behind a fragment that may discard, so it shades every hidden surface. Without the discard the scene's pass took 0.69 ms instead of 1.25 on an M1 Pro
//! and the whole frame 6.2 instead of 6.8 (a captured frame replayed; the forced early test alone costs nothing). What changes: where a triangle covers the second sample alone, the pixel may
//! take its colour, about 1 % of the G-buffer's pixels, on edges.
//!
//! So it is a game's choice, never a general rule. The key is one of the `shader_*` rows that every shader's digest covers (`game::Game::profile_rows`): a game that takes it has all its shaders
//! translated again, and every other game keeps its cache and its bytes.
use std::collections::HashMap;

pub const KEY: &str = "shader_first_sample_kill";

/// The game's choice: `drop`; anything else is `keep` (`None` for a value that is neither, which the build names).
pub fn wanted(game: &crate::game::Game) -> Option<bool> {
    match game.get(KEY).as_deref() {
        None | Some("keep") => Some(false),
        Some("drop") => Some(true),
        Some(_) => None,
    }
}

const NAME_WORD: u32 = 0x0723_0203;
const OP_EXECUTION_MODE: u32 = 16;
const OP_CONSTANT: u32 = 43;
const OP_VARIABLE: u32 = 59;
const OP_LOAD: u32 = 61;
const OP_STORE: u32 = 62;
const OP_ACCESS_CHAIN: u32 = 65;
const OP_IN_BOUNDS_ACCESS_CHAIN: u32 = 66;
const OP_DECORATE: u32 = 71;
const OP_COPY_OBJECT: u32 = 83;
const OP_BITCAST: u32 = 124;
const OP_LOGICAL_NOT: u32 = 168;
const OP_I_EQUAL: u32 = 170;
const OP_I_NOT_EQUAL: u32 = 171;
const OP_BITWISE_AND: u32 = 199;
const OP_SELECTION_MERGE: u32 = 247;
const OP_LABEL: u32 = 248;
const OP_BRANCH: u32 = 249;
const OP_BRANCH_CONDITIONAL: u32 = 250;
const OP_SWITCH: u32 = 251;
const OP_KILL: u32 = 252;
const OP_TERMINATE_INVOCATION: u32 = 4416;
const OP_DEMOTE: u32 = 5380;
const BUILTIN: u32 = 11;
const SAMPLE_MASK: u32 = 20;
const EARLY_FRAGMENT_TESTS: u32 = 9;
const INPUT: u32 = 1;
const FUNCTION: u32 = 7;

/// What a value says of the fragment's coverage
#[derive(Clone, Copy, PartialEq, Debug)]
enum Says {
    /// the coverage mask itself, as an integer or its bits in a float
    Mask,
    /// its bit 0, alone
    Bit,
    /// a boolean: whether bit 0 is set (`true`) or clear (`false`)
    Covered(bool),
}

struct Module<'a> {
    w: &'a [u32],
    /// result id -> the word its instruction starts at
    def: HashMap<u32, usize>,
    /// function variable -> the instructions that store to it
    stores: HashMap<u32, Vec<usize>>,
    /// variables whose address goes somewhere other than a plain load or store
    escaped: std::collections::HashSet<u32>,
    mask: u32,
}

impl Module<'_> {
    fn op(&self, at: usize) -> u32 {
        self.w[at] & 0xffff
    }

    fn constant(&self, id: u32) -> Option<u32> {
        let at = *self.def.get(&id)?;
        (self.op(at) == OP_CONSTANT && self.w[at] >> 16 == 4).then(|| self.w[at + 3])
    }

    /// The other operand of `a op b` when one of them is the constant `c`
    fn beside(&self, at: usize, c: u32) -> Option<u32> {
        let (a, b) = (self.w[at + 3], self.w[at + 4]);
        if self.constant(b) == Some(c) {
            Some(a)
        } else if self.constant(a) == Some(c) {
            Some(b)
        } else {
            None
        }
    }

    fn says(&self, id: u32, depth: u32) -> Option<Says> {
        if depth > 32 {
            return None;
        }
        let at = *self.def.get(&id)?;
        let next = |id: u32| self.says(id, depth + 1);
        match self.op(at) {
            OP_BITCAST | OP_COPY_OBJECT => next(self.w[at + 3]),
            OP_LOAD => {
                let p = self.w[at + 3];
                let pa = *self.def.get(&p)?;
                match self.op(pa) {
                    // gl_SampleMask[0]
                    OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN => (self.w[pa] >> 16 == 5
                        && self.w[pa + 3] == self.mask
                        && self.constant(self.w[pa + 4]) == Some(0))
                    .then_some(Says::Mask),
                    // a local with one value: written once, before this load
                    OP_VARIABLE if self.w[pa + 3] == FUNCTION && self.w[pa] >> 16 == 4 => {
                        match self.stores.get(&p).map(Vec::as_slice) {
                            Some([s]) if *s < at && !self.escaped.contains(&p) => {
                                next(self.w[s + 2])
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            OP_BITWISE_AND => (next(self.beside(at, 1)?)? == Says::Mask).then_some(Says::Bit),
            op @ (OP_I_EQUAL | OP_I_NOT_EQUAL) => {
                let equal = op == OP_I_EQUAL;
                let (x, one) = match self.beside(at, 0) {
                    Some(x) => (x, false),
                    None => (self.beside(at, 1)?, true),
                };
                (next(x)? == Says::Bit).then_some(Says::Covered(equal == one))
            }
            OP_LOGICAL_NOT => match next(self.w[at + 3])? {
                Says::Covered(c) => Some(Says::Covered(!c)),
                _ => None,
            },
            _ => None,
        }
    }
}

/// The module without its discard, when that discard is exactly `if (sample 0 is not covered) discard;`, the only way the shader ends a fragment, and the early depth test is forced.
/// `None`: another shader, left as it is. The discarded block then goes on to where the shader continues; no other instruction changes.
pub fn without_first_sample_kill(spv: &[u8]) -> Option<Vec<u8>> {
    if spv.len() < 20 || !spv.len().is_multiple_of(4) {
        return None;
    }
    let w: Vec<u32> = spv
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    if w[0] != NAME_WORD {
        return None;
    }
    let (mut early, mut mask) = (false, None);
    let (mut kills, mut branches) = (Vec::new(), Vec::new());
    let mut m = Module {
        w: &w,
        def: HashMap::new(),
        stores: HashMap::new(),
        escaped: Default::default(),
        mask: 0,
    };
    let mut before = 0usize; // the instruction before this one
    let mut at = 5usize;
    while at < w.len() {
        let (n, op) = ((w[at] >> 16) as usize, w[at] & 0xffff);
        if n == 0 || at + n > w.len() {
            return None;
        }
        let ops = &w[at + 1..at + n];
        match op {
            OP_EXECUTION_MODE if n >= 3 => early |= ops[1] == EARLY_FRAGMENT_TESTS,
            OP_DECORATE if n == 4 && ops[1] == BUILTIN && ops[2] == SAMPLE_MASK => {
                // the output mask has the same builtin: a shader that has one too is not this one
                if mask.replace(ops[0]).is_some() {
                    return None;
                }
            }
            OP_STORE if n >= 3 => {
                m.stores.entry(ops[0]).or_default().push(at);
                m.escaped.insert(ops[1]); // an address stored as a value; harmless for a plain one
            }
            OP_LABEL if n == 2 => {
                m.def.insert(ops[0], at);
            }
            OP_KILL => kills.push((at, before)),
            OP_TERMINATE_INVOCATION | OP_DEMOTE => return None,
            OP_BRANCH | OP_BRANCH_CONDITIONAL | OP_SWITCH => branches.push((at, before)),
            // everything this looks through has its type and its result first. A definition is kept only with the words its kind is read for, so that nothing is read past an instruction
            OP_CONSTANT | OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN if n >= 3 => {
                m.def.insert(ops[1], at);
                if op != OP_CONSTANT && n >= 4 {
                    m.escaped.insert(ops[2]);
                }
            }
            OP_VARIABLE | OP_LOAD | OP_COPY_OBJECT | OP_BITCAST | OP_LOGICAL_NOT if n >= 4 => {
                m.def.insert(ops[1], at);
            }
            OP_I_EQUAL | OP_I_NOT_EQUAL | OP_BITWISE_AND if n >= 5 => {
                m.def.insert(ops[1], at);
            }
            // OpFunctionCall, OpCopyMemory, atomics...: an address among their operands may be written through
            57 | 63 | 64 | 227..=242 => m.escaped.extend(ops.iter().copied()),
            _ => {}
        }
        before = at;
        at += n;
    }
    m.mask = mask?;
    let va = *m.def.get(&m.mask)?;
    let [(kill, label)] = kills[..] else {
        return None;
    };
    if !early || m.op(va) != OP_VARIABLE || w[va + 3] != INPUT || m.op(label) != OP_LABEL {
        return None;
    }
    // the block holds nothing but the discard, and one place goes there: a plain `if`, whose other side is where the shader goes on
    let block = w[label + 1];
    let to_it: Vec<&(usize, usize)> = branches
        .iter()
        .filter(|(b, _)| w[b + 1..b + (w[*b] >> 16) as usize].contains(&block))
        .collect();
    let [&(b, merge)] = to_it[..] else {
        return None;
    };
    if m.op(b) != OP_BRANCH_CONDITIONAL
        || w[b] >> 16 < 4
        || m.op(merge) != OP_SELECTION_MERGE
        || w[merge] >> 16 != 3
    {
        return None;
    }
    let (on, yes, no, goes_on) = (w[b + 1], w[b + 2], w[b + 3], w[merge + 1]);
    let kills_when = match (yes == block, no == block) {
        (true, false) if no == goes_on => true,
        (false, true) if yes == goes_on => false,
        _ => return None,
    };
    if m.says(on, 0)? != Says::Covered(!kills_when) {
        return None;
    }
    let mut out = Vec::with_capacity(spv.len() + 4);
    out.extend_from_slice(&spv[..kill * 4]);
    out.extend_from_slice(&(2 << 16 | OP_BRANCH).to_le_bytes());
    out.extend_from_slice(&goes_on.to_le_bytes());
    out.extend_from_slice(&spv[(kill + 1) * 4..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(op: u32, a: &[u32]) -> Vec<u32> {
        let mut v = vec![(a.len() as u32 + 1) << 16 | op];
        v.extend_from_slice(a);
        v
    }
    fn bytes(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// What the translator writes for `PIXLD.COVMASK`, `& 1`, `!= 0`, `KIL`: each register a function variable written once. Ids: 1 main, 2 the mask, 10 int, 11 uint, 12 float, 13 bool,
    /// 20 / 21 / 22 the constants 0 / 1 / 2, 40.. the locals, 60 the block that goes on, 61 the discarded one.
    #[derive(Clone)]
    struct Shape {
        early: bool,
        bit: u32,
        compare: u32,
        not: bool,
        swapped: bool,
        second_kill: bool,
        rewritten: bool,
        work_in_block: bool,
        index: u32,
    }
    const SHAPE: Shape = Shape {
        early: true,
        bit: 21,
        compare: OP_I_NOT_EQUAL,
        not: true,
        swapped: false,
        second_kill: false,
        rewritten: false,
        work_in_block: false,
        index: 20,
    };

    fn module(s: &Shape) -> Vec<u32> {
        let mut w = vec![NAME_WORD, 0x0001_0500, 0, 100, 0];
        if s.early {
            w.extend(i(OP_EXECUTION_MODE, &[1, EARLY_FRAGMENT_TESTS]));
        }
        w.extend(i(OP_DECORATE, &[2, BUILTIN, SAMPLE_MASK]));
        for (id, v) in [(20, 0), (21, 1), (22, 2)] {
            w.extend(i(OP_CONSTANT, &[10, id, v]));
        }
        w.extend(i(OP_VARIABLE, &[14, 2, INPUT]));
        w.extend(i(OP_LABEL, &[59]));
        for v in [40, 41, 42] {
            w.extend(i(OP_VARIABLE, &[15, v, FUNCTION]));
        }
        w.extend(i(OP_ACCESS_CHAIN, &[16, 70, 2, s.index]));
        w.extend(i(OP_LOAD, &[10, 71, 70]));
        w.extend(i(OP_BITCAST, &[12, 72, 71]));
        w.extend(i(OP_STORE, &[40, 72]));
        w.extend(i(OP_LOAD, &[12, 73, 40]));
        w.extend(i(OP_BITCAST, &[10, 74, 73]));
        w.extend(i(OP_BITWISE_AND, &[10, 75, 74, s.bit]));
        w.extend(i(OP_STORE, &[41, 75]));
        w.extend(i(OP_LOAD, &[10, 76, 41]));
        w.extend(i(s.compare, &[13, 77, 76, 20]));
        w.extend(i(OP_STORE, &[42, 77]));
        if s.rewritten {
            w.extend(i(OP_STORE, &[41, 22]));
        }
        w.extend(i(OP_LOAD, &[13, 78, 42]));
        let on = if s.not {
            w.extend(i(OP_LOGICAL_NOT, &[13, 79, 78]));
            79
        } else {
            78
        };
        w.extend(i(OP_SELECTION_MERGE, &[60, 0]));
        let (yes, no) = if s.swapped { (60, 61) } else { (61, 60) };
        w.extend(i(OP_BRANCH_CONDITIONAL, &[on, yes, no]));
        w.extend(i(OP_LABEL, &[61]));
        if s.work_in_block {
            w.extend(i(OP_STORE, &[40, 72]));
        }
        w.extend(i(OP_KILL, &[]));
        w.extend(i(OP_LABEL, &[60]));
        if s.second_kill {
            w.extend(i(OP_KILL, &[]));
        } else {
            w.extend(i(253, &[]));
        }
        w
    }

    #[test]
    fn the_first_sample_kill_goes_and_nothing_else_changes() {
        for s in [
            SHAPE,
            Shape {
                not: false,
                swapped: true,
                ..SHAPE
            },
            Shape {
                compare: OP_I_EQUAL,
                not: false,
                ..SHAPE
            },
            Shape {
                compare: OP_I_EQUAL,
                swapped: true,
                ..SHAPE
            },
        ] {
            let w = module(&s);
            let got = without_first_sample_kill(&bytes(&w)).expect("the shape of the games");
            let kill = w.iter().rposition(|x| *x == 1 << 16 | OP_KILL).unwrap();
            let mut want = w.clone();
            want.splice(kill..=kill, [2 << 16 | OP_BRANCH, 60]);
            assert_eq!(got, bytes(&want));
            // done once: no discard is left
            assert_eq!(without_first_sample_kill(&got), None);
        }
    }

    #[test]
    fn any_other_discard_stays() {
        for (why, s) in [
            (
                "the depth test is not forced early: the discard decides the depth",
                Shape {
                    early: false,
                    ..SHAPE
                },
            ),
            ("the second sample's bit", Shape { bit: 22, ..SHAPE }),
            ("the mask's second word", Shape { index: 21, ..SHAPE }),
            (
                "discards what IS covered",
                Shape {
                    not: false,
                    ..SHAPE
                },
            ),
            (
                "discards what IS covered (equal)",
                Shape {
                    compare: OP_I_EQUAL,
                    ..SHAPE
                },
            ),
            (
                "another discard keeps the hidden surfaces anyway",
                Shape {
                    second_kill: true,
                    ..SHAPE
                },
            ),
            (
                "a register written twice",
                Shape {
                    rewritten: true,
                    ..SHAPE
                },
            ),
            (
                "the block does more than discard",
                Shape {
                    work_in_block: true,
                    ..SHAPE
                },
            ),
        ] {
            assert_eq!(
                without_first_sample_kill(&bytes(&module(&s))),
                None,
                "{why}"
            );
        }
        assert_eq!(without_first_sample_kill(b""), None);
        assert_eq!(without_first_sample_kill(&[1; 64]), None);
        let w = module(&SHAPE);
        for cut in 5..w.len() {
            let _ = without_first_sample_kill(&bytes(&w[..cut])); // a truncated module never panics
        }
    }

    /// An instruction shorter than its kind, at the very end of the module: nothing is read past it
    #[test]
    fn a_truncated_last_instruction_is_no_definition() {
        let whole = module(&SHAPE);
        assert!(without_first_sample_kill(&bytes(&whole)).is_some());
        // the instruction that makes `id` leaves its place, and `words` of it come last
        let cut = |id: u32, words: usize| {
            let mut w = whole[..5].to_vec();
            let (mut at, mut was) = (5, Vec::new());
            while at < whole.len() {
                let n = (whole[at] >> 16) as usize;
                let inst = &whole[at..at + n];
                // the result is the third word of the instructions that have a type
                if n >= 3 && inst[2] == id && was.is_empty() {
                    was = inst.to_vec();
                } else {
                    w.extend_from_slice(inst);
                }
                at += n;
            }
            assert!(was.len() > words, "{id}");
            w.extend(i(was[0] & 0xffff, &was[1..words]));
            without_first_sample_kill(&bytes(&w))
        };
        // OpLogicalNot, OpLoad, OpINotEqual, OpBitwiseAnd, OpBitcast, OpVariable (a local, then the mask's)
        for (id, words) in [
            (79, 3),
            (78, 3),
            (77, 3),
            (77, 4),
            (75, 3),
            (75, 4),
            (72, 3),
            (42, 3),
            (2, 3),
        ] {
            assert_eq!(cut(id, words), None, "{id} on {words} words");
        }
    }

    #[test]
    fn the_key_is_off_unless_it_says_drop() {
        let game = |v: Option<&str>| crate::game::Game {
            dir: Default::default(),
            id: String::new(),
            rows: v
                .iter()
                .map(|v| (KEY.to_string(), vec![v.to_string()]))
                .collect(),
        };
        assert_eq!(wanted(&game(None)), Some(false));
        assert_eq!(wanted(&game(Some("keep"))), Some(false));
        assert_eq!(wanted(&game(Some("drop"))), Some(true));
        assert_eq!(wanted(&game(Some("yes"))), None);
        // a game that takes it has shaders of its own in every cache; one that does not keeps its digests
        assert_eq!(game(None).profile_rows(), b"");
        assert_eq!(
            game(Some("drop")).profile_rows(),
            b"shader_first_sample_kill\tdrop\n"
        );
    }
}
