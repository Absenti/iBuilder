//! Offset jump tables proved by dataflow over a function's control flow: the answers of the shipped engine's
//! `dm/tools/jump_solver.py`. Its docstring, shortened:
//!
//! A dispatch is `br xD` where xD = C + (entry << s), the entry loaded from a table (ldrsw / ldrb / ldrh / ldrsb / ldrsh
//! [xB, xI ...]) and C a constant (the table base itself, or an adr). One forward analysis over the function proves, for
//! every such dispatch at once, which values the index can take at the load and which constant the base holds, on every
//! path that reaches it. The tables' entries then become edges of the control flow, and the analysis runs again until no
//! table changes. A register holds a symbolic value: a root (an unknown value, created where a register was written or
//! where paths with different values join) and a chain of operations applied to it (a 32-bit truncation, an and with a
//! mask, a complement, an add). Each root carries a range, the set of its possible low 12 bits, and narrowed ranges on
//! masked projections of it. A guard (cmp / b.cond, tst / b.cond, cbz, tbz) refines the root, so every register derived
//! from it narrows at once. Calls clobber x0-x18 and x30; a direct `bl` to a callee that provably never returns ends its
//! block; provably local fixed stack slots survive calls and reloads as long as no stack pointer escapes, and a `bl`
//! receiving stack pointers is summarized over the callee's code ([`callees`]). Two readings: the first knows every
//! number the code writes and gives the control flow; the second reads the `br x18` tables again on that control flow
//! with those numbers unknown.
//!
//! `jump_solver_ref.rs` (compiled for the tests only) is the port that follows the Python line for line; this file gives
//! the same answer, byte for byte, in a fraction of its time and memory. What makes the Python's answer what it is beyond
//! the arithmetic stays:
//! * the order of the fixpoint's work list, which the widening (after `WIDEN` visits) and the order of the results depend
//!   on: the seeds are iterated in the order of a CPython set of ints ([`crate::pyset::PySet`]), the constraints and the
//!   stack slots of a state in the insertion order of a dict, the work list is the same stack;
//! * Python's integers: every value is an `i128` (the Python ints here stay within 2**65 in magnitude);
//! * Python's exceptions: `Unsupported` (an instruction the analysis does not know, no fixpoint) is caught by `solve`,
//!   which then fails every dispatch of the function, as the Python does; a `TypeError` of the Python (its `State.key`
//!   sorts the constraint dict, whose keys are tuples that cannot always be ordered: a root `('x', root, i, w)` beside a
//!   root `('x', k, root, i, w)`, or the same two shapes of 'xs') stops the whole module in the Python, and here too
//!   ([`Stop::Fatal`]), with the Python's message, found by replaying CPython's sort on the same keys in the same order
//!   (`py_sort_check`);
//! * the order in which the module's callees are asked whether they return ([`Callees`]).
//!
//! What is done differently, and why the answer cannot change:
//! * **One part at a time.** Text without unwind entries is analysed in pieces of hundreds of functions. The parts of the
//!   control flow no edge joins (`Code::partition`) never read each other's states, and the work list is a stack: what one
//!   part pushes is popped before the part below it goes on, so the visits of a part come in the same order whether the
//!   others run or not. Each part is run alone, on any thread, and its states are dropped when its tables are read. What
//!   the parts share is the count of steps that ends the Python's fixpoint, added up in the order the single stack would
//!   have run them (`Func::settle`), and the answers about callees (next point).
//! * **Callees are asked ahead, and checked.** `CalleeAnalyzer.noreturn` keeps its answers for the whole module, and near
//!   its caps an answer can depend on what was asked before. A part (and a function solved ahead of its turn) takes the
//!   answer the module already has, or the one of an empty cache, and notes the question. [`Callees::commit`] then asks
//!   the module's cache the same questions in the Python's order: any answer that differs, and the function is solved
//!   again as the Python does it, one stack over the whole of it, asking the cache as it goes.
//! * **A part is not run twice on the same input.** The analysis starts again each time a table or a function start is
//!   found; the answer of a part whose seeds, edges and leaders did not change is the one of the round before.
//! * **Values are numbers.** Constraints, bit sets, chains and constant sets are kept once each ([`Tab`]) and named by
//!   their index: two of them are equal when their numbers are, and a union, a filter or a refinement already made is
//!   looked up instead of made again.

pub(crate) mod callees;

use crate::pyset::PySet;
use callees::{
    Analyzer, CVal, Imports, NOREG, Noret, Reg, Summary, W32, ZR, imm_sh, is_pure_load, is_sp_id,
    is_sp_op, is_store_exclusive, is_x, reg_id, reg_op, rn, rw, store_size,
};
use ibuilder_a64::cs::{self, GRP_CALL, GRP_INT, GRP_JUMP, GRP_RET, Ins, OP_IMM, OP_MEM, OP_REG};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

type I = i128;
const M32: I = (1 << 32) - 1;
const M64: I = (1 << 64) - 1;
const LOW: I = 0xfff;
const MAXC: usize = 8;
const MAXN: I = 1 << 16;
const MAXS: usize = 64;
const ENUM: I = 1 << 12;
const WIDEN: u32 = 6;
const OUTER: usize = 16;
const STEPS: u64 = 3_000_000;

/// Capstone's ARM64_SFT_LSL, and the extenders the table loads accept
const SFT_LSL: u8 = 1;
const EXT_INVALID: u8 = 0;
const EXT_UXTW: u8 = 3;
const EXT_UXTX: u8 = 4;
const EXT_SXTW: u8 = 7;
const EXT_SXTX: u8 = 8;

/// No index (an instruction, a constant set, a point)
const NONE: u32 = u32::MAX;

fn mask(w: u32) -> I {
    if w == 32 { M32 } else { M64 }
}

/// What ends a solve early: `Unsupported` is the Python's exception of that name (caught by [`solve`]); `Fatal` is any
/// other exception, which stops the module
#[derive(Clone, Debug)]
enum Stop {
    Unsupported(String),
    Fatal(String),
}
type R<T> = Result<T, Stop>;

/// A multiply-rotate hasher for the solver's maps of small keys (roots, chains, constant sets, addresses): SipHash was a
/// tenth of the solver's time, and nothing here is fed by an adversary who could aim at collisions beyond slowness
#[derive(Default, Clone, Copy)]
struct Fx(u64);
impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        // the product's low bits only depend on the key's low bits, and the table is indexed by them
        self.0.rotate_left(26)
    }
    fn write(&mut self, b: &[u8]) {
        for &x in b {
            self.write_u64(x as u64);
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64)
    }
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64)
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64)
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn write_i32(&mut self, i: i32) {
        self.write_u64(i as u32 as u64)
    }
    fn write_u128(&mut self, i: u128) {
        self.write_u64(i as u64);
        self.write_u64((i >> 64) as u64);
    }
    fn write_i128(&mut self, i: i128) {
        self.write_u128(i as u128)
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64)
    }
}
type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Fx>>;

/// A set of instruction indices, one bit each
#[derive(Clone, Default)]
struct BitSet(Vec<u64>);
impl BitSet {
    fn new(n: usize) -> BitSet {
        BitSet(vec![0; n.div_ceil(64)])
    }
    #[inline]
    fn has(&self, i: usize) -> bool {
        self.0[i >> 6] >> (i & 63) & 1 != 0
    }
    #[inline]
    fn set(&mut self, i: usize) {
        self.0[i >> 6] |= 1 << (i & 63);
    }
    fn clear(&mut self, i: usize) {
        self.0[i >> 6] &= !(1 << (i & 63));
    }
}

// ---- registers and instructions ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cond {
    Eq,
    Ne,
    Hs,
    Lo,
    Mi,
    Pl,
    Vs,
    Vc,
    Hi,
    Ls,
    Ge,
    Lt,
    Gt,
    Le,
    Al,
    Nv,
}
const CONDS: [Cond; 16] = {
    use Cond::*;
    [
        Eq, Ne, Hs, Lo, Mi, Pl, Vs, Vc, Hi, Ls, Ge, Lt, Gt, Le, Al, Nv,
    ]
};

