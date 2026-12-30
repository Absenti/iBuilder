//! `jump_solver.py`'s `CalleeAnalyzer`, line for line, with the helpers of the Python it reads instructions with: what a
//! direct `bl` does with the stack pointers it receives (`summarize`), and whether it ever comes back (`noreturn`).
//! The solver and its witness both use this one port: each answer is bounded by the `CALLEE_*` caps and kept per target,
//! so there is nothing to make faster, and two copies would be two places to keep in step with the Python. The
//! comparisons with the Python check it.
//!
//! `summarize` is a function of its arguments alone. `noreturn` is not: it reads and fills the Python's `_noret` cache,
//! and near the caps its answer can depend on what was asked before. The cache is therefore the caller's ([`Noret`]).

use ibuilder_a64::cs::{self, GRP_CALL, GRP_INT, GRP_JUMP, GRP_RET, Ins, OP_IMM, OP_MEM, OP_REG};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

const CALLEE_INSNS: usize = 512;
const CALLEE_STEPS: i64 = 4096;
const CALLEE_DEPTH: u32 = 3;
const CALLEE_SLOTS: usize = 64;
const CALLEE_WRITES: usize = 64;

/// Capstone's ARM64_SFT_LSL
const SFT_LSL: u8 = 1;

// ---- registers and operands ----

/// A general-purpose register operand in a byte: the number, bit 5 set for a wN; `ZR` for xzr / wzr, `NOREG` for none
pub(crate) type Reg = u8;
pub(crate) const W32: u8 = 0x20;
pub(crate) const ZR: Reg = 31;
pub(crate) const NOREG: Reg = 0xff;
pub(crate) fn rn(r: Reg) -> usize {
    (r & 31) as usize
}
pub(crate) fn rw(r: Reg) -> u32 {
    if r & W32 != 0 { 32 } else { 64 }
}
/// a register, not the zero register nor none
pub(crate) fn is_x(r: Reg) -> bool {
    r != ZR && r != NOREG
}

fn reg_of_name(n: &str) -> Reg {
    match n {
        "xzr" | "wzr" => return ZR,
        "lr" => return 30,
        "fp" => return 29,
        _ => {}
    }
    let b = n.as_bytes();
    if b.len() >= 2 && (b[0] == b'x' || b[0] == b'w') && b[1..].iter().all(|c| c.is_ascii_digit()) {
        return match n[1..].parse::<u8>() {
            Ok(v) if v <= 30 => v | if b[0] == b'x' { 0 } else { W32 },
            _ => NOREG, // not a general-purpose register number this analysis tracks (never printed by Capstone)
        };
    }
    NOREG
}

/// `_name(p.reg_name(id))`
pub(crate) fn reg_id(id: u16) -> Reg {
    static T: OnceLock<Vec<Reg>> = OnceLock::new();
    T.get_or_init(|| (0..1024).map(|i| reg_of_name(cs::reg_name(i))).collect())
        .get(id as usize)
        .copied()
        .unwrap_or(NOREG)
}

/// `_reg(p, op)`
pub(crate) fn reg_op(op: &cs::Op) -> Reg {
    if op.ty == OP_REG {
        reg_id(op.reg)
    } else {
        NOREG
    }
}

/// `_imm(op)`
pub(crate) fn imm_sh(op: &cs::Op) -> i64 {
    if op.shift_type() == SFT_LSL && op.shift_value != 0 {
        op.imm << op.shift_value // a 12-bit immediate, lsl #12
    } else {
        op.imm
    }
}

/// `p.reg_name(id)` is sp or wsp
pub(crate) fn is_sp_id(id: u16) -> bool {
    id != 0 && matches!(cs::reg_name(id), "sp" | "wsp")
}

/// `_is_sp(p, op)`
pub(crate) fn is_sp_op(op: &cs::Op) -> bool {
    op.ty == OP_REG && is_sp_id(op.reg)
}

/// `_reg_size`: 0 for None
fn reg_size(id: u16) -> u32 {
    let name = if id == 0 { "" } else { cs::reg_name(id) };
    match name {
        "xzr" | "fp" | "lr" => return 8,
        "wzr" => return 4,
        _ => {}
    }
    let b = name.as_bytes();
    if b.len() >= 2 && b[1..].iter().all(|c| c.is_ascii_digit()) {
        return match b[0] {
            b'x' | b'd' => 8,
            b'w' | b's' => 4,
            b'q' => 16,
            b'h' => 2,
            b'b' => 1,
            _ => 0,
        };
    }
    0
}

/// The size of register operand `i`, 0 when it is not one
fn op_size(ops: &[cs::Op], i: usize) -> u32 {
    match ops.get(i) {
        Some(o) if o.ty == OP_REG => reg_size(o.reg),
        _ => 0,
    }
}

/// `_load_size`: 0 bytes for a prefetch, None when unknown
fn load_size(m: &str, ops: &[cs::Op]) -> Option<u32> {
    Some(match m {
        "prfm" | "prfum" => 0,
        "ldrb" | "ldurb" | "ldarb" | "ldaprb" | "ldtrb" | "ldxrb" | "ldaxrb" | "ldrsb"
        | "ldursb" | "ldtrsb" => 1,
        "ldrh" | "ldurh" | "ldarh" | "ldaprh" | "ldtrh" | "ldxrh" | "ldaxrh" | "ldrsh"
        | "ldursh" | "ldtrsh" => 2,
        "ldrsw" | "ldursw" | "ldtrsw" => 4,
        "ldpsw" => 8,
        "ldr" | "ldur" | "ldar" | "ldapr" | "ldtr" | "ldxr" | "ldaxr"
            if ops.first().is_some_and(|o| o.ty == OP_REG) =>
        {
            return Some(op_size(ops, 0)).filter(|&s| s != 0);
        }
        "ldp" | "ldnp" | "ldxp" | "ldaxp"
            if ops.len() >= 2 && ops[0].ty == OP_REG && ops[1].ty == OP_REG =>
        {
            let (s0, s1) = (op_size(ops, 0), op_size(ops, 1));
            return (s0 != 0 && s0 == s1).then_some(2 * s0);
        }
        _ => return None,
    })
}