fn cond_of(s: &str) -> Option<Cond> {
    Some(match s {
        "eq" => Cond::Eq,
        "ne" => Cond::Ne,
        "hs" | "cs" => Cond::Hs,
        "lo" | "cc" => Cond::Lo,
        "mi" => Cond::Mi,
        "pl" => Cond::Pl,
        "vs" => Cond::Vs,
        "vc" => Cond::Vc,
        "hi" => Cond::Hi,
        "ls" => Cond::Ls,
        "ge" => Cond::Ge,
        "lt" => Cond::Lt,
        "gt" => Cond::Gt,
        "le" => Cond::Le,
        "al" => Cond::Al,
        "nv" => Cond::Nv,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mn {
    Trap,
    Ret,
    B,
    BCond(Cond),
    Cbz,
    Cbnz,
    Tbz,
    Tbnz,
    Bl,
    Blr,
    Svc,
    Brs,
    Br,
    Cmp,
    Cmn,
    Tst,
    Ccmp,
    Subs,
    Adds,
    Ands,
    Cset,
    Csetm,
    Adrp,
    Mov,
    Add,
    Sub,
    And,
    Mvn,
    Uxtb,
    Uxth,
    Ubfx,
    Lsr,
    Sxtw,
    Cinc,
    Csinc,
    Csel,
    /// a table load: entry size and signedness
    Load(u8, bool),
    Nop,
    Udf,
    Other,
}

fn mn_of(m: &str) -> Mn {
    match m {
        "brk" | "hlt" | "eret" | "drps" | "eretaa" | "eretab" => Mn::Trap,
        "udf" => Mn::Udf,
        "ret" | "retaa" | "retab" => Mn::Ret,
        "b" => Mn::B,
        "cbz" => Mn::Cbz,
        "cbnz" => Mn::Cbnz,
        "tbz" => Mn::Tbz,
        "tbnz" => Mn::Tbnz,
        "bl" => Mn::Bl,
        "blr" | "blraa" | "blrab" | "blraaz" | "blrabz" => Mn::Blr,
        "svc" | "hvc" | "smc" => Mn::Svc,
        "braa" | "brab" | "braaz" | "brabz" => Mn::Brs,
        "br" => Mn::Br,
        "cmp" => Mn::Cmp,
        "cmn" => Mn::Cmn,
        "tst" => Mn::Tst,
        "ccmp" => Mn::Ccmp,
        "subs" => Mn::Subs,
        "adds" => Mn::Adds,
        "ands" => Mn::Ands,
        "cset" => Mn::Cset,
        "csetm" => Mn::Csetm,
        "adrp" | "adr" => Mn::Adrp,
        "mov" => Mn::Mov,
        "add" => Mn::Add,
        "sub" => Mn::Sub,
        "and" => Mn::And,
        "mvn" => Mn::Mvn,
        "uxtb" => Mn::Uxtb,
        "uxth" => Mn::Uxth,
        "ubfx" => Mn::Ubfx,
        "lsr" => Mn::Lsr,
        "sxtw" => Mn::Sxtw,
        "cinc" => Mn::Cinc,
        "csinc" => Mn::Csinc,
        "csel" => Mn::Csel,
        "ldrsw" => Mn::Load(4, true),
        "ldrb" => Mn::Load(1, false),
        "ldrsb" => Mn::Load(1, true),
        "ldrh" => Mn::Load(2, false),
        "ldrsh" => Mn::Load(2, true),
        "nop" => Mn::Nop,
        _ => match m.strip_prefix("b.").and_then(cond_of) {
            Some(c) => Mn::BCond(c),
            None => Mn::Other,
        },
    }
}

/// What an instruction does to the analysis: the cases of the Python's `step` and `data`, decided once from the operands.
/// The names in brackets are the fields of [`Ci`] each one reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum K {
    /// nothing follows (a trap, a return, an authenticated br)
    End,
    B,
    /// [x: the condition]
    BCond,
    /// [a]
    Cbz,
    Cbnz,
    /// [a, x: the bit]
    Tbz,
    Tbnz,
    /// bl (x: 1, imm: its target) / blr
    Call,
    Svc,
    /// [a]
    Br,
    /// an instruction the analysis does not know
    Bad,
    /// [w] every register it writes is unknown
    Unknown,
    /// a load or a store [t: its `Code::mems`]
    Mem,
    /// sp is the first operand [x: which form, a, imm: what is added]
    SpDst,
    /// ccmp [x: 1 when the guards read it, a, t: the flags' source]
    Ccmp,
    /// a compare the guards do not read
    FlagNone,
    /// the same, of an instruction that also writes a register
    FlagUnknown,
    /// cmp / cmn / tst with an immediate [a, t: the flags' source]
    Flag2,
    /// subs / adds / ands with an immediate [a, d or none, t: the flags' source, x: which, imm]
    Flag3,
    /// a stack pointer made from sp [d, imm: the offset]
    FromSp,
    /// [d, x: csetm]
    Cset,
    /// [d, imm]
    Adr,
    MovI,
    /// [d, a]
    MovR,
    /// [d, a, imm]
    AddI,
    /// [d, a, imm, y: imm is unsigned]
    AndI,
    /// and with 0xffffffff
    AndW,
    Not,
    /// lsr / ubfx [d, a, x: the shift, y: the width of the field, 0 for lsr]
    Shift,
    Sxtw,
    /// [d, a, b]
    Cinc,
    Csel,
    /// add of two 64-bit registers [d, a, b, x: the shift]
    AddR,
    /// a register operand is read, and what is written is unknown [a]
    Linked,
}

/// The next instruction follows it in memory
const NXT: u8 = 1;
/// It sets the flags
const SETS: u8 = 2;
/// `p.reads()` names sp
const RDSP: u8 = 4;
/// its operand text names sp
const SPTXT: u8 = 8;
/// `mov xD, xA` / `add xD, xA, #imm`: what xA holds of the stack pointer goes to xD
const DMOV: u8 = 16;
const DADD: u8 = 32;

/// An instruction as the analysis needs it: 32 bytes, against the 250 of the decoded one
#[derive(Clone, Copy)]
struct Ci {
    imm: i64,
    /// the branch's target (an instruction's index, or `NONE`), the flags' source, or the memory operand
    t: u32,
    /// the general-purpose registers it writes, six bits each in Capstone's order; `nw` of them, or the index of the list
    /// in `Code::more` when there are more than five (`nw` = 0xff)
    w: u32,
    /// the registers `_reads_sp` looks at, one bit each
    rd: u32,
    k: K,
    d: Reg,
    a: Reg,
    b: Reg,
    x: u8,
    y: u8,
    nw: u8,
    /// `NXT`, `SETS`, `RDSP`, `SPTXT`, `DMOV`, `DADD`
    f: u8,
}

impl Ci {
    fn nxt(&self) -> bool {
        self.f & NXT != 0
    }
}

/// What the operands of a load or a store say
const M_LOAD: u16 = 1;
/// a table load: entry size in `size`
const M_TABLE: u16 = 2;
const M_SIGNED: u16 = 4;
/// the index is sign-extended from 32 or from 64 bits
const M_SXTW: u16 = 8;
const M_SXTX: u16 = 16;
const M_HASIDX: u16 = 32;
const M_WB: u16 = 64;
const M_PRE: u16 = 128;
const M_POST: u16 = 256;
const M_BASESP: u16 = 512;
/// sp itself is stored
const M_DATASP: u16 = 1024;
/// ldr / ldur / ldar into a register
const M_LDR: u16 = 2048;
/// ldp / ldnp into two registers of one width
const M_LDP: u16 = 4096;
/// ldrb / ldrh into a register, without writeback
const M_BH: u16 = 8192;
/// str / stur / stlr, stp / stnp, without a post-index
const M_STR: u16 = 16384;
const M_STP: u16 = 32768;

#[derive(Clone, Copy)]
struct Mem {
    disp: i64,
    /// the post-index immediate
    post: i64,
    /// the registers stored, one bit each
    data: u32,
    f: u16,
    base: Reg,
    index: Reg,
    /// the first two operands, when they are registers
    d1: Reg,
    d2: Reg,
    /// what a str / stp stores: a register, or a zero register with its width (`ZR`, `ZR | W32`)
    s0: Reg,
    s1: Reg,
    /// a table load's or an ldrb / ldrh's entry size
    size: u8,
    /// the bytes a store writes, 0 when unknown
    wsz: u8,
}

/// The compare a guard reads: (kind, imm, width)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct FlagSrc {
    kind: FlagKind,
    imm: I,
    /// what a skipped ccmp leaves
    nzcv: I,
    w: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum FlagKind {
    Cmp,
    Tst,
    Ccmp,
}

fn source(flags: &mut Vec<FlagSrc>, ix: &mut FxMap<FlagSrc, u32>, src: FlagSrc) -> u32 {
    *ix.entry(src).or_insert_with(|| {
        flags.push(src);
        flags.len() as u32 - 1
    })
}

/// The function's instructions, compact, with what of them never changes from one round to the next
struct Code {
    ci: Vec<Ci>,
    base: i64,
    /// (first instruction after a hole, how many words of the range up to it are not instructions)
    gaps: Vec<(u32, u32)>,
    more: Vec<Box<[Reg]>>,
    mems: Vec<Mem>,
    flags: Vec<FlagSrc>,
    /// the mnemonics of the `K::Bad`
    bad: Vec<(u32, Box<str>)>,
    /// targets of the bl, in the order of the calls
    bls: Vec<u32>,
    /// targets of the direct branches
    direct: BitSet,
    /// the instructions after a conditional branch
    after_cond: BitSet,
    /// code after a terminator and padding: a function's start when nothing reaches it. The second number is the call
    /// that terminator is, which only counts once it is proved never to return (`NONE`: not a call)
    starts: Vec<(u32, u32)>,
}

impl Code {
    fn new(insl: &[Ins]) -> Code {
        let n = insl.len();
        let base = insl[0].address;
        let mut c = Code {
            ci: Vec::with_capacity(n),
            base,
            gaps: Vec::new(),
            more: Vec::new(),
            mems: Vec::new(),
            flags: Vec::new(),
            bad: Vec::new(),
            bls: Vec::new(),
            direct: BitSet::new(n),
            after_cond: BitSet::new(n),
            starts: Vec::new(),
        };
        let mut src_ix: FxMap<FlagSrc, u32> = FxMap::default();
        // `ends`: whether the last instruction before the udf padding that ends here (or the hole before it) ends a function
        let (mut ends, mut prev, mut prev_addr) = (true, Mn::Udf, base - 4);
        // the call that precedes the padding, when that is all that could make it the end of a function
        let mut call = NONE;
        let mut missing = 0u32;
        let mut bl_at: Vec<i64> = Vec::new();
        for (k, p) in insl.iter().enumerate() {
            let m = mn_of(p.mn());
            let follows = p.address == prev_addr + 4;
            if k > 0 {
                if follows {
                    c.ci[k - 1].f |= NXT;
                    if matches!(
                        c.ci[k - 1].k,
                        K::BCond | K::Cbz | K::Cbnz | K::Tbz | K::Tbnz
                    ) {
                        c.after_cond.set(k);
                    }
                } else {
                    missing += ((p.address - prev_addr) / 4 - 1) as u32;
                    c.gaps.push((k as u32, missing));
                }
                // `starts` of the Python: k is padded (udf before it, or a hole), and what precedes the padding ends a function
                let udf = prev == Mn::Udf && follows;
                if !udf {
                    ends = !follows
                        || matches!(
                            prev,
                            Mn::B | Mn::Br | Mn::Ret | Mn::Brs | Mn::Trap | Mn::Udf
                        );
                    call = if !ends && prev == Mn::Bl {
                        k as u32 - 1
                    } else {
                        NONE
                    };
                }
                if (udf || !follows) && !matches!(m, Mn::Nop | Mn::Udf) {
                    if ends {
                        c.starts.push((k as u32, NONE));
                    } else if call != NONE {
                        c.starts.push((k as u32, call));
                    }
                }
            }
            (prev, prev_addr) = (m, p.address);
            let ci = c.compile(p, m, k as u32, &mut src_ix, &mut bl_at);
            c.ci.push(ci);
        }
        for k in 0..n {
            if matches!(
                c.ci[k].k,
                K::B | K::BCond | K::Cbz | K::Cbnz | K::Tbz | K::Tbnz | K::Bad
            ) {
                let raw = c.ci[k].t;
                let t = if raw == NONE {
                    None
                } else {
                    c.index(base + 4 * raw as i64)
                };
                c.ci[k].t = t.unwrap_or(NONE);
                if let Some(t) = t {
                    c.direct.set(t as usize);
                }
            }
        }
        c.bls = bl_at.iter().filter_map(|&a| c.index(a)).collect();
        c
    }

    /// The address of instruction `k`
    fn addr(&self, k: u32) -> i64 {
        let g = self.gaps.partition_point(|&(i, _)| i <= k);
        let miss = if g > 0 { self.gaps[g - 1].1 } else { 0 };
        self.base + 4 * (k as i64 + miss as i64)
    }

    /// The instruction at address `a`
    fn index(&self, a: i64) -> Option<u32> {
        let d = a.checked_sub(self.base)?;
        if d < 0 || d % 4 != 0 {
            return None;
        }
        let w = d / 4;
        let g = self
            .gaps
            .partition_point(|&(i, miss)| i as i64 + miss as i64 <= w);
        let miss = if g > 0 { self.gaps[g - 1].1 } else { 0 };
        let k = w - miss as i64;
        // past the last instruction before the next hole: in the hole
        let end = self
            .gaps
            .get(g)
            .map_or(self.ci.len() as i64, |g| g.0 as i64);
        (k < end).then_some(k as u32)
    }

    fn mnemonic(&self, k: u32) -> &str {
        let i = self.bad.partition_point(|(b, _)| *b < k);
        &self.bad[i].1
    }

    fn writes(&self, c: &Ci, mut f: impl FnMut(Reg)) {
        if c.nw == 0xff {
            for &r in &*self.more[c.w as usize] {
                f(r);
            }
        } else {
            for i in 0..c.nw {
                f((c.w >> (6 * i) & 63) as u8);
            }
        }
    }

    fn compile(
        &mut self,
        p: &Ins,
        m: Mn,
        k: u32,
        src_ix: &mut FxMap<FlagSrc, u32>,
        bl_at: &mut Vec<i64>,
    ) -> Ci {
        let mut c = Ci {
            imm: 0,
            t: NONE,
            w: 0,
            rd: 0,
            k: K::Unknown,
            d: NOREG,
            a: NOREG,
            b: NOREG,
            x: 0,
            y: 0,
            nw: 0,
            f: 0,
        };
        // the target of a branch is kept as the word's place in the range until every instruction has its index
        let base = self.base;
        let place = |a: i64| -> u32 {
            let d = a.wrapping_sub(base);
            if d >= 0 && d % 4 == 0 && d / 4 < NONE as i64 {
                (d / 4) as u32
            } else {
                NONE
            }
        };
        match m {
            Mn::Trap | Mn::Udf | Mn::Ret | Mn::Brs => {
                c.k = K::End;
                return c;
            }
            Mn::B => {
                c.k = K::B;
                c.t = place(p.ops[0].imm);
                return c;
            }
            Mn::BCond(cond) => {
                c.k = K::BCond;
                c.x = cond as u8;
                c.t = place(p.ops[0].imm);
                return c;
            }
            Mn::Cbz | Mn::Cbnz | Mn::Tbz | Mn::Tbnz => {
                c.k = match m {
                    Mn::Cbz => K::Cbz,
                    Mn::Cbnz => K::Cbnz,
                    Mn::Tbz => K::Tbz,
                    _ => K::Tbnz,
                };
                c.a = reg_op(&p.ops[0]);
                c.t = place(p.ops.last().map(|o| o.imm).unwrap_or(0));
                if matches!(m, Mn::Tbz | Mn::Tbnz) {
                    c.x = p.ops[1].imm as u8;
                }
                return c;
            }
            Mn::Bl | Mn::Blr | Mn::Svc => {
                c.k = if m == Mn::Svc { K::Svc } else { K::Call };
                if m == Mn::Bl {
                    bl_at.push(p.ops[0].imm);
                    c.imm = p.ops[0].imm;
                    c.x = 1;
                }
                return c;
            }
            Mn::Br => {
                c.k = K::Br;
                c.a = reg_op(&p.ops[0]);
                return c;
            }
            _ => {}
        }
        if [GRP_JUMP, GRP_CALL, GRP_RET, GRP_INT]
            .iter()
            .any(|&g| p.group(g))
        {
            c.k = K::Bad;
            if p.mn().starts_with("b.") {
                c.t = p.ops.last().map_or(NONE, |o| place(o.imm));
            }
            self.bad.push((k, p.mn().into()));
            return c;
        }
        // what it writes, in Capstone's order
        if let Some((_, w)) = &p.regs {
            let ws: Vec<Reg> = w
                .iter()
                .map(|&id| reg_id(id))
                .filter(|&r| is_x(r))
                .collect();
            if ws.len() <= 5 {
                c.nw = ws.len() as u8;
                for (i, &r) in ws.iter().enumerate() {
                    c.w |= (r as u32) << (6 * i);
                }
            } else {
                c.nw = 0xff;
                c.w = self.more.len() as u32;
                self.more.push(ws.into());
            }
        }
        if p.ops.is_empty() {
            return c;
        }
        if p.update_flags {
            c.f |= SETS;
        }
        if let Some(at) = p.ops.iter().position(|o| o.ty == OP_MEM) {
            self.memory(p, m, at, &mut c);
            return c;
        }
        reads(p, &mut c);
        self.data(p, m, &mut c, src_ix);
        c
    }

    /// The part of `_mem` that only looks at the operands
    fn memory(&mut self, p: &Ins, m: Mn, at: usize, c: &mut Ci) {
        let (ops, name) = (p.ops.as_slice(), p.mn());
        let mo = &ops[at];
        let base = if is_sp_id(mo.base) {
            NOREG
        } else {
            reg_id(mo.base)
        };
        let d1 = reg_op(&ops[0]);
        let d2 = if ops.len() > 1 {
            reg_op(&ops[1])
        } else {
            NOREG
        };
        let mut o = Mem {
            disp: mo.disp as i64,
            post: 0,
            data: 0,
            f: 0,
            base,
            index: if mo.index != 0 {
                reg_id(mo.index)
            } else {
                NOREG
            },
            d1,
            d2,
            s0: NOREG,
            s1: NOREG,
            size: 0,
            wsz: 0,
        };
        let mut set = |on: bool, bit: u16| {
            if on {
                o.f |= bit;
            }
        };
        let post = p.writeback && at + 1 < ops.len() && ops[ops.len() - 1].ty == OP_IMM;
        set(is_sp_id(mo.base), M_BASESP);
        set(mo.index != 0, M_HASIDX);
        set(p.writeback, M_WB);
        set(p.writeback && at + 1 == ops.len(), M_PRE);
        set(post, M_POST);
        if post {
            o.post = imm_sh(&ops[ops.len() - 1]);
        }
        let store_source = |i: usize| -> Reg {
            match ops.get(i) {
                Some(op) if op.ty == OP_REG => match reg_id(op.reg) {
                    ZR if cs::reg_name(op.reg) != "xzr" => ZR | W32,
                    r => r,
                },
                _ => NOREG,
            }
        };
        if is_pure_load(name) {
            o.f |= M_LOAD;
            if let Mn::Load(size, sgn) = m
                && ops.len() == 2
                && is_x(d1)
                && mo.index != 0
                && mo.disp == 0
                && !p.writeback
                && is_x(o.base)
                && is_x(o.index)
                && mo.shift_value as u32 == (size as u32).ilog2()
                && matches!(
                    mo.ext(),
                    EXT_INVALID | EXT_UXTW | EXT_SXTW | EXT_UXTX | EXT_SXTX
                )
            {
                o.f |= M_TABLE
                    | if sgn { M_SIGNED } else { 0 }
                    | if mo.ext() == EXT_SXTW { M_SXTW } else { 0 }
                    | if mo.ext() == EXT_SXTX { M_SXTX } else { 0 };
                o.size = size;
            }
            if matches!(name, "ldr" | "ldur" | "ldar") && is_x(d1) {
                o.f |= M_LDR;
            }
            if matches!(name, "ldp" | "ldnp")
                && ops.len() >= 3
                && is_x(d1)
                && is_x(d2)
                && rw(d1) == rw(d2)
            {
                o.f |= M_LDP;
            }
            if matches!(name, "ldrb" | "ldrh") && is_x(d1) && !p.writeback {
                o.f |= M_BH;
                o.size = if name == "ldrb" { 1 } else { 2 };
            }
        } else {
            let data = if is_store_exclusive(name) {
                ops.get(1..at).unwrap_or(&[])
            } else {
                &ops[..at]
            };
            for op in data {
                if is_sp_op(op) {
                    o.f |= M_DATASP;
                }
                let r = reg_op(op);
                if is_x(r) {
                    o.data |= 1 << rn(r);
                }
            }
            o.wsz = store_size(name, ops).unwrap_or(0) as u8;
            if matches!(name, "str" | "stur" | "stlr") && !post {
                o.f |= M_STR;
                o.s0 = store_source(0);
            }
            if matches!(name, "stp" | "stnp") && !post {
                o.f |= M_STP;
                o.s0 = store_source(0);
                o.s1 = store_source(1);
            }
        }
        c.k = K::Mem;
        c.t = self.mems.len() as u32;
        self.mems.push(o);
    }

    /// The part of `data` that only looks at the operands, for an instruction without a memory one
    fn data(&mut self, p: &Ins, m: Mn, c: &mut Ci, src_ix: &mut FxMap<FlagSrc, u32>) {
        let ops = p.ops.as_slice();
        let dst = reg_op(&ops[0]);
        let d = if is_x(dst) { dst } else { NOREG };
        let sets = p.update_flags;
        let imm3 = ops.len() == 3 && ops[2].ty == OP_IMM;
        let delta = || {
            if m == Mn::Add {
                imm_sh(&ops[2])
            } else {
                -imm_sh(&ops[2])
            }
        };
        if is_sp_op(&ops[0]) {
            c.k = K::SpDst;
            c.x = 4;
            if !sets && matches!(m, Mn::Add | Mn::Sub) && imm3 {
                c.imm = delta();
                c.a = reg_op(&ops[1]);
                if is_sp_op(&ops[1]) {
                    c.x = 0;
                } else if is_x(c.a) && rw(c.a) == 64 {
                    c.x = 1;
                }
            } else if !sets && m == Mn::Mov && ops.len() == 2 {
                c.a = reg_op(&ops[1]);
                if is_sp_op(&ops[1]) {
                    c.x = 2;
                } else if is_x(c.a) && rw(c.a) == 64 {
                    c.x = 3;
                }
            }
            return;
        }
        if m == Mn::Ccmp {
            c.k = K::Ccmp;
            if is_x(dst) && ops.len() == 3 && ops[1].ty == OP_IMM && ops[2].ty == OP_IMM {
                let src = FlagSrc {
                    kind: FlagKind::Ccmp,
                    imm: ops[1].imm as I,
                    nzcv: ops[2].imm as I,
                    w: rw(dst),
                };
                (c.x, c.a, c.t) = (1, dst, source(&mut self.flags, src_ix, src));
            }
            return;
        }
        if matches!(
            m,
            Mn::Cmp | Mn::Cmn | Mn::Tst | Mn::Subs | Mn::Adds | Mn::Ands
        ) {
            let three = matches!(m, Mn::Subs | Mn::Adds | Mn::Ands);
            let want = if three { 3 } else { 2 };
            let r = if ops.len() >= 2 {
                reg_op(&ops[if three { 1 } else { 0 }])
            } else {
                NOREG
            };
            if is_x(r) && ops.last().unwrap().ty == OP_IMM && ops.len() == want {
                let imm = imm_sh(ops.last().unwrap());
                let (kind, fimm) = match m {
                    Mn::Cmp | Mn::Subs => (FlagKind::Cmp, imm as I),
                    Mn::Cmn | Mn::Adds => (FlagKind::Cmp, -(imm as I) & mask(rw(r))),
                    _ => (FlagKind::Tst, imm as I),
                };
                let src = FlagSrc {
                    kind,
                    imm: fimm,
                    nzcv: 0,
                    w: rw(r),
                };
                c.t = source(&mut self.flags, src_ix, src);
                c.a = r;
                c.k = K::Flag2;
                if three {
                    c.k = K::Flag3;
                    c.d = d;
                    c.imm = imm;
                    c.x = match m {
                        Mn::Ands => 0,
                        Mn::Adds => 1,
                        _ => 2,
                    };
                }
            } else {
                c.k = if three { K::FlagUnknown } else { K::FlagNone };
            }
            return;
        }
        if d == NOREG {
            return;
        }
        c.d = d;
        // a stack pointer derived into a 64-bit register
        if !sets && rw(d) == 64 && ops.len() >= 2 {
            let add = matches!(m, Mn::Add | Mn::Sub) && imm3;
            if is_sp_op(&ops[1]) && (m == Mn::Mov && ops.len() == 2 || add) {
                c.k = K::FromSp;
                c.imm = if add { delta() } else { 0 };
                return;
            }
            let sr = reg_op(&ops[1]);
            if is_x(sr) && rw(sr) == 64 {
                if m == Mn::Mov && ops.len() == 2 && ops[1].shift_value == 0 {
                    c.f |= DMOV;
                } else if add {
                    c.f |= DADD;
                }
            }
        }
        if matches!(m, Mn::Cset | Mn::Csetm) {
            c.k = K::Cset;
            c.x = (m == Mn::Csetm) as u8;
            return;
        }
        if m == Mn::Adrp {
            c.k = K::Adr;
            c.imm = ops[1].imm;
            return;
        }
        if m == Mn::Mov && ops.len() == 2 {
            let r = reg_op(&ops[1]);
            if ops[1].ty == OP_IMM || r == ZR {
                c.k = K::MovI;
                c.imm = if ops[1].ty == OP_IMM { ops[1].imm } else { 0 };
                return;
            }
            if r != NOREG && ops[1].shift_value == 0 {
                c.k = K::MovR;
                c.a = r;
                return;
            }
        }
        let src = if ops.len() > 1 {
            reg_op(&ops[1])
        } else {
            NOREG
        };
        if src != NOREG && !sets {
            c.a = src;
            c.k = K::Linked;
            match m {
                Mn::Add | Mn::Sub if imm3 => {
                    c.k = K::AddI;
                    c.imm = delta();
                }
                Mn::And if imm3 => {
                    c.imm = imm_sh(&ops[2]);
                    c.k = if c.imm as I == M32 { K::AndW } else { K::AndI };
                }
                Mn::Mvn if ops.len() == 2 && ops[1].shift_value == 0 => c.k = K::Not,
                Mn::Uxtb | Mn::Uxth if ops.len() == 2 => {
                    c.k = K::AndI;
                    c.imm = if m == Mn::Uxtb { 0xff } else { 0xffff };
                }
                Mn::Ubfx if ops.len() == 4 && ops[2].imm == 0 => {
                    c.k = K::AndI;
                    c.imm = (pow2(ops[3].imm) - 1) as u64 as i64;
                    c.y = 1;
                }
                Mn::Lsr if imm3 => {
                    c.k = K::Shift;
                    c.x = ops[2].imm as u8;
                }
                Mn::Ubfx if ops.len() == 4 => {
                    c.k = K::Shift;
                    c.x = ops[2].imm as u8;
                    c.y = ops[3].imm as u8;
                }
                Mn::Sxtw if ops.len() == 2 => c.k = K::Sxtw,
                Mn::Cinc | Mn::Csinc if matches!(ops.len(), 2 | 3) => {
                    let rb = if ops.len() == 3 { reg_op(&ops[2]) } else { src };
                    if rb != NOREG {
                        c.k = K::Cinc;
                        c.b = rb;
                    }
                }
                Mn::Csel if ops.len() == 3 && reg_op(&ops[2]) != NOREG => {
                    c.k = K::Csel;
                    c.b = reg_op(&ops[2]);
                }
                Mn::Add if ops.len() == 3 && rw(d) == 64 => {
                    let rb = reg_op(&ops[2]);
                    if is_x(src)
                        && rw(src) == 64
                        && is_x(rb)
                        && rw(rb) == 64
                        && matches!(ops[2].ext(), EXT_INVALID | EXT_UXTX | EXT_SXTX)
                        && matches!(ops[2].shift_type(), 0 | SFT_LSL)
                    {
                        c.k = K::AddR;
                        c.b = rb;
                        c.x = ops[2].shift_value;
                    }
                }
                _ => {}
            }
        }
    }
}

/// What `_reads_sp` reads of an instruction: the registers, and whether sp is among them and in the text
fn reads(p: &Ins, c: &mut Ci) {
    if let Some((read, _)) = &p.regs {
        for &id in read.iter() {
            if is_sp_id(id) {
                c.f |= RDSP;
            } else if is_x(reg_id(id)) {
                c.rd |= 1 << rn(reg_id(id));
            }
        }
    }
    let all = matches!(p.mn(), "dc" | "ic" | "at" | "tlbi");
    for (i, op) in p.ops.iter().enumerate() {
        if op.ty == OP_REG && (i > 0 || all) && is_x(reg_id(op.reg)) {
            c.rd |= 1 << rn(reg_id(op.reg));
        }
    }
    if p.op_str.contains("sp") {
        c.f |= SPTXT;
    }
}

// ---- values, kept once each ----

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Op {
    W,
    And(I),
    Not(u32),
    Add(I, u32),
}

type RootId = u32;
type ChainId = u32;
type SetId = u32;
type BitsId = u32;
type ConId = u32;

/// The Python's root tuples: `('seed', k, n, 64)`, `('z',)`, `('d', k, n, w)`, `('e', k, n, w)`, `('k', k, n, 64)`,
/// `('p', k, i, w)`, `('ps', k, off, w)`, `('es', k, i, 64)`, `('x', root, i, w)` (detach), `('x', k, root, i, w)`
/// (join), `('xs', root, off, w)` and `('xs', k, root, off, w)` (the same of a slot), `('r', root, chain, w)`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum RootData {
    Seed(i32, u8),
    Z,
    D(i32, u8, u8),
    E(i32, u8, u8),
    K(i32, u8),
    P(i32, u8, u8),
    Ps(i32, i64, u8),
    Es(i32, u8),
    Xd(RootId, u8, u8),
    Xj(i32, RootId, u8, u8),
    Xsd(RootId, i64, u8),
    Xsj(i32, RootId, i64, u8),
    R(RootId, ChainId, u8),
}

/// A register's value in 64 bits, a kind and two numbers of 31 bits: unknown (`VQ`), or a stack pointer (`SPANY`, or
/// `SPOFF` and sp's offset); constants, the values and the numbers among them (a mov wrote them, not an adrp / adr); a
/// root and a chain of operations; a table target (`Tab::targets`). Two values are equal when their bits are.
type V = u64;
const VQ: V = 0;
/// `('sp?',)`
const SPANY: V = 1;
/// `('sp', off)`: the offset is in the bits below
const SPOFF: u64 = 1 << 61;
const KIND_C: u64 = 1;
const KIND_S: u64 = 2;
const KIND_T: u64 = 3;
#[inline]
fn kind(v: V) -> u64 {
    v >> 62
}
#[inline]
fn val_c(vs: SetId, ns: SetId) -> V {
    KIND_C << 62 | (vs as u64) << 31 | ns as u64
}
#[inline]
fn val_s(r: RootId, c: ChainId) -> V {
    KIND_S << 62 | (r as u64) << 31 | c as u64
}
/// the first number of a value: the constants' set, the root
#[inline]
fn hi31(v: V) -> u32 {
    (v >> 31) as u32 & 0x7fff_ffff
}
#[inline]
fn lo31(v: V) -> u32 {
    v as u32 & 0x7fff_ffff
}
/// what every value on root `r` has in its bits from 31 up
#[inline]
fn on_root(r: RootId) -> u64 {
    KIND_S << 31 | r as u64
}

#[inline]
fn val_sp(off: i64) -> V {
    SPOFF | (off as u64 & (SPOFF - 1))
}
#[inline]
fn sp_off(v: V) -> Option<i64> {
    (v >> 61 == 1).then_some(((v << 3) as i64) >> 3)
}
/// `v[0] in ('sp', 'sp?')`
#[inline]
fn holds_sp(v: V) -> bool {
    kind(v) == 0 && v != VQ
}
/// The registers that hold a stack pointer, one bit each
#[inline]
fn sp_mask(regs: &[V; 31]) -> u32 {
    let mut m = 0;
    for (i, &v) in regs.iter().enumerate() {
        m |= (holds_sp(v) as u32) << i;
    }
    m
}

/// The two common sets of low 12 bits; the others are numbered from 2
const BZERO: BitsId = 0;
const BFULL: BitsId = 1;
type Words = [u64; 64];

/// (mask, lo, hi): bounds on (root & mask), sorted by mask
type Masked = (I, I, I);

/// A root's constraint: its range, its low 12 bits, its masked ranges (`Tab::masks`, 0: none)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Con {
    lo: I,
    hi: I,
    bits: BitsId,
    masks: u32,
}
/// No value at all
const NEVER: Con = Con {
    lo: 1,
    hi: 0,
    bits: BZERO,
    masks: 0,
};
/// What nothing is known of, for a root of 64 and of 32 bits (made first by [`Tab::new`])
const DEF64: ConId = 0;
const DEF32: ConId = 1;

/// Bounds on a value, and its low 12 bits
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Abs {
    lo: I,
    hi: I,
    bits: BitsId,
}
impl Abs {
    fn empty(&self) -> bool {
        self.lo > self.hi || self.bits == BZERO
    }
}

struct Chain {
    ops: Arc<[Op]>,
    /// an and with a mask of the low 12 bits is among them
    masked: bool,
    /// an upper bound of the output for a root of 64 and of 32 bits
    top: [I; 2],
}

fn apply(chain: &[Op], mut v: I) -> I {
    for op in chain {
        v = match *op {
            Op::W => v & M32,
            Op::And(m) => v & m,
            Op::Not(w) => !v & mask(w),
            Op::Add(a, w) => (v + a) & mask(w),
        };
    }
    v
}

/// An upper bound of a chain's output for a root of width w (`_top`)
fn top(chain: &[Op], w: u32) -> I {
    let mut hi = mask(w);
    for op in chain {
        match *op {
            Op::W => hi = hi.min(M32),
            Op::And(m) => hi = hi.min(m),
            Op::Not(w) | Op::Add(_, w) => hi = mask(w),
        }
    }
    hi
}

/// `_mask_prefix`: (count of leading w/and ops, combined mask of those ops and root's width)
fn mask_prefix(chain: &[Op], w: u32) -> (usize, I) {
    let mut m = mask(w);
    let mut p = 0;
    while p < chain.len() {
        match chain[p] {
            Op::W => m &= M32,
            Op::And(a) => m &= a,
            _ => break,
        }
        p += 1;
    }
    (p, m)
}

/// The condition that holds of a compared value on an edge, its imm (masked) and width
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct CmpTest {
    cond: Cond,
    imm: I,
    w: u32,
}
impl std::hash::Hash for Cond {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        h.write_u8(*self as u8)
    }
}

/// `_cond`: the test, and the interval of the value it allows; None when it bounds nothing usable
fn cond_test(cond: Cond, imm: I, w: u32, taken: bool) -> Option<(CmpTest, Option<(I, I)>)> {
    let m = mask(w);
    let imm = imm & m;
    let cond = if taken {
        cond
    } else {
        match cond {
            Cond::Eq => Cond::Ne,
            Cond::Ne => Cond::Eq,
            Cond::Hi => Cond::Ls,
            Cond::Ls => Cond::Hi,
            Cond::Hs => Cond::Lo,
            Cond::Lo => Cond::Hs,
            Cond::Gt => Cond::Le,
            Cond::Le => Cond::Gt,
            Cond::Ge => Cond::Lt,
            Cond::Lt => Cond::Ge,
            _ => return None,
        }
    };
    let t = CmpTest { cond, imm, w };
    let iv = match cond {
        Cond::Eq => Some((imm, imm)),
        Cond::Hi => Some((imm + 1, m)),
        Cond::Ls => Some((0, imm)),
        Cond::Hs => Some((imm, m)),
        Cond::Lo => Some((0, imm - 1)),
        Cond::Ne | Cond::Gt | Cond::Le | Cond::Ge | Cond::Lt => None,
        _ => return None,
    };
    Some((t, iv))
}

fn signed(x: I, w: u32) -> I {
    if x & (1 << (w - 1)) != 0 {
        x - (1 << w)
    } else {
        x
    }
}

/// The test a guard's edge makes of a value (`_pred` of its key)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Pred {
    Cmp(CmpTest),
    Tst(I, bool),
    Bit(u8, bool),
    Zero(bool),
}

impl Pred {
    fn test(&self, x: I) -> bool {
        match *self {
            Pred::Cmp(CmpTest { cond, imm, w }) => match cond {
                Cond::Eq => x == imm,
                Cond::Ne => x != imm,
                Cond::Hi => x > imm,
                Cond::Ls => x <= imm,
                Cond::Hs => x >= imm,
                Cond::Lo => x < imm,
                Cond::Gt => signed(x, w) > signed(imm, w),
                Cond::Le => signed(x, w) <= signed(imm, w),
                Cond::Ge => signed(x, w) >= signed(imm, w),
                Cond::Lt => signed(x, w) < signed(imm, w),
                _ => unreachable!("flag_edge refines only on a condition _cond reads"),
            },
            Pred::Tst(m, zero) => (x & m == 0) == zero,
            Pred::Bit(b, zero) => (shr(x, b as I) & 1 == 0) == zero,
            Pred::Zero(zero) => (x == 0) == zero,
        }
    }
}

/// A guard's edge: the test, the interval of the values that pass it, and whether the low 12 bits alone decide it
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Guard {
    pred: Pred,
    interval: Option<(I, I)>,
    low: bool,
}

/// What a guard makes of a root's constraint
#[derive(Clone, Copy, Debug)]
enum Narrowed {
    /// the edge cannot be taken
    Never,
    To(ConId),
    /// the chain cannot be undone: the registers holding exactly this value get it as a root of their own
    Own(ConId),
}

/// The constants, bit sets, constraints and chains met so far, each kept once, and the answers of the operations on them.
/// Nothing in it depends on the function analysed: it serves one part after the other ([`Tab::trim`] keeps it small).
#[derive(Default)]
struct Tab {
    words: Vec<Words>,
    words_ix: FxMap<Box<Words>, BitsId>,
    and_m: FxMap<(BitsId, BitsId), BitsId>,
    or_m: FxMap<(BitsId, BitsId), BitsId>,
    pat_m: FxMap<u32, BitsId>,
    cons: Vec<Con>,
    con_ix: FxMap<Con, ConId>,
    masks: Vec<Arc<[Masked]>>,
    mask_ix: FxMap<Arc<[Masked]>, u32>,
    union_m: FxMap<(ConId, ConId), ConId>,
    sets: Vec<Arc<[I]>>,
    set_ix: FxMap<Arc<[I]>, SetId>,
    /// the sets of one value
    one_m: FxMap<I, SetId>,
    /// what a constant set's values are as bounds, and as a constraint when they are few and small (`linked`), or `NONE`
    set_abs: Vec<(Abs, ConId)>,
    set_op_m: FxMap<(SetId, Op), SetId>,
    /// two constant sets joined, and whether the second's values are all in the first
    set_or_m: FxMap<(SetId, SetId), (SetId, bool)>,
    /// `addresses`
    addr_m: FxMap<(SetId, SetId), SetId>,
    chains: Vec<Chain>,
    chain_ix: FxMap<Arc<[Op]>, ChainId>,
    plus_m: FxMap<(ChainId, Op), ChainId>,
    /// by constraint, chain (twice its number, one more for a root of 32 bits)
    eval_m: FxMap<(ConId, ChainId), Abs>,
    guards: FxMap<Guard, u32>,
    narrow_m: FxMap<(ConId, ChainId, u32), Narrowed>,
    /// table targets: the load's instruction, the constants added, the shift
    targets: Vec<(u32, SetId, u32)>,
    target_ix: FxMap<(u32, SetId, u32), u32>,
}

impl Tab {
    fn new() -> Tab {
        let mut t = Tab::default();
        t.words.push([0; 64]);
        t.words.push([u64::MAX; 64]);
        t.masks.push(Arc::from([]));
        t.con(Con {
            lo: 0,
            hi: M64,
            bits: BFULL,
            masks: 0,
        });
        t.con(Con {
            lo: 0,
            hi: M32,
            bits: BFULL,
            masks: 0,
        });
        t.chain(&[]);
        t
    }

    /// Start again empty when it has grown (between two parts: no value of the last one is read again)
    fn trim(&mut self) {
        let entries = self.words.len() * 8
            + self.cons.len()
            + self.masks.len()
            + self.eval_m.len()
            + self.narrow_m.len()
            + self.union_m.len()
            + self.sets.len()
            + self.and_m.len()
            + self.or_m.len();
        if entries > 50_000 {
            *self = Tab::new();
        }
    }

    // -- sets of low 12 bits --

    fn bits(&mut self, w: Words) -> BitsId {
        if w == [u64::MAX; 64] {
            return BFULL;
        }
        if w == [0; 64] {
            return BZERO;
        }
        if let Some(&i) = self.words_ix.get(&w) {
            return i;
        }
        let i = self.words.len() as BitsId;
        self.words.push(w);
        self.words_ix.insert(Box::new(w), i);
        i
    }
    fn has(&self, b: BitsId, v: I) -> bool {
        let v = (v & LOW) as usize;
        self.words[b as usize][v >> 6] >> (v & 63) & 1 != 0
    }
    fn and(&mut self, a: BitsId, b: BitsId) -> BitsId {
        match (a, b) {
            (BFULL, x) | (x, BFULL) => return x,
            (BZERO, _) | (_, BZERO) => return BZERO,
            _ if a == b => return a,
            _ => {}
        }
        let key = (a.min(b), a.max(b));
        if let Some(&r) = self.and_m.get(&key) {
            return r;
        }
        let (x, y) = (&self.words[a as usize], &self.words[b as usize]);
        let w = std::array::from_fn(|i| x[i] & y[i]);
        let r = self.bits(w);
        self.and_m.insert(key, r);
        r
    }
    fn or(&mut self, a: BitsId, b: BitsId) -> BitsId {
        match (a, b) {
            (BFULL, _) | (_, BFULL) => return BFULL,
            (BZERO, x) | (x, BZERO) => return x,
            _ if a == b => return a,
            _ => {}
        }
        let key = (a.min(b), a.max(b));
        if let Some(&r) = self.or_m.get(&key) {
            return r;
        }
        let (x, y) = (&self.words[a as usize], &self.words[b as usize]);
        let w = std::array::from_fn(|i| x[i] | y[i]);
        let r = self.bits(w);
        self.or_m.insert(key, r);
        r
    }
    /// The low-12-bit set of the values lo..hi
    fn pattern(&mut self, lo: I, hi: I) -> BitsId {
        if hi < lo {
            return BZERO;
        }
        if hi - lo >= LOW {
            return BFULL;
        }
        let (a, b) = ((lo & LOW) as usize, (hi & LOW) as usize);
        let key = (a << 12 | b) as u32;
        if let Some(&r) = self.pat_m.get(&key) {
            return r;
        }
        let mut w = [0u64; 64];
        // the bits a..=b, a <= b
        let mut fill = |a: usize, b: usize| {
            for (i, x) in w.iter_mut().enumerate().take((b >> 6) + 1).skip(a >> 6) {
                let from = if i == a >> 6 { a & 63 } else { 0 };
                let to = if i == b >> 6 { b & 63 } else { 63 };
                *x |= u64::MAX >> (63 - to) & u64::MAX << from;
            }
        };
        if a <= b {
            fill(a, b);
        } else {
            fill(0, b);
            fill(a, 4095);
        }
        let r = self.bits(w);
        self.pat_m.insert(key, r);
        r
    }
    /// The members of a set, ascending (`_bits`)
    fn each(&self, b: BitsId, mut f: impl FnMut(I)) {
        for (i, &x) in self.words[b as usize].iter().enumerate() {
            let mut x = x;
            while x != 0 {
                f((i * 64) as I + x.trailing_zeros() as I);
                x &= x - 1;
            }
        }
    }
    /// The low-12-bit set of op's outputs for inputs with low bits in bs (`_image`)
    fn image(&mut self, bs: BitsId, op: Op) -> BitsId {
        if bs == BFULL && !matches!(op, Op::And(_)) {
            return BFULL;
        }
        let mut b = Values::new();
        self.each(bs, |x| b.add(apply(&[op], x) & LOW));
        b.abs(self).bits
    }

    // -- constraints and bounds --

    fn con(&mut self, c: Con) -> ConId {
        if let Some(&i) = self.con_ix.get(&c) {
            return i;
        }
        let i = self.cons.len() as ConId;
        self.cons.push(c);
        self.con_ix.insert(c, i);
        i
    }
    fn abs(&mut self, lo: I, hi: I, bits: BitsId) -> Abs {
        let p = self.pattern(lo, hi);
        Abs {
            lo,
            hi,
            bits: self.and(bits, p),
        }
    }
    fn mask_list(&mut self, m: &[Masked]) -> u32 {
        if m.is_empty() {
            return 0;
        }
        if let Some(&i) = self.mask_ix.get(m) {
            return i;
        }
        let i = self.masks.len() as u32;
        let rc: Arc<[Masked]> = m.into();
        self.masks.push(rc.clone());
        self.mask_ix.insert(rc, i);
        i
    }
    /// A root's constraint (`_mk`)
    fn mk_raw(&mut self, mut lo: I, mut hi: I, bs: BitsId, masks: &[Masked]) -> Con {
        let mut bs = bs;
        let mut kept: Vec<Masked> = Vec::new();
        if !masks.is_empty() {
            // one range a mask, the widest mask first
            let mut out: Vec<Masked> = Vec::with_capacity(masks.len());
            for &(m, mlo, mhi) in masks {
                let (mut mlo, mut mhi) = (mlo.max(0), mhi.min(m));
                let at = out.binary_search_by(|e| e.0.cmp(&m));
                if let Ok(i) = at {
                    (mlo, mhi) = (out[i].1.max(mlo), out[i].2.min(mhi));
                }
                if mlo > mhi {
                    return NEVER;
                }
                match at {
                    Ok(i) => out[i] = (m, mlo, mhi),
                    Err(i) => out.insert(i, (m, mlo, mhi)),
                }
            }
            for &(m, mlo, mhi) in out.iter().rev() {
                if m & (m + 1) == 0 && hi <= m {
                    (lo, hi) = (lo.max(mlo), hi.min(mhi));
                    continue;
                }
                if (m & LOW) == LOW {
                    let p = self.pattern(mlo, mhi);
                    bs = self.and(bs, p);
                }
                if mlo > 0 || mhi < m {
                    kept.push((m, mlo, mhi));
                }
            }
            kept.reverse();
        }
        let p = self.pattern(lo, hi);
        let bits = self.and(bs, p);
        if lo > hi || bits == BZERO {
            return NEVER;
        }
        let masks = self.mask_list(&kept);
        Con {
            lo,
            hi,
            bits,
            masks,
        }
    }
    fn mk(&mut self, lo: I, hi: I, bs: BitsId, masks: &[Masked]) -> ConId {
        let c = self.mk_raw(lo, hi, bs, masks);
        self.con(c)
    }
    fn abs_con(&mut self, a: Abs) -> ConId {
        self.mk(a.lo, a.hi, a.bits, &[])
    }
    /// `_mrange`: (lo, hi) of (root & m) under the constraint c
    fn mrange(&self, c: &Con, m: I) -> (I, I) {
        let (mut mlo, mut mhi) = if c.hi <= m && m & (m + 1) == 0 {
            (c.lo, c.hi)
        } else {
            (0, c.hi.min(m))
        };
        for &(km, klo, khi) in self.masks[c.masks as usize].iter() {
            if km == m {
                (mlo, mhi) = (mlo.max(klo), mhi.min(khi));
            } else if m & !km == 0 {
                let diff = km & !m;
                if khi < diff.isolate_lowest_one() {
                    (mlo, mhi) = (mlo.max(klo), mhi.min(khi));
                } else {
                    mhi = mhi.min(khi);
                }
            }
        }
        (mlo, mhi)
    }
    /// `_cunion`. A constraint without masked ranges joined with itself is itself; one with them can come out narrower.
    fn cunion(&mut self, a: ConId, b: ConId) -> ConId {
        if a == b && self.cons[a as usize].masks == 0 {
            return a;
        }
        if let Some(&r) = self.union_m.get(&(a, b)) {
            return r;
        }
        let (x, y) = (self.cons[a as usize], self.cons[b as usize]);
        let mut ms: Vec<Masked> = Vec::new();
        if x.masks != 0 || y.masks != 0 {
            let (mx, my) = (
                self.masks[x.masks as usize].clone(),
                self.masks[y.masks as usize].clone(),
            );
            let only_y = my
                .iter()
                .filter(|e| mx.binary_search_by(|f| f.0.cmp(&e.0)).is_err());
            for &(m, ..) in mx.iter().chain(only_y) {
                let (la, ha) = self.mrange(&x, m);
                let (lb, hb) = self.mrange(&y, m);
                let (lo, hi) = (la.min(lb), ha.max(hb));
                if lo > 0 || hi < m {
                    ms.push((m, lo, hi));
                }
            }
        }
        let bits = self.or(x.bits, y.bits);
        let r = self.mk(x.lo.min(y.lo), x.hi.max(y.hi), bits, &ms);
        self.union_m.insert((a, b), r);
        r
    }
    fn aunion(&mut self, a: Abs, b: Abs) -> Abs {
        if a.empty() {
            return b;
        }
        if b.empty() {
            return a;
        }
        let bits = self.or(a.bits, b.bits);
        self.abs(a.lo.min(b.lo), a.hi.max(b.hi), bits)
    }
    fn widen(&mut self, old: ConId, new: ConId, default: ConId) -> ConId {
        if new == old {
            return new;
        }
        let (o, n) = (self.cons[old as usize], self.cons[new as usize]);
        let d = self.cons[default as usize];
        let (lo, hi) = if (n.lo, n.hi) == (o.lo, o.hi) {
            (n.lo, n.hi)
        } else {
            (d.lo, d.hi)
        };
        let ms: Vec<Masked> = self.masks[n.masks as usize]
            .iter()
            .copied()
            .filter(|&(m, mlo, mhi)| self.mrange(&o, m) == (mlo, mhi))
            .collect();
        let bits = if n.bits == o.bits { n.bits } else { BFULL };
        self.mk(lo, hi, bits, &ms)
    }

    // -- constant sets --

    fn set(&mut self, mut v: Vec<I>) -> SetId {
        v.sort_unstable();
        v.dedup();
        if let Some(&id) = self.set_ix.get(&v[..]) {
            return id;
        }
        let a = Values::of(v.iter().copied()).abs(self);
        let small = v.last().is_some_and(|&m| m < ENUM);
        let con = if small { self.abs_con(a) } else { NONE };
        let rc: Arc<[I]> = Arc::from(v);
        let id = self.sets.len() as SetId;
        self.sets.push(rc.clone());
        self.set_ix.insert(rc, id);
        self.set_abs.push((a, con));
        id
    }
    fn one(&mut self, x: I) -> SetId {
        if let Some(&id) = self.one_m.get(&x) {
            return id;
        }
        let id = self.set(vec![x]);
        self.one_m.insert(x, id);
        id
    }
    fn s(&self, id: SetId) -> &[I] {
        &self.sets[id as usize]
    }
    fn set_op(&mut self, s: SetId, op: Op) -> SetId {
        if let Some(&r) = self.set_op_m.get(&(s, op)) {
            return r;
        }
        let v = self.s(s).iter().map(|&x| apply(&[op], x)).collect();
        let r = self.set(v);
        self.set_op_m.insert((s, op), r);
        r
    }
    /// The two sets as one, and whether the second was in the first
    fn set_or(&mut self, a: SetId, b: SetId) -> (SetId, bool) {
        if a == b {
            return (a, true);
        }
        if let Some(&r) = self.set_or_m.get(&(a, b)) {
            return r;
        }
        let mut v = self.s(a).to_vec();
        v.extend(self.s(b));
        let r = self.set(v);
        let r = (r, r == a);
        self.set_or_m.insert((a, b), r);
        r
    }
    /// `_addresses`: the constants of a 'c' value that can be a table's base (a number inside page zero cannot)
    fn addresses(&mut self, vs: SetId, ns: SetId) -> SetId {
        if let Some(&r) = self.addr_m.get(&(vs, ns)) {
            return r;
        }
        let (v, n) = (self.s(vs), self.s(ns));
        let keep = v
            .iter()
            .copied()
            .filter(|x| !n.contains(x) || *x >= 0x1000)
            .collect();
        let r = self.set(keep);
        self.addr_m.insert((vs, ns), r);
        r
    }

    // -- chains --

    fn chain(&mut self, c: &[Op]) -> ChainId {
        if let Some(&id) = self.chain_ix.get(c) {
            return id;
        }
        let id = self.chains.len() as ChainId;
        let ops: Arc<[Op]> = c.into();
        self.chains.push(Chain {
            ops: ops.clone(),
            masked: c.iter().any(|op| matches!(op, Op::And(m) if *m <= LOW)),
            top: [top(c, 64), top(c, 32)],
        });
        self.chain_ix.insert(ops, id);
        id
    }
    fn chain_plus(&mut self, c: ChainId, op: Op) -> ChainId {
        if let Some(&r) = self.plus_m.get(&(c, op)) {
            return r;
        }
        let mut v = self.chains[c as usize].ops.to_vec();
        v.push(op);
        let r = self.chain(&v);
        self.plus_m.insert((c, op), r);
        r
    }

    /// `_eval` of a root of `w` bits under constraint `con` through `chain`
    fn eval(&mut self, con: ConId, chain: ChainId, w: u32) -> Abs {
        let key = (con, chain << 1 | (w == 32) as u32);
        if let Some(&a) = self.eval_m.get(&key) {
            return a;
        }
        let a = self.eval_raw(self.cons[con as usize], chain, w);
        self.eval_m.insert(key, a);
        a
    }
    /// The outputs of `ops` over the values of lo..=hi that `bs` and `keep` allow
    fn over(&self, lo: I, hi: I, bs: BitsId, ops: &[Op], keep: impl Fn(I) -> bool) -> Values {
        let mut b = Values::new();
        for x in lo..=hi {
            if keep(x) && self.has(bs, x) {
                b.add(apply(ops, x));
            }
        }
        b
    }
    fn eval_raw(&mut self, c: Con, chain: ChainId, w: u32) -> Abs {
        let (mut lo, mut hi) = (c.lo, c.hi);
        let mut bs = c.bits;
        let ops = self.chains[chain as usize].ops.clone();
        if self.chains[chain as usize].masked {
            let mut b = Values::new();
            self.each(bs, |x| b.add(apply(&ops, x)));
            return b.abs(self);
        }
        if hi - lo < ENUM {
            return self.over(lo, hi, bs, &ops, |_| true).abs(self);
        }
        let (p, pm) = mask_prefix(&ops, w);
        if p > 0 {
            (lo, hi) = self.mrange(&c, pm);
            let ebs = if (pm & LOW) == LOW {
                bs
            } else {
                self.image(bs, Op::And(pm))
            };
            if hi - lo < ENUM {
                return self
                    .over(lo, hi, ebs, &ops[p..], |x| x & !pm == 0)
                    .abs(self);
            }
            bs = ebs;
        }
        for &op in &ops[p..] {
            match op {
                Op::W => {
                    (lo, hi) = if hi <= M32 { (lo, hi) } else { (0, M32) };
                }
                Op::And(m) => {
                    lo = 0;
                    hi = hi.min(m);
                }
                Op::Not(w) => {
                    let m = mask(w);
                    if hi <= m {
                        (lo, hi) = (m - hi, m - lo);
                    } else {
                        (lo, hi) = (0, m);
                    }
                }
                Op::Add(x, w) => {
                    let m = mask(w);
                    if 0 <= lo + x && hi + x <= m {
                        (lo, hi) = (lo + x, hi + x);
                    } else {
                        (lo, hi) = (0, m);
                    }
                }
            }
            bs = self.image(bs, op);
        }
        self.abs(lo, hi, bs)
    }