/// `_store_size`
pub(crate) fn store_size(m: &str, ops: &[cs::Op]) -> Option<u32> {
    let reg = |i: usize| ops.get(i).is_some_and(|o| o.ty == OP_REG);
    let pair = |a: usize, b: usize| {
        let (s0, s1) = (op_size(ops, a), op_size(ops, b));
        (s0 != 0 && s0 == s1).then_some(2 * s0)
    };
    match m {
        "strb" | "sturb" | "stlrb" | "sttrb" | "stxrb" | "stlxrb" => Some(1),
        "strh" | "sturh" | "stlrh" | "sttrh" | "stxrh" | "stlxrh" => Some(2),
        "str" | "stur" | "stlr" | "sttr" if reg(0) => Some(op_size(ops, 0)).filter(|&s| s != 0),
        "stxr" | "stlxr" if ops.len() >= 2 && reg(1) => Some(op_size(ops, 1)).filter(|&s| s != 0),
        "stp" | "stnp" if ops.len() >= 2 && reg(0) && reg(1) => pair(0, 1),
        "stxp" | "stlxp" if ops.len() >= 3 && reg(1) && reg(2) => pair(1, 2),
        _ => None,
    }
}

/// `PURE_LOADS`
pub(crate) fn is_pure_load(m: &str) -> bool {
    matches!(
        m,
        "ldr"
            | "ldur"
            | "ldrb"
            | "ldurb"
            | "ldrh"
            | "ldurh"
            | "ldrsb"
            | "ldursb"
            | "ldrsh"
            | "ldursh"
            | "ldrsw"
            | "ldursw"
            | "ldp"
            | "ldnp"
            | "ldpsw"
            | "ldar"
            | "ldarb"
            | "ldarh"
            | "ldaxr"
            | "ldaxrb"
            | "ldaxrh"
            | "ldaxp"
            | "ldxr"
            | "ldxrb"
            | "ldxrh"
            | "ldxp"
            | "ldapr"
            | "ldaprb"
            | "ldaprh"
            | "ldtr"
            | "ldtrb"
            | "ldtrh"
            | "ldtrsb"
            | "ldtrsh"
            | "ldtrsw"
            | "ld1"
            | "ld2"
            | "ld3"
            | "ld4"
            | "ld1r"
            | "ld2r"
            | "ld3r"
            | "ld4r"
            | "prfm"
            | "prfum"
    )
}

/// The stores whose first operand is the status, not data
pub(crate) fn is_store_exclusive(m: &str) -> bool {
    matches!(
        m,
        "stxr" | "stxrb" | "stxrh" | "stlxr" | "stlxrb" | "stlxrh" | "stxp" | "stlxp"
    )
}

/// Standard C99 scalar-only imports that take no pointer arguments
fn safe_no_ptr_import(n: &str) -> bool {
    const SAFE: &str = "sqrtf sqrt cbrtf cbrt sinf sin cosf cos tanf tan asinf asin acosf acos atanf atan atan2f atan2 \
        sinhf sinh coshf cosh tanhf tanh asinhf asinh acoshf acosh atanhf atanh expf exp exp2f exp2 expm1f expm1 \
        logf log log2f log2 log10f log10 log1pf log1p logbf logb ilogbf ilogb powf pow hypotf hypot fmodf fmod \
        remainderf remainder ldexpf ldexp scalbnf scalbn scalblnf scalbln floorf floor ceilf ceil truncf trunc \
        roundf round lroundf lround llroundf llround rintf rint lrintf lrint llrintf llrint nearbyintf nearbyint \
        fabsf fabs copysignf copysign fmaf fma fmaxf fmax fminf fmin fdimf fdim nextafterf nextafter nexttowardf \
        nexttoward erff erf erfcf erfc tgammaf tgamma lgammaf lgamma abs labs llabs __errno_location";
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| SAFE.split_ascii_whitespace().collect())
        .contains(n)
}

/// Imports that never return to their caller
fn noreturn_import(n: &str) -> bool {
    matches!(
        n,
        "abort"
            | "exit"
            | "_exit"
            | "_Exit"
            | "quick_exit"
            | "longjmp"
            | "siglongjmp"
            | "__stack_chk_fail"
            | "__cxa_throw"
            | "__cxa_rethrow"
            | "__cxa_bad_cast"
            | "__cxa_bad_typeid"
            | "__cxa_throw_bad_array_new_length"
            | "_ZSt9terminatev"
    )
}

// ---- the analyzer ----

/// A register of a summarized callee: `('o',)`, `('arg_any',)`, `('csp', off)`, `('arg', r, off)`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CVal {
    O,
    ArgAny,
    Csp(i64),
    Arg(u8, i64),
}

#[derive(Clone, PartialEq, Eq)]
struct CState {
    regs: [CVal; 31],
    /// bytes allocated below entry sp, None if unknown
    frame: Option<i64>,
    /// fixed 8-byte offsets in [0, frame) holding a caller pointer
    slots: BTreeMap<i64, CVal>,
    escaped: bool,
}

/// What a callee does with the pointers it receives: the byte ranges it writes off them, and the registers that may still
/// hold one at return
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Summary {
    pub writes: Vec<(u8, i64, i64)>,
    pub rets: Vec<(u8, CVal)>,
}

/// The Python's `_noret` cache
pub(crate) trait Noret {
    fn get(&mut self, target: i64) -> Option<bool>;
    fn set(&mut self, target: i64, never_returns: bool);
}

pub(crate) type Imports = HashMap<i64, String>;

/// A module as the analyzer reads it
#[derive(Clone, Copy)]
pub(crate) struct Analyzer<'a> {
    pub img: &'a [u8],
    /// the module's code ranges (`code_ok`)
    pub code: &'a [(i64, i64)],
    /// `_import_slots`, read once
    pub imports: &'a OnceLock<Imports>,
}

#[derive(PartialEq, Eq)]
enum Walk {
    Ok,
    Ret,
    Cap,
}

/// `struct.unpack_from`'s bytes: a negative offset counts from the end; None where it raises
fn unpack(img: &[u8], offset: i128, size: usize) -> Option<&[u8]> {
    let len = img.len() as i128;
    let mut o = offset;
    if o < 0 {
        if o + size as i128 > 0 || o + len < 0 {
            return None;
        }
        o += len;
    }
    if len - o < size as i128 {
        return None;
    }
    Some(&img[o as usize..o as usize + size])
}