    /// `_refine` of a root of `w` bits under constraint `con` through `chain`
    fn narrow(&mut self, con: ConId, chain: ChainId, w: u32, g: &Guard) -> Narrowed {
        let n = self.guards.len() as u32;
        let gi = *self.guards.entry(*g).or_insert(n) << 1 | (w == 32) as u32;
        if let Some(&r) = self.narrow_m.get(&(con, chain, gi)) {
            return r;
        }
        let r = self.narrow_raw(con, chain, w, g);
        self.narrow_m.insert((con, chain, gi), r);
        r
    }
    fn narrow_raw(&mut self, con: ConId, chain: ChainId, w: u32, g: &Guard) -> Narrowed {
        let c = self.cons[con as usize];
        let (mut lo, mut hi, mut bs) = (c.lo, c.hi, c.bits);
        let mut masks: Vec<Masked> = self.masks[c.masks as usize].to_vec();
        // one range a mask: the one set here replaces the root's
        let bound =
            |masks: &mut Vec<Masked>, m: I, lo: I, hi: I| match masks.iter_mut().find(|e| e.0 == m)
            {
                Some(e) => *e = (m, lo, hi),
                None => masks.push((m, lo, hi)),
            };
        let ops = self.chains[chain as usize].ops.clone();
        let (p, pm) = mask_prefix(&ops, w);
        // `_filter`: the low-12-bit patterns of bs whose output through the chain passes the test
        let filter = |t: &mut Tab, bs: BitsId, low: bool| {
            let mut b = Values::new();
            t.each(bs, |x| {
                let y = apply(&ops, x);
                if g.pred.test(if low { y & LOW } else { y }) {
                    b.add(x);
                }
            });
            t.bits(b.words)
        };
        // the values of lo..=hi that `bs` and `keep` allow and whose output through `ops` passes the test
        let passing = |t: &Tab, lo: I, hi: I, bs: BitsId, ops: &[Op], keep: &dyn Fn(I) -> bool| {
            let mut b = Values::new();
            for x in lo..=hi {
                if keep(x) && t.has(bs, x) && g.pred.test(apply(ops, x)) {
                    b.add(x);
                }
            }
            b
        };
        if self.chains[chain as usize].masked {
            bs = filter(self, bs, false);
        } else if hi - lo < ENUM {
            let b = passing(self, lo, hi, bs, &ops, &|_| true);
            if !b.any {
                return Narrowed::Never;
            }
            let a = b.abs(self);
            (lo, hi, bs) = (a.lo, a.hi, a.bits);
        } else if p > 0 && {
            let mr = self.mrange(&c, pm);
            mr.1 - mr.0 < ENUM
        } {
            let mr = self.mrange(&c, pm);
            let ebs = if (pm & LOW) == LOW {
                bs
            } else {
                self.image(bs, Op::And(pm))
            };
            let b = passing(self, mr.0, mr.1, ebs, &ops[p..], &|x| x & !pm == 0);
            if !b.any {
                return Narrowed::Never;
            }
            let a = b.abs(self);
            bound(&mut masks, pm, a.lo, a.hi);
            if (pm & LOW) == LOW {
                bs = self.and(bs, a.bits);
            }
        } else {
            if g.low {
                bs = filter(self, bs, true);
            }
            if let Some((plo0, phi0)) = g.interval {
                let (mut plo, mut phi) = (plo0, phi0);
                let mut ok = true;
                for i in (0..ops.len()).rev() {
                    if i < p {
                        // ops[..p] is a mask prefix (w / and): record the narrowed range on (root & pm)
                        let (mlo, mhi) = self.mrange(&c, pm);
                        let (mlo, mhi) = (mlo.max(plo), mhi.min(phi));
                        if mlo > mhi {
                            return Narrowed::Never;
                        }
                        bound(&mut masks, pm, mlo, mhi);
                        (plo, phi) = (0, M64);
                        break;
                    }
                    match ops[i] {
                        Op::W => {
                            if top(&ops[..i], w) > M32 {
                                ok = false;
                                break;
                            }
                        }
                        Op::Not(w) => {
                            let m = mask(w);
                            (plo, phi) = (m - phi, m - plo);
                        }
                        Op::Add(x, w) => {
                            let m = mask(w);
                            if plo - x < 0 || phi - x > m {
                                ok = false;
                                break;
                            }
                            (plo, phi) = (plo - x, phi - x);
                        }
                        Op::And(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    let a = self.eval(con, chain, w);
                    let (lo2, hi2) = (a.lo.max(plo0), a.hi.min(phi0));
                    let pat = self.pattern(lo2, hi2);
                    if lo2 > hi2 || self.and(a.bits, pat) == BZERO {
                        return Narrowed::Never;
                    }
                    return Narrowed::Own(self.mk(lo2, hi2, a.bits, &[]));
                }
                lo = lo.max(plo);
                hi = hi.min(phi);
            }
        }
        let c = self.mk_raw(lo, hi, bs, &masks);
        if c.lo > c.hi || c.bits == BZERO {
            return Narrowed::Never;
        }
        Narrowed::To(self.con(c))
    }

    fn target(&mut self, load: u32, s: SetId, sh: u32) -> V {
        let n = self.targets.len() as u32;
        let i = *self.target_ix.entry((load, s, sh)).or_insert(n);
        if i == n {
            self.targets.push((load, s, sh));
        }
        KIND_T << 62 | i as u64
    }
}

/// Values gathered one by one: their bounds and their low 12 bits (`_of`)
struct Values {
    lo: I,
    hi: I,
    any: bool,
    words: Words,
}
impl Values {
    fn new() -> Values {
        Values {
            lo: 1,
            hi: 0,
            any: false,
            words: [0; 64],
        }
    }
    fn of(v: impl Iterator<Item = I>) -> Values {
        let mut b = Values::new();
        v.for_each(|x| b.add(x));
        b
    }
    #[inline]
    fn add(&mut self, v: I) {
        if !self.any {
            (self.lo, self.hi, self.any) = (v, v, true);
        } else {
            self.lo = self.lo.min(v);
            self.hi = self.hi.max(v);
        }
        let b = (v & LOW) as usize;
        self.words[b >> 6] |= 1 << (b & 63);
    }
    fn abs(self, t: &mut Tab) -> Abs {
        let b = t.bits(self.words);
        t.abs(self.lo, self.hi, b)
    }
}

// ---- the roots of one part ----

/// Not an instruction, nor the -1 the landing pads' calls are joined at
const NOWHERE: i32 = -2;

struct Root {
    data: RootData,
    /// the run that last named it: what a run never named, no state of that run holds
    run: u32,
    /// `root[-1]` is 32
    narrow: bool,
    /// a root ('r', this one, chain) exists
    renamed: bool,
    /// the point whose join made it (`P`, `PS`), or `NOWHERE`
    point: i32,
    /// which shapes of 'x' and 'xs' tuples the root holds: `XD`, `XJ`, `XSD`, `XSJ`
    x: u8,
}

/// ('x', root, ..), ('x', k, root, ..), ('xs', root, ..), ('xs', k, root, ..)
const XD: u8 = 1;
const XJ: u8 = 2;
const XSD: u8 = 4;
const XSJ: u8 = 8;

/// Whether two roots of those shapes may be unordered for Python: only the two shapes of one tag can be
fn unordered(x: u8) -> bool {
    x & (XD | XJ) == XD | XJ || x & (XSD | XSJ) == XSD | XSJ
}

#[derive(Default)]
struct Roots {
    v: Vec<Root>,
    ix: FxMap<RootData, RootId>,
    /// the call's instruction -> the first of the roots of the registers a call leaves unknown ([`CLOBBERED`]), numbered
    /// one after the other
    calls: FxMap<u32, RootId>,
    run: u32,
}

/// The registers a call does not keep: x0..x18 and x30
const CLOBBERED: [u8; 20] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 30,
];

impl Roots {
    fn push(&mut self, data: RootData) -> RootId {
        let x_of = |r: RootId| self.v[r as usize].x;
        let (w, x) = match data {
            RootData::D(_, _, w)
            | RootData::E(_, _, w)
            | RootData::P(_, _, w)
            | RootData::Ps(_, _, w) => (w, 0),
            RootData::Xd(inner, _, w) => (w, XD | x_of(inner)),
            RootData::Xj(_, inner, _, w) => (w, XJ | x_of(inner)),
            RootData::Xsd(inner, _, w) => (w, XSD | x_of(inner)),
            RootData::Xsj(_, inner, _, w) => (w, XSJ | x_of(inner)),
            RootData::R(inner, _, w) => (w, x_of(inner)),
            RootData::Seed(..) | RootData::Z | RootData::K(..) | RootData::Es(..) => (64, 0),
        };
        if let RootData::R(inner, ..) = data {
            self.v[inner as usize].renamed = true;
        }
        let point = match data {
            RootData::P(k, ..) | RootData::Ps(k, ..) => k,
            _ => NOWHERE,
        };
        let id = self.v.len() as RootId;
        self.v.push(Root {
            data,
            run: 0,
            narrow: w == 32,
            renamed: false,
            point,
            x,
        });
        id
    }
    /// The root, and whether this run had not named it yet
    fn get(&mut self, data: RootData) -> (RootId, bool) {
        let id = match self.ix.get(&data) {
            Some(&id) => id,
            None => {
                let id = self.push(data);
                self.ix.insert(data, id);
                id
            }
        };
        (id, self.name(id))
    }
    fn name(&mut self, id: RootId) -> bool {
        let r = &mut self.v[id as usize];
        let new = r.run != self.run;
        r.run = self.run;
        new
    }
    /// The first of the twenty roots of the call at `k`
    fn call(&mut self, k: u32) -> (RootId, bool) {
        let id = match self.calls.get(&k) {
            Some(&id) => id,
            None => {
                let id = self.v.len() as RootId;
                for n in CLOBBERED {
                    self.push(RootData::D(k as i32, n, 64));
                }
                self.calls.insert(k, id);
                id
            }
        };
        (id, self.name(id))
    }
    fn width(&self, r: RootId) -> u32 {
        if self.v[r as usize].narrow { 32 } else { 64 }
    }
    fn default_con(&self, r: RootId) -> ConId {
        if self.v[r as usize].narrow {
            DEF32
        } else {
            DEF64
        }
    }
    /// Begin a run (another part, or the same one again)
    fn begin(&mut self) {
        if self.v.len() > 50_000 {
            *self = Roots::default();
        }
        self.run += 1;
    }
}

// ---- Python's ordering of the root tuples (only to find the TypeError of `State.key`'s sort) ----

#[derive(Clone, Copy)]
enum PyE {
    Str(&'static str),
    Int(I),
    Root(RootId),
    Chain(ChainId),
    Op(Op),
}

/// The roots and the chains, to compare them as the Python compares its tuples
struct PyOrder<'a>(&'a Roots, &'a Tab);

impl PyOrder<'_> {
    fn elems(&self, e: PyE) -> Vec<PyE> {
        use PyE::*;
        let int = |v: i64| Int(v as I);
        let small = |v: u8| Int(v as I);
        let at = |v: i32| Int(v as I);
        match e {
            Root(r) => match self.0.v[r as usize].data {
                RootData::Seed(k, n) => vec![Str("seed"), at(k), small(n), Int(64)],
                RootData::Z => vec![Str("z")],
                RootData::D(k, n, w) => vec![Str("d"), at(k), small(n), small(w)],
                RootData::E(k, n, w) => vec![Str("e"), at(k), small(n), small(w)],
                RootData::K(k, n) => vec![Str("k"), at(k), small(n), Int(64)],
                RootData::P(k, i, w) => vec![Str("p"), at(k), small(i), small(w)],
                RootData::Ps(k, off, w) => vec![Str("ps"), at(k), int(off), small(w)],
                RootData::Es(k, i) => vec![Str("es"), at(k), small(i), Int(64)],
                RootData::Xd(r, i, w) => vec![Str("x"), Root(r), small(i), small(w)],
                RootData::Xj(k, r, i, w) => vec![Str("x"), at(k), Root(r), small(i), small(w)],
                RootData::Xsd(r, off, w) => vec![Str("xs"), Root(r), int(off), small(w)],
                RootData::Xsj(k, r, off, w) => {
                    vec![Str("xs"), at(k), Root(r), int(off), small(w)]
                }
                RootData::R(r, c, w) => vec![Str("r"), Root(r), Chain(c), small(w)],
            },
            Chain(c) => self.1.chains[c as usize]
                .ops
                .iter()
                .map(|&o| Op(o))
                .collect(),
            Op(o) => match o {
                self::Op::W => vec![Str("w")],
                self::Op::And(m) => vec![Str("and"), Int(m)],
                self::Op::Not(w) => vec![Str("not"), Int(w as I)],
                self::Op::Add(x, w) => vec![Str("add"), Int(x), Int(w as I)],
            },
            _ => vec![],
        }
    }

    fn eq(&self, x: PyE, y: PyE) -> bool {
        use PyE::*;
        match (x, y) {
            (Str(p), Str(q)) => p == q,
            (Int(p), Int(q)) => p == q,
            (Root(p), Root(q)) => p == q,
            (Chain(p), Chain(q)) => p == q,
            (Op(p), Op(q)) => p == q,
            (Str(_), _) | (_, Str(_)) | (Int(_), _) | (_, Int(_)) => false,
            // tuples of different kinds: equal when their items are
            _ => {
                let (u, v) = (self.elems(x), self.elems(y));
                u.len() == v.len() && u.iter().zip(&v).all(|(&p, &q)| self.eq(p, q))
            }
        }
    }

    /// `x < y` with Python's semantics; Err(the TypeError's message) when the two cannot be ordered
    fn lt(&self, x: PyE, y: PyE) -> Result<bool, String> {
        use PyE::*;
        let ty = |e: PyE| match e {
            Str(_) => "str",
            Int(_) => "int",
            _ => "tuple",
        };
        match (x, y) {
            (Str(p), Str(q)) => Ok(p < q),
            (Int(p), Int(q)) => Ok(p < q),
            (Str(_), _) | (_, Str(_)) | (Int(_), _) | (_, Int(_)) => Err(format!(
                "'<' not supported between instances of '{}' and '{}'",
                ty(x),
                ty(y)
            )),
            _ => {
                let (u, v) = (self.elems(x), self.elems(y));
                let mut i = 0;
                while i < u.len() && i < v.len() && self.eq(u[i], v[i]) {
                    i += 1;
                }
                if i >= u.len() || i >= v.len() {
                    return Ok(u.len() < v.len());
                }
                self.lt(u[i], v[i])
            }
        }
    }
}

/// CPython's `list.sort` of `sorted(self.cons.items())` (fewer than 64 items: count_run, then binary insertion), only
/// to know whether it raises; the items are (root, constraint) with distinct roots, so only roots are compared. Past 63
/// items CPython merges runs instead: a sort that ends without an error has compared every two neighbours of its result,
/// so whether it raises does not depend on the method; only the types its message names could.
fn py_sort_check(o: &PyOrder, keys: &[RootId]) -> Result<(), String> {
    let n = keys.len();
    if n < 2 {
        return Ok(());
    }
    let lt = |x: RootId, y: RootId| o.lt(PyE::Root(x), PyE::Root(y));
    let mut v: Vec<RootId> = keys.to_vec();
    // count_run
    let mut r = 1;
    while r < n {
        if lt(v[r], v[r - 1])? {
            break;
        }
        r += 1;
    }
    if r < n {
        let mut ascending_done = false;
        if r > 1 {
            if lt(v[0], v[r - 1])? {
                ascending_done = true;
            } else {
                v[..r].reverse();
            }
        }
        if !ascending_done {
            r += 1;
            let mut neq = 0usize;
            while r < n {
                if lt(v[r], v[r - 1])? {
                    if neq > 0 {
                        neq += 1;
                        v[r - neq..r].reverse();
                        neq = 0;
                    }
                } else if lt(v[r - 1], v[r])? {
                    break;
                } else {
                    neq += 1;
                }
                r += 1;
            }
            if neq > 0 {
                neq += 1;
                v[r - neq..r].reverse();
            }
            v[..r].reverse();
            while r < n {
                if lt(v[r], v[r - 1])? {
                    break;
                }
                r += 1;
            }
        }
    }
    if r < n {
        // binarysort(v, n, ok = r)
        let mut ok = r.max(1);
        while ok < n {
            let pivot = v[ok];
            let (mut l, mut rr) = (0usize, ok);
            while l < rr {
                let m = (l + rr) >> 1;
                if lt(pivot, v[m])? {
                    rr = m;
                } else {
                    l = m + 1;
                }
            }
            v.copy_within(l..ok, l + 1);
            v[l] = pivot;
            ok += 1;
        }
    }
    Ok(())
}

// ---- states ----

const INLINE_CONS: usize = 9;

/// root -> constraint, in the insertion order of the Python dict: in the state itself while they are few
#[derive(Clone, Debug)]
struct Cons {
    n: u32,
    few: [(RootId, ConId); INLINE_CONS],
    /// all of them when they are more (then `n` is not read)
    many: Vec<(RootId, ConId)>,
}
impl Cons {
    fn new() -> Cons {
        Cons {
            n: 0,
            few: [(0, 0); INLINE_CONS],
            many: Vec::new(),
        }
    }
    #[inline]
    fn all(&self) -> &[(RootId, ConId)] {
        if self.many.is_empty() {
            &self.few[..self.n as usize]
        } else {
            &self.many
        }
    }
    #[inline]
    fn get(&self, r: RootId) -> Option<ConId> {
        self.all().iter().find(|(k, _)| *k == r).map(|(_, c)| *c)
    }
    fn set(&mut self, r: RootId, c: ConId) {
        let all = if self.many.is_empty() {
            &mut self.few[..self.n as usize]
        } else {
            &mut self.many[..]
        };
        if let Some(e) = all.iter_mut().find(|(k, _)| *k == r) {
            e.1 = c;
        } else {
            self.push(r, c);
        }
    }
    /// `set` of a root that is not there
    fn push(&mut self, r: RootId, c: ConId) {
        if self.many.is_empty() && (self.n as usize) < INLINE_CONS {
            self.few[self.n as usize] = (r, c);
            self.n += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push((r, c));
        }
    }
    fn retain(&mut self, mut f: impl FnMut(RootId, ConId) -> bool) {
        if self.many.is_empty() {
            let mut n = 0;
            for i in 0..self.n as usize {
                let (r, c) = self.few[i];
                if f(r, c) {
                    self.few[n] = (r, c);
                    n += 1;
                }
            }
            self.n = n as u32;
        } else {
            self.many.retain(|&(r, c)| f(r, c));
            if self.many.len() <= INLINE_CONS {
                self.n = self.many.len() as u32;
                self.few[..self.many.len()].copy_from_slice(&self.many);
                self.many = Vec::new();
            }
        }
    }
}

/// A provably local stack slot: `slots[off] = (sz, v)`
#[derive(Clone, Copy, PartialEq, Debug)]
struct Slot {
    off: i64,
    v: V,
    sz: u8,
}

/// What is known at a point. The flags are the last compare: its value `fv`, its source `fg` in `Code::flags` (`NONE`:
/// no compare) and its register `fr`
#[derive(Clone, Debug)]
struct State {
    regs: [V; 31],
    fv: V,
    fg: u32,
    fr: u8,
    /// a stack pointer may have escaped
    escaped: bool,
    /// bytes allocated below entry sp
    frame: i64,
    cons: Cons,
    /// in the insertion order of the Python dict
    slots: Vec<Slot>,
}

impl State {
    fn new(regs: [V; 31]) -> State {
        State {
            regs,
            fv: VQ,
            fg: NONE,
            fr: 0,
            escaped: false,
            frame: 0,
            cons: Cons::new(),
            slots: Vec::new(),
        }
    }
    #[inline]
    fn con(&self, a: &Roots, r: RootId) -> ConId {
        self.cons.get(r).unwrap_or_else(|| a.default_con(r))
    }
    #[inline]
    fn no_flags(&mut self) {
        (self.fv, self.fg, self.fr) = (VQ, NONE, 0);
    }
    fn slot(&self, off: i64) -> Option<&Slot> {
        self.slots.iter().find(|s| s.off == off)
    }
    /// The registers whose value is on root `r`, one bit each
    #[inline]
    fn holders(&self, r: RootId) -> u32 {
        let want = on_root(r);
        let mut m = 0;
        for (i, v) in self.regs.iter().enumerate() {
            m |= ((v >> 31 == want) as u32) << i;
        }
        m
    }
    /// Whether a register or a slot holds a value on root `r`
    #[inline]
    fn held(&self, r: RootId) -> bool {
        let want = on_root(r);
        self.regs.iter().fold(false, |m, v| m | (v >> 31 == want))
            || self.slots.iter().any(|s| s.v >> 31 == want)
    }
    fn tidy(&mut self, a: &Roots) {
        if self.cons.all().is_empty() {
            return;
        }
        let (regs, slots, fv) = (&self.regs, &self.slots, self.fv);
        self.cons.retain(|r, c| {
            let want = on_root(r);
            c != a.default_con(r)
                && (regs.iter().fold(false, |m, v| m | (v >> 31 == want))
                    || fv >> 31 == want
                    || slots.iter().any(|s| s.v >> 31 == want))
        });
    }
    /// `State.key()`'s sort: the TypeError it raises, if any
    fn key_check(&self, a: &Roots, t: &Tab) -> R<()> {
        let all = self.cons.all();
        if !unordered(all.iter().fold(0, |m, (r, _)| m | a.v[*r as usize].x)) {
            return Ok(());
        }
        let keys: Vec<RootId> = all.iter().map(|(r, _)| *r).collect();
        py_sort_check(&PyOrder(a, t), &keys).map_err(Stop::Fatal)
    }
    fn same_key(&self, o: &State) -> bool {
        self.regs == o.regs
            && (self.fv, self.fg, self.fr) == (o.fv, o.fg, o.fr)
            && (self.frame, self.escaped) == (o.frame, o.escaped)
            && self.cons.all().len() == o.cons.all().len()
            && self
                .cons
                .all()
                .iter()
                .all(|&(r, c)| o.cons.get(r) == Some(c))
            && self.slots.len() == o.slots.len()
            && (self.slots == o.slots || self.slots.iter().all(|s| o.slot(s.off) == Some(s)))
    }
}

// ---- the control flow, cut where no edge goes ----

/// {the br's instruction: its targets, ascending} and the number of that list in `Lists`
type Edges = FxMap<u32, (Vec<u32>, u32)>;
/// Every list of targets met, numbered (0: none)
type Lists = FxMap<Vec<u32>, u32>;

/// The call ranges of a landing pad, by the pad's instruction
type Pads = Vec<(u32, Vec<(i64, i64)>)>;

/// Instructions no edge joins to the others
struct Part {
    /// its seeds, in the order of the seeds' set
    seeds: Vec<u32>,
    /// their places in that order
    places: Vec<u32>,
    /// its points, in `Shape::points`
    points: std::ops::Range<usize>,
    /// how many instructions its edges can reach
    size: usize,
}

/// The parts of one round. A point is an instruction a state can be kept at: a leader, or what follows a conditional branch
struct Shape {
    /// a point's number in its part, `NONE` for what is not a point (or that no edge reaches)
    number: Vec<u32>,
    points: Vec<u32>,
    parts: Vec<Part>,
    /// seed (its place in the set's order) -> (part, its place among the part's seeds)
    of_seed: Vec<(u32, u32)>,
    /// the br of each part, ascending
    brs: Vec<Vec<u32>>,
    /// what an edge reaches, whether a guard lets it through or not
    marked: BitSet,
}

/// The points met so far. A point first gets the number of the seed it is reached from; two seeds that meet are one part
struct Marks {
    number: Vec<u32>,
    points: Vec<u32>,
    up: Vec<u32>,
    todo: Vec<u32>,
}
impl Marks {
    fn visit(&mut self, q: u32, seed: u32) {
        let n = self.number[q as usize];
        if n == NONE {
            self.number[q as usize] = seed;
            self.points.push(q);
            self.todo.push(q);
        } else {
            self.join(n, seed);
        }
    }
    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (find(&mut self.up, a), find(&mut self.up, b));
        self.up[a.max(b) as usize] = a.min(b);
    }
}

fn find(up: &mut [u32], mut i: u32) -> u32 {
    while up[i as usize] != i {
        up[i as usize] = up[up[i as usize] as usize];
        i = up[i as usize];
    }
    i
}

impl Code {
    fn is_point(&self, leaders: &BitSet, k: usize) -> bool {
        leaders.has(k) || self.after_cond.has(k)
    }

    /// `one`: all the seeds in one part, run as the Python's single stack
    fn partition(
        &self,
        seeds: &[u32],
        leaders: &BitSet,
        edges: &Edges,
        landing: &Pads,
        one: bool,
    ) -> Shape {
        let mut marked = BitSet::new(self.ci.len());
        let mut m = Marks {
            number: vec![NONE; self.ci.len()],
            points: Vec::new(),
            up: (0..seeds.len() as u32).collect(),
            todo: Vec::new(),
        };
        let mut size = vec![0usize; seeds.len()];
        let mut br_at: Vec<(u32, u32)> = Vec::new();
        let starts = seeds.iter().enumerate().map(|(i, &k)| (i as u32, k));
        for (i, k) in starts.chain(landing.iter().map(|&(k, _)| (0, k))) {
            m.visit(k, i);
            if one || !landing.is_empty() {
                m.join(i, 0); // the pads read the states of all the calls: one part
            }
            while let Some(p) = m.todo.pop() {
                let mut k = p as usize;
                loop {
                    let c = &self.ci[k];
                    marked.set(k);
                    size[i as usize] += 1;
                    match c.k {
                        K::End | K::Bad => break,
                        K::Br => {
                            br_at.push((k as u32, i));
                            if let Some((ts, _)) = edges.get(&(k as u32)) {
                                ts.iter().for_each(|&t| m.visit(t, i));
                            }
                            break;
                        }
                        K::B | K::BCond | K::Cbz | K::Cbnz | K::Tbz | K::Tbnz => {
                            if c.t != NONE {
                                m.visit(c.t, i);
                            }
                            if c.k == K::B {
                                break;
                            }
                        }
                        _ => {}
                    }
                    if !c.nxt() {
                        break;
                    }
                    k += 1;
                    if self.is_point(leaders, k) {
                        m.visit(k as u32, i);
                        break;
                    }
                }
            }
        }
        let Marks {
            mut number,
            points,
            mut up,
            ..
        } = m;
        // number the parts by their first seed, and the points inside each
        let mut part_no = vec![NONE; seeds.len()];
        let mut parts: Vec<Part> = Vec::new();
        let mut of_seed = Vec::with_capacity(seeds.len());
        for (i, &k) in seeds.iter().enumerate() {
            let top = find(&mut up, i as u32) as usize;
            if part_no[top] == NONE {
                part_no[top] = parts.len() as u32;
                parts.push(Part {
                    seeds: Vec::new(),
                    places: Vec::new(),
                    points: 0..0,
                    size: 0,
                });
            }
            let p = &mut parts[part_no[top] as usize];
            of_seed.push((part_no[top], p.seeds.len() as u32));
            p.seeds.push(k);
            p.places.push(i as u32);
            p.size += size[i];
        }
        let mut count = vec![0u32; parts.len()];
        for &q in &points {
            count[of_seed[number[q as usize] as usize].0 as usize] += 1;
        }
        let mut at = 0;
        for (p, n) in parts.iter_mut().zip(&mut count) {
            p.points = at..at + *n as usize;
            at = p.points.end;
            *n = 0;
        }
        let mut sorted = vec![0u32; points.len()];
        for &q in &points {
            let p = of_seed[number[q as usize] as usize].0 as usize;
            sorted[parts[p].points.start + count[p] as usize] = q;
            number[q as usize] = count[p];
            count[p] += 1;
        }
        let mut brs: Vec<Vec<u32>> = vec![Vec::new(); parts.len()];
        for (k, i) in br_at {
            brs[of_seed[i as usize].0 as usize].push(k);
        }
        for b in &mut brs {
            b.sort_unstable();
        }
        Shape {
            number,
            points: sorted,
            parts,
            of_seed,
            brs,
            marked,
        }
    }

    /// Forget the instructions from point `k` to the next one: every path to it goes through a guard that never lets it
    /// by, or through a call that never returns
    fn unmark(&self, marked: &mut BitSet, leaders: &BitSet, k: u32) {
        let mut k = k as usize;
        loop {
            marked.clear(k);
            let c = &self.ci[k];
            if matches!(
                c.k,
                K::End | K::Bad | K::Br | K::B | K::BCond | K::Cbz | K::Cbnz | K::Tbz | K::Tbnz
            ) || !c.nxt()
                || self.is_point(leaders, k + 1)
            {
                return;
            }
            k += 1;
        }
    }
}

// ---- the callees of a module ----

impl Noret for FxMap<i64, bool> {
    fn get(&mut self, t: i64) -> Option<bool> {
        HashMap::get(self, &t).copied()
    }
    fn set(&mut self, t: i64, never: bool) {
        self.insert(t, never);
    }
}

/// The module's cache, noting what gets added to it
struct Journal<'a> {
    map: &'a mut FxMap<i64, bool>,
    added: &'a mut Vec<i64>,
}
impl Noret for Journal<'_> {
    fn get(&mut self, t: i64) -> Option<bool> {
        HashMap::get(self.map, &t).copied()
    }
    fn set(&mut self, t: i64, never: bool) {
        if self.map.insert(t, never).is_none() {
            self.added.push(t);
        }
    }
}

/// The answers about a module's callees, the `CalleeAnalyzer` `patch_nso.py` keeps from one function to the next: one per
/// module, given to every [`solve`] of it
#[derive(Default)]
pub struct Callees {
    /// the module's code ranges (`code_ok`)
    code: Vec<(i64, i64)>,
    imports: OnceLock<Imports>,
    /// `_noret`, filled in the Python's order
    noret: FxMap<i64, bool>,
    /// whether each callee returns, asked of an empty cache
    fresh: RwLock<FxMap<i64, bool>>,
    /// what each callee does with the stack pointers it is given (by target, known and unknown pointers)
    summaries: RwLock<FxMap<(i64, u32, u32), Summarized>>,
}

/// A callee's summary, None when it cannot be made
type Summarized = Option<Arc<Summary>>;

/// A function solved ahead of its turn: its answer, and what it took for granted about its callees
pub struct Pending {
    solved: Result<Solved, String>,
    asked: Asked,
}

/// The callees a solve asked about that the module had no answer for, in the order the Python asks, with the answer used
#[derive(Default)]
struct Asked {
    list: Vec<(i64, bool)>,
    seen: HashSet<i64>,
    /// a question whose place in that order is not known
    unordered: bool,
}

impl Callees {
    pub fn new(code_ranges: Vec<(i64, i64)>) -> Callees {
        Callees {
            code: code_ranges,
            ..Callees::default()
        }
    }

    fn analyzer<'a>(&'a self, img: &'a [u8]) -> Analyzer<'a> {
        Analyzer {
            img,
            code: &self.code,
            imports: &self.imports,
        }
    }

    /// Whether `target` never returns, for a cache that holds nothing yet
    fn fresh(&self, img: &[u8], target: i64) -> bool {
        if let Some(&v) = self
            .fresh
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&target)
        {
            return v;
        }
        let v = self
            .analyzer(img)
            .noreturn(target, &mut FxMap::<i64, bool>::default());
        self.fresh
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(target, v);
        v
    }

    fn summary(&self, img: &[u8], target: i64, exact: u32, any: u32) -> Option<Arc<Summary>> {
        let key = (target, exact, any);
        if let Some(s) = self
            .summaries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return s.clone();
        }
        let s = self
            .analyzer(img)
            .summarize(target, exact, any)
            .map(Arc::new);
        self.summaries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, s.clone());
        s
    }

    /// Ask the module's cache what a solve asked ahead, in its order: its answer when the cache says the same all the way,
    /// None (the cache as it was) when the function has to be solved again with [`Callees::solve_in_order`]
    pub fn commit(&mut self, img: &[u8], p: Pending) -> Option<Result<Solved, String>> {
        if p.asked.unordered {
            return None;
        }
        let analyzer = Analyzer {
            img,
            code: &self.code,
            imports: &self.imports,
        };
        let mut added = Vec::new();
        for (target, used) in p.asked.list {
            let mut cache = Journal {
                map: &mut self.noret,
                added: &mut added,
            };
            if analyzer.noreturn(target, &mut cache) != used {
                for t in added {
                    self.noret.remove(&t);
                }
                return None;
            }
        }
        Some(p.solved)
    }

    /// The solve as the Python runs it: one stack over the whole function, the module's cache asked as it goes
    #[allow(clippy::too_many_arguments)]
    pub fn solve_in_order(
        &mut self,
        insl: &[Ins],
        img: &[u8],
        entries: &PySet,
        outside: &PySet,
        landing: &[(i64, Vec<(i64, i64)>)],
        unwound: bool,
    ) -> Result<Solved, String> {
        self.solve_in_order_within(insl, img, entries, outside, landing, unwound, STEPS)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_in_order_within(
        &mut self,
        insl: &[Ins],
        img: &[u8],
        entries: &PySet,
        outside: &PySet,
        landing: &[(i64, Vec<(i64, i64)>)],
        unwound: bool,
        limit: u64,
    ) -> Result<Solved, String> {
        let cache = Mutex::new(std::mem::take(&mut self.noret));
        let p = run_solve(
            self,
            Some(&cache),
            insl,
            img,
            entries,
            outside,
            landing,
            unwound,
            limit,
        );
        self.noret = cache.into_inner().unwrap_or_else(PoisonError::into_inner);
        p.solved
    }
}

// ---- the fixpoint of one part ----

/// What a run reads and does not change
struct Job<'a> {
    code: &'a Code,
    img: &'a [u8],
    /// the first reading (the numbers the code writes are known) or the second
    consts: bool,
    leaders: &'a BitSet,
    edges: &'a Edges,
    number: &'a [u32],
    landing: &'a Pads,
    /// `STEPS`
    limit: u64,
    callees: &'a Callees,
    /// the module's own cache, when the function is solved as the Python solves it
    in_order: Option<&'a Mutex<FxMap<i64, bool>>>,
}

/// What a br of the part jumps to
struct Table {
    br: u32,
    /// the seed (its place among the part's) whose turn on the stack found the br's block, and whether it is the seed's own
    seed: u32,
    own: bool,
    targets: Result<Vec<u32>, String>,
    /// for an unproved byte or halfword table, the pads it can land on
    spread: Option<Vec<u32>>,
}

/// A callee asked about during a run: the turn (`NONE`: after the run) and the step in it, the callee, the answer
type Question = (u32, u32, i64, bool);

/// The answer of one part
struct Answer {
    /// how many steps each seed's turn on the stack took
    steps: Vec<u32>,
    /// the turn a step stopped the analysis in, and why (that step is the last one counted for the turn)
    stop: Option<(u32, Stop)>,
    /// the points no path reaches
    unreached: Vec<u32>,
    /// the calls met that never return
    noret: Vec<u32>,
    asked: Vec<Question>,
    tables: Vec<Table>,
}

/// The work of one run
struct Run {
    states: Vec<Option<Box<State>>>,
    visits: Vec<u32>,
    reached: Vec<bool>,
    /// the points that got a state, in that order: (the instruction, the turn it was in, whether it is a seed)
    order: Vec<(u32, u32, bool)>,
    work: Vec<u32>,
    /// the seed whose turn it is
    turn: u32,
    steps: Vec<u32>,
}

/// One table load's records: the constants of its base, the bounds of its index
type Rec = (Option<SetId>, Option<Abs>);

/// What one join shares between the registers and the slots: the roots made here, the pairs of roots some of them stand
/// for, and which output slots one was made for
#[derive(Default)]
struct Joining {
    phis: Vec<RootId>,
    pairs: Vec<((RootId, RootId), RootId)>,
    slots: Vec<bool>,
}

/// What a join makes a value of: a register (`('p', i)`) or a stack slot (`('ps', off)`)
#[derive(Clone, Copy)]
enum Key {
    Reg(u8),
    Slot(i64),
}

/// One join: where, and how
#[derive(Clone, Copy)]
struct Meet<'a> {
    a: &'a State,
    b: &'a State,
    k: i32,
    widen: bool,
    escaped: bool,
    /// a register or a slot holds a root made at this very point by an earlier pass: that root can be set twice, and its
    /// place in the dict is that of the first
    again: bool,
}

/// What a thread keeps from one part to the next
struct Worker {
    t: Tab,
    a: Roots,
    /// xzr's value, and the empty set
    zero: V,
    none: SetId,
    loads: FxMap<u32, Vec<Rec>>,
    /// what this run was told of each callee it asked about
    said: FxMap<i64, bool>,
    asked: Vec<Question>,
    noret: Vec<u32>,
    /// the turn and the step a question is asked at
    now: (u32, u32),
    joining: Joining,
}

impl Worker {
    fn new() -> Worker {
        Worker {
            t: Tab::new(),
            a: Roots::default(),
            zero: VQ,
            none: 0,
            loads: FxMap::default(),
            said: FxMap::default(),
            asked: Vec::new(),
            noret: Vec::new(),
            now: (0, 0),
            joining: Joining::default(),
        }
    }

    // -- callees --

    /// Whether the callee of a `bl` never returns
    fn noreturn(&mut self, j: &Job, target: i64) -> bool {
        if let Some(m) = j.in_order {
            let mut cache = m.lock().unwrap_or_else(PoisonError::into_inner);
            return j.callees.analyzer(j.img).noreturn(target, &mut *cache);
        }
        if let Some(&v) = self.said.get(&target) {
            return v;
        }
        let v = match j.callees.noret.get(&target) {
            Some(&v) => v,
            None => {
                let v = j.callees.fresh(j.img, target);
                self.asked.push((self.now.0, self.now.1, target, v));
                v
            }
        };
        self.said.insert(target, v);
        v
    }

    // -- values --

    fn eval(&mut self, st: &State, v: V) -> Option<Abs> {
        match kind(v) {
            KIND_C => Some(self.t.set_abs[hi31(v) as usize].0),
            KIND_S => {
                let root = hi31(v);
                let con = st.con(&self.a, root);
                Some(self.t.eval(con, lo31(v), self.a.width(root)))
            }
            _ => None,
        }
    }

    /// `_refine`: narrow v (held by register reg) to the values that pass the test; false when the edge cannot be taken
    fn refine(&mut self, st: &mut State, v: V, reg: Reg, g: &Guard) -> bool {
        match kind(v) {
            KIND_C => {
                let (vs, ns) = (hi31(v), lo31(v));
                let keep: Vec<I> = self
                    .t
                    .s(vs)
                    .iter()
                    .copied()
                    .filter(|&x| g.pred.test(x))
                    .collect();
                if keep.is_empty() {
                    return false;
                }
                if is_x(reg) && st.regs[rn(reg)] == v {
                    let nums = self
                        .t
                        .s(ns)
                        .iter()
                        .copied()
                        .filter(|x| keep.contains(x))
                        .collect();
                    st.regs[rn(reg)] = val_c(self.t.set(keep), self.t.set(nums));
                }
                true
            }
            KIND_S => {
                let (root, chain) = (hi31(v), lo31(v));
                let con = st.con(&self.a, root);
                let w = self.a.width(root);
                match self.t.narrow(con, chain, w, g) {
                    Narrowed::Never => false,
                    Narrowed::To(c) => {
                        st.cons.set(root, c);
                        true
                    }
                    Narrowed::Own(c) => {
                        // a guard on a wrapping expression of a W register may need a new root, whose zeroed upper half
                        // the widening of a loop keeps
                        let top = self.t.chains[chain as usize].top[(w == 32) as usize];
                        let ow = if top <= M32 { 32 } else { 64 };
                        let own = self.a.get(RootData::R(root, chain, ow)).0;
                        let nv = val_s(own, 0);
                        for r in st.regs.iter_mut() {
                            if *r == v {
                                *r = nv;
                            }
                        }
                        for s in st.slots.iter_mut() {
                            if s.v == v {
                                s.v = nv;
                            }
                        }
                        st.cons.set(own, c);
                        if st.fg != NONE && st.fv == v {
                            st.fv = nv;
                        }
                        true
                    }
                }
            }
            _ => true,
        }
    }