/// The imported symbols by GOT slot; empty when a table of the module cannot be read
fn import_slots(img: &[u8]) -> Imports {
    let u32_at = |o: i128| unpack(img, o, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let i32_at = |o: i128| u32_at(o).map(|v| v as i32);
    let u64_at = |o: i128| unpack(img, o, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let read = || -> Option<Imports> {
        let mut out = Imports::new();
        let module = u32_at(4)? as i128;
        let magic = img.get(module as usize..(module as usize).saturating_add(4));
        if magic != Some(&b"MOD0"[..]) {
            return Some(out);
        }
        let dynamic = module + i32_at(module + 4)? as i128;
        let mut tags: HashMap<i64, u64> = HashMap::new();
        for k in 0..4096 {
            let entry = dynamic + 16 * k;
            unpack(img, entry, 16)?;
            let (t, v) = (u64_at(entry)? as i64, u64_at(entry + 8)?);
            if t == 0 {
                break;
            }
            tags.entry(t).or_insert(v);
        }
        if tags.get(&20) == Some(&7) {
            // DT_PLTREL == RELA
            let (start, size) = (*tags.get(&23)? as i128, *tags.get(&2)? as i128);
            let mut pos = start;
            while pos < start + size {
                unpack(img, pos, 24)?;
                let (slot, info) = (u64_at(pos)?, u64_at(pos + 8)?);
                pos += 24;
                if info & 0xffff_ffff != 1026 {
                    continue; // R_AARCH64_JUMP_SLOT
                }
                let name = u32_at(*tags.get(&6)? as i128 + (info >> 32) as i128 * 24)? as u128
                    + *tags.get(&5)? as u128;
                let name = usize::try_from(name).ok()?;
                let tail = img.get(name..)?;
                let end = tail.iter().position(|&c| c == 0)?;
                out.insert(
                    slot as i64,
                    std::str::from_utf8(&tail[..end]).ok()?.to_string(),
                );
            }
        }
        Some(out)
    };
    read().unwrap_or_default()
}

fn signed(v: i64, bits: u32) -> i64 {
    let s = 1i64 << (bits - 1);
    if v & s != 0 { v - (s << 1) } else { v }
}

fn group_control(p: &Ins) -> bool {
    [GRP_JUMP, GRP_CALL, GRP_RET, GRP_INT]
        .iter()
        .any(|&g| p.group(g))
}

/// `m.startswith('b.') and m[2:] in CONDS`, or a compare-and-branch
fn conditional(m: &str) -> bool {
    matches!(m, "cbz" | "cbnz" | "tbz" | "tbnz")
        || m.strip_prefix("b.").is_some_and(|c| {
            matches!(
                c,
                "eq" | "ne"
                    | "hs"
                    | "cs"
                    | "lo"
                    | "cc"
                    | "mi"
                    | "pl"
                    | "vs"
                    | "vc"
                    | "hi"
                    | "ls"
                    | "ge"
                    | "lt"
                    | "gt"
                    | "le"
                    | "al"
                    | "nv"
            )
        })
}

fn is_blr(m: &str) -> bool {
    matches!(m, "blr" | "blraa" | "blrab" | "blraaz" | "blrabz")
}
fn is_ret(m: &str) -> bool {
    matches!(m, "ret" | "retaa" | "retab")
}
fn is_brs(m: &str) -> bool {
    matches!(m, "braa" | "brab" | "braaz" | "brabz")
}
fn is_trap(m: &str) -> bool {
    matches!(
        m,
        "brk" | "udf" | "hlt" | "eret" | "drps" | "eretaa" | "eretab"
    )
}

/// An instruction as the walk of `_noreturn` takes it; the branches with the distance to their target
#[derive(Clone, Copy)]
enum Step {
    /// brk / udf / hlt: the path ends without returning
    Stop,
    /// eret and its kin: a return for a walk, no function when it is the callee's first instruction
    Trap,
    /// a return, a br, or any other transfer the walk cannot follow
    Ret,
    B(i64),
    Cond(i64),
    Bl(i64),
    /// the walk goes on to the next instruction
    On,
}

fn step_of(p: &Ins, addr: i64) -> Step {
    let (m, ops) = (p.mn(), p.ops.as_slice());
    let to = |i: usize| ops[i].imm - addr;
    if matches!(m, "brk" | "udf" | "hlt") {
        Step::Stop
    } else if is_trap(m) {
        Step::Trap
    } else if is_ret(m) || is_brs(m) || m == "br" {
        Step::Ret
    } else if m == "b" {
        Step::B(to(0))
    } else if conditional(m) {
        Step::Cond(to(ops.len() - 1))
    } else if m == "bl" {
        Step::Bl(to(0))
    } else if !is_blr(m) && !matches!(m, "svc" | "hvc" | "smc") && group_control(p) {
        Step::Ret
    } else {
        Step::On
    }
}

/// `_cjoin_val`
fn cjoin_val(x: CVal, y: CVal, frame: Option<i64>) -> CVal {
    if x == y {
        return match x {
            CVal::Csp(_) if frame.is_none() => CVal::ArgAny,
            _ => x,
        };
    }
    CVal::ArgAny
}

fn csp_shift(st: &mut CState, delta: i64) -> bool {
    let Some(mut frame) = st.frame else {
        return false;
    };
    if delta < 0 {
        frame += -delta;
        if !st.slots.is_empty() {
            st.slots = st.slots.iter().map(|(&o, &v)| (o - delta, v)).collect();
        }
    } else if delta > 0 {
        if delta > frame {
            return false;
        }
        frame -= delta;
        if !st.slots.is_empty() {
            st.slots = st
                .slots
                .iter()
                .filter(|(o, _)| **o >= delta)
                .map(|(&o, &v)| (o - delta, v))
                .collect();
        }
    }
    st.frame = Some(frame);
    for v in &mut st.regs {
        if let CVal::Csp(o) = *v {
            let off = o - delta;
            if delta > 0 && off < 0 {
                st.escaped = true;
                if !st.slots.is_empty() {
                    return false;
                }
                *v = CVal::ArgAny;
            } else {
                *v = CVal::Csp(off);
            }
        }
    }
    true
}

/// `_cjoin`
fn cjoin(a: &CState, b: &CState) -> Option<CState> {
    let frame = if a.frame == b.frame { a.frame } else { None };
    let escaped = a.escaped
        || b.escaped
        || frame.is_none()
        || a.regs
            .iter()
            .zip(&b.regs)
            .any(|(x, y)| (matches!(x, CVal::Csp(_)) || matches!(y, CVal::Csp(_))) && x != y);
    let regs = std::array::from_fn(|i| cjoin_val(a.regs[i], b.regs[i], frame));
    let mut slots = BTreeMap::new();
    if escaped || frame.is_none() {
        if !a.slots.is_empty() || !b.slots.is_empty() {
            return None;
        }
    } else {
        for &off in a.slots.keys().chain(b.slots.keys()) {
            let v = match (a.slots.get(&off), b.slots.get(&off)) {
                (Some(&sa), Some(&sb)) => cjoin_val(sa, sb, frame),
                _ => CVal::ArgAny,
            };
            slots.insert(off, v);
        }
        if slots.len() > CALLEE_SLOTS {
            return None;
        }
    }
    Some(CState {
        regs,
        frame,
        slots,
        escaped,
    })
}

fn overlap(slots: &BTreeMap<i64, CVal>, lo: i64, hi: i64) -> bool {
    slots.keys().any(|&so| so < hi && lo < so + 8)
}

fn check_return_cs(st: &CState, exact: u32, any: u32) -> bool {
    if st.frame != Some(0) {
        return false;
    }
    for r in 19..30u8 {
        let want = if exact >> r & 1 != 0 {
            CVal::Arg(r, 0)
        } else if any >> r & 1 != 0 {
            CVal::ArgAny
        } else {
            CVal::O
        };
        if st.regs[r as usize] != want {
            return false;
        }
    }
    true
}

/// `p.writes()` as register ids; None where Capstone refuses them (the Python raises there)
fn writes_of(p: &Ins) -> Option<&[u16]> {
    p.regs.as_ref().map(|(_, w)| w.as_slice())
}

/// Every general-purpose register `p` writes gets `v`
fn set_written(st: &mut CState, p: &Ins, v: CVal) -> Option<()> {
    for &id in writes_of(p)? {
        let r = reg_id(id);
        if is_x(r) {
            st.regs[rn(r)] = v;
        }
    }
    Some(())
}

/// `_reads_tracked`: (reads a caller pointer, reads a stack pointer) for a non-memory instruction
fn reads_tracked(st: &CState, p: &Ins) -> Option<(bool, bool)> {
    let (mut arg, mut csp) = (false, false);
    let mut check = |id: u16| {
        if is_sp_id(id) {
            csp = true;
            return;
        }
        let r = reg_id(id);
        if is_x(r) {
            match st.regs[rn(r)] {
                CVal::Arg(..) | CVal::ArgAny => arg = true,
                CVal::Csp(_) => csp = true,
                CVal::O => {}
            }
        }
    };
    for &id in p.regs.as_ref()?.0.as_slice() {
        check(id);
    }
    let all = matches!(p.mn(), "dc" | "ic" | "at" | "tlbi");
    for (i, op) in p.ops.iter().enumerate() {
        if op.ty == OP_REG && (i > 0 || all) {
            check(op.reg);
        }
    }
    Some((arg, csp))
}

/// `_step_data`; false when the callee cannot be summarized
fn step_data(st: &mut CState, p: &Ins, writes: &mut BTreeSet<(u8, i64, i64)>) -> bool {
    let (m, ops) = (p.mn(), p.ops.as_slice());
    if ops.is_empty() {
        return set_written(st, p, CVal::O).is_some();
    }
    if let Some(mem) = ops.iter().position(|o| o.ty == OP_MEM) {
        return step_mem(st, p, mem, writes);
    }
    let sets = p.update_flags;
    let imm3 = ops.len() == 3 && ops[2].ty == OP_IMM;
    let delta = || {
        if m == "add" {
            imm_sh(&ops[2])
        } else {
            -imm_sh(&ops[2])
        }
    };
    let csp_of = |st: &CState, r: Reg| {
        (is_x(r) && rw(r) == 64)
            .then(|| match st.regs[rn(r)] {
                CVal::Csp(o) => Some(o),
                _ => None,
            })
            .flatten()
    };
    // Stack pointer updates
    if is_sp_op(&ops[0]) {
        if !sets && matches!(m, "add" | "sub") && imm3 {
            if is_sp_op(&ops[1]) {
                return csp_shift(st, delta());
            }
            if let Some(o) = csp_of(st, reg_op(&ops[1])) {
                return csp_shift(st, o + delta());
            }
        } else if !sets && m == "mov" && ops.len() == 2 {
            if is_sp_op(&ops[1]) {
                return true;
            }
            if let Some(o) = csp_of(st, reg_op(&ops[1])) {
                return csp_shift(st, o);
            }
        }
        st.frame = None;
        st.escaped = true;
        if !st.slots.is_empty() {
            return false;
        }
        for v in &mut st.regs {
            if matches!(v, CVal::Csp(_)) {
                *v = CVal::ArgAny;
            }
        }
        return true;
    }
    if matches!(m, "cmp" | "cmn" | "tst" | "ccmp" | "ccmn") {
        return true;
    }
    let dst = reg_op(&ops[0]);
    if !sets && is_x(dst) && rw(dst) == 64 {
        let d = rn(dst);
        let csp = |st: &CState, off: i64| {
            if !st.escaped && st.frame.is_some() {
                CVal::Csp(off)
            } else {
                CVal::ArgAny
            }
        };
        if m == "mov" && ops.len() == 2 && is_sp_op(&ops[1]) {
            st.regs[d] = csp(st, 0);
            return true;
        }
        if matches!(m, "add" | "sub") && imm3 && is_sp_op(&ops[1]) {
            st.regs[d] = csp(st, delta());
            return true;
        }
        if ops.len() >= 2 {
            let sr = reg_op(&ops[1]);
            if is_x(sr) && rw(sr) == 64 {
                let sv = st.regs[rn(sr)];
                if m == "mov" && ops.len() == 2 && ops[1].shift_value == 0 {
                    st.regs[d] = sv;
                    return true;
                }
                if matches!(m, "add" | "sub") && imm3 {
                    let delta = delta();
                    match sv {
                        CVal::Arg(r, o) => {
                            st.regs[d] = CVal::Arg(r, o + delta);
                            return true;
                        }
                        CVal::Csp(o) => {
                            st.regs[d] = csp(st, o + delta);
                            return true;
                        }
                        CVal::ArgAny => {
                            st.regs[d] = CVal::ArgAny;
                            return true;
                        }
                        CVal::O => {}
                    }
                }
            }
        }
    }
    let Some((arg, csp)) = reads_tracked(st, p) else {
        return false;
    };
    if arg || csp {
        if matches!(m, "dc" | "ic" | "at" | "tlbi" | "msr") {
            return false;
        }
        if csp {
            st.escaped = true;
            if !st.slots.is_empty() {
                return false;
            }
        }
        let Some(written) = writes_of(p) else {
            return false;
        };
        for &id in written {
            if cs::reg_name(id) != "nzcv" && reg_id(id) == NOREG {
                return false; // moved a tracked pointer into a vector/FP/system register
            }
        }
        return set_written(st, p, CVal::ArgAny).is_some();
    }
    set_written(st, p, CVal::O).is_some()
}

/// `_step_mem`
fn step_mem(st: &mut CState, p: &Ins, mem: usize, writes: &mut BTreeSet<(u8, i64, i64)>) -> bool {
    let (m, ops) = (p.mn(), p.ops.as_slice());
    let mo = &ops[mem];
    let (has_idx, disp) = (mo.index != 0, mo.disp as i64);
    let base_is_sp = is_sp_id(mo.base);
    let base = if base_is_sp { NOREG } else { reg_id(mo.base) };
    let base_val = if base_is_sp {
        CVal::Csp(0)
    } else if is_x(base) {
        st.regs[rn(base)]
    } else {
        CVal::O
    };
    let index = if has_idx { reg_id(mo.index) } else { NOREG };
    let idx_val = if is_x(index) {
        st.regs[rn(index)]
    } else {
        CVal::O
    };
    let post_imm = p.writeback && mem + 1 < ops.len() && ops[ops.len() - 1].ty == OP_IMM;
    let pre_wb = p.writeback && mem + 1 == ops.len();
    let post = || imm_sh(&ops[ops.len() - 1]);
    if is_pure_load(m) {
        if matches!(m, "prfm" | "prfum") {
            return true;
        }
        let mut wb_val = None;
        if p.writeback {
            let step = |o: i64| o + if pre_wb { disp } else { post() };
            if base_is_sp {
                if pre_wb {
                    if !csp_shift(st, disp) {
                        return false;
                    }
                } else if !post_imm {
                    st.frame = None;
                    st.escaped = true;
                    if !st.slots.is_empty() {
                        return false;
                    }
                }
            } else if let CVal::Arg(r, o) = base_val {
                wb_val = Some(if pre_wb || post_imm {
                    CVal::Arg(r, step(o))
                } else {
                    CVal::ArgAny
                });
            } else if let CVal::Csp(o) = base_val {
                if pre_wb || post_imm {
                    wb_val = Some(if !st.escaped && st.frame.is_some() {
                        CVal::Csp(step(o))
                    } else {
                        CVal::ArgAny
                    });
                } else {
                    st.escaped = true;
                    wb_val = Some(CVal::ArgAny);
                    if !st.slots.is_empty() {
                        return false;
                    }
                }
            } else if base_val == CVal::ArgAny {
                wb_val = Some(CVal::ArgAny);
            }
        }
        if let CVal::Csp(o) = base_val
            && !st.slots.is_empty()
        {
            if has_idx || st.frame.is_none() || st.escaped {
                return false;
            }
            let off = if base_is_sp && p.writeback {
                0
            } else {
                o + if post_imm { 0 } else { disp }
            };
            let dst = ops.first().map_or(NOREG, reg_op);
            let x64 = |r: Reg| is_x(r) && rw(r) == 64;
            let second = if ops.len() >= 3 {
                reg_op(&ops[1])
            } else {
                NOREG
            };
            if matches!(m, "ldr" | "ldur" | "ldar") && x64(dst) {
                if p.writeback && is_x(base) && rn(dst) == rn(base) {
                    return false;
                }
                st.regs[rn(dst)] = match st.slots.get(&off) {
                    Some(&v) => v,
                    None if overlap(&st.slots, off, off + 8) => return false,
                    None => CVal::O,
                };
            } else if matches!(m, "ldp" | "ldnp") && ops.len() >= 3 && x64(dst) && x64(second) {
                if p.writeback && is_x(base) && (rn(base) == rn(dst) || rn(base) == rn(second)) {
                    return false;
                }
                let get = |off: i64| match st.slots.get(&off) {
                    Some(&v) => Some(v),
                    None => (!overlap(&st.slots, off, off + 8)).then_some(CVal::O),
                };
                let (Some(v1), Some(v2)) = (get(off), get(off + 8)) else {
                    return false;
                };
                st.regs[rn(dst)] = v1;
                st.regs[rn(second)] = v2;
            } else {
                match load_size(m, ops) {
                    Some(n) if !overlap(&st.slots, off, off + n as i64) => {}
                    _ => return false,
                }
                if set_written(st, p, CVal::O).is_none() {
                    return false;
                }
            }
        } else {
            if p.writeback && is_x(base) && wb_val.is_some() {
                let loaded = ops[..mem]
                    .iter()
                    .map(reg_op)
                    .any(|r| is_x(r) && rn(r) == rn(base));
                if loaded {
                    return false;
                }
            }
            if set_written(st, p, CVal::O).is_none() {
                return false;
            }
        }
        if p.writeback
            && !base_is_sp
            && is_x(base)
            && let Some(v) = wb_val
        {
            st.regs[rn(base)] = v;
        }
        if post_imm && base_is_sp && !csp_shift(st, post()) {
            return false;
        }
        return true;
    }
    // Memory write or atomic RMW
    if matches!(idx_val, CVal::Arg(..) | CVal::ArgAny | CVal::Csp(_)) {
        return false;
    }
    let data_ops = if is_store_exclusive(m) {
        ops.get(1..mem).unwrap_or(&[])
    } else {
        &ops[..mem]
    };
    let mut arg_data: Vec<(i64, u32, CVal)> = Vec::new();
    for (i, op) in data_ops.iter().enumerate() {
        if is_sp_op(op) {
            st.escaped = true;
            if !st.slots.is_empty() {
                return false;
            }
            continue;
        }
        let r = reg_op(op);
        if is_x(r) {
            match st.regs[rn(r)] {
                CVal::Csp(_) => {
                    st.escaped = true;
                    if !st.slots.is_empty() {
                        return false;
                    }
                }
                v @ (CVal::Arg(..) | CVal::ArgAny) => arg_data.push((i as i64, rw(r), v)),
                CVal::O => {}
            }
        }
    }
    if !arg_data.is_empty()
        && (!matches!(base_val, CVal::Csp(_))
            || has_idx
            || st.escaped
            || st.frame.is_none()
            || post_imm
            || !matches!(m, "str" | "stur" | "stlr" | "stp" | "stnp")
            || arg_data.iter().any(|&(_, w, _)| w != 64))
    {
        return false;
    }
    if base_val == CVal::ArgAny {
        return false;
    }
    // what the instruction writes is unknown, but the base a writeback has just moved
    let clobber = |st: &mut CState, keep_base: bool| {
        let Some(written) = writes_of(p) else {
            return false;
        };
        for &id in written {
            let r = reg_id(id);
            if is_x(r) && !(keep_base && p.writeback && is_x(base) && rn(r) == rn(base)) {
                st.regs[rn(r)] = CVal::O;
            }
        }
        true
    };
    if let CVal::Arg(r, o) = base_val {
        if has_idx {
            return false;
        }
        let Some(size) = store_size(m, ops) else {
            return false;
        };
        let at = o + if post_imm { 0 } else { disp };
        writes.insert((r, at, at + size as i64));
        if writes.len() > CALLEE_WRITES {
            return false;
        }
        if p.writeback && is_x(base) {
            st.regs[rn(base)] = if pre_wb {
                CVal::Arg(r, o + disp)
            } else if post_imm {
                CVal::Arg(r, o + post())
            } else {
                CVal::ArgAny
            };
        }
        return clobber(st, true);
    }
    if let CVal::Csp(o) = base_val {
        if p.writeback {
            if base_is_sp && pre_wb {
                if !csp_shift(st, disp) {
                    return false;
                }
            } else if base_is_sp && !post_imm || !base_is_sp && !(pre_wb || post_imm) {
                return false;
            }
        }
        let Some(frame) = st.frame else {
            return false;
        };
        if has_idx || st.escaped {
            return false;
        }
        let Some(size) = store_size(m, ops) else {
            return false;
        };
        let at = if base_is_sp && p.writeback {
            0
        } else {
            o + if post_imm { 0 } else { disp }
        };
        if at < 0 || at + size as i64 > frame {
            return false;
        }
        st.slots
            .retain(|&so, _| !(so < at + size as i64 && at < so + 8));
        for &(i, _, v) in &arg_data {
            st.slots.insert(at + 8 * i, v);
            if st.slots.len() > CALLEE_SLOTS {
                return false;
            }
        }
        if p.writeback {
            if post_imm && base_is_sp {
                if !csp_shift(st, post()) {
                    return false;
                }
            } else if !base_is_sp && is_x(base) {
                st.regs[rn(base)] = CVal::Csp(o + if pre_wb { disp } else { post() });
            }
        }
        return clobber(st, !base_is_sp);
    }
    // Store to non-caller-stack, non-callee-stack memory
    set_written(st, p, CVal::O).is_some()
}

impl Analyzer<'_> {
    pub(crate) fn code_ok(&self, a: i64) -> bool {
        self.code.iter().any(|&(s, e)| s <= a && a < e)
    }

    /// `_decode`
    fn decode(&self, addr: i64) -> Option<Ins> {
        if addr < 0 || addr & 3 != 0 || addr + 4 > self.img.len() as i64 || !self.code_ok(addr) {
            return None;
        }
        let at = addr as usize;
        let word = u32::from_le_bytes(self.img[at..at + 4].try_into().unwrap());
        cs::decode(word, addr)
    }

    /// Imported symbol name if target is a standard AArch64 PLT stub (with optional leading `bti c`)
    fn plt_import(&self, target: i64) -> Option<&str> {
        let len = self.img.len() as i64;
        if target < 0 || target & 3 != 0 || target > len - 16 {
            return None;
        }
        let word =
            |o: i64| u32::from_le_bytes(self.img[o as usize..o as usize + 4].try_into().unwrap());
        let mut off = target;
        if word(off) == 0xd503_245f {
            // bti c (Switch 2)
            off += 4;
            if off > len - 16 {
                return None;
            }
        }
        let (a, b, c, d) = (word(off), word(off + 4), word(off + 8), word(off + 12));
        if a & 0x9f00_001f == 0x9000_0010
            && b & 0xffc0_03ff == 0xf940_0211
            && c & 0xffc0_03ff == 0x9100_0210
            && d == 0xd61f_0220
        {
            let pages = signed((((a >> 29) & 3) | ((a >> 5) & 0x7ffff) << 2) as i64, 21);
            let page = (off & !0xfff) + (pages << 12);
            let lo = ((b >> 10) & 0xfff) as i64 * 8;
            if ((c >> 10) & 0xfff) as i64 == lo {
                return self
                    .imports
                    .get_or_init(|| import_slots(self.img))
                    .get(&(page + lo))
                    .map(|s| s.as_str());
            }
        }
        None
    }

    /// Whether a direct `bl` to target provably never comes back to the instruction after it
    pub(crate) fn noreturn(&self, target: i64, cache: &mut impl Noret) -> bool {
        if let Some(res) = cache.get(target) {
            return res;
        }
        let mut budget = CALLEE_STEPS;
        let (res, _) = self.noreturn_in(target, 0, &mut Vec::new(), &mut budget, cache);
        cache.set(target, res);
        res
    }

    /// `_noreturn`: (never returns, the answer may be kept)
    fn noreturn_in(
        &self,
        target: i64,
        depth: u32,
        active: &mut Vec<i64>,
        budget: &mut i64,
        cache: &mut impl Noret,
    ) -> (bool, bool) {
        if let Some(res) = cache.get(target) {
            return (res, true);
        }
        if let Some(name) = self.plt_import(target) {
            let res = noreturn_import(name);
            cache.set(target, res);
            return (res, true);
        }
        if !self.code_ok(target) {
            return (false, true);
        }
        if active.contains(&target) {
            return (false, false);
        }
        if matches!(self.step_at(target), None | Some(Step::Stop | Step::Trap)) {
            return (false, true);
        }

        // Fast pass: walk target's own CFG without descending into unproved bls
        let (status, saw_bl) =
            self.walk(&mut HashSet::new(), &mut vec![target], None, budget, cache);
        if status == Walk::Ok {
            cache.set(target, true);
            return (true, true);
        }
        if !saw_bl {
            if status == Walk::Ret {
                cache.set(target, false);
            }
            return (false, status == Walk::Ret);
        }
        if depth >= CALLEE_DEPTH || *budget <= 0 {
            return (false, false);
        }

        // Second pass: defer unproved bls so bl-free returning paths still fail fast, and check nested bls locally
        let mut seen = HashSet::new();
        let mut work = vec![target];
        let mut after_bl: Vec<(i64, i64)> = Vec::new();
        let mut cacheable = true;
        loop {
            let (status, _) = self.walk(&mut seen, &mut work, Some(&mut after_bl), budget, cache);
            if status == Walk::Cap {
                return (false, false);
            }
            if status == Walk::Ret {
                if cacheable {
                    cache.set(target, false);
                }
                return (false, cacheable);
            }
            let Some((dest, fall)) = after_bl.pop() else {
                cache.set(target, true);
                return (true, true);
            };
            if seen.contains(&fall) {
                continue;
            }
            active.push(target);
            let (never, keep) = self.noreturn_in(dest, depth + 1, active, budget, cache);
            active.pop();
            if never {
                continue;
            }
            if !keep {
                cacheable = false;
            }
            work.push(fall);
        }
    }

    fn walk(
        &self,
        seen: &mut HashSet<i64>,
        work: &mut Vec<i64>,
        mut defer: Option<&mut Vec<(i64, i64)>>,
        budget: &mut i64,
        cache: &mut impl Noret,
    ) -> (Walk, bool) {
        let mut saw_bl = false;
        while let Some(mut addr) = work.pop() {
            while !seen.contains(&addr) {
                seen.insert(addr);
                *budget -= 1;
                if seen.len() > CALLEE_INSNS || *budget < 0 {
                    return (Walk::Cap, saw_bl);
                }
                match self.step_at(addr) {
                    None | Some(Step::Ret | Step::Trap) => return (Walk::Ret, saw_bl),
                    Some(Step::Stop) => break,
                    Some(Step::B(delta)) => {
                        let dest = addr + delta;
                        let known = cache.get(dest);
                        if dest == addr || known == Some(true) {
                            break;
                        }
                        if known.is_some() {
                            return (Walk::Ret, saw_bl);
                        }
                        if let Some(name) = self.plt_import(dest) {
                            if noreturn_import(name) {
                                break;
                            }
                            return (Walk::Ret, saw_bl);
                        }
                        if !self.code_ok(dest) {
                            return (Walk::Ret, saw_bl);
                        }
                        addr = dest;
                        continue;
                    }
                    Some(Step::Cond(delta)) => {
                        let dest = addr + delta;
                        if !self.code_ok(dest) {
                            return (Walk::Ret, saw_bl);
                        }
                        work.push(dest);
                    }
                    Some(Step::Bl(delta)) => {
                        let dest = addr + delta;
                        let known = cache.get(dest);
                        if known == Some(true) || self.plt_import(dest).is_some_and(noreturn_import)
                        {
                            break;
                        }
                        if !self.code_ok(addr + 4) {
                            return (Walk::Ret, saw_bl);
                        }
                        if known.is_none() && self.plt_import(dest).is_none() {
                            if let Some(defer) = defer.as_deref_mut() {
                                defer.push((dest, addr + 4));
                                break;
                            }
                            saw_bl = true;
                        }
                    }
                    Some(Step::On) => {}
                }
                if !self.code_ok(addr + 4) {
                    return (Walk::Ret, saw_bl);
                }
                addr += 4;
            }
        }
        (Walk::Ok, saw_bl)
    }

    /// What the walks of `noreturn` read of the instruction at `addr` (`_decode`): None where there is none. It is the
    /// word's alone but for the branches' distance, so each thread decodes a word once
    fn step_at(&self, addr: i64) -> Option<Step> {
        thread_local! {
            static KNOWN: std::cell::RefCell<HashMap<u32, Option<Step>>> = Default::default();
        }
        if addr < 0 || addr & 3 != 0 || addr + 4 > self.img.len() as i64 || !self.code_ok(addr) {
            return None;
        }
        let at = addr as usize;
        let word = u32::from_le_bytes(self.img[at..at + 4].try_into().unwrap());
        KNOWN.with_borrow_mut(|known| {
            if let Some(&s) = known.get(&word) {
                return s;
            }
            let step = cs::decode_no_regs(word, addr).map(|p| step_of(&p, addr));
            if known.len() >= 1 << 16 {
                known.clear();
            }
            known.insert(word, step);
            step
        })
    }

    /// `summarize`: None when unsafe or unproved. `exact`, `any`: the registers holding a known and an unknown stack
    /// pointer of the caller, one bit each
    pub(crate) fn summarize(&self, target: i64, exact: u32, any: u32) -> Option<Summary> {
        self.summarize_in(target, exact, any, 0, &mut Vec::new())
    }

    fn summarize_in(
        &self,
        target: i64,
        exact: u32,
        any: u32,
        depth: u32,
        active: &mut Vec<i64>,
    ) -> Option<Summary> {
        if self.plt_import(target).is_some_and(safe_no_ptr_import) {
            return Some(Summary {
                writes: Vec::new(),
                rets: Vec::new(),
            });
        }
        if !self.code_ok(target) || active.contains(&target) {
            return None;
        }
        active.push(target);
        let res = self.summarize_body(target, exact, any, depth, active);
        active.pop();
        res
    }

    fn summarize_body(
        &self,
        target: i64,
        exact: u32,
        any: u32,
        depth: u32,
        active: &mut Vec<i64>,
    ) -> Option<Summary> {
        let regs = std::array::from_fn(|r| {
            if exact >> r & 1 != 0 {
                CVal::Arg(r as u8, 0)
            } else if any >> r & 1 != 0 {
                CVal::ArgAny
            } else {
                CVal::O
            }
        });
        let init = CState {
            regs,
            frame: Some(0),
            slots: BTreeMap::new(),
            escaped: false,
        };
        let mut states: HashMap<i64, CState> = HashMap::from([(target, init)]);
        let mut work = vec![target];
        let mut seen: HashSet<i64> = HashSet::new();
        let mut writes: BTreeSet<(u8, i64, i64)> = BTreeSet::new();
        let mut ret_regs: Option<[CVal; 19]> = None;
        let mut steps = 0;
        let mut merge_ret = |cur: &[CVal]| match &mut ret_regs {
            None => {
                let mut r = [CVal::O; 19];
                r.copy_from_slice(&cur[..19]);
                ret_regs = Some(r);
            }
            Some(r) => {
                for (a, &b) in r.iter_mut().zip(cur) {
                    *a = cjoin_val(*a, b, Some(0));
                }
            }
        };
        while let Some(mut addr) = work.pop() {
            let mut st = states[&addr].clone();
            loop {
                steps += 1;
                if steps > CALLEE_STEPS {
                    return None;
                }
                let p = self.decode(addr)?;
                seen.insert(addr);
                if seen.len() > CALLEE_INSNS {
                    return None;
                }
                let (m, ops) = (p.mn(), p.ops.as_slice());
                if matches!(m, "udf" | "hlt" | "eret" | "drps" | "eretaa" | "eretab") {
                    return None;
                }
                if m == "brk" {
                    break;
                }
                if is_ret(m) {
                    if !check_return_cs(&st, exact, any)
                        || st.regs[..19].iter().any(|v| matches!(v, CVal::Csp(_)))
                    {
                        return None;
                    }
                    merge_ret(&st.regs);
                    break;
                }
                let succ: [Option<(i64, CState)>; 2] = if m == "b" {
                    let dest = ops[0].imm;
                    if self.plt_import(dest).is_some_and(safe_no_ptr_import) {
                        if !check_return_cs(&st, exact, any) || !st.slots.is_empty() {
                            return None;
                        }
                        merge_ret(&[CVal::O; 19]);
                        break;
                    }
                    if !self.code_ok(dest) {
                        return None;
                    }
                    [Some((dest, st)), None]
                } else if conditional(m) {
                    let dest = ops[ops.len() - 1].imm;
                    if !self.code_ok(dest) || !self.code_ok(addr + 4) {
                        return None;
                    }
                    [Some((dest, st.clone())), Some((addr + 4, st))]
                } else if m == "bl" {
                    let dest = ops[0].imm;
                    if !self.code_ok(addr + 4) {
                        return None;
                    }
                    let held = st.regs[..19]
                        .iter()
                        .any(|v| matches!(v, CVal::Arg(..) | CVal::ArgAny));
                    let csp = st.regs[..19].iter().any(|v| matches!(v, CVal::Csp(_)));
                    let plt_safe = self.plt_import(dest).is_some_and(safe_no_ptr_import);
                    if csp && !plt_safe {
                        return None;
                    }
                    let mut new_ret = [None::<CVal>; 19];
                    if held && !plt_safe {
                        if depth >= CALLEE_DEPTH || !self.code_ok(dest) || active.contains(&dest) {
                            return None;
                        }
                        let (mut sub_exact, mut sub_any) = (0u32, 0u32);
                        for (r, v) in st.regs.iter().take(30).enumerate() {
                            match v {
                                CVal::Arg(..) => sub_exact |= 1 << r,
                                CVal::ArgAny => sub_any |= 1 << r,
                                _ => {}
                            }
                        }
                        let sub = self.summarize_in(dest, sub_exact, sub_any, depth + 1, active)?;
                        for &(sr, lo, hi) in &sub.writes {
                            let CVal::Arg(r, o) = st.regs[sr as usize] else {
                                return None;
                            };
                            writes.insert((r, o + lo, o + hi));
                            if writes.len() > CALLEE_WRITES {
                                return None;
                            }
                        }
                        for &(r, rv) in &sub.rets {
                            new_ret[r as usize] = Some(match rv {
                                CVal::Arg(from, off) => match st.regs[from as usize] {
                                    CVal::Arg(orig, o) => CVal::Arg(orig, o + off),
                                    _ => CVal::ArgAny,
                                },
                                _ => CVal::ArgAny,
                            });
                        }
                    }
                    for (r, v) in new_ret.iter().enumerate() {
                        st.regs[r] = v.unwrap_or(CVal::O);
                    }
                    st.regs[30] = CVal::O;
                    [Some((addr + 4, st)), None]
                } else if is_blr(m)
                    || is_brs(m)
                    || matches!(m, "br" | "svc" | "hvc" | "smc")
                    || group_control(&p)
                {
                    return None;
                } else {
                    if !step_data(&mut st, &p, &mut writes) || !self.code_ok(addr + 4) {
                        return None;
                    }
                    [Some((addr + 4, st)), None]
                };

                let straight = matches!(&succ, [Some((d, _)), None]
                    if *d == addr + 4 && !states.contains_key(d));
                if straight {
                    let [first, _] = succ;
                    (addr, st) = first.expect("one successor");
                    continue;
                }
                for (dest, s2) in succ.into_iter().flatten() {
                    match states.get(&dest) {
                        None => {
                            states.insert(dest, s2);
                            work.push(dest);
                        }
                        Some(old) => {
                            let joined = cjoin(old, &s2)?;
                            if &joined != old {
                                states.insert(dest, joined);
                                work.push(dest);
                            }
                        }
                    }
                }
                break;
            }
        }
        let ret_regs = ret_regs?;
        let rets = ret_regs
            .iter()
            .enumerate()
            .filter(|(_, v)| matches!(v, CVal::Arg(..) | CVal::ArgAny))
            .map(|(r, &v)| (r as u8, v))
            .collect();
        Some(Summary {
            writes: writes.into_iter().collect(),
            rets,
        })
    }
}