    /// Register `n` is about to get a value on `root`: what still holds that root from an earlier pass keeps its own
    fn detach(&mut self, st: &mut State, root: RootId, n: u8) {
        if self.a.v[root as usize].renamed {
            return self.detach_renamed(st, root, n);
        }
        let mut m = st.holders(root) & !(1 << n);
        let con = st.cons.get(root);
        let w = self.a.width(root) as u8;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let old = self.a.get(RootData::Xd(root, i as u8, w)).0;
            st.regs[i] = val_s(old, lo31(st.regs[i]));
            if let Some(c) = con {
                st.cons.set(old, c);
            }
        }
        let want = on_root(root);
        for s in st.slots.iter_mut() {
            if s.v >> 31 == want {
                let old = self.a.get(RootData::Xsd(root, s.off, w)).0;
                s.v = val_s(old, lo31(s.v));
                if let Some(c) = con {
                    st.cons.set(old, c);
                }
            }
        }
        if st.fv >> 31 == want {
            st.no_flags();
        }
        if con.is_some() {
            st.cons.retain(|r, _| r != root);
        }
    }
    /// The same when a root ('r', root, chain, w) exists, which goes the way of its root
    fn detach_renamed(&mut self, st: &mut State, root: RootId, n: u8) {
        let stale = |a: &Roots, r: RootId| {
            r == root || matches!(a.v[r as usize].data, RootData::R(inner, ..) if inner == root)
        };
        for i in 0..31 {
            let v = st.regs[i];
            let r = hi31(v);
            if kind(v) == KIND_S && stale(&self.a, r) && (i != n as usize || r != root) {
                let w = self.a.width(r) as u8;
                let old = self.a.get(RootData::Xd(r, i as u8, w)).0;
                st.regs[i] = val_s(old, lo31(v));
                if let Some(c) = st.cons.get(r) {
                    st.cons.set(old, c);
                }
            }
        }
        for i in 0..st.slots.len() {
            let Slot { off, v, .. } = st.slots[i];
            let r = hi31(v);
            if kind(v) == KIND_S && stale(&self.a, r) {
                let w = self.a.width(r) as u8;
                let old = self.a.get(RootData::Xsd(r, off, w)).0;
                st.slots[i].v = val_s(old, lo31(v));
                if let Some(c) = st.cons.get(r) {
                    st.cons.set(old, c);
                }
            }
        }
        if kind(st.fv) == KIND_S && stale(&self.a, hi31(st.fv)) {
            st.no_flags();
        }
        let a = &self.a;
        st.cons.retain(|r, _| !stale(a, r));
    }

    /// A value on the root `data`, for register `n`
    fn root(&mut self, st: &mut State, data: RootData, n: u8) -> RootId {
        let (root, new) = self.a.get(data);
        if !new {
            self.detach(st, root, n);
        }
        root
    }
    fn fresh(&mut self, st: &mut State, k: u32, d: Reg) -> RootId {
        let n = rn(d) as u8;
        self.root(st, RootData::D(k as i32, n, rw(d) as u8), n)
    }

    fn trunc(&mut self, v: V) -> V {
        match kind(v) {
            KIND_C => val_c(self.t.set_op(hi31(v), Op::W), self.t.set_op(lo31(v), Op::W)),
            KIND_S => {
                let (root, chain) = (hi31(v), lo31(v));
                let narrow = self.a.v[root as usize].narrow as usize;
                if self.t.chains[chain as usize].top[narrow] <= M32 {
                    v
                } else {
                    val_s(root, self.t.chain_plus(chain, Op::W))
                }
            }
            _ => VQ,
        }
    }

    fn val(&mut self, st: &State, r: Reg) -> V {
        if r == ZR {
            return self.zero;
        }
        if r == NOREG {
            return VQ;
        }
        let v = st.regs[rn(r)];
        if r & W32 != 0 { self.trunc(v) } else { v }
    }

    /// The value r reads, for a value derived from it: a register holding a few small numbers gets a root of its own
    /// holding exactly them
    fn linked(&mut self, st: &mut State, k: u32, r: Reg) -> V {
        if is_x(r) {
            let n = rn(r);
            let v = st.regs[n];
            if kind(v) == KIND_C && hi31(v) == lo31(v) {
                let con = self.t.set_abs[hi31(v) as usize].1;
                if con != NONE {
                    let root = self.root(st, RootData::K(k as i32, n as u8), n as u8);
                    st.regs[n] = val_s(root, 0);
                    st.cons.set(root, con);
                    if st.fg != NONE && st.fr as usize == n && st.fv == v {
                        st.no_flags();
                    }
                }
            }
        }
        self.val(st, r)
    }

    fn put(&mut self, st: &mut State, d: Reg, v: V) {
        let v = if d & W32 != 0 && matches!(kind(v), KIND_C | KIND_S) {
            self.trunc(v)
        } else {
            v
        };
        if st.fg != NONE && st.fr as usize == rn(d) && kind(st.fv) != KIND_S {
            st.no_flags();
        }
        st.regs[rn(d)] = v;
    }

    fn put_fresh(&mut self, st: &mut State, k: u32, d: Reg) -> RootId {
        let r = self.fresh(st, k, d);
        self.put(st, d, val_s(r, 0));
        r
    }

    fn op(&mut self, st: &mut State, k: u32, d: Reg, src: V, op: Op) {
        match kind(src) {
            KIND_C => {
                let v = val_c(self.t.set_op(hi31(src), op), self.t.set_op(lo31(src), op));
                self.put(st, d, v)
            }
            KIND_S => {
                let c = self.t.chain_plus(lo31(src), op);
                self.put(st, d, val_s(hi31(src), c))
            }
            _ => {
                self.put_fresh(st, k, d);
            }
        }
    }

    /// Every general-purpose register the instruction writes becomes unknown
    fn unknown(&mut self, st: &mut State, code: &Code, k: u32, c: &Ci) {
        code.writes(c, |r| {
            self.put_fresh(st, k, r);
        });
    }

    // -- the stack --

    /// A stack pointer may have escaped: drop all tracked local slots and stop tracking stack pointers
    fn escape(&mut self, st: &mut State, k: u32) {
        st.escaped = true;
        st.frame = 0;
        st.slots.clear();
        if holds_sp(st.fv) {
            st.no_flags();
        }
        for i in 0..31 {
            if holds_sp(st.regs[i]) {
                let root = self.root(st, RootData::Es(k as i32, i as u8), i as u8);
                st.regs[i] = val_s(root, 0);
            }
        }
    }

    /// sp_new = sp_old + delta (delta < 0 allocates -delta bytes; delta > 0 frees delta bytes)
    fn sp_shift(&mut self, st: &mut State, k: u32, delta: i64) {
        if st.escaped || delta == 0 {
            return;
        }
        if delta < 0 {
            st.frame += -delta;
        } else {
            st.frame = 0.max(st.frame - delta);
            let frame = st.frame;
            st.slots
                .retain(|s| s.off >= delta && s.off - delta + s.sz as i64 <= frame);
        }
        for s in st.slots.iter_mut() {
            s.off -= delta;
        }
        for i in 0..31 {
            if let Some(o) = sp_off(st.regs[i]) {
                let off = o - delta;
                if delta > 0 && off < 0 {
                    self.escape(st, k);
                    return;
                }
                st.regs[i] = val_sp(off);
            }
        }
    }

    /// sp was written to an unknown value
    fn sp_reset(&mut self, st: &mut State, k: u32) {
        st.frame = 0;
        st.slots.clear();
        if sp_mask(&st.regs) != 0 {
            self.escape(st, k);
        }
    }

    fn slot_kill(st: &mut State, off: i64, sz: i64) {
        let end = off + sz;
        st.slots
            .retain(|s| !(s.off < end && off < s.off + s.sz as i64));
    }

    fn slot_put(st: &mut State, off: i64, sz: i64, v: V) {
        if !st.escaped && 0 <= off && off + sz <= st.frame && matches!(kind(v), KIND_C | KIND_S) {
            st.slots.retain(|s| s.off != off);
            st.slots.push(Slot {
                off,
                v,
                sz: sz as u8,
            });
            if st.slots.len() > MAXS {
                st.slots.remove(0);
            }
        }
    }

    fn slot_get(st: &State, off: i64, dw: u32) -> Option<V> {
        let s = st.slot(off)?;
        let sz = (dw / 8) as u8;
        (s.sz == sz || (sz == 4 && s.sz == 8)).then_some(s.v)
    }

    /// `_store_val`
    fn store_val(&mut self, st: &State, r: Reg) -> Option<(i64, V)> {
        if r == NOREG {
            return None;
        }
        let zr = r & 31 == 31;
        let mut v = self.val(st, if zr { ZR } else { r });
        if zr && r & W32 != 0 {
            v = self.trunc(v);
        }
        matches!(kind(v), KIND_C | KIND_S).then_some(((rw(r) / 8) as i64, v))
    }

    fn reads_sp(st: &State, c: &Ci) -> bool {
        if st.escaped {
            return false;
        }
        let held = sp_mask(&st.regs);
        if held == 0 {
            return c.f & (RDSP | SPTXT) == RDSP | SPTXT;
        }
        c.f & RDSP != 0 || c.rd & held != 0
    }

    /// A call: what it does not keep is unknown, but the stack pointers a summarized callee hands back
    fn clobber(&mut self, st: &mut State, j: &Job, k: u32, c: &Ci) {
        let mut handed = [VQ; 19];
        if !st.escaped {
            if c.k == K::Svc {
                self.escape(st, k);
            } else if sp_mask(&st.regs) & 0x7ffff != 0 {
                let summary = (c.x == 1)
                    .then(|| {
                        let (mut exact, mut any) = (0u32, 0u32);
                        for (n, &v) in st.regs.iter().take(30).enumerate() {
                            if sp_off(v).is_some() {
                                exact |= 1 << n;
                            } else if v == SPANY {
                                any |= 1 << n;
                            }
                        }
                        j.callees.summary(j.img, c.imm, exact, any)
                    })
                    .flatten();
                match summary {
                    None => self.escape(st, k),
                    Some(s) => {
                        for &(r, lo, hi) in &s.writes {
                            let off = sp_off(st.regs[r as usize])
                                .expect("a write is off a known stack pointer");
                            Self::slot_kill(st, off + lo, hi - lo);
                        }
                        for &(r, rv) in &s.rets {
                            let off = match rv {
                                CVal::Arg(from, add) => {
                                    sp_off(st.regs[from as usize]).map(|o| o + add)
                                }
                                _ => None,
                            };
                            handed[r as usize] = off.map_or(SPANY, val_sp);
                        }
                    }
                }
            }
        }
        let (base, new) = self.a.call(k);
        for (i, n) in CLOBBERED.into_iter().enumerate() {
            if n < 19 && handed[n as usize] != VQ {
                st.regs[n as usize] = handed[n as usize];
                continue;
            }
            let root = base + i as u32;
            if !new {
                self.detach(st, root, n);
            }
            st.regs[n as usize] = val_s(root, 0);
        }
        st.no_flags();
    }

    // -- instructions --

    /// Whether the edge of the conditional branch c can be taken (or not taken), with what it says of the value it tests
    fn edge(&mut self, st: &mut State, code: &Code, c: &Ci, taken: bool) -> bool {
        if c.k == K::BCond {
            if st.fg == NONE {
                return true;
            }
            let (f, cond) = (code.flags[st.fg as usize], CONDS[c.x as usize]);
            if f.kind == FlagKind::Ccmp {
                // When the compare is skipped, NZCV is literal. Only the edge that literal cannot take proves the
                // comparison. HI means C && !Z.
                if !matches!(cond, Cond::Hi | Cond::Ls) {
                    return true;
                }
                let fallback_hi = (f.nzcv & 0b0110) == 0b0010;
                if taken == (fallback_hi == (cond == Cond::Hi)) {
                    return true;
                }
            }
            let guard = if f.kind == FlagKind::Tst {
                if !matches!(cond, Cond::Eq | Cond::Ne) {
                    return true;
                }
                Guard {
                    pred: Pred::Tst(f.imm, (cond == Cond::Eq) == taken),
                    interval: None,
                    low: f.imm <= LOW,
                }
            } else {
                let Some((t, interval)) = cond_test(cond, f.imm, f.w, taken) else {
                    return true;
                };
                if interval.is_some_and(|(a, b)| a > b) {
                    return false;
                }
                Guard {
                    pred: Pred::Cmp(t),
                    interval,
                    low: false,
                }
            };
            return self.refine(st, st.fv, st.fr, &guard);
        }
        let zero = matches!(c.k, K::Cbz | K::Tbz) == taken;
        let guard = if matches!(c.k, K::Cbz | K::Cbnz) {
            Guard {
                pred: Pred::Zero(zero),
                interval: zero.then_some((0, 0)),
                low: false,
            }
        } else {
            let w = if is_x(c.a) { rw(c.a) } else { 64 };
            Guard {
                pred: Pred::Bit(c.x, zero),
                interval: (zero && c.x as u32 == w - 1).then_some((0, (1 << c.x) - 1)),
                low: c.x < 12,
            }
        };
        let v = self.val(st, c.a);
        self.refine(st, v, c.a, &guard)
    }

    /// An instruction that is not a jump nor a call
    fn data(&mut self, st: &mut State, j: &Job, k: u32, c: &Ci, record: bool) {
        let code = j.code;
        match c.k {
            K::Mem => return self.mem(st, j, k, c, record),
            K::SpDst => return self.sp_dst(st, code, k, c),
            K::Ccmp => {
                st.no_flags();
                if c.x == 1 {
                    let v = self.val(st, c.a);
                    (st.fv, st.fg, st.fr) = (v, c.t, rn(c.a) as u8);
                }
                return;
            }
            K::FlagNone => return st.no_flags(),
            K::FlagUnknown => {
                if Self::reads_sp(st, c) {
                    self.escape(st, k);
                }
                self.unknown(st, code, k, c);
                return st.no_flags();
            }
            K::Flag2 => {
                st.fv = self.val(st, c.a);
                (st.fg, st.fr) = (c.t, rn(c.a) as u8);
                return;
            }
            K::Flag3 => {
                if Self::reads_sp(st, c) {
                    self.escape(st, k);
                }
                let v = self.linked(st, k, c.a);
                if c.d != NOREG {
                    let imm = c.imm as I;
                    let op = match c.x {
                        0 => Op::And(imm),
                        1 => Op::Add(imm, rw(c.d)),
                        _ => Op::Add(-imm, rw(c.d)),
                    };
                    self.op(st, k, c.d, v, op);
                }
                (st.fv, st.fg, st.fr) = (v, c.t, rn(c.a) as u8);
                return;
            }
            _ => {}
        }
        if !st.escaped {
            if c.k == K::FromSp {
                return self.put(st, c.d, val_sp(c.imm));
            }
            if c.f & (DMOV | DADD) != 0
                && let Some(o) = sp_off(st.regs[rn(c.a)])
            {
                let v = if c.f & DMOV != 0 {
                    st.regs[rn(c.a)]
                } else {
                    val_sp(o + c.imm)
                };
                return self.put(st, c.d, v);
            }
        }
        if Self::reads_sp(st, c) {
            self.escape(st, k);
        }
        match c.k {
            K::Unknown | K::FromSp => {
                self.unknown(st, code, k, c);
                if c.f & SETS != 0 {
                    st.no_flags();
                }
                return;
            }
            K::Cset => {
                let s = self
                    .t
                    .set(vec![0, if c.x == 0 { 1 } else { mask(rw(c.d)) }]);
                if j.consts {
                    return self.put(st, c.d, val_c(s, s));
                }
                let con = self.t.abs_con(self.t.set_abs[s as usize].0);
                let r = self.fresh(st, k, c.d);
                st.cons.set(r, con);
                return self.put(st, c.d, val_s(r, 0));
            }
            K::Adr => {
                let v = val_c(self.t.one(c.imm as I), self.none);
                return self.put(st, c.d, v);
            }
            K::MovI => {
                if !j.consts {
                    self.put_fresh(st, k, c.d);
                    return;
                }
                let s = self.t.one(c.imm as I & mask(rw(c.d)));
                return self.put(st, c.d, val_c(s, s));
            }
            _ => {}
        }
        let v = self.linked(st, k, c.a);
        if c.k == K::MovR {
            if v != VQ {
                self.put(st, c.d, v);
            } else {
                self.put_fresh(st, k, c.d);
            }
            return;
        }
        if c.k == K::AddR && self.table_target(st, c) {
            return;
        }
        if v == VQ || c.k == K::Linked || c.k == K::AddR {
            self.unknown(st, code, k, c);
            if c.f & SETS != 0 {
                st.no_flags();
            }
            return;
        }
        let w = rw(c.d);
        match c.k {
            K::AddI => self.op(st, k, c.d, v, Op::Add(c.imm as I, w)),
            K::AndI => {
                let m = if c.y == 1 {
                    c.imm as u64 as I
                } else {
                    c.imm as I
                };
                self.op(st, k, c.d, v, Op::And(m))
            }
            K::AndW => self.op(st, k, c.d, v, Op::W),
            K::Not => self.op(st, k, c.d, v, Op::Not(w)),
            K::Shift => {
                let s = c.x as I;
                let a = self.eval(st, v);
                let (lo, hi) = if c.y != 0 {
                    (0, pow2(c.y as i64) - 1)
                } else {
                    let top = shr(mask(w), s);
                    a.map_or((0, top), |a| (shr(a.lo, s), shr(a.hi, s).min(top)))
                };
                let bits = self.t.pattern(lo, hi);
                let con = self.t.mk(lo, hi, bits, &[]);
                let r = self.fresh(st, k, c.d);
                st.cons.set(r, con);
                self.put(st, c.d, val_s(r, 0))
            }
            K::Sxtw => {
                if self.eval(st, v).is_some_and(|a| a.hi <= 0x7fffffff) {
                    self.put(st, c.d, v)
                } else {
                    self.put_fresh(st, k, c.d);
                }
            }
            K::Cinc => {
                let vb = self.linked(st, k, c.b);
                let (a, b) = (self.eval(st, v), self.eval(st, vb));
                let r = self.fresh(st, k, c.d);
                if let (Some(a), Some(b)) = (a, b)
                    && b.hi < mask(w)
                {
                    let bits = self.t.image(b.bits, Op::Add(1, w));
                    let b1 = self.t.abs(b.lo + 1, b.hi + 1, bits);
                    let u = self.t.aunion(a, b1);
                    let con = self.t.abs_con(u);
                    st.cons.set(r, con);
                }
                self.put(st, c.d, val_s(r, 0))
            }
            K::Csel => {
                let vb = self.val(st, c.b);
                if v == vb {
                    return self.put(st, c.d, v);
                }
                if kind(v) == KIND_C && kind(vb) == KIND_C {
                    let (u, _) = self.t.set_or(hi31(v), hi31(vb));
                    if self.t.s(u).len() <= MAXC {
                        let (n, _) = self.t.set_or(lo31(v), lo31(vb));
                        return self.put(st, c.d, val_c(u, n));
                    }
                }
                let (a, b) = (self.eval(st, v), self.eval(st, vb));
                let r = self.fresh(st, k, c.d);
                if let (Some(a), Some(b)) = (a, b) {
                    let u = self.t.aunion(a, b);
                    let con = self.t.abs_con(u);
                    st.cons.set(r, con);
                }
                self.put(st, c.d, val_s(r, 0))
            }
            _ => unreachable!("every other kind is done above"),
        }
    }

    /// An instruction whose first operand is sp (prologue, epilogue, dynamic alloca)
    fn sp_dst(&mut self, st: &mut State, code: &Code, k: u32, c: &Ci) {
        let held = |st: &State| (!st.escaped).then(|| sp_off(st.regs[rn(c.a)])).flatten();
        match c.x {
            0 => return self.sp_shift(st, k, c.imm),
            1 => {
                if let Some(o) = held(st) {
                    return self.sp_shift(st, k, o + c.imm);
                }
            }
            2 => return,
            3 => {
                if let Some(o) = held(st) {
                    return self.sp_shift(st, k, o);
                }
            }
            _ => {}
        }
        self.sp_reset(st, k);
        self.unknown(st, code, k, c);
        if c.f & SETS != 0 {
            st.no_flags();
        }
    }

    /// `_mem`: loads and stores, tracking provably local fixed stack slots and rejecting aliases and overlaps
    fn mem(&mut self, st: &mut State, j: &Job, k: u32, c: &Ci, record: bool) {
        let code = j.code;
        let m = code.mems[c.t as usize];
        let is = |bit: u16| m.f & bit != 0;
        let base_is_sp = is(M_BASESP);
        let mut base_off = if base_is_sp {
            Some(0)
        } else if !st.escaped && is_x(m.base) {
            sp_off(st.regs[rn(m.base)])
        } else {
            None
        };
        let mut base_any = !st.escaped && is_x(m.base) && st.regs[rn(m.base)] == SPANY;
        if !st.escaped && is_x(m.index) && holds_sp(st.regs[rn(m.index)]) {
            self.escape(st, k);
            base_off = None;
            base_any = false;
        }
        let (post_imm, pre_wb) = (is(M_POST), is(M_PRE));
        if is(M_LOAD) {
            if is(M_TABLE) {
                return self.load(st, k, &m, record);
            }
            if is(M_WB) {
                if base_is_sp && pre_wb {
                    self.sp_shift(st, k, m.disp);
                    return self.unknown(st, code, k, c);
                }
                if base_is_sp && !post_imm {
                    self.sp_reset(st, k);
                    return self.unknown(st, code, k, c);
                }
                if !base_is_sp && (base_off.is_some() || base_any) {
                    self.escape(st, k);
                    return self.unknown(st, code, k, c);
                }
            }
            let mut reloaded = false;
            if !st.escaped
                && !is(M_HASIDX)
                && let Some(o) = base_off
            {
                let off = if post_imm { 0 } else { o + m.disp };
                if is(M_LDR) {
                    if let Some(sv) = Self::slot_get(st, off, rw(m.d1)) {
                        self.put(st, m.d1, sv);
                        reloaded = true;
                    }
                } else if is(M_LDP) {
                    let sz = (rw(m.d1) / 8) as i64;
                    let v1 = Self::slot_get(st, off, rw(m.d1));
                    let v2 = Self::slot_get(st, off + sz, rw(m.d2));
                    if v1.is_some() || v2.is_some() {
                        for (d, v) in [(m.d1, v1), (m.d2, v2)] {
                            let v = v.unwrap_or_else(|| val_s(self.fresh(st, k, d), 0));
                            self.put(st, d, v);
                        }
                        reloaded = true;
                    }
                }
            }
            if !reloaded {
                if is(M_BH) {
                    // An ordinary byte or halfword load zero-extends just like a table load
                    let con = self.t.mk(0, (1 << (8 * m.size as u32)) - 1, BFULL, &[]);
                    let r = self.fresh(st, k, m.d1);
                    st.cons.set(r, con);
                    self.put(st, m.d1, val_s(r, 0));
                } else {
                    self.unknown(st, code, k, c);
                }
            }
            if post_imm && base_is_sp {
                self.sp_shift(st, k, m.post);
            }
            if c.f & SETS != 0 {
                st.no_flags();
            }
            return;
        }
        // a store (or atomic RMW): any stack pointer stored to memory escapes the stack frame
        if !st.escaped && (is(M_DATASP) || m.data & sp_mask(&st.regs) != 0) {
            self.escape(st, k);
        }
        if !st.escaped && base_any {
            self.escape(st, k);
        }
        if is(M_WB) {
            if base_is_sp && pre_wb {
                self.sp_shift(st, k, m.disp);
            } else if base_is_sp && !post_imm {
                self.sp_reset(st, k);
            } else if !base_is_sp && base_off.is_some() {
                self.escape(st, k);
            }
        }
        if !st.escaped
            && let Some(o) = base_off
        {
            if is(M_HASIDX) || m.wsz == 0 {
                st.slots.clear();
            } else {
                let wsz = m.wsz as i64;
                let off = if base_is_sp && is(M_WB) {
                    0
                } else {
                    o + m.disp
                };
                Self::slot_kill(st, off, wsz);
                if is(M_STR) {
                    if let Some((sz, v)) = self.store_val(st, m.s0) {
                        Self::slot_put(st, off, sz, v);
                    }
                } else if is(M_STP) {
                    let sz = wsz / 2;
                    let first = self.store_val(st, m.s0);
                    let second = self.store_val(st, m.s1);
                    for (at, stored) in [(off, first), (off + sz, second)] {
                        if let Some((s, v)) = stored
                            && s == sz
                        {
                            Self::slot_put(st, at, sz, v);
                        }
                    }
                }
            }
        }
        if post_imm && base_is_sp {
            self.sp_shift(st, k, m.post);
        }
        self.unknown(st, code, k, c);
        if c.f & SETS != 0 {
            st.no_flags();
        }
    }

    /// An entry read from a table: its base and its index are recorded, and the register holds the entry
    fn load(&mut self, st: &mut State, k: u32, m: &Mem, record: bool) {
        if record {
            let bv = st.regs[rn(m.base)];
            let iv = self.val(st, m.index);
            let index = self.eval(st, iv).filter(|a| {
                if m.f & M_SXTW != 0 {
                    a.hi <= 0x7fffffff
                } else if m.f & M_SXTX != 0 {
                    a.hi <= M64 >> 1
                } else {
                    true
                }
            });
            let base = (kind(bv) == KIND_C).then(|| self.t.addresses(hi31(bv), lo31(bv)));
            // the table is read from the union of the records and the first one that is not known: once each is enough
            let recs = self.loads.entry(k).or_default();
            if !recs.contains(&(base, index)) {
                recs.push((base, index));
            }
        }
        let n = rn(m.d1) as u8;
        let root = self.root(st, RootData::E(k as i32, n, rw(m.d1) as u8), n);
        if m.f & M_SIGNED == 0 {
            let con = self.t.mk(0, (1 << (8 * m.size as u32)) - 1, BFULL, &[]);
            st.cons.set(root, con);
        }
        self.put(st, m.d1, val_s(root, 0))
    }

    /// `add xD, xA, xB, lsl #s` of a constant and a table's entry
    fn table_target(&mut self, st: &mut State, c: &Ci) -> bool {
        let (va, vb) = (st.regs[rn(c.a)], st.regs[rn(c.b)]);
        let entry = |a: &Roots, v: V| {
            if kind(v) == KIND_S
                && lo31(v) == 0
                && let RootData::E(k, ..) = a.v[hi31(v) as usize].data
            {
                Some(k as u32)
            } else {
                None
            }
        };
        let (load, cv, sh) = match (entry(&self.a, va), entry(&self.a, vb)) {
            (_, Some(l)) if kind(va) == KIND_C => (l, va, c.x as u32),
            (Some(l), _) if kind(vb) == KIND_C && c.x == 0 => (l, vb, 0),
            _ => return false,
        };
        let ad = self.t.addresses(hi31(cv), lo31(cv));
        let v = self.t.target(load, ad, sh);
        self.put(st, c.d, v);
        true
    }

    // -- the fixpoint --

    /// `_join_val`: what a register or a slot holds where `x` and `y` meet, and whether a root of this point was made
    /// for it
    fn join_val(&mut self, m: Meet, o: &mut Cons, x: V, y: V, key: Key) -> (V, bool) {
        let (a, b, k) = (m.a, m.b, m.k);
        // A constraint that says nothing is not kept (`tidy`), and need not be made, unless the root can be set again
        if x == y && !(m.escaped && holds_sp(x)) {
            if kind(x) == KIND_S {
                let r = hi31(x);
                if o.get(r).is_none() {
                    let (ca, cb) = (a.con(&self.a, r), b.con(&self.a, r));
                    let d = self.a.default_con(r);
                    let mut c = self.t.cunion(ca, cb);
                    if m.widen {
                        c = self.t.widen(ca, c, d);
                    }
                    if m.again || c != d {
                        o.push(r, c);
                    }
                }
            }
            return (x, false);
        }
        if !m.escaped && (holds_sp(x) || holds_sp(y)) {
            return (SPANY, false);
        }
        if kind(x) == KIND_C && kind(y) == KIND_C {
            let (u, subset) = self.t.set_or(hi31(x), hi31(y));
            if self.t.s(u).len() <= MAXC && !(m.widen && !subset) {
                let (n, _) = self.t.set_or(lo31(x), lo31(y));
                return (val_c(u, n), false);
            }
        }
        let data = |w: u8| match key {
            Key::Reg(i) => RootData::P(k, i, w),
            Key::Slot(off) => RootData::Ps(k, off, w),
        };
        if kind(x) == KIND_S && kind(y) == KIND_S && lo31(x) == lo31(y) {
            let (xr, yr) = (hi31(x), hi31(y));
            let root = match self.joining.pairs.iter().find(|(p, _)| *p == (xr, yr)) {
                Some((_, r)) => *r,
                None => {
                    let w = self.a.width(xr).max(self.a.width(yr));
                    let root = self.a.get(data(w as u8)).0;
                    self.joining.pairs.push(((xr, yr), root));
                    self.joining.phis.push(root);
                    let (ca, cb) = (a.con(&self.a, xr), b.con(&self.a, yr));
                    let d = self.a.default_con(root);
                    let mut c = self.t.cunion(ca, cb);
                    if m.widen && xr == root {
                        c = self.t.widen(ca, c, d);
                    }
                    if m.again || c != d {
                        o.set(root, c);
                    }
                    root
                }
            };
            return (val_s(root, lo31(x)), true);
        }
        let (ea, eb) = (self.eval(a, x), self.eval(b, y));
        // 32 bits wide when both values are: a copy into wN is then the same value
        let w = match (ea, eb) {
            (Some(p), Some(q)) if p.hi.max(q.hi) <= M32 => 32,
            _ => 64,
        };
        let root = self.a.get(data(w)).0;
        self.joining.phis.push(root);
        if let (Some(p), Some(q)) = (ea, eb) {
            let u = self.t.aunion(p, q);
            let mut c = self.t.abs_con(u);
            let d = self.a.default_con(root);
            if m.widen && x == val_s(root, 0) {
                c = self.t.widen(a.con(&self.a, root), c, d);
            }
            if m.again || c != d {
                o.set(root, c);
            }
        }
        (val_s(root, 0), true)
    }

    fn join(&mut self, a: &State, b: &State, k: i32, visits: u32) -> State {
        let widen = visits > WIDEN;
        let escaped = a.escaped || b.escaped;
        let mut frame = if escaped { 0 } else { a.frame.min(b.frame) };
        if widen && frame < a.frame {
            frame = 0;
        }
        let here = |v: V| kind(v) == KIND_S && self.a.v[hi31(v) as usize].point == k;
        let again = (0..31).any(|i| a.regs[i] == b.regs[i] && here(a.regs[i]))
            || a.slots
                .iter()
                .any(|s| here(s.v) && b.slot(s.off).is_some_and(|t| t.v == s.v));
        let m = Meet {
            a,
            b,
            k,
            widen,
            escaped,
            again,
        };
        self.joining.phis.clear();
        self.joining.pairs.clear();
        self.joining.slots.clear();
        let mut o = State::new([VQ; 31]);
        (o.escaped, o.frame) = (escaped, frame);
        let mut assigned = 0u32;
        for i in 0..31 {
            let (x, y) = (a.regs[i], b.regs[i]);
            // most registers are unchanged: constants, unknowns, table targets, and roots nothing is known of
            if x == y
                && !(escaped && holds_sp(x))
                && (kind(x) != KIND_S
                    || !again && a.cons.get(hi31(x)).is_none() && b.cons.get(hi31(x)).is_none())
            {
                o.regs[i] = x;
                continue;
            }
            let (v, made) = self.join_val(m, &mut o.cons, x, y, Key::Reg(i as u8));
            o.regs[i] = v;
            assigned |= (made as u32) << i;
        }
        if !escaped && !a.slots.is_empty() && !b.slots.is_empty() {
            for (i, s) in a.slots.iter().enumerate() {
                let other = match b.slots.get(i) {
                    Some(t) if t.off == s.off => Some(t),
                    _ => b.slot(s.off),
                };
                if let Some(t) = other
                    && t.sz == s.sz
                    && 0 <= s.off
                    && s.off + s.sz as i64 <= frame
                {
                    let (v, made) = self.join_val(m, &mut o.cons, s.v, t.v, Key::Slot(s.off));
                    o.slots.push(Slot {
                        off: s.off,
                        v,
                        sz: s.sz,
                    });
                    self.joining.slots.push(made);
                }
            }
        }
        // a register or a slot still holding a phi of this point from an earlier pass keeps it as a root of its own
        if again {
            for i in 0..31 {
                let v = o.regs[i];
                let r = hi31(v);
                if assigned >> i & 1 == 0 && kind(v) == KIND_S && self.joining.phis.contains(&r) {
                    let w = self.a.width(r) as u8;
                    let old = self.a.get(RootData::Xj(k, r, i as u8, w)).0;
                    o.regs[i] = val_s(old, lo31(v));
                    if let Some(c) = o.cons.get(r) {
                        o.cons.set(old, c);
                    }
                }
            }
            for i in 0..o.slots.len() {
                let Slot { off, v, .. } = o.slots[i];
                let r = hi31(v);
                if !self.joining.slots[i] && kind(v) == KIND_S && self.joining.phis.contains(&r) {
                    let w = self.a.width(r) as u8;
                    let old = self.a.get(RootData::Xsj(k, r, off, w)).0;
                    o.slots[i].v = val_s(old, lo31(v));
                    if let Some(c) = o.cons.get(r) {
                        o.cons.set(old, c);
                    }
                }
            }
        }
        if (a.fv, a.fg, a.fr) == (b.fv, b.fg, b.fr)
            && !(kind(a.fv) == KIND_S && self.joining.phis.contains(&hi31(a.fv)))
        {
            (o.fv, o.fg, o.fr) = (a.fv, a.fg, a.fr);
        }
        o.tidy(&self.a);
        o
    }

    /// Whether joining `st` into `old` is sure to change nothing: they are the same, every constraint is of a root a
    /// register or a slot holds (the join forgets the one only the flags hold) and is what its union with itself gives,
    /// and no stack pointer is left in an escaped state
    fn settled(&mut self, old: &State, st: &State) -> bool {
        if !st.same_key(old)
            || (st.escaped && sp_mask(&st.regs) != 0)
            || st
                .slots
                .iter()
                .any(|s| s.off < 0 || s.off + s.sz as i64 > st.frame)
        {
            return false;
        }
        let mut x = 0;
        for &(r, c) in st.cons.all() {
            if !st.held(r) || self.t.cunion(c, c) != c {
                return false;
            }
            x |= self.a.v[r as usize].x;
        }
        !unordered(x)
    }

    /// `st` reaches the point `dest`
    fn flow(&mut self, j: &Job, r: &mut Run, dest: u32, mut st: State) -> R<()> {
        st.tidy(&self.a);
        let i = j.number[dest as usize] as usize;
        let Some(mut old) = r.states[i].take() else {
            r.states[i] = Some(Box::new(st));
            r.order.push((dest, r.turn, false));
            r.visits[i] = 1;
            r.work.push(dest);
            return Ok(());
        };
        r.visits[i] += 1;
        if !self.settled(&old, &st) {
            let new = self.join(&old, &st, dest as i32, r.visits[i]);
            // `new.key() != old.key()`: new's key is made first, then old's (either sort may raise)
            new.key_check(&self.a, &self.t)?;
            old.key_check(&self.a, &self.t)?;
            if !new.same_key(&old) {
                *old = new;
                r.work.push(dest);
            }
        }
        r.states[i] = Some(old);
        Ok(())
    }

    /// Whether the walk goes from instruction `k - 1` straight on to `k`
    fn straight(j: &Job, states: &[Option<Box<State>>], k: usize) -> bool {
        !j.leaders.has(k) && (j.number[k] == NONE || states[j.number[k] as usize].is_none())
    }

    /// The fixpoint from the seeds and, once the paths they start are done, from the landing pads
    fn fixpoint(&mut self, j: &Job, r: &mut Run) -> R<()> {
        // {pad: (the join of the states after its calls so far, how many calls were looked at)}
        let mut lands: Vec<(Option<State>, usize)> = vec![(None, 0); j.landing.len()];
        let mut calls: Vec<(i64, State)> = Vec::new();
        let (mut done, mut total) = (0usize, 0u64);
        // the seeds not yet popped from the bottom of the stack
        let mut below = r.work.len();
        loop {
            while let Some(k0) = r.work.pop() {
                if r.work.len() < below {
                    below = r.work.len();
                    r.turn = below as u32;
                }
                let mut k = k0 as usize;
                let mut st = State::clone(r.states[j.number[k] as usize].as_ref().unwrap());
                loop {
                    total += 1;
                    r.steps[r.turn as usize] += 1;
                    if j.number[k] != NONE {
                        r.reached[j.number[k] as usize] = true;
                    }
                    if total > j.limit {
                        return Err(Stop::Unsupported("no fixpoint".into()));
                    }
                    let c = &j.code.ci[k];
                    match c.k {
                        K::End => break,
                        K::Bad => {
                            return Err(Stop::Unsupported(format!(
                                "{} at {:#x}",
                                j.code.mnemonic(k as u32),
                                j.code.addr(k as u32)
                            )));
                        }
                        K::B => {
                            if c.t != NONE {
                                self.flow(j, r, c.t, st)?;
                            }
                            break;
                        }
                        K::Br => {
                            if let Some((ts, _)) = j.edges.get(&(k as u32)) {
                                for &t in ts {
                                    self.flow(j, r, t, st.clone())?;
                                }
                            }
                            break;
                        }
                        K::BCond | K::Cbz | K::Cbnz | K::Tbz | K::Tbnz => {
                            let mut taken = None;
                            if c.t != NONE {
                                let mut s2 = st.clone();
                                if self.edge(&mut s2, j.code, c, true) {
                                    taken = Some(s2);
                                }
                            }
                            let falls = c.nxt() && self.edge(&mut st, j.code, c, false);
                            if falls && taken.is_none() && Self::straight(j, &r.states, k + 1) {
                                k += 1;
                                continue;
                            }
                            if let Some(s2) = taken {
                                self.flow(j, r, c.t, s2)?;
                            }
                            if falls {
                                self.flow(j, r, k as u32 + 1, st)?;
                            }
                            break;
                        }
                        K::Call | K::Svc => {
                            self.now = (r.turn, r.steps[r.turn as usize]);
                            let noret = c.x == 1 && self.noreturn(j, c.imm);
                            // the state after a call that never returns is only read by the landing pads
                            if !noret || !j.landing.is_empty() {
                                self.clobber(&mut st, j, k as u32, c);
                                if c.k == K::Call && !j.landing.is_empty() {
                                    calls.push((j.code.addr(k as u32), st.clone()));
                                }
                            }
                            if noret {
                                // it ends the block: what follows is another function's entry, padding, or dead code
                                self.noret.push(k as u32);
                                break;
                            }
                        }
                        _ => self.data(&mut st, j, k as u32, c, true),
                    }
                    if !c.nxt() {
                        break;
                    }
                    k += 1;
                    if !Self::straight(j, &r.states, k) {
                        self.flow(j, r, k as u32, st)?;
                        break;
                    }
                }
            }
            if done == calls.len() {
                return Ok(());
            }
            done = calls.len();
            for ((k, ranges), (land, seen)) in j.landing.iter().zip(&mut lands) {
                for (at, c) in &calls[*seen..] {
                    if ranges.iter().any(|&(lo, hi)| lo <= *at && at < &hi) {
                        *land = Some(match land {
                            None => c.clone(),
                            Some(l) => self.join(l, c, -1, 1),
                        });
                    }
                }
                *seen = calls.len();
                let Some(land) = land else { continue };
                let mut land = land.clone();
                land.tidy(&self.a);
                let i = j.number[*k as usize] as usize;
                match r.states[i].take() {
                    None => {
                        r.states[i] = Some(Box::new(land));
                        r.order.push((*k, r.turn, false));
                    }
                    Some(old) => {
                        let new = self.join(&old, &land, *k as i32, r.visits[i] + 1);
                        new.key_check(&self.a, &self.t)?;
                        old.key_check(&self.a, &self.t)?;
                        if new.same_key(&old) {
                            r.states[i] = Some(old);
                            continue;
                        }
                        r.states[i] = Some(Box::new(new));
                    }
                }
                r.visits[i] += 1;
                r.work.push(*k);
            }
            if r.work.is_empty() {
                return Ok(());
            }
        }
    }

    /// Run one part to its fixpoint and read its tables
    fn run(&mut self, j: &Job, seeds: &[u32], points: &[u32]) -> Answer {
        self.t.trim();
        self.a.begin();
        self.loads.clear();
        self.said.clear();
        self.asked.clear();
        self.noret.clear();
        self.none = self.t.set(vec![]);
        self.zero = if j.consts {
            let s = self.t.one(0);
            val_c(s, s)
        } else {
            val_s(self.a.get(RootData::Z).0, 0)
        };
        let n = points.len();
        let mut r = Run {
            states: (0..n).map(|_| None).collect(),
            visits: vec![0; n],
            reached: vec![false; n],
            order: Vec::new(),
            work: seeds.to_vec(),
            turn: 0,
            steps: vec![0; seeds.len()],
        };
        for (i, &k) in seeds.iter().enumerate() {
            let regs =
                std::array::from_fn(|n| val_s(self.a.get(RootData::Seed(k as i32, n as u8)).0, 0));
            let p = j.number[k as usize] as usize;
            r.states[p] = Some(Box::new(State::new(regs)));
            r.visits[p] = 1;
            r.order.push((k, i as u32, true));
        }
        let stop = self.fixpoint(j, &mut r).err().map(|e| (r.turn, e));
        let tables = if stop.is_none() {
            self.now = (NONE, 0);
            self.read(j, &r)
        } else {
            Vec::new()
        };
        Answer {
            tables,
            stop,
            steps: r.steps,
            unreached: points
                .iter()
                .zip(&r.reached)
                .filter(|(_, r)| !**r)
                .map(|(&k, _)| k)
                .collect(),
            noret: std::mem::take(&mut self.noret),
            asked: std::mem::take(&mut self.asked),
        }
    }

    /// The br a walk from `k` ends at, with its value; None when it ends elsewhere
    fn walk(&mut self, j: &Job, states: &[Option<Box<State>>], k0: u32) -> Option<(u32, V)> {
        // most blocks hold no br: find it before running anything
        let mut k = k0 as usize;
        while j.code.ci[k].k != K::Br {
            if matches!(j.code.ci[k].k, K::End | K::B | K::Bad)
                || !j.code.ci[k].nxt()
                || !Self::straight(j, states, k + 1)
            {
                return None;
            }
            k += 1;
        }
        let br = k;
        let mut st = State::clone(states[j.number[k0 as usize] as usize].as_ref().unwrap());
        for k in k0 as usize..br {
            let c = &j.code.ci[k];
            match c.k {
                K::BCond | K::Cbz | K::Cbnz | K::Tbz | K::Tbnz => {
                    if c.t != NONE && self.edge(&mut st.clone(), j.code, c, true)
                        || !self.edge(&mut st, j.code, c, false)
                    {
                        return None;
                    }
                }
                K::Call | K::Svc => {
                    if c.x == 1 && self.noreturn(j, c.imm) {
                        return None;
                    }
                    self.clobber(&mut st, j, k as u32, c)
                }
                _ => self.data(&mut st, j, k as u32, c, false),
            }
        }
        let a = j.code.ci[br].a;
        Some((br as u32, if is_x(a) { st.regs[rn(a)] } else { VQ }))
    }

    /// Each br's value, from a last walk of its block from its fixpoint state, and the tables they read
    fn read(&mut self, j: &Job, r: &Run) -> Vec<Table> {
        let mut values: Vec<(u32, u32, bool, Vec<V>)> = Vec::new();
        for &(k0, seed, own) in &r.order {
            let Some((k, v)) = self.walk(j, &r.states, k0) else {
                continue;
            };
            match values.iter_mut().find(|e| e.0 == k) {
                Some(e) => e.3.push(v),
                None => values.push((k, seed, own, vec![v])),
            }
        }
        values
            .into_iter()
            .map(|(br, seed, own, vs)| {
                let (targets, spread) = self.table_of(j, &vs);
                Table {
                    br,
                    seed,
                    own,
                    targets,
                    spread,
                }
            })
            .collect()
    }

    /// The table the values of a br read: its targets, or why it has none and the pads it may still land on
    fn table_of(&self, j: &Job, vs: &[V]) -> (Result<Vec<u32>, String>, Option<Vec<u32>>) {
        let tables = vs.iter().filter(|v| kind(**v) == KIND_T).count();
        if tables != vs.len() {
            let why = if tables > 0 {
                "a table target joined with another value"
            } else {
                "not a table"
            };
            return (Err(why.into()), None);
        }
        let ts: Vec<(u32, SetId, u32)> = vs
            .iter()
            .map(|&v| self.t.targets[lo31(v) as usize])
            .collect();
        let (kl, _, sh) = ts[0];
        if ts.iter().any(|t| (t.0, t.2) != (kl, sh)) {
            return (Err("more than one table load reaches the br".into()), None);
        }
        let mut cs: Vec<I> = ts.iter().flat_map(|t| self.t.s(t.1)).copied().collect();
        cs.sort_unstable();
        cs.dedup();
        let recs = self.loads.get(&kl).map_or(&[][..], |v| v);
        let load = &j.code.mems[j.code.ci[kl as usize].t as usize];
        let why = match self.table(j, load, &cs, sh, recs) {
            Ok(t) => return (Ok(t), None),
            Err(why) => why,
        };
        let (size, sgn) = (load.size, load.f & M_SIGNED != 0);
        let mut spread = None;
        if size <= 2 && !sgn && sh == 2 && cs.len() == 1 {
            // an unproved byte or halfword table still lands only on its pads
            let c = cs[0];
            let last = j.code.addr(j.code.ci.len() as u32 - 1) as I;
            let lim = (1i128 << (8 * size as u32)).min((last + 4 - c).div_euclid(4) + 1);
            spread = Some(
                (0..lim)
                    .filter_map(|e| i64::try_from(c + 4 * e).ok())
                    .filter_map(|t| j.code.index(t))
                    .collect(),
            );
        }
        (Err(why), spread)
    }

    fn table(
        &self,
        j: &Job,
        load: &Mem,
        cs: &[I],
        sh: u32,
        recs: &[Rec],
    ) -> Result<Vec<u32>, String> {
        if recs.is_empty() {
            return Err("the table load is not reached".into());
        }
        let (size, sgn) = (load.size, load.f & M_SIGNED != 0);
        let mut bases: Vec<I> = Vec::new();
        // the union of the records' bounds
        let mut idx = Abs {
            lo: 1,
            hi: 0,
            bits: BZERO,
        };
        let mut words = [0u64; 64];
        for (b, a) in recs {
            let Some(b) = b else {
                return Err("the table base is not a constant".into());
            };
            let Some(a) = a else {
                return Err("the index is not bounded".into());
            };
            bases.extend(self.t.s(*b));
            if idx.empty() {
                idx = *a;
                words = self.t.words[a.bits as usize];
            } else if !a.empty() {
                (idx.lo, idx.hi) = (idx.lo.min(a.lo), idx.hi.max(a.hi));
                for (w, x) in words.iter_mut().zip(&self.t.words[a.bits as usize]) {
                    *w |= x;
                }
            }
        }
        if idx.empty() {
            return Err("no index reaches the load".into());
        }
        let n = idx.hi + 1;
        if n > MAXN {
            return Err(format!("the index reaches {}", py_hex(idx.hi)));
        }
        let size_i = size as I;
        bases.sort_unstable();
        bases.dedup();
        bases.retain(|&b| 0 <= b && b + size_i * n <= j.img.len() as I);
        if bases.len() != 1 || cs.len() != 1 {
            return Err(format!(
                "{} table bases and {} target bases",
                bases.len(),
                cs.len()
            ));
        }
        let (tb, c) = (bases[0], cs[0]);
        let entry = |i: I| -> Option<u32> {
            // the indexes of the second try start at the lowest one, which may be under 0: before the table, or before the image
            let o = usize::try_from(tb + size_i * i).ok()?;
            let v: I = match (size, sgn) {
                (4, _) => i32::from_le_bytes(j.img[o..o + 4].try_into().unwrap()) as I,
                (1, false) => j.img[o] as I,
                (1, true) => j.img[o] as i8 as I,
                (2, false) => u16::from_le_bytes(j.img[o..o + 2].try_into().unwrap()) as I,
                _ => i16::from_le_bytes(j.img[o..o + 2].try_into().unwrap()) as I,
            };
            i64::try_from(c + (v << sh))
                .ok()
                .and_then(|t| j.code.index(t))
        };
        if let Some(targets) = (0..n).map(entry).collect() {
            return Ok(targets);
        }
        // the entries of the indexes no path gives may be anything
        if idx.hi - idx.lo < ENUM
            && let Some(targets) = (idx.lo..=idx.hi)
                .filter(|v| words[(v & LOW) as usize >> 6] >> (v & 63) & 1 != 0)
                .map(entry)
                .collect()
        {
            return Ok(targets);
        }
        Err("a target is not an instruction of the function".into())
    }
}

// ---- a function: all its parts, round after round ----

type Found = Vec<(i64, Vec<i64>)>;
type Failed = Vec<(i64, String)>;
/// {br's instruction: targets} of a round
type Targets = BTreeMap<u32, Vec<u32>>;

fn dict_set<V>(d: &mut Vec<(i64, V)>, k: i64, v: V) {
    if let Some(e) = d.iter_mut().find(|(x, _)| *x == k) {
        e.1 = v;
    } else {
        d.push((k, v));
    }
}

/// Add targets to a br's; true when that changes the map
fn add_targets(to: &mut Targets, br: u32, ts: &[u32]) -> bool {
    let known = to.contains_key(&br);
    let l = to.entry(br).or_default();
    let n = l.len();
    l.extend_from_slice(ts);
    l.sort_unstable();
    l.dedup();
    !known || l.len() != n
}

/// Work given to one thread at a time, and between two looks at the count of steps, in instructions (small in the tests,
/// whose functions are)
const SHARE: usize = if cfg!(test) { 64 } else { 4096 };
const BATCH: usize = if cfg!(test) { 512 } else { 1 << 19 };

/// A part to run and what its answer is kept under
type Todo = (usize, Box<[u32]>);

/// The control flow of a function under one of the two readings
struct Func<'a> {
    code: &'a Code,
    img: &'a [u8],
    consts: bool,
    landing: &'a Pads,
    /// `STEPS`
    limit: u64,
    callees: &'a Callees,
    in_order: Option<&'a Mutex<FxMap<i64, bool>>>,
    workers: &'a Mutex<Vec<Worker>>,
    /// {what a part's run reads that can change from a round to another: its answer}
    known: FxMap<Box<[u32]>, Arc<Answer>>,
}

impl Func<'_> {
    /// Everything the run of a part depends on besides the code: its seeds in their order, its br's targets, and the
    /// leaders among its points that no direct branch makes
    fn key(&self, s: &Shape, p: usize, leaders: &BitSet, edges: &Edges) -> Box<[u32]> {
        let part = &s.parts[p];
        let mut key = Vec::with_capacity(part.seeds.len() + 2 * s.brs[p].len() + 2);
        key.push(part.seeds.len() as u32);
        key.extend_from_slice(&part.seeds);
        key.push(s.brs[p].len() as u32);
        for br in &s.brs[p] {
            key.push(*br);
            key.push(edges.get(br).map_or(0, |e| e.1));
        }
        let from = key.len();
        key.extend(s.points[part.points.clone()].iter().filter(|&&q| {
            let q = q as usize;
            leaders.has(q) && !self.code.direct.has(q)
        }));
        key[from..].sort_unstable();
        key.into()
    }

    /// What the new answers took for granted about callees, in the order the single stack would have asked: the last
    /// seed's turn first. `cut`: the turn that stopped the analysis, and how many of its steps were run
    fn note(s: &Shape, fresh: &[(usize, Arc<Answer>)], cut: Option<(u32, u64)>, asked: &mut Asked) {
        let mut all: Vec<Question> = Vec::new();
        for (p, a) in fresh {
            for &(turn, step, target, used) in &a.asked {
                if turn == NONE {
                    asked.unordered = true;
                    continue;
                }
                all.push((s.parts[*p].places[turn as usize], step, target, used));
            }
        }
        all.sort_unstable_by_key(|q| (std::cmp::Reverse(q.0), q.1));
        for (place, step, target, used) in all {
            if let Some((at, steps)) = cut
                && (place < at || place == at && step as u64 > steps)
            {
                continue;
            }
            if asked.seen.insert(target) {
                asked.list.push((target, used));
            }
        }
    }

    /// The answer of every part of the round, or the exception the Python's single run would have ended with
    fn answers(
        &mut self,
        s: &Shape,
        leaders: &BitSet,
        edges: &Edges,
        asked: &mut Asked,
    ) -> Result<Vec<Arc<Answer>>, Stop> {
        let mut out: Vec<Option<Arc<Answer>>> = Vec::with_capacity(s.parts.len());
        let mut todo: Vec<Todo> = Vec::new();
        for p in 0..s.parts.len() {
            let key = self.key(s, p, leaders, edges);
            let known = self.known.get(&key).cloned();
            if known.is_none() {
                todo.push((p, key));
            }
            out.push(known);
        }
        // the last seed is the first the stack gives back: in that order, so that a function whose steps run out is left
        // as soon as the parts that use them up are done
        todo.sort_by_key(|(p, _)| std::cmp::Reverse(*s.parts[*p].places.last().unwrap()));
        let job = Job {
            code: self.code,
            img: self.img,
            consts: self.consts,
            leaders,
            edges,
            number: &s.number,
            landing: self.landing,
            limit: self.limit,
            callees: self.callees,
            in_order: self.in_order,
        };
        let run = |share: &[Todo]| -> Vec<Answer> {
            let mut w = self
                .workers
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(Worker::new);
            let r = share
                .iter()
                .map(|(p, _)| {
                    let part = &s.parts[*p];
                    w.run(&job, &part.seeds, &s.points[part.points.clone()])
                })
                .collect();
            self.workers.lock().unwrap().push(w);
            r
        };
        let mut turn = (s.of_seed.len(), 0u64);
        let mut fresh: Vec<(usize, Arc<Answer>)> = Vec::new();
        let mut from = 0;
        let mut settled = Ok(());
        while from < todo.len() && settled.is_ok() {
            // the shares of this batch
            let mut shares: Vec<&[Todo]> = Vec::new();
            let (mut at, mut batch) = (from, 0);
            while at < todo.len() && batch < BATCH {
                let (start, mut share) = (at, 0);
                while at < todo.len() && share < SHARE {
                    share += s.parts[todo[at].0].size;
                    at += 1;
                }
                batch += share;
                shares.push(&todo[start..at]);
            }
            #[cfg(test)]
            tests::RUNS.with(|r| r.set(r.get() + at - from));
            let done: Vec<Vec<Answer>> = if shares.len() == 1 || rayon::current_num_threads() < 2 {
                shares.into_iter().map(run).collect()
            } else {
                shares.into_par_iter().with_max_len(1).map(run).collect()
            };
            for (a, (p, _)) in done.into_iter().flatten().zip(&todo[from..at]) {
                let a = Arc::new(a);
                fresh.push((*p, a.clone()));
                out[*p] = Some(a);
            }
            from = at;
            settled = Self::settle(s, &out, self.limit, &mut turn);
        }
        if settled.is_ok() {
            settled = Self::settle(s, &out, self.limit, &mut turn);
        }
        let cut = settled.as_ref().err().map(|e| (e.1, e.2));
        Self::note(s, &fresh, cut, asked);
        settled.map_err(|e| e.0)?;
        let fresh: FxMap<usize, Arc<Answer>> = fresh.into_iter().collect();
        for (p, key) in todo {
            self.known.insert(key, fresh[&p].clone());
        }
        Ok(out
            .into_iter()
            .map(|a| a.expect("every part has run"))
            .collect())
    }

    /// Count the steps in the order of the Python's single stack, whose seeds have their turns from the last to the
    /// first, as far as the answers go: the first step past `limit`, or the first that stopped its part, ends the solve,
    /// with the seed's place and how many steps of its turn were run. `turn`: the seeds whose turn is still to be
    /// counted, and the steps before them
    fn settle(
        s: &Shape,
        answers: &[Option<Arc<Answer>>],
        limit: u64,
        turn: &mut (usize, u64),
    ) -> Result<(), (Stop, u32, u64)> {
        while turn.0 > 0 {
            let (part, seed) = s.of_seed[turn.0 - 1];
            let Some(a) = &answers[part as usize] else {
                return Ok(());
            };
            turn.0 -= 1;
            let place = turn.0 as u32;
            let before = turn.1;
            turn.1 += a.steps[seed as usize] as u64;
            if turn.1 > limit {
                return Err((
                    Stop::Unsupported("no fixpoint".into()),
                    place,
                    limit - before,
                ));
            }
            if let Some((at, stop)) = &a.stop
                && *at == seed
            {
                return Err((stop.clone(), place, u64::MAX));
            }
        }
        Ok(())
    }

    fn solve(
        &mut self,
        seeds: &PySet,
        fixed: &Targets,
        unwound: bool,
        lists: &mut Lists,
        asked: &mut Asked,
    ) -> R<(Found, Failed, Targets)> {
        let code = self.code;
        let mut seeds = seeds.clone();
        let mut targets = fixed.clone();
        // `self.noret`: the calls that never return met in any round
        let mut noret = BitSet::new(code.ci.len());
        for _ in 0..OUTER {
            let mut leaders = code.direct.clone();
            let order: Vec<u32> = seeds.iter().map(|k| k as u32).collect();
            for &k in &order {
                leaders.set(k as usize);
            }
            for &(k, _) in self.landing {
                leaders.set(k as usize);
            }
            let mut edges = Edges::default();
            for (br, ts) in &targets {
                for &t in ts {
                    leaders.set(t as usize);
                }
                if !ts.is_empty() {
                    let n = lists.len() as u32 + 1;
                    let id = *lists.entry(ts.clone()).or_insert(n);
                    edges.insert(*br, (ts.clone(), id));
                }
            }
            let mut shape = code.partition(
                &order,
                &leaders,
                &edges,
                self.landing,
                self.in_order.is_some(),
            );
            let answers = self.answers(&shape, &leaders, &edges, asked)?;
            let mut changed = false;
            for a in &answers {
                for &k in &a.noret {
                    noret.set(k as usize);
                }
            }
            for t in answers.iter().flat_map(|a| &a.tables) {
                if let Ok(ts) = &t.targets {
                    changed |= add_targets(&mut targets, t.br, ts);
                } else if let Some(ts) = &t.spread {
                    changed |= add_targets(&mut targets, t.br, ts);
                }
            }
            if changed {
                continue;
            }
            if !unwound {
                // unreached code after a terminator and padding: a function's start (text without unwind entries)
                for &k in answers.iter().flat_map(|a| &a.unreached) {
                    code.unmark(&mut shape.marked, &leaders, k);
                }
                for &k in answers.iter().flat_map(|a| &a.noret) {
                    let next = k as usize + 1;
                    if code.ci[k as usize].nxt() && !code.is_point(&leaders, next) {
                        code.unmark(&mut shape.marked, &leaders, next as u32);
                    }
                }
                let mut starts = PySet::new();
                for &(k, call) in &code.starts {
                    if (call == NONE || noret.has(call as usize)) && !shape.marked.has(k as usize) {
                        starts.add(k as u64);
                    }
                }
                let more = starts.sub(&seeds);
                if !more.is_empty() {
                    seeds.merge(&more);
                    continue;
                }
            }
            // in the order the single run would have met the br: the seeds' own blocks, then turn after turn
            let mut tables: Vec<((u32, u32), &Table)> = Vec::new();
            for (a, p) in answers.iter().zip(&shape.parts) {
                tables.extend(a.tables.iter().map(|t| {
                    let place = p.places[t.seed as usize];
                    let key = if t.own {
                        (0, place)
                    } else {
                        (1, u32::MAX - place)
                    };
                    (key, t)
                }));
            }
            tables.sort_by_key(|(key, _)| *key);
            let (mut found, mut failed) = (Found::new(), Failed::new());
            for (_, t) in tables {
                let a = code.addr(t.br);
                match &t.targets {
                    Ok(ts) => found.push((a, ts.iter().map(|&t| code.addr(t)).collect())),
                    Err(why) => failed.push((a, why.clone())),
                }
            }
            return Ok((found, failed, targets));
        }
        Ok((
            vec![],
            code.brs()
                .map(|k| (code.addr(k), "tables kept changing".to_string()))
                .collect(),
            targets,
        ))
    }
}

impl Code {
    fn brs(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.ci.len() as u32).filter(|&k| self.ci[k as usize].k == K::Br)
    }
}

fn pow2(e: i64) -> I {
    if (0..127).contains(&e) { 1 << e } else { 0 }
}

fn shr(v: I, s: I) -> I {
    if s >= 127 {
        if v < 0 { -1 } else { 0 }
    } else if s < 0 {
        v
    } else {
        v >> s
    }
}

/// Python's `f'{v:#x}'`
fn py_hex(v: I) -> String {
    if v < 0 {
        format!("-{:#x}", -v)
    } else {
        format!("{v:#x}")
    }
}

/// What [`solve`] proves for one function: {br address: targets} in the Python dict's order, {br address: reason}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Solved {
    pub found: Vec<(i64, Vec<i64>)>,
    pub failed: Vec<(i64, String)>,
}

impl Solved {
    pub fn targets(&self, at: i64) -> Option<&Vec<i64>> {
        self.found.iter().find(|(a, _)| *a == at).map(|(_, t)| t)
    }
    pub fn why(&self, at: i64) -> Option<&str> {
        self.failed
            .iter()
            .find(|(a, _)| *a == at)
            .map(|(_, w)| w.as_str())
    }
}

/// `jump_solver.solve`: {br address: targets} and {br address: reason} for the function `insl` (decoded with details).
/// callees: the module's, the same from one function to the next, asked in the order the functions are solved; entries:
/// direct branches into it from elsewhere; outside: targets in it of tables elsewhere (both as the Python's sets, whose
/// order counts); landing: [(landing pad, [(start, end) of the calls it catches])] in address order; unwound: false for
/// text without unwind entries. `Err` is an exception of the Python that stops the module.
pub fn solve(
    callees: &mut Callees,
    insl: &[Ins],
    img: &[u8],
    entries: &PySet,
    outside: &PySet,
    landing: &[(i64, Vec<(i64, i64)>)],
    unwound: bool,
) -> Result<Solved, String> {
    let ahead = solve_ahead(callees, insl, img, entries, outside, landing, unwound);
    match callees.commit(img, ahead) {
        Some(r) => r,
        None => callees.solve_in_order(insl, img, entries, outside, landing, unwound),
    }
}

/// [`solve`] before the function's turn, beside others: [`Callees::commit`] then says whether its answer stands
pub fn solve_ahead(
    callees: &Callees,
    insl: &[Ins],
    img: &[u8],
    entries: &PySet,
    outside: &PySet,
    landing: &[(i64, Vec<(i64, i64)>)],
    unwound: bool,
) -> Pending {
    run_solve(
        callees, None, insl, img, entries, outside, landing, unwound, STEPS,
    )
}

/// The two readings, round after round, giving up after `limit` steps of one fixpoint
#[allow(clippy::too_many_arguments)]
fn run_solve(
    callees: &Callees,
    in_order: Option<&Mutex<FxMap<i64, bool>>>,
    insl: &[Ins],
    img: &[u8],
    entries: &PySet,
    outside: &PySet,
    landing: &[(i64, Vec<(i64, i64)>)],
    unwound: bool,
    limit: u64,
) -> Pending {
    let mut asked = Asked::default();
    if insl.is_empty() {
        return Pending {
            solved: Ok(Solved::default()),
            asked,
        };
    }
    let code = Code::new(insl);
    let landing: Pads = landing
        .iter()
        .filter_map(|(a, r)| code.index(*a).map(|k| (k, r.clone())))
        .collect();
    let mut calls = PySet::new();
    for &t in &code.bls {
        calls.add(t as u64);
    }
    let mut zero = PySet::new();
    zero.add(0);
    let named = entries.copy().or(&outside.copy());
    let mut third = PySet::new();
    for a in named.iter() {
        if let Some(i) = code.index(a as i64) {
            third.add(i as u64);
        }
    }
    let seeds = zero.or(&calls).or(&third);
    let workers = Mutex::new(Vec::new());
    let func = |consts| Func {
        code: &code,
        img,
        consts,
        landing: &landing,
        limit,
        callees,
        in_order,
        workers: &workers,
        known: FxMap::default(),
    };
    // the two readings, the second with the numbers the code writes unknown
    let (mut full, mut guard) = (func(true), func(false));
    let mut lists = Lists::default();
    let mut edges = Targets::new();
    let (mut found, mut failed, mut guarded) = (Found::new(), Failed::new(), Found::new());
    for _ in 0..OUTER {
        let mut round = || -> R<_> {
            let (fo, fa, used) = full.solve(&seeds, &edges, unwound, &mut lists, &mut asked)?;
            let (gu, ..) = guard.solve(&seeds, &used, unwound, &mut lists, &mut asked)?;
            Ok((fo, fa, used, gu))
        };
        let mut used;
        (found, failed, used, guarded) = match round() {
            Ok(r) => r,
            Err(Stop::Unsupported(e)) => {
                return Pending {
                    solved: Ok(Solved {
                        found: vec![],
                        failed: code.brs().map(|k| (code.addr(k), e.clone())).collect(),
                    }),
                    asked,
                };
            }
            Err(Stop::Fatal(e)) => {
                return Pending {
                    solved: Err(e),
                    asked,
                };
            }
        };
        let mut changed = false;
        for (a, ts) in &guarded {
            let ts: Vec<u32> = ts.iter().filter_map(|&t| code.index(t)).collect();
            changed |= add_targets(&mut used, code.index(*a).unwrap(), &ts);
        }
        if !changed {
            break;
        }
        edges = used;
    }
    let x18 = PySet::from_iter_ordered(
        code.brs()
            .filter(|&k| code.ci[k as usize].a == 18)
            .map(|k| code.addr(k) as u64),
    );
    for a in x18.iter() {
        let a = a as i64;
        if let Some((_, t)) = guarded.iter().find(|(x, _)| *x == a) {
            dict_set(&mut found, a, t.clone());
            failed.retain(|(x, _)| *x != a);
        }
    }
    Pending {
        solved: Ok(Solved { found, failed }),
        asked,
    }
}

#[cfg(test)]
mod tests;
