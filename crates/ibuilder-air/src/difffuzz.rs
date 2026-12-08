//! GPU differential fuzzer for the SPIR-V to AIR translator.
//!
//! Each case is a pure function of its seed. The generator builds a random straight-line GLCompute kernel (plus
//! diamond-shaped `OpPhi`s) over f32 / f16 / i32 / u32 / i16 / u16 / i8 / u8 / bool scalars and vectors: integer and
//! float arithmetic, bit operations, conversions, bitcasts, comparisons, select, composite operations and GLSL.std.450
//! functions. Every value the kernel computes (each "node") is written to the output buffer, so a mismatch is blamed on
//! the first node whose inputs agree bit for bit on both sides but whose result does not: the culprit operation is
//! located without any shrinking, and a node fed by an already-divergent value is never blamed for it.
//!
//! The module is checked by `spirv-val`, translated by this crate (`translate_spirv`, Direct bindings) and by
//! SPIRV-Cross (`spirv-cross --msl`, the repository's `.metal` fallback path), and both run on the Metal GPU over the
//! same 64 threads of input (edge values included: zeros of both signs, denormals, infinities, NaNs with payloads,
//! integer minima and maxima). The reference MSL is compiled with `MTLMathModeRelaxed`, the translator's own
//! floating-point model (fast functions, `nsz` / `arcp` / `afn`, NaN and infinities preserved). Integer, boolean and
//! data-movement results must match bit for bit; float results match with NaN equivalence, signed-zero and
//! denormal-flush equivalence and a per-operation tolerance ([`Tol`]). Operations with a host model ([`cpu_eval`]) are
//! also checked against it, so a bug shared by both GPU paths is still caught.
//!
//! Undefined behaviour is kept out of the comparison in two ways: integer UB that LLVM may exploit (division by zero
//! and `INT_MIN / -1`, shifts by at least the bit width, out-of-range bitfield offset/count, out-of-range
//! float-to-integer conversion, out-of-range dynamic vector index) is sanitised inside the kernel, and floating-point
//! results the SPIR-V / GLSL.std.450 specifications leave undefined or implementation-defined are excluded lane by lane
//! on the host ([`spec_exclusion`]) with the reason recorded.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::spirv_grammar::{glsl, op};
use crate::{BindingMode, MslMathMode, TargetPlatform, TranslateOptions};

/// Threads per case (one 64-wide workgroup).
pub const THREADS: usize = 64;
/// Random input words per thread.
pub const IN_WORDS: usize = 24;
const MAX_NODES: usize = 72;

// ---- RNG --------------------------------------------------------------------------------------------------------

/// SplitMix64: small, fast and fully deterministic.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9e37_79b9_7f4a_7c15)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
    /// True with probability `pct` percent.
    pub fn pct(&mut self, pct: u32) -> bool {
        (self.next_u64() % 100) < u64::from(pct)
    }
    pub fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len())]
    }
}

// ---- Types ------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Sc {
    Bool,
    U8,
    I8,
    U16,
    I16,
    F16,
    U32,
    I32,
    F32,
}

impl Sc {
    pub fn width(self) -> u32 {
        match self {
            Sc::Bool => 1,
            Sc::U8 | Sc::I8 => 8,
            Sc::U16 | Sc::I16 | Sc::F16 => 16,
            Sc::U32 | Sc::I32 | Sc::F32 => 32,
        }
    }
    pub fn is_float(self) -> bool {
        matches!(self, Sc::F16 | Sc::F32)
    }
    pub fn is_int(self) -> bool {
        !self.is_float() && self != Sc::Bool
    }
    pub fn signed(self) -> bool {
        matches!(self, Sc::I8 | Sc::I16 | Sc::I32)
    }
    pub fn int(width: u32, signed: bool) -> Sc {
        match (width, signed) {
            (8, false) => Sc::U8,
            (8, true) => Sc::I8,
            (16, false) => Sc::U16,
            (16, true) => Sc::I16,
            (32, false) => Sc::U32,
            _ => Sc::I32,
        }
    }
    pub fn float(width: u32) -> Sc {
        if width == 16 { Sc::F16 } else { Sc::F32 }
    }
    fn name(self) -> &'static str {
        match self {
            Sc::Bool => "bool",
            Sc::U8 => "u8",
            Sc::I8 => "i8",
            Sc::U16 => "u16",
            Sc::I16 => "i16",
            Sc::F16 => "f16",
            Sc::U32 => "u32",
            Sc::I32 => "i32",
            Sc::F32 => "f32",
        }
    }
    fn mask(self) -> u64 {
        if self == Sc::Bool {
            1
        } else {
            (1u64 << self.width()) - 1
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Ty {
    pub s: Sc,
    pub n: u8,
}

impl Ty {
    pub fn new(s: Sc, n: u8) -> Ty {
        Ty { s, n }
    }
    pub fn scalar(s: Sc) -> Ty {
        Ty { s, n: 1 }
    }
    fn elem(self) -> Ty {
        Ty::scalar(self.s)
    }
    fn with(self, s: Sc) -> Ty {
        Ty { s, n: self.n }
    }
    fn bits(self) -> u32 {
        self.s.width() * u32::from(self.n)
    }
    fn name(self) -> String {
        if self.n == 1 {
            self.s.name().to_string()
        } else {
            format!("v{}{}", self.n, self.s.name())
        }
    }
}

const ALL_SC: [Sc; 8] = [
    Sc::U8,
    Sc::I8,
    Sc::U16,
    Sc::I16,
    Sc::F16,
    Sc::U32,
    Sc::I32,
    Sc::F32,
];

// ---- Program ----------------------------------------------------------------------------------------------------

/// Comparison rule for a node's result lanes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tol {
    /// Bit-exact, NaN payloads included (data movement: leaves, constants, bitcasts, select, composites).
    Move,
    /// Integers / booleans bit-exact; floats equal as values (any NaN matches any NaN, +0 == -0, a denormal matches
    /// zero).
    Exact,
    /// Floats within `k` ulps of the largest magnitude among the result and the node's float inputs (so a sum that
    /// cancels, or that one side contracts into an FMA, is judged on its inputs' scale).
    Ulps(u32),
    /// Floats within `abs + rel * scale` (scale as for `Ulps`): approximate (fast) functions.
    Approx { rel: f64, abs: f64 },
}

#[derive(Clone, Debug)]
pub enum Kind {
    /// One input word per lane, converted to the lane type (low bits; bool = word != 0).
    Leaf(Vec<u16>),
    /// Constant lanes (bits, zero-extended).
    Const(Vec<u64>),
    /// Core instruction: `<result type> <result> <arg ids...> <literal words...>`.
    Core {
        op: u16,
        args: Vec<usize>,
        lits: Vec<u32>,
    },
    /// GLSL.std.450 instruction.
    Glsl { ext: u32, args: Vec<usize> },
    /// Member `member` of a two-member struct result (`OpIAddCarry`, `OpISubBorrow`, `OpUMulExtended`,
    /// `OpSMulExtended`).
    StructPart {
        op: u16,
        args: Vec<usize>,
        member: u32,
    },
    /// `cond ? a : b` through an `OpSelectionMerge` diamond and an `OpPhi`.
    Phi { args: Vec<usize> },
}

#[derive(Clone, Debug)]
pub struct Node {
    pub ty: Ty,
    pub kind: Kind,
    pub tol: Tol,
    pub name: &'static str,
    /// Inserted by the generator to keep an operand inside a defined domain.
    pub sanitizer: bool,
}

impl Node {
    pub fn args(&self) -> &[usize] {
        match &self.kind {
            Kind::Leaf(_) | Kind::Const(_) => &[],
            Kind::Core { args, .. }
            | Kind::Glsl { args, .. }
            | Kind::StructPart { args, .. }
            | Kind::Phi { args } => args,
        }
    }
    fn args_mut(&mut self) -> Option<&mut Vec<usize>> {
        match &mut self.kind {
            Kind::Leaf(_) | Kind::Const(_) => None,
            Kind::Core { args, .. }
            | Kind::Glsl { args, .. }
            | Kind::StructPart { args, .. }
            | Kind::Phi { args } => Some(args),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub nodes: Vec<Node>,
}

impl Program {
    pub fn describe_node(&self, i: usize) -> String {
        let n = &self.nodes[i];
        let args: Vec<String> = n.args().iter().map(|a| format!("n{a}")).collect();
        let extra = match &n.kind {
            Kind::Leaf(w) => format!(" words {w:?}"),
            Kind::Const(l) => format!(
                " {}",
                l.iter()
                    .map(|&b| fmt_lane(n.ty.s, b))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Kind::Core { lits, .. } if !lits.is_empty() => format!(" lits {lits:?}"),
            Kind::StructPart { member, .. } => format!(" member {member}"),
            _ => String::new(),
        };
        format!(
            "n{i}: {} = {}({}){extra}{}",
            n.ty.name(),
            n.name,
            args.join(", "),
            if n.sanitizer { "  [sanitizer]" } else { "" }
        )
    }
}

// ---- Value generation -------------------------------------------------------------------------------------------

const F32_EDGE: &[u32] = &[
    0x0000_0000,
    0x8000_0000,
    0x3f80_0000,
    0xbf80_0000,
    0x3f00_0000,
    0x4000_0000,
    0x0000_0001,
    0x8000_0001,
    0x007f_ffff,
    0x0080_0000,
    0x7f7f_ffff,
    0xff7f_ffff,
    0x7f80_0000,
    0xff80_0000,
    0x7fc0_0000,
    0xffc0_0001,
    0x7fa0_0001,
    0x4049_0fdb,
    0x4b80_0000,
    0x4f00_0000,
    0xcf00_0000,
    0x4f80_0000,
    0x3dcc_cccd,
    0x3eaa_aaab,
    0x3fc0_0000,
    0xbfc0_0000,
    0x4020_0000,
    0x3f7f_ffff,
];
const F16_EDGE: &[u16] = &[
    0x0000, 0x8000, 0x3c00, 0xbc00, 0x3800, 0x4000, 0x0001, 0x8001, 0x03ff, 0x0400, 0x7bff, 0xfbff,
    0x7c00, 0xfc00, 0x7e00, 0xfe01, 0x7d01, 0x4248, 0x3e00, 0xbe00, 0x3bff, 0x5bf8, 0x6400,
];

fn random_f32_bits(rng: &mut Rng) -> u32 {
    match rng.below(10) {
        0..=2 => rng.pick(F32_EDGE),
        3..=6 => {
            // Normal-range values, mostly small magnitudes.
            let e = rng.below(30) as i32 - 15;
            let m = 1.0 + (rng.next_u64() % (1 << 23)) as f64 / f64::from(1u32 << 23);
            let v = m * 2f64.powi(e) * if rng.pct(50) { -1.0 } else { 1.0 };
            (v as f32).to_bits()
        }
        7 => {
            let v = (rng.below(65) as i32 - 32) as f32 * if rng.pct(30) { 0.5 } else { 1.0 };
            v.to_bits()
        }
        _ => rng.next_u64() as u32,
    }
}

fn random_f16_bits(rng: &mut Rng) -> u16 {
    match rng.below(10) {
        0..=2 => rng.pick(F16_EDGE),
        3..=6 => {
            let e = rng.below(16) as i32 - 8; // biased exponent 7..22 (normal)
            let m = rng.below(1 << 10) as u16;
            let s = if rng.pct(50) { 0x8000 } else { 0 };
            s | (((e + 15) as u16) << 10) | m
        }
        7 => f32_to_f16_bits((rng.below(33) as i32 - 16) as f32),
        _ => rng.next_u64() as u16,
    }
}

fn random_int_bits(rng: &mut Rng, width: u32) -> u64 {
    let mask = (1u64 << width) - 1;
    let min = 1u64 << (width - 1);
    match rng.below(10) {
        0 => 0,
        1 => 1,
        2 => mask,
        3 => min,
        4 => min - 1,
        5 => min + 1,
        6 => (rng.below(33) as i64 - 16) as u64 & mask,
        7 => (1u64 << rng.below(width as usize)) & mask,
        _ => rng.next_u64() & mask,
    }
}

fn random_bits(rng: &mut Rng, s: Sc) -> u64 {
    match s {
        Sc::Bool => u64::from(rng.pct(50)),
        Sc::F32 => u64::from(random_f32_bits(rng)),
        Sc::F16 => u64::from(random_f16_bits(rng)),
        _ => random_int_bits(rng, s.width()),
    }
}

/// One random input word: shaped for one of the lane types it may be read as (the low bits matter for narrow types).
fn random_input_word(rng: &mut Rng) -> u32 {
    match rng.below(7) {
        0 | 1 => random_f32_bits(rng),
        2 => {
            u32::from(random_f16_bits(rng))
                | if rng.pct(50) {
                    0
                } else {
                    (rng.next_u64() as u32) << 16
                }
        }
        3 => random_int_bits(rng, 32) as u32,
        4 => {
            random_int_bits(rng, 16) as u32
                | if rng.pct(50) {
                    0
                } else {
                    (rng.next_u64() as u32) << 16
                }
        }
        5 => {
            random_int_bits(rng, 8) as u32
                | if rng.pct(50) {
                    0
                } else {
                    (rng.next_u64() as u32) << 8
                }
        }
        _ => rng.next_u64() as u32,
    }
}

pub fn random_inputs(seed: u64) -> Vec<u32> {
    let mut rng = Rng::new(seed ^ 0x5eed_da7a);
    (0..THREADS * IN_WORDS)
        .map(|_| random_input_word(&mut rng))
        .collect()
}

// ---- Generator --------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum G {
    // integer
    IArith,
    UDivMod,
    SDivRemMod,
    SNegate,
    Shift,
    Bitwise,
    Not,
    BitFieldInsert,
    BitFieldExtract,
    BitReverse,
    BitCount,
    IntConvert,
    FToI,
    StructPart,
    GlslIntUnary,
    GlslIntMinMax,
    GlslIntClamp,
    GlslFind,
    GlslPack,
    // float
    FArith,
    FRemMod,
    FNegate,
    IToF,
    FConvert,
    Quantize,
    Dot,
    VectorTimesScalar,
    GlslFUnary,
    GlslFTrans,
    GlslFBinary,
    GlslFMinMax,
    GlslFClamp,
    GlslFMix,
    GlslSmoothStep,
    GlslFma,
    GlslLdexp,
    GlslLength,
    GlslCross,
    GlslNormalize,
    GlslFaceForward,
    GlslReflect,
    GlslRefract,
    GlslUnpack,
    // bool
    ICompare,
    FCompare,
    IsNanInf,
    Logical,
    LogicalNot,
    AnyAll,
    // any type
    Bitcast,
    Select,
    Phi,
    CopyObject,
    Extract,
    Construct,
    Shuffle,
    Insert,
    ExtractDynamic,
    InsertDynamic,
}

const GENS: &[G] = &[
    G::IArith,
    G::IArith,
    G::UDivMod,
    G::SDivRemMod,
    G::SNegate,
    G::Shift,
    G::Shift,
    G::Bitwise,
    G::Not,
    G::BitFieldInsert,
    G::BitFieldExtract,
    G::BitReverse,
    G::BitCount,
    G::IntConvert,
    G::IntConvert,
    G::FToI,
    G::StructPart,
    G::GlslIntUnary,
    G::GlslIntMinMax,
    G::GlslIntClamp,
    G::GlslFind,
    G::GlslPack,
    G::FArith,
    G::FArith,
    G::FArith,
    G::FRemMod,
    G::FNegate,
    G::IToF,
    G::FConvert,
    G::Quantize,
    G::Dot,
    G::VectorTimesScalar,
    G::GlslFUnary,
    G::GlslFUnary,
    G::GlslFTrans,
    G::GlslFTrans,
    G::GlslFBinary,
    G::GlslFMinMax,
    G::GlslFClamp,
    G::GlslFMix,
    G::GlslSmoothStep,
    G::GlslFma,
    G::GlslLdexp,
    G::GlslLength,
    G::GlslCross,
    G::GlslNormalize,
    G::GlslFaceForward,
    G::GlslReflect,
    G::GlslRefract,
    G::GlslUnpack,
    G::ICompare,
    G::ICompare,
    G::FCompare,
    G::FCompare,
    G::IsNanInf,
    G::Logical,
    G::LogicalNot,
    G::AnyAll,
    G::Bitcast,
    G::Bitcast,
    G::Select,
    G::Phi,
    G::CopyObject,
    G::Extract,
    G::Construct,
    G::Shuffle,
    G::Insert,
    G::ExtractDynamic,
    G::InsertDynamic,
];

const TRANS_TOL: Tol = Tol::Approx {
    rel: 1.0 / 512.0,
    abs: 1.0 / 4096.0,
};

struct Gen {
    rng: Rng,
    prog: Program,
    by_ty: HashMap<Ty, Vec<usize>>,
}

impl Gen {
    fn push(&mut self, ty: Ty, kind: Kind, tol: Tol, name: &'static str) -> usize {
        let i = self.prog.nodes.len();
        self.prog.nodes.push(Node {
            ty,
            kind,
            tol,
            name,
            sanitizer: false,
        });
        self.by_ty.entry(ty).or_default().push(i);
        i
    }
    fn core(
        &mut self,
        ty: Ty,
        opc: u16,
        args: Vec<usize>,
        lits: Vec<u32>,
        tol: Tol,
        name: &'static str,
    ) -> usize {
        self.push(
            ty,
            Kind::Core {
                op: opc,
                args,
                lits,
            },
            tol,
            name,
        )
    }
    fn glsl(&mut self, ty: Ty, ext: u32, args: Vec<usize>, tol: Tol, name: &'static str) -> usize {
        self.push(ty, Kind::Glsl { ext, args }, tol, name)
    }
    fn san(&mut self, i: usize) -> usize {
        self.prog.nodes[i].sanitizer = true;
        i
    }
    fn leaf(&mut self, ty: Ty) -> usize {
        let words = (0..ty.n).map(|_| self.rng.below(IN_WORDS) as u16).collect();
        self.push(ty, Kind::Leaf(words), Tol::Move, "Leaf")
    }
    fn constant(&mut self, ty: Ty) -> usize {
        let lanes = (0..ty.n)
            .map(|_| random_bits(&mut self.rng, ty.s))
            .collect();
        self.push(ty, Kind::Const(lanes), Tol::Move, "Const")
    }
    fn splat(&mut self, ty: Ty, bits: u64) -> usize {
        self.push(
            ty,
            Kind::Const(vec![bits & ty.s.mask(); ty.n as usize]),
            Tol::Move,
            "Const",
        )
    }
    fn splat_f(&mut self, ty: Ty, v: f64) -> usize {
        let bits = if ty.s == Sc::F16 {
            u64::from(f32_to_f16_bits(v as f32))
        } else {
            u64::from((v as f32).to_bits())
        };
        self.splat(ty, bits)
    }

    fn rand_int(&mut self) -> Sc {
        self.rng.pick(&[
            Sc::U8,
            Sc::I8,
            Sc::U16,
            Sc::I16,
            Sc::U32,
            Sc::I32,
            Sc::U32,
            Sc::I32,
        ])
    }
    fn rand_float(&mut self) -> Sc {
        if self.rng.pct(70) { Sc::F32 } else { Sc::F16 }
    }
    fn rand_sign(&mut self, width: u32) -> Sc {
        Sc::int(width, self.rng.pct(50))
    }
    fn rand_n(&mut self) -> u8 {
        self.rng.pick(&[1, 1, 2, 3, 4])
    }
    fn rand_ty(&mut self) -> Ty {
        let s = if self.rng.pct(8) {
            Sc::Bool
        } else {
            self.rng.pick(&ALL_SC)
        };
        Ty::new(s, self.rand_n())
    }

    /// A node of type `ty`: an existing one, a leaf, a constant or a new operation (`depth` levels deep at most).
    fn value(&mut self, ty: Ty, depth: u32) -> usize {
        if let Some(v) = self.by_ty.get(&ty)
            && !v.is_empty()
            && self.rng.pct(30)
        {
            let v = v.clone();
            return self.rng.pick(&v);
        }
        if depth == 0 || self.prog.nodes.len() >= MAX_NODES || self.rng.pct(12) {
            return if self.rng.pct(20) {
                self.constant(ty)
            } else {
                self.leaf(ty)
            };
        }
        for _ in 0..24 {
            let g = self.rng.pick(GENS);
            if let Some(i) = self.build(g, ty, depth - 1) {
                return i;
            }
        }
        self.leaf(ty)
    }

    // ---- sanitizers (all their nodes are compared too) ----

    fn bool_of(ty: Ty) -> Ty {
        ty.with(Sc::Bool)
    }
    /// `d == 0 ? 1 : d`, plus `a == MIN && d == -1 ? 1 : d` when `signed_div`.
    fn san_divisor(&mut self, a: usize, d: usize, signed_div: bool) -> usize {
        let (aty, dty) = (self.prog.nodes[a].ty, self.prog.nodes[d].ty);
        let bty = Self::bool_of(dty);
        let zero = self.splat(dty, 0);
        let mut bad = self.core(
            bty,
            op::OpIEqual,
            vec![d, zero],
            vec![],
            Tol::Exact,
            "IEqual",
        );
        self.san(bad);
        if signed_div {
            let min = self.splat(aty, 1u64 << (aty.s.width() - 1));
            let m1 = self.splat(dty, u64::MAX);
            let is_min = self.core(
                bty,
                op::OpIEqual,
                vec![a, min],
                vec![],
                Tol::Exact,
                "IEqual",
            );
            let is_m1 = self.core(bty, op::OpIEqual, vec![d, m1], vec![], Tol::Exact, "IEqual");
            let both = self.core(
                bty,
                op::OpLogicalAnd,
                vec![is_min, is_m1],
                vec![],
                Tol::Exact,
                "LogicalAnd",
            );
            bad = self.core(
                bty,
                op::OpLogicalOr,
                vec![bad, both],
                vec![],
                Tol::Exact,
                "LogicalOr",
            );
            for i in [is_min, is_m1, both, bad] {
                self.san(i);
            }
        }
        let one = self.splat(dty, 1);
        let r = self.core(
            dty,
            op::OpSelect,
            vec![bad, one, d],
            vec![],
            Tol::Move,
            "Select",
        );
        self.san(r)
    }
    fn san_and(&mut self, x: usize, mask: u64) -> usize {
        let ty = self.prog.nodes[x].ty;
        let m = self.splat(ty, mask);
        let r = self.core(
            ty,
            op::OpBitwiseAnd,
            vec![x, m],
            vec![],
            Tol::Exact,
            "BitwiseAnd",
        );
        self.san(r)
    }
    /// Scalar u32 index in [0, n).
    fn san_index(&mut self, idx: usize, n: u8) -> usize {
        if n.is_power_of_two() {
            return self.san_and(idx, u64::from(n) - 1);
        }
        let ty = self.prog.nodes[idx].ty;
        let c = self.splat(ty, u64::from(n));
        let r = self.core(ty, op::OpUMod, vec![idx, c], vec![], Tol::Exact, "UMod");
        self.san(r)
    }
    /// (offset, count) with offset + count <= width, both u32 scalars.
    fn san_bitfield(&mut self, off: usize, cnt: usize, width: u32) -> (usize, usize) {
        let off = self.san_and(off, u64::from(width - 1));
        let u = Ty::scalar(Sc::U32);
        let wp1 = self.splat(u, u64::from(width + 1));
        let room = self.core(u, op::OpISub, vec![wp1, off], vec![], Tol::Exact, "ISub");
        self.san(room);
        let cnt = self.core(u, op::OpUMod, vec![cnt, room], vec![], Tol::Exact, "UMod");
        (off, self.san(cnt))
    }
    /// `cmp(a, b) ? (a, b) : (b, a)`.
    fn san_order(&mut self, a: usize, b: usize, cmp: u16) -> (usize, usize) {
        let ty = self.prog.nodes[a].ty;
        let le = self.core(
            Self::bool_of(ty),
            cmp,
            vec![a, b],
            vec![],
            Tol::Exact,
            "Compare",
        );
        self.san(le);
        let lo = self.core(
            ty,
            op::OpSelect,
            vec![le, a, b],
            vec![],
            Tol::Move,
            "Select",
        );
        let hi = self.core(
            ty,
            op::OpSelect,
            vec![le, b, a],
            vec![],
            Tol::Move,
            "Select",
        );
        (self.san(lo), self.san(hi))
    }
    /// Float in the open interval (lo, hi), else `fallback`.
    fn san_frange(&mut self, x: usize, lo: f64, hi: f64, fallback: f64) -> usize {
        let ty = self.prog.nodes[x].ty;
        let bty = Self::bool_of(ty);
        let (clo, chi, cfb) = (
            self.splat_f(ty, lo),
            self.splat_f(ty, hi),
            self.splat_f(ty, fallback),
        );
        let gt = self.core(
            bty,
            op::OpFOrdGreaterThan,
            vec![x, clo],
            vec![],
            Tol::Exact,
            "FOrdGreaterThan",
        );
        let lt = self.core(
            bty,
            op::OpFOrdLessThan,
            vec![x, chi],
            vec![],
            Tol::Exact,
            "FOrdLessThan",
        );
        let ok = self.core(
            bty,
            op::OpLogicalAnd,
            vec![gt, lt],
            vec![],
            Tol::Exact,
            "LogicalAnd",
        );
        let r = self.core(
            ty,
            op::OpSelect,
            vec![ok, x, cfb],
            vec![],
            Tol::Move,
            "Select",
        );
        for i in [gt, lt, ok] {
            self.san(i);
        }
        self.san(r)
    }
    /// Components with lo < |x| < hi, else 1 (geometric functions: no overflow, no zero vector).
    fn san_geom(&mut self, x: usize) -> usize {
        let ty = self.prog.nodes[x].ty;
        let (lo, hi) = if ty.s == Sc::F16 {
            (1.0 / 64.0, 64.0)
        } else {
            (1.0 / 4096.0, 4096.0)
        };
        let bty = Self::bool_of(ty);
        let a = self.glsl(ty, glsl::FAbs, vec![x], Tol::Exact, "FAbs");
        let (clo, chi, one) = (
            self.splat_f(ty, lo),
            self.splat_f(ty, hi),
            self.splat_f(ty, 1.0),
        );
        let gt = self.core(
            bty,
            op::OpFOrdGreaterThan,
            vec![a, clo],
            vec![],
            Tol::Exact,
            "FOrdGreaterThan",
        );
        let lt = self.core(
            bty,
            op::OpFOrdLessThan,
            vec![a, chi],
            vec![],
            Tol::Exact,
            "FOrdLessThan",
        );
        let ok = self.core(
            bty,
            op::OpLogicalAnd,
            vec![gt, lt],
            vec![],
            Tol::Exact,
            "LogicalAnd",
        );
        let r = self.core(
            ty,
            op::OpSelect,
            vec![ok, x, one],
            vec![],
            Tol::Move,
            "Select",
        );
        for i in [a, gt, lt, ok] {
            self.san(i);
        }
        self.san(r)
    }

    fn build(&mut self, g: G, ty: Ty, d: u32) -> Option<usize> {
        let s = ty.s;
        let n = ty.n;
        let w = s.width();
        let int = s.is_int();
        let fl = s.is_float();
        let u32s = Ty::scalar(Sc::U32);
        Some(match g {
            G::IArith if int => {
                let opc = self.rng.pick(&[op::OpIAdd, op::OpISub, op::OpIMul]);
                let (ta, tb) = (ty.with(self.rand_sign(w)), ty.with(self.rand_sign(w)));
                let (a, b) = (self.value(ta, d), self.value(tb, d));
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::UDivMod if int && !s.signed() => {
                let opc = self.rng.pick(&[op::OpUDiv, op::OpUMod]);
                let a = self.value(ty, d);
                let b = self.value(ty, d);
                let b = self.san_divisor(a, b, false);
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::SDivRemMod if int => {
                let opc = self.rng.pick(&[op::OpSDiv, op::OpSRem, op::OpSMod]);
                let (ta, tb) = (ty.with(self.rand_sign(w)), ty.with(self.rand_sign(w)));
                let a = self.value(ta, d);
                let b = self.value(tb, d);
                let b = self.san_divisor(a, b, true);
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::SNegate if int => {
                let a = {
                    let t = ty.with(self.rand_sign(w));
                    self.value(t, d)
                };
                self.core(ty, op::OpSNegate, vec![a], vec![], Tol::Exact, "SNegate")
            }
            G::Shift if int => {
                let opc = self.rng.pick(&[
                    op::OpShiftLeftLogical,
                    op::OpShiftRightLogical,
                    op::OpShiftRightArithmetic,
                ]);
                let base = {
                    let t = ty.with(self.rand_sign(w));
                    self.value(t, d)
                };
                let sty = ty.with(self.rand_int());
                let sh = self.value(sty, d);
                let sh = self.san_and(sh, u64::from(w - 1));
                self.core(ty, opc, vec![base, sh], vec![], Tol::Exact, op_name(opc))
            }
            G::Bitwise if int => {
                let opc = self
                    .rng
                    .pick(&[op::OpBitwiseAnd, op::OpBitwiseOr, op::OpBitwiseXor]);
                let (ta, tb) = (ty.with(self.rand_sign(w)), ty.with(self.rand_sign(w)));
                let (a, b) = (self.value(ta, d), self.value(tb, d));
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::Not if int => {
                let a = {
                    let t = ty.with(self.rand_sign(w));
                    self.value(t, d)
                };
                self.core(ty, op::OpNot, vec![a], vec![], Tol::Exact, "Not")
            }
            G::BitFieldInsert if int => {
                let base = self.value(ty, d);
                let ins = self.value(ty, d);
                let (o, c) = (self.value(u32s, d), self.value(u32s, d));
                let (o, c) = self.san_bitfield(o, c, w);
                self.core(
                    ty,
                    op::OpBitFieldInsert,
                    vec![base, ins, o, c],
                    vec![],
                    Tol::Exact,
                    "BitFieldInsert",
                )
            }
            G::BitFieldExtract if int => {
                let opc = self
                    .rng
                    .pick(&[op::OpBitFieldSExtract, op::OpBitFieldUExtract]);
                let base = self.value(ty, d);
                let (o, c) = (self.value(u32s, d), self.value(u32s, d));
                let (o, c) = self.san_bitfield(o, c, w);
                self.core(ty, opc, vec![base, o, c], vec![], Tol::Exact, op_name(opc))
            }
            G::BitReverse if int => {
                let a = self.value(ty, d);
                self.core(
                    ty,
                    op::OpBitReverse,
                    vec![a],
                    vec![],
                    Tol::Exact,
                    "BitReverse",
                )
            }
            G::BitCount if int => {
                let a = {
                    let t = ty.with(self.rand_sign(w));
                    self.value(t, d)
                };
                self.core(ty, op::OpBitCount, vec![a], vec![], Tol::Exact, "BitCount")
            }
            G::IntConvert if int => {
                let sw = self.rng.pick(
                    &[8u32, 16, 32]
                        .into_iter()
                        .filter(|&x| x != w)
                        .collect::<Vec<_>>(),
                );
                let a = {
                    let t = ty.with(self.rand_sign(sw));
                    self.value(t, d)
                };
                if !s.signed() && self.rng.pct(50) {
                    self.core(ty, op::OpUConvert, vec![a], vec![], Tol::Exact, "UConvert")
                } else {
                    self.core(ty, op::OpSConvert, vec![a], vec![], Tol::Exact, "SConvert")
                }
            }
            G::FToI if int => {
                let fty = ty.with(self.rand_float());
                let x = self.value(fty, d);
                let unsigned = !s.signed() && self.rng.pct(60);
                let (lo, hi) = if unsigned {
                    (-1.0, 2f64.powi(w as i32))
                } else {
                    (-(2f64.powi(w as i32 - 1)) - 1.0, 2f64.powi(w as i32 - 1))
                };
                let lim = if fty.s == Sc::F16 {
                    65504.0
                } else {
                    f64::from(f32::MAX)
                };
                let x = self.san_frange(x, lo.max(-lim), hi.min(lim), 0.0);
                if unsigned {
                    self.core(
                        ty,
                        op::OpConvertFToU,
                        vec![x],
                        vec![],
                        Tol::Exact,
                        "ConvertFToU",
                    )
                } else {
                    self.core(
                        ty,
                        op::OpConvertFToS,
                        vec![x],
                        vec![],
                        Tol::Exact,
                        "ConvertFToS",
                    )
                }
            }
            G::StructPart if int => {
                let opc = self.rng.pick(&[
                    op::OpIAddCarry,
                    op::OpISubBorrow,
                    op::OpUMulExtended,
                    op::OpSMulExtended,
                ]);
                if opc != op::OpSMulExtended && s.signed() {
                    return None;
                }
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                let member = self.rng.below(2) as u32;
                self.push(
                    ty,
                    Kind::StructPart {
                        op: opc,
                        args: vec![a, b],
                        member,
                    },
                    Tol::Exact,
                    op_name(opc),
                )
            }
            G::GlslIntUnary if int => {
                let (ext, name) = self
                    .rng
                    .pick(&[(glsl::SAbs, "SAbs"), (glsl::SSign, "SSign")]);
                let a = self.value(ty, d);
                self.glsl(ty, ext, vec![a], Tol::Exact, name)
            }
            G::GlslIntMinMax if int => {
                let (ext, name) = self.rng.pick(&[
                    (glsl::UMin, "UMin"),
                    (glsl::SMin, "SMin"),
                    (glsl::UMax, "UMax"),
                    (glsl::SMax, "SMax"),
                ]);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.glsl(ty, ext, vec![a, b], Tol::Exact, name)
            }
            G::GlslIntClamp if int => {
                let signed_cmp = self.rng.pct(50);
                let (ext, name, cmp) = if signed_cmp {
                    (glsl::SClamp, "SClamp", op::OpSLessThanEqual)
                } else {
                    (glsl::UClamp, "UClamp", op::OpULessThanEqual)
                };
                let x = self.value(ty, d);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                let (lo, hi) = self.san_order(a, b, cmp);
                self.glsl(ty, ext, vec![x, lo, hi], Tol::Exact, name)
            }
            G::GlslFind if int && w == 32 => {
                let (ext, name) = self.rng.pick(&[
                    (glsl::FindILsb, "FindILsb"),
                    (glsl::FindSMsb, "FindSMsb"),
                    (glsl::FindUMsb, "FindUMsb"),
                ]);
                let a = {
                    let t = ty.with(self.rand_sign(32));
                    self.value(t, d)
                };
                self.glsl(ty, ext, vec![a], Tol::Exact, name)
            }
            G::GlslPack if int && w == 32 && n == 1 => {
                let (ext, name, vn) = self.rng.pick(&[
                    (glsl::PackSnorm4x8, "PackSnorm4x8", 4u8),
                    (glsl::PackUnorm4x8, "PackUnorm4x8", 4),
                    (glsl::PackSnorm2x16, "PackSnorm2x16", 2),
                    (glsl::PackUnorm2x16, "PackUnorm2x16", 2),
                    (glsl::PackHalf2x16, "PackHalf2x16", 2),
                ]);
                let v = self.value(Ty::new(Sc::F32, vn), d);
                self.glsl(ty, ext, vec![v], Tol::Exact, name)
            }
            G::FArith if fl => {
                let opc = self
                    .rng
                    .pick(&[op::OpFAdd, op::OpFSub, op::OpFMul, op::OpFDiv]);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                let tol = if opc == op::OpFDiv {
                    Tol::Ulps(4)
                } else {
                    Tol::Ulps(2)
                };
                self.core(ty, opc, vec![a, b], vec![], tol, op_name(opc))
            }
            G::FRemMod if fl => {
                let opc = self.rng.pick(&[op::OpFRem, op::OpFMod]);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.core(ty, opc, vec![a, b], vec![], Tol::Ulps(4), op_name(opc))
            }
            G::FNegate if fl => {
                let a = self.value(ty, d);
                self.core(ty, op::OpFNegate, vec![a], vec![], Tol::Exact, "FNegate")
            }
            G::IToF if fl => {
                let ity = ty.with(self.rand_int());
                let a = self.value(ity, d);
                let opc = if self.rng.pct(50) {
                    op::OpConvertSToF
                } else {
                    op::OpConvertUToF
                };
                self.core(ty, opc, vec![a], vec![], Tol::Exact, op_name(opc))
            }
            G::FConvert if fl => {
                let a = self.value(ty.with(Sc::float(48 - w)), d);
                self.core(ty, op::OpFConvert, vec![a], vec![], Tol::Exact, "FConvert")
            }
            G::Quantize if s == Sc::F32 => {
                let a = self.value(ty, d);
                self.core(
                    ty,
                    op::OpQuantizeToF16,
                    vec![a],
                    vec![],
                    Tol::Exact,
                    "QuantizeToF16",
                )
            }
            G::Dot if fl && n == 1 => {
                let vty = Ty::new(s, 2 + self.rng.below(3) as u8);
                let (a, b) = (self.value(vty, d), self.value(vty, d));
                self.core(ty, op::OpDot, vec![a, b], vec![], Tol::Ulps(8), "Dot")
            }
            G::VectorTimesScalar if fl && n > 1 => {
                let (a, b) = (self.value(ty, d), self.value(ty.elem(), d));
                self.core(
                    ty,
                    op::OpVectorTimesScalar,
                    vec![a, b],
                    vec![],
                    Tol::Ulps(2),
                    "VectorTimesScalar",
                )
            }
            G::GlslFUnary if fl => {
                let (ext, name, tol) = self.rng.pick(&[
                    (glsl::Round, "Round", Tol::Exact),
                    (glsl::RoundEven, "RoundEven", Tol::Exact),
                    (glsl::Trunc, "Trunc", Tol::Exact),
                    (glsl::FAbs, "FAbs", Tol::Exact),
                    (glsl::FSign, "FSign", Tol::Exact),
                    (glsl::Floor, "Floor", Tol::Exact),
                    (glsl::Ceil, "Ceil", Tol::Exact),
                    (glsl::Fract, "Fract", Tol::Ulps(2)),
                    (glsl::Radians, "Radians", Tol::Ulps(2)),
                    (glsl::Degrees, "Degrees", Tol::Ulps(2)),
                ]);
                let a = self.value(ty, d);
                self.glsl(ty, ext, vec![a], tol, name)
            }
            G::GlslFTrans if fl => {
                let (ext, name) = self.rng.pick(&[
                    (glsl::Sin, "Sin"),
                    (glsl::Cos, "Cos"),
                    (glsl::Tan, "Tan"),
                    (glsl::Asin, "Asin"),
                    (glsl::Acos, "Acos"),
                    (glsl::Atan, "Atan"),
                    (glsl::Sinh, "Sinh"),
                    (glsl::Cosh, "Cosh"),
                    (glsl::Tanh, "Tanh"),
                    (glsl::Asinh, "Asinh"),
                    (glsl::Acosh, "Acosh"),
                    (glsl::Atanh, "Atanh"),
                    (glsl::Exp, "Exp"),
                    (glsl::Log, "Log"),
                    (glsl::Exp2, "Exp2"),
                    (glsl::Log2, "Log2"),
                    (glsl::Sqrt, "Sqrt"),
                    (glsl::InverseSqrt, "InverseSqrt"),
                ]);
                let a = self.value(ty, d);
                self.glsl(ty, ext, vec![a], TRANS_TOL, name)
            }
            G::GlslFBinary if fl => {
                let (ext, name, tol) = self.rng.pick(&[
                    (glsl::Atan2, "Atan2", TRANS_TOL),
                    (glsl::Pow, "Pow", TRANS_TOL),
                    (glsl::Step, "Step", Tol::Exact),
                ]);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.glsl(ty, ext, vec![a, b], tol, name)
            }
            G::GlslFMinMax if fl => {
                let (ext, name) = self.rng.pick(&[
                    (glsl::FMin, "FMin"),
                    (glsl::FMax, "FMax"),
                    (glsl::NMin, "NMin"),
                    (glsl::NMax, "NMax"),
                ]);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.glsl(ty, ext, vec![a, b], Tol::Exact, name)
            }
            G::GlslFClamp if fl => {
                let (ext, name) = if self.rng.pct(50) {
                    (glsl::FClamp, "FClamp")
                } else {
                    (glsl::NClamp, "NClamp")
                };
                let x = self.value(ty, d);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                let (lo, hi) = self.san_order(a, b, op::OpFOrdLessThanEqual);
                self.glsl(ty, ext, vec![x, lo, hi], Tol::Exact, name)
            }
            G::GlslFMix if fl => {
                let (x, y, a) = (self.value(ty, d), self.value(ty, d), self.value(ty, d));
                self.glsl(ty, glsl::FMix, vec![x, y, a], Tol::Ulps(8), "FMix")
            }
            G::GlslSmoothStep if fl => {
                let (e0, e1, x) = (self.value(ty, d), self.value(ty, d), self.value(ty, d));
                self.glsl(
                    ty,
                    glsl::SmoothStep,
                    vec![e0, e1, x],
                    TRANS_TOL,
                    "SmoothStep",
                )
            }
            G::GlslFma if fl => {
                let (a, b, c) = (self.value(ty, d), self.value(ty, d), self.value(ty, d));
                self.glsl(ty, glsl::Fma, vec![a, b, c], Tol::Ulps(2), "Fma")
            }
            G::GlslLdexp if fl => {
                let x = self.value(ty, d);
                let e = {
                    let t = ty.with(self.rand_int());
                    self.value(t, d)
                };
                self.glsl(ty, glsl::Ldexp, vec![x, e], Tol::Exact, "Ldexp")
            }
            G::GlslLength if fl && n == 1 => {
                let vty = Ty::new(s, self.rand_n());
                let distance = self.rng.pct(40);
                let a = self.value(vty, d);
                let a = self.san_geom(a);
                if distance {
                    let b = self.value(vty, d);
                    let b = self.san_geom(b);
                    self.glsl(ty, glsl::Distance, vec![a, b], TRANS_TOL, "Distance")
                } else {
                    self.glsl(ty, glsl::Length, vec![a], TRANS_TOL, "Length")
                }
            }
            G::GlslCross if fl && n == 3 => {
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                let (a, b) = (self.san_geom(a), self.san_geom(b));
                self.glsl(ty, glsl::Cross, vec![a, b], Tol::Ulps(8), "Cross")
            }
            G::GlslNormalize if fl => {
                let a = self.value(ty, d);
                let a = self.san_geom(a);
                self.glsl(ty, glsl::Normalize, vec![a], TRANS_TOL, "Normalize")
            }
            G::GlslFaceForward if fl => {
                let (nn, i, nr) = (self.value(ty, d), self.value(ty, d), self.value(ty, d));
                let (nn, i, nr) = (self.san_geom(nn), self.san_geom(i), self.san_geom(nr));
                self.glsl(
                    ty,
                    glsl::FaceForward,
                    vec![nn, i, nr],
                    Tol::Exact,
                    "FaceForward",
                )
            }
            G::GlslReflect if fl => {
                let (i, nn) = (self.value(ty, d), self.value(ty, d));
                let (i, nn) = (self.san_geom(i), self.san_geom(nn));
                self.glsl(ty, glsl::Reflect, vec![i, nn], TRANS_TOL, "Reflect")
            }
            G::GlslRefract if fl => {
                let (i, nn) = (self.value(ty, d), self.value(ty, d));
                let (i, nn) = (self.san_geom(i), self.san_geom(nn));
                let eta = self.value(ty.elem(), d);
                let eta = self.san_frange(eta, -4.0, 4.0, 0.5);
                self.glsl(ty, glsl::Refract, vec![i, nn, eta], TRANS_TOL, "Refract")
            }
            G::GlslUnpack if s == Sc::F32 && (n == 2 || n == 4) => {
                let (ext, name) = if n == 2 {
                    self.rng.pick(&[
                        (glsl::UnpackSnorm2x16, "UnpackSnorm2x16"),
                        (glsl::UnpackUnorm2x16, "UnpackUnorm2x16"),
                        (glsl::UnpackHalf2x16, "UnpackHalf2x16"),
                    ])
                } else {
                    self.rng.pick(&[
                        (glsl::UnpackSnorm4x8, "UnpackSnorm4x8"),
                        (glsl::UnpackUnorm4x8, "UnpackUnorm4x8"),
                    ])
                };
                let p = {
                    let t = Ty::scalar(self.rand_sign(32));
                    self.value(t, d)
                };
                self.glsl(ty, ext, vec![p], Tol::Exact, name)
            }
            G::ICompare if s == Sc::Bool => {
                let opc = self.rng.pick(&[
                    op::OpIEqual,
                    op::OpINotEqual,
                    op::OpUGreaterThan,
                    op::OpSGreaterThan,
                    op::OpUGreaterThanEqual,
                    op::OpSGreaterThanEqual,
                    op::OpULessThan,
                    op::OpSLessThan,
                    op::OpULessThanEqual,
                    op::OpSLessThanEqual,
                ]);
                let iw = self.rand_int().width();
                let (ta, tb) = (
                    Ty::new(self.rand_sign(iw), n),
                    Ty::new(self.rand_sign(iw), n),
                );
                let (a, b) = (self.value(ta, d), self.value(tb, d));
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::FCompare if s == Sc::Bool => {
                let opc = self.rng.pick(&[
                    op::OpFOrdEqual,
                    op::OpFUnordEqual,
                    op::OpFOrdNotEqual,
                    op::OpFUnordNotEqual,
                    op::OpFOrdLessThan,
                    op::OpFUnordLessThan,
                    op::OpFOrdGreaterThan,
                    op::OpFUnordGreaterThan,
                    op::OpFOrdLessThanEqual,
                    op::OpFUnordLessThanEqual,
                    op::OpFOrdGreaterThanEqual,
                    op::OpFUnordGreaterThanEqual,
                ]);
                let fty = Ty::new(self.rand_float(), n);
                let (a, b) = (self.value(fty, d), self.value(fty, d));
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::IsNanInf if s == Sc::Bool => {
                let opc = if self.rng.pct(50) {
                    op::OpIsNan
                } else {
                    op::OpIsInf
                };
                let a = {
                    let t = Ty::new(self.rand_float(), n);
                    self.value(t, d)
                };
                self.core(ty, opc, vec![a], vec![], Tol::Exact, op_name(opc))
            }
            G::Logical if s == Sc::Bool => {
                let opc = self.rng.pick(&[
                    op::OpLogicalAnd,
                    op::OpLogicalOr,
                    op::OpLogicalEqual,
                    op::OpLogicalNotEqual,
                ]);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.core(ty, opc, vec![a, b], vec![], Tol::Exact, op_name(opc))
            }
            G::LogicalNot if s == Sc::Bool => {
                let a = self.value(ty, d);
                self.core(
                    ty,
                    op::OpLogicalNot,
                    vec![a],
                    vec![],
                    Tol::Exact,
                    "LogicalNot",
                )
            }
            G::AnyAll if s == Sc::Bool && n == 1 => {
                let opc = if self.rng.pct(50) {
                    op::OpAny
                } else {
                    op::OpAll
                };
                let a = {
                    let t = Ty::new(Sc::Bool, 2 + self.rng.below(3) as u8);
                    self.value(t, d)
                };
                self.core(ty, opc, vec![a], vec![], Tol::Exact, op_name(opc))
            }
            G::Bitcast if s != Sc::Bool => {
                let mut cands = Vec::new();
                for &cs in &ALL_SC {
                    for cn in 1..=4u8 {
                        let c = Ty::new(cs, cn);
                        if c.bits() == ty.bits() && c != ty {
                            cands.push(c);
                        }
                    }
                }
                if cands.is_empty() {
                    return None;
                }
                let from = self.rng.pick(&cands);
                let a = self.value(from, d);
                self.core(ty, op::OpBitcast, vec![a], vec![], Tol::Move, "Bitcast")
            }
            G::Select => {
                let c = self.value(Ty::new(Sc::Bool, n), d);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.core(ty, op::OpSelect, vec![c, a, b], vec![], Tol::Move, "Select")
            }
            G::Phi => {
                let c = self.value(Ty::scalar(Sc::Bool), d);
                let (a, b) = (self.value(ty, d), self.value(ty, d));
                self.push(
                    ty,
                    Kind::Phi {
                        args: vec![c, a, b],
                    },
                    Tol::Move,
                    "Phi",
                )
            }
            G::CopyObject => {
                let a = self.value(ty, d);
                self.core(
                    ty,
                    op::OpCopyObject,
                    vec![a],
                    vec![],
                    Tol::Move,
                    "CopyObject",
                )
            }
            G::Extract if n == 1 => {
                let vn = 2 + self.rng.below(3) as u8;
                let v = self.value(Ty::new(s, vn), d);
                let idx = self.rng.below(vn as usize) as u32;
                self.core(
                    ty,
                    op::OpCompositeExtract,
                    vec![v],
                    vec![idx],
                    Tol::Move,
                    "CompositeExtract",
                )
            }
            G::Construct if n > 1 => {
                let mut parts = Vec::new();
                let mut left = n;
                while left > 0 {
                    let k = if left >= 2 && self.rng.pct(35) {
                        2 + self.rng.below(left as usize - 1) as u8
                    } else {
                        1
                    };
                    let k = if k == n { 1 } else { k };
                    parts.push(self.value(Ty::new(s, k), d));
                    left -= k;
                }
                self.core(
                    ty,
                    op::OpCompositeConstruct,
                    parts,
                    vec![],
                    Tol::Move,
                    "CompositeConstruct",
                )
            }
            G::Shuffle if n > 1 => {
                let (n1, n2) = (2 + self.rng.below(3) as u8, 2 + self.rng.below(3) as u8);
                let (a, b) = (self.value(Ty::new(s, n1), d), self.value(Ty::new(s, n2), d));
                let lits = (0..n)
                    .map(|_| self.rng.below(usize::from(n1 + n2)) as u32)
                    .collect();
                self.core(
                    ty,
                    op::OpVectorShuffle,
                    vec![a, b],
                    lits,
                    Tol::Move,
                    "VectorShuffle",
                )
            }
            G::Insert if n > 1 => {
                let (obj, comp) = (self.value(ty.elem(), d), self.value(ty, d));
                let idx = self.rng.below(n as usize) as u32;
                self.core(
                    ty,
                    op::OpCompositeInsert,
                    vec![obj, comp],
                    vec![idx],
                    Tol::Move,
                    "CompositeInsert",
                )
            }
            G::ExtractDynamic if n == 1 => {
                let vn = 2 + self.rng.below(3) as u8;
                let v = self.value(Ty::new(s, vn), d);
                let i = self.value(u32s, d);
                let i = self.san_index(i, vn);
                self.core(
                    ty,
                    op::OpVectorExtractDynamic,
                    vec![v, i],
                    vec![],
                    Tol::Move,
                    "VectorExtractDynamic",
                )
            }
            G::InsertDynamic if n > 1 => {
                let (v, obj) = (self.value(ty, d), self.value(ty.elem(), d));
                let i = self.value(u32s, d);
                let i = self.san_index(i, n);
                self.core(
                    ty,
                    op::OpVectorInsertDynamic,
                    vec![v, obj, i],
                    vec![],
                    Tol::Move,
                    "VectorInsertDynamic",
                )
            }
            _ => return None,
        })
    }
}

fn op_name(opc: u16) -> &'static str {
    crate::spirv_grammar::OPCODES
        .iter()
        .find(|(_, o)| *o == opc)
        .map_or("Op?", |(n, _)| n.strip_prefix("Op").unwrap_or(n))
}

/// The program for `seed`.
pub fn generate(seed: u64) -> Program {
    let mut g = Gen {
        rng: Rng::new(seed),
        prog: Program::default(),
        by_ty: HashMap::new(),
    };
    let roots = 2 + g.rng.below(5);
    for _ in 0..roots {
        let ty = g.rand_ty();
        let depth = 2 + g.rng.below(3) as u32;
        g.value(ty, depth);
    }
    g.prog
}

// ---- SPIR-V emission --------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TyKey {
    Void,
    VoidFn,
    Val(Ty),
    Struct2(Ty),
    RtArr,
    Block,
    PtrSbBlock,
    PtrSbU32,
    PtrInV3,
}

struct Emitter {
    bound: u32,
    caps: BTreeSet<u32>,
    decorations: Vec<u32>,
    globals: Vec<u32>,
    body: Vec<u32>,
    types: HashMap<TyKey, u32>,
    consts: HashMap<(Ty, u64), u32>,
    composite_consts: HashMap<(Ty, Vec<u64>), u32>,
}

fn ins(out: &mut Vec<u32>, opc: u16, operands: &[u32]) {
    out.push(((operands.len() as u32 + 1) << 16) | u32::from(opc));
    out.extend_from_slice(operands);
}

fn str_words(s: &str) -> Vec<u32> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

impl Emitter {
    fn id(&mut self) -> u32 {
        self.bound += 1;
        self.bound - 1
    }
    fn ty(&mut self, k: TyKey) -> u32 {
        if let Some(&id) = self.types.get(&k) {
            return id;
        }
        let words: Vec<u32>;
        let opc;
        match k {
            TyKey::Void => {
                opc = op::OpTypeVoid;
                words = vec![];
            }
            TyKey::VoidFn => {
                let v = self.ty(TyKey::Void);
                opc = op::OpTypeFunction;
                words = vec![v];
            }
            TyKey::Val(t) if t.n > 1 => {
                let e = self.ty(TyKey::Val(t.elem()));
                opc = op::OpTypeVector;
                words = vec![e, u32::from(t.n)];
            }
            TyKey::Val(t) => {
                match t.s {
                    Sc::U8 | Sc::I8 => {
                        self.caps.insert(39); // Int8
                    }
                    Sc::U16 | Sc::I16 => {
                        self.caps.insert(22); // Int16
                    }
                    Sc::F16 => {
                        self.caps.insert(9); // Float16
                    }
                    _ => {}
                }
                match t.s {
                    Sc::Bool => {
                        opc = op::OpTypeBool;
                        words = vec![];
                    }
                    Sc::F16 | Sc::F32 => {
                        opc = op::OpTypeFloat;
                        words = vec![t.s.width()];
                    }
                    _ => {
                        opc = op::OpTypeInt;
                        words = vec![t.s.width(), u32::from(t.s.signed())];
                    }
                }
            }
            TyKey::Struct2(t) => {
                let m = self.ty(TyKey::Val(t));
                opc = op::OpTypeStruct;
                words = vec![m, m];
            }
            TyKey::RtArr => {
                let u = self.ty(TyKey::Val(Ty::scalar(Sc::U32)));
                opc = op::OpTypeRuntimeArray;
                words = vec![u];
            }
            TyKey::Block => {
                let a = self.ty(TyKey::RtArr);
                opc = op::OpTypeStruct;
                words = vec![a];
            }
            TyKey::PtrSbBlock => {
                let b = self.ty(TyKey::Block);
                opc = op::OpTypePointer;
                words = vec![12, b]; // StorageBuffer
            }
            TyKey::PtrSbU32 => {
                let u = self.ty(TyKey::Val(Ty::scalar(Sc::U32)));
                opc = op::OpTypePointer;
                words = vec![12, u];
            }
            TyKey::PtrInV3 => {
                let v = self.ty(TyKey::Val(Ty::new(Sc::U32, 3)));
                opc = op::OpTypePointer;
                words = vec![1, v]; // Input
            }
        }
        let id = self.id();
        let mut w = vec![id];
        w.extend(words);
        ins(&mut self.globals, opc, &w);
        self.types.insert(k, id);
        id
    }
    fn scalar_const(&mut self, s: Sc, bits: u64) -> u32 {
        let t = Ty::scalar(s);
        let bits = bits & s.mask();
        if let Some(&id) = self.consts.get(&(t, bits)) {
            return id;
        }
        let ty = self.ty(TyKey::Val(t));
        let id = self.id();
        if s == Sc::Bool {
            ins(
                &mut self.globals,
                if bits != 0 {
                    op::OpConstantTrue
                } else {
                    op::OpConstantFalse
                },
                &[ty, id],
            );
        } else {
            // Narrow literals: signed integers are sign-extended to the word, everything else zero-extended.
            let word = if s.signed() && s.width() < 32 && bits >> (s.width() - 1) & 1 == 1 {
                (bits | !s.mask()) as u32
            } else {
                bits as u32
            };
            ins(&mut self.globals, op::OpConstant, &[ty, id, word]);
        }
        self.consts.insert((t, bits), id);
        id
    }
    fn const_of(&mut self, t: Ty, lanes: &[u64]) -> u32 {
        if t.n == 1 {
            return self.scalar_const(t.s, lanes[0]);
        }
        let key = (t, lanes.to_vec());
        if let Some(&id) = self.composite_consts.get(&key) {
            return id;
        }
        let parts: Vec<u32> = lanes.iter().map(|&b| self.scalar_const(t.s, b)).collect();
        let ty = self.ty(TyKey::Val(t));
        let id = self.id();
        let mut w = vec![ty, id];
        w.extend(parts);
        ins(&mut self.globals, op::OpConstantComposite, &w);
        self.composite_consts.insert(key, id);
        id
    }
    fn u32c(&mut self, v: u32) -> u32 {
        self.scalar_const(Sc::U32, u64::from(v))
    }
}

/// Where each node's lanes land in a thread's output words.
#[derive(Clone, Debug)]
pub struct Layout {
    pub first_word: Vec<usize>,
    pub words_per_thread: usize,
}

/// SPIR-V words for `prog`, and the output layout.
pub fn emit(prog: &Program) -> (Vec<u32>, Layout) {
    let mut e = Emitter {
        bound: 1,
        caps: BTreeSet::from([1]), // Shader
        decorations: Vec::new(),
        globals: Vec::new(),
        body: Vec::new(),
        types: HashMap::new(),
        consts: HashMap::new(),
        composite_consts: HashMap::new(),
    };
    let glsl_set = e.id();
    let main = e.id();
    let gid_var = e.id();
    let in_var = e.id();
    let out_var = e.id();
    let void_fn = e.ty(TyKey::VoidFn);
    let void = e.ty(TyKey::Void);
    let u32t = e.ty(TyKey::Val(Ty::scalar(Sc::U32)));
    let ptr_in = e.ty(TyKey::PtrInV3);
    let rtarr = e.ty(TyKey::RtArr);
    let block = e.ty(TyKey::Block);
    let ptr_block = e.ty(TyKey::PtrSbBlock);
    let ptr_u32 = e.ty(TyKey::PtrSbU32);
    let v3u = e.ty(TyKey::Val(Ty::new(Sc::U32, 3)));
    ins(&mut e.globals, op::OpVariable, &[ptr_in, gid_var, 1]);
    ins(&mut e.globals, op::OpVariable, &[ptr_block, in_var, 12]);
    ins(&mut e.globals, op::OpVariable, &[ptr_block, out_var, 12]);
    for d in [
        vec![gid_var, 11, 28], // BuiltIn GlobalInvocationId
        vec![rtarr, 6, 4],     // ArrayStride 4
        vec![block, 2],        // Block
        vec![in_var, 34, 0],
        vec![in_var, 33, 0],
        vec![in_var, 24], // NonWritable
        vec![out_var, 34, 0],
        vec![out_var, 33, 1],
    ] {
        ins(&mut e.decorations, op::OpDecorate, &d);
    }
    ins(&mut e.decorations, op::OpMemberDecorate, &[block, 0, 35, 0]); // Offset 0

    let mut words_per_thread = 0;
    let mut first_word = Vec::with_capacity(prog.nodes.len());
    for n in &prog.nodes {
        first_word.push(words_per_thread);
        words_per_thread += n.ty.n as usize;
    }

    // Body prologue: thread index, input / output bases.
    let label = e.id();
    ins(&mut e.body, op::OpLabel, &[label]);
    let gid = e.id();
    ins(&mut e.body, op::OpLoad, &[v3u, gid, gid_var]);
    let gx = e.id();
    ins(&mut e.body, op::OpCompositeExtract, &[u32t, gx, gid, 0]);
    let (inw, outw) = (e.u32c(IN_WORDS as u32), e.u32c(words_per_thread as u32));
    let base_in = e.id();
    ins(&mut e.body, op::OpIMul, &[u32t, base_in, gx, inw]);
    let base_out = e.id();
    ins(&mut e.body, op::OpIMul, &[u32t, base_out, gx, outw]);
    let zero = e.u32c(0);

    let mut word_ids: HashMap<u16, u32> = HashMap::new();
    let mut ids: Vec<u32> = Vec::with_capacity(prog.nodes.len());
    for node in &prog.nodes {
        let t = node.ty;
        let tid = e.ty(TyKey::Val(t));
        let id = match &node.kind {
            Kind::Leaf(words) => {
                let mut lanes = Vec::new();
                for &wi in words {
                    let w = if let Some(&w) = word_ids.get(&wi) {
                        w
                    } else {
                        let k = e.u32c(u32::from(wi));
                        let idx = e.id();
                        ins(&mut e.body, op::OpIAdd, &[u32t, idx, base_in, k]);
                        let p = e.id();
                        ins(
                            &mut e.body,
                            op::OpAccessChain,
                            &[ptr_u32, p, in_var, zero, idx],
                        );
                        let w = e.id();
                        ins(&mut e.body, op::OpLoad, &[u32t, w, p]);
                        word_ids.insert(wi, w);
                        w
                    };
                    lanes.push(word_to_lane(&mut e, w, t.s));
                }
                if t.n == 1 {
                    lanes[0]
                } else {
                    let id = e.id();
                    let mut w = vec![tid, id];
                    w.extend(lanes);
                    ins(&mut e.body, op::OpCompositeConstruct, &w);
                    id
                }
            }
            Kind::Const(lanes) => e.const_of(t, lanes),
            Kind::Core {
                op: opc,
                args,
                lits,
            } => {
                let id = e.id();
                let mut w = vec![tid, id];
                w.extend(args.iter().map(|&a| ids[a]));
                w.extend_from_slice(lits);
                ins(&mut e.body, *opc, &w);
                id
            }
            Kind::Glsl { ext, args } => {
                let id = e.id();
                let mut w = vec![tid, id, glsl_set, *ext];
                w.extend(args.iter().map(|&a| ids[a]));
                ins(&mut e.body, op::OpExtInst, &w);
                id
            }
            Kind::StructPart {
                op: opc,
                args,
                member,
            } => {
                let st = e.ty(TyKey::Struct2(t));
                let sid = e.id();
                ins(&mut e.body, *opc, &[st, sid, ids[args[0]], ids[args[1]]]);
                let id = e.id();
                ins(
                    &mut e.body,
                    op::OpCompositeExtract,
                    &[tid, id, sid, *member],
                );
                id
            }
            Kind::Phi { args } => {
                let (lt, lf, lm) = (e.id(), e.id(), e.id());
                ins(&mut e.body, op::OpSelectionMerge, &[lm, 0]);
                ins(
                    &mut e.body,
                    op::OpBranchConditional,
                    &[ids[args[0]], lt, lf],
                );
                ins(&mut e.body, op::OpLabel, &[lt]);
                ins(&mut e.body, op::OpBranch, &[lm]);
                ins(&mut e.body, op::OpLabel, &[lf]);
                ins(&mut e.body, op::OpBranch, &[lm]);
                ins(&mut e.body, op::OpLabel, &[lm]);
                let id = e.id();
                ins(
                    &mut e.body,
                    op::OpPhi,
                    &[tid, id, ids[args[1]], lt, ids[args[2]], lf],
                );
                id
            }
        };
        ids.push(id);
    }
    // Stores: every lane of every node, as a zero-extended word (bool: 0 / 1).
    for (i, node) in prog.nodes.iter().enumerate() {
        let t = node.ty;
        for lane in 0..t.n {
            let v = if t.n == 1 {
                ids[i]
            } else {
                let et = e.ty(TyKey::Val(t.elem()));
                let x = e.id();
                ins(
                    &mut e.body,
                    op::OpCompositeExtract,
                    &[et, x, ids[i], u32::from(lane)],
                );
                x
            };
            let word = lane_to_word(&mut e, v, t.s);
            let k = e.u32c((first_word[i] + lane as usize) as u32);
            let idx = e.id();
            ins(&mut e.body, op::OpIAdd, &[u32t, idx, base_out, k]);
            let p = e.id();
            ins(
                &mut e.body,
                op::OpAccessChain,
                &[ptr_u32, p, out_var, zero, idx],
            );
            ins(&mut e.body, op::OpStore, &[p, word]);
        }
    }
    ins(&mut e.body, op::OpReturn, &[]);
    ins(&mut e.body, op::OpFunctionEnd, &[]);

    let mut out = vec![0x0723_0203, 0x0001_0300, 0, 0, 0];
    for &c in &e.caps {
        ins(&mut out, op::OpCapability, &[c]);
    }
    let mut imp = vec![glsl_set];
    imp.extend(str_words("GLSL.std.450"));
    ins(&mut out, op::OpExtInstImport, &imp);
    ins(&mut out, op::OpMemoryModel, &[0, 1]);
    let mut ep = vec![5, main];
    ep.extend(str_words("main"));
    ep.push(gid_var);
    ins(&mut out, op::OpEntryPoint, &ep);
    ins(
        &mut out,
        op::OpExecutionMode,
        &[main, 17, THREADS as u32, 1, 1],
    );
    out.extend_from_slice(&e.decorations);
    out.extend_from_slice(&e.globals);
    ins(&mut out, op::OpFunction, &[void, main, 0, void_fn]);
    out.extend_from_slice(&e.body);
    out[3] = e.bound;
    (
        out,
        Layout {
            first_word,
            words_per_thread,
        },
    )
}

fn word_to_lane(e: &mut Emitter, w: u32, s: Sc) -> u32 {
    let t = e.ty(TyKey::Val(Ty::scalar(s)));
    match s {
        Sc::U32 => w,
        Sc::I32 | Sc::F32 => {
            let id = e.id();
            ins(&mut e.body, op::OpBitcast, &[t, id, w]);
            id
        }
        Sc::Bool => {
            let z = e.u32c(0);
            let id = e.id();
            ins(&mut e.body, op::OpINotEqual, &[t, id, w, z]);
            id
        }
        _ => {
            let ut = e.ty(TyKey::Val(Ty::scalar(Sc::int(s.width(), false))));
            let id = e.id();
            ins(&mut e.body, op::OpUConvert, &[ut, id, w]);
            if s.signed() || s.is_float() {
                let id2 = e.id();
                ins(&mut e.body, op::OpBitcast, &[t, id2, id]);
                id2
            } else {
                id
            }
        }
    }
}

fn lane_to_word(e: &mut Emitter, v: u32, s: Sc) -> u32 {
    let u32t = e.ty(TyKey::Val(Ty::scalar(Sc::U32)));
    match s {
        Sc::U32 => v,
        Sc::I32 | Sc::F32 => {
            let id = e.id();
            ins(&mut e.body, op::OpBitcast, &[u32t, id, v]);
            id
        }
        Sc::Bool => {
            let (one, zero) = (e.u32c(1), e.u32c(0));
            let id = e.id();
            ins(&mut e.body, op::OpSelect, &[u32t, id, v, one, zero]);
            id
        }
        Sc::F16 => {
            let u16t = e.ty(TyKey::Val(Ty::scalar(Sc::U16)));
            let b = e.id();
            ins(&mut e.body, op::OpBitcast, &[u16t, b, v]);
            let id = e.id();
            ins(&mut e.body, op::OpUConvert, &[u32t, id, b]);
            id
        }
        _ => {
            let id = e.id();
            ins(&mut e.body, op::OpUConvert, &[u32t, id, v]);
            id
        }
    }
}

pub fn words_to_bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

// ---- Floats -----------------------------------------------------------------------------------------------------

pub fn f16_to_f32(h: u16) -> f32 {
    let s = u32::from(h >> 15) << 31;
    let e = u32::from((h >> 10) & 0x1f);
    let m = u32::from(h & 0x3ff);
    let bits = if e == 0 {
        if m == 0 {
            s
        } else {
            // subnormal: m * 2^-24
            let v = m as f32 * 2f32.powi(-24);
            return if s != 0 { -v } else { v };
        }
    } else if e == 31 {
        s | 0x7f80_0000 | (m << 13)
    } else {
        s | ((e + 112) << 23) | (m << 13)
    };
    f32::from_bits(bits)
}

/// Round-to-nearest-even f32 -> f16 bits.
pub fn f32_to_f16_bits(f: f32) -> u16 {
    let x = f.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let e = ((x >> 23) & 0xff) as i32;
    let m = x & 0x7f_ffff;
    if e == 255 {
        return sign | 0x7c00 | if m != 0 { 0x200 | (m >> 13) as u16 } else { 0 };
    }
    let e16 = e - 127 + 15;
    if e16 >= 31 {
        return sign | 0x7c00;
    }
    if e16 <= 0 {
        if e16 < -10 {
            return sign;
        }
        let mm = m | 0x80_0000;
        let shift = (14 - e16) as u32;
        let half = 1u32 << (shift - 1);
        let mut r = mm >> shift;
        let rem = mm & ((1 << shift) - 1);
        if rem > half || (rem == half && r & 1 == 1) {
            r += 1;
        }
        return sign | r as u16;
    }
    let mut r = ((e16 as u32) << 10) | (m >> 13);
    let rem = m & 0x1fff;
    if rem > 0x1000 || (rem == 0x1000 && r & 1 == 1) {
        r += 1;
    }
    sign | r as u16
}

fn lane_f64(s: Sc, bits: u64) -> f64 {
    match s {
        Sc::F32 => f64::from(f32::from_bits(bits as u32)),
        Sc::F16 => f64::from(f16_to_f32(bits as u16)),
        _ => bits as f64,
    }
}

fn fmt_lane(s: Sc, bits: u64) -> String {
    match s {
        Sc::F32 | Sc::F16 => format!("{:e} ({bits:#x})", lane_f64(s, bits)),
        Sc::Bool => (bits != 0).to_string(),
        _ if s.signed() => format!("{} ({bits:#x})", sext(bits, s.width())),
        _ => format!("{bits} ({bits:#x})"),
    }
}

fn min_normal(s: Sc) -> f64 {
    if s == Sc::F16 {
        2f64.powi(-14)
    } else {
        2f64.powi(-126)
    }
}

fn max_finite(s: Sc) -> f64 {
    if s == Sc::F16 {
        65504.0
    } else {
        f64::from(f32::MAX)
    }
}

/// `x` with a denormal flushed to a zero of the same sign, as the GPU may do.
fn flush_denormal(s: Sc, x: f64) -> f64 {
    if x != 0.0 && x.abs() < min_normal(s) {
        0.0f64.copysign(x)
    } else {
        x
    }
}

/// The lane bits of `v` rounded to nearest-even in the lane type (f16 without double rounding through f32).
fn float_bits(s: Sc, v: f64) -> u64 {
    if s != Sc::F16 {
        return u64::from((v as f32).to_bits());
    }
    let h = f32_to_f16_bits(v as f32);
    if !v.is_finite() || h & 0x7c00 == 0x7c00 {
        return u64::from(h);
    }
    // f64 -> f32 -> f16 can round twice: pick the nearest of h's neighbours (ties to even).
    let cands = [h.wrapping_sub(1), h, h.wrapping_add(1)];
    let best = cands
        .iter()
        .copied()
        .filter(|&c| c & 0x7c00 != 0x7c00 && (c & 0x8000) == (h & 0x8000))
        .min_by(|&a, &b| {
            let (da, db) = (
                (f64::from(f16_to_f32(a)) - v).abs(),
                (f64::from(f16_to_f32(b)) - v).abs(),
            );
            da.partial_cmp(&db).unwrap().then((a & 1).cmp(&(b & 1)))
        })
        .unwrap_or(h);
    u64::from(best)
}

fn ulp(s: Sc, x: f64) -> f64 {
    let (mant, min_sub) = if s == Sc::F16 {
        (10, 2f64.powi(-24))
    } else {
        (23, 2f64.powi(-149))
    };
    let a = x.abs();
    if !a.is_finite() || a < min_normal(s) {
        return min_sub;
    }
    2f64.powi(a.log2().floor() as i32 - mant)
}

/// Whether two float lanes agree under `tol` (`scale`: largest finite float magnitude among the node's inputs).
fn float_ok(tol: Tol, s: Sc, a: u64, b: u64, scale: f64) -> bool {
    if a == b {
        return true;
    }
    if tol == Tol::Move {
        return false;
    }
    let (x, y) = (lane_f64(s, a), lane_f64(s, b));
    if x.is_nan() || y.is_nan() {
        return x.is_nan() && y.is_nan();
    }
    // +0 == -0, and a denormal matches a zero (either side may flush).
    let flush = |v: f64| if v.abs() < min_normal(s) { 0.0 } else { v };
    let (fx, fy) = (flush(x), flush(y));
    if fx == fy {
        return true;
    }
    if tol == Tol::Exact {
        return false;
    }
    if x.is_infinite() || y.is_infinite() {
        // One side rounds past the largest finite value: fine for approximate operations near overflow.
        let other = if x.is_infinite() { y } else { x };
        let inf = if x.is_infinite() { x } else { y };
        return other.is_finite()
            && other.signum() == inf.signum()
            && other.abs() >= max_finite(s) / 2.0;
    }
    let mag = x.abs().max(y.abs()).max(scale);
    let diff = (fx - fy).abs();
    match tol {
        Tol::Ulps(k) => diff <= f64::from(k) * ulp(s, mag),
        Tol::Approx { rel, abs } => diff <= abs + rel * mag,
        Tol::Move | Tol::Exact => false,
    }
}

// ---- Host model of exact operations ----------------------------------------------------------------------------

fn sext(v: u64, w: u32) -> i64 {
    ((v << (64 - w)) as i64) >> (64 - w)
}

/// What SPIR-V defines for an exact (integer, boolean, data-movement, IEEE-exact float) node, from its arguments'
/// lanes. `None` when the node is not modelled.
pub fn cpu_eval(prog: &Program, i: usize, args: &[Vec<u64>]) -> Option<Vec<u64>> {
    let node = &prog.nodes[i];
    let t = node.ty;
    let w = t.s.width();
    let mask = t.s.mask();
    let n = t.n as usize;
    let aty = |k: usize| prog.nodes[node.args()[k]].ty;
    let lanes = |f: &dyn Fn(usize) -> Option<u64>| -> Option<Vec<u64>> {
        (0..n).map(|l| f(l).map(|v| v & mask)).collect()
    };
    let fbool = |b: bool| u64::from(b);
    match &node.kind {
        Kind::Leaf(_) | Kind::Const(_) => None,
        Kind::Phi { .. } => lanes(&|l| {
            Some(if args[0][0] != 0 {
                args[1][l]
            } else {
                args[2][l]
            })
        }),
        Kind::StructPart {
            op: opc, member, ..
        } => {
            let (a, b) = (&args[0], &args[1]);
            lanes(&|l| {
                let (x, y) = (a[l], b[l]);
                let (lo, hi) = match *opc {
                    op::OpIAddCarry => (x.wrapping_add(y), (x + y) >> w),
                    op::OpISubBorrow => (x.wrapping_sub(y), u64::from(x < y)),
                    op::OpUMulExtended => {
                        let p = u128::from(x) * u128::from(y);
                        (p as u64, (p >> w) as u64)
                    }
                    op::OpSMulExtended => {
                        let p = i128::from(sext(x, w)) * i128::from(sext(y, w));
                        (p as u64, (p >> w) as u64)
                    }
                    _ => return None,
                };
                Some(if *member == 0 { lo } else { hi })
            })
        }
        Kind::Glsl { ext, .. } => {
            let a = |k: usize, l: usize| args[k][l];
            match *ext {
                glsl::SAbs => lanes(&|l| Some(sext(a(0, l), w).unsigned_abs())),
                glsl::SSign => lanes(&|l| Some(sext(a(0, l), w).signum() as u64)),
                glsl::UMin => lanes(&|l| Some(a(0, l).min(a(1, l)))),
                glsl::UMax => lanes(&|l| Some(a(0, l).max(a(1, l)))),
                glsl::SMin => lanes(&|l| Some(sext(a(0, l), w).min(sext(a(1, l), w)) as u64)),
                glsl::SMax => lanes(&|l| Some(sext(a(0, l), w).max(sext(a(1, l), w)) as u64)),
                glsl::UClamp => lanes(&|l| Some(a(0, l).max(a(1, l)).min(a(2, l)))),
                glsl::SClamp => lanes(&|l| {
                    Some(sext(a(0, l), w).max(sext(a(1, l), w)).min(sext(a(2, l), w)) as u64)
                }),
                glsl::FindILsb => lanes(&|l| {
                    Some(if a(0, l) == 0 {
                        u64::MAX
                    } else {
                        u64::from(a(0, l).trailing_zeros())
                    })
                }),
                glsl::FindUMsb => lanes(&|l| {
                    let v = a(0, l);
                    Some(if v == 0 {
                        u64::MAX
                    } else {
                        u64::from(63 - v.leading_zeros())
                    })
                }),
                glsl::FindSMsb => lanes(&|l| {
                    let v = sext(a(0, l), 32);
                    let u = if v < 0 { !v as u64 } else { v as u64 } & 0xffff_ffff;
                    Some(if u == 0 {
                        u64::MAX
                    } else {
                        u64::from(63 - u.leading_zeros())
                    })
                }),
                glsl::FAbs if t.s.is_float() => lanes(&|l| Some(a(0, l) & (mask >> 1))),
                // Step(edge, x) = x < edge ? 0 : 1 (a NaN operand makes the comparison false: 1).
                glsl::Step if t.s.is_float() => lanes(&|l| {
                    let (e, x) = (lane_f64(t.s, a(0, l)), lane_f64(t.s, a(1, l)));
                    let lt = x < e;
                    if lt != (flush_denormal(t.s, x) < flush_denormal(t.s, e)) {
                        return None;
                    }
                    Some(float_bits(t.s, if lt { 0.0 } else { 1.0 }))
                }),
                _ => None,
            }
        }
        Kind::Core { op: opc, lits, .. } => {
            let opc = *opc;
            let a = |k: usize, l: usize| args[k][l];
            let sa = |k: usize, l: usize| sext(args[k][l], prog.nodes[node.args()[k]].ty.s.width());
            let fa = |k: usize, l: usize| lane_f64(aty(k).s, args[k][l]);
            match opc {
                op::OpIAdd => lanes(&|l| Some(a(0, l).wrapping_add(a(1, l)))),
                op::OpISub => lanes(&|l| Some(a(0, l).wrapping_sub(a(1, l)))),
                op::OpIMul => lanes(&|l| Some(a(0, l).wrapping_mul(a(1, l)))),
                op::OpUDiv => lanes(&|l| a(0, l).checked_div(a(1, l))),
                op::OpUMod => lanes(&|l| a(0, l).checked_rem(a(1, l))),
                op::OpSDiv => lanes(&|l| sa(0, l).checked_div(sa(1, l)).map(|v| v as u64)),
                op::OpSRem => lanes(&|l| sa(0, l).checked_rem(sa(1, l)).map(|v| v as u64)),
                op::OpSMod => lanes(&|l| {
                    let (x, y) = (sa(0, l), sa(1, l));
                    let r = x.checked_rem(y)?;
                    Some(
                        (if r != 0 && (r < 0) != (y < 0) {
                            r + y
                        } else {
                            r
                        }) as u64,
                    )
                }),
                op::OpSNegate => lanes(&|l| Some(a(0, l).wrapping_neg())),
                op::OpNot => lanes(&|l| Some(!a(0, l))),
                op::OpBitwiseAnd => lanes(&|l| Some(a(0, l) & a(1, l))),
                op::OpBitwiseOr => lanes(&|l| Some(a(0, l) | a(1, l))),
                op::OpBitwiseXor => lanes(&|l| Some(a(0, l) ^ a(1, l))),
                op::OpShiftLeftLogical => {
                    lanes(&|l| (a(1, l) < u64::from(w)).then(|| a(0, l) << a(1, l)))
                }
                op::OpShiftRightLogical => {
                    lanes(&|l| (a(1, l) < u64::from(w)).then(|| a(0, l) >> a(1, l)))
                }
                op::OpShiftRightArithmetic => lanes(&|l| {
                    (a(1, l) < u64::from(w)).then(|| (sext(a(0, l), w) >> a(1, l)) as u64)
                }),
                op::OpBitFieldInsert => lanes(&|l| {
                    let (off, cnt) = (args[2][0], args[3][0]);
                    if off + cnt > u64::from(w) {
                        return None;
                    }
                    let m = if cnt == 64 {
                        u64::MAX
                    } else {
                        ((1u64 << cnt) - 1) << off
                    };
                    Some((a(0, l) & !m) | ((a(1, l) << off) & m))
                }),
                op::OpBitFieldUExtract | op::OpBitFieldSExtract => lanes(&|l| {
                    let (off, cnt) = (args[1][0], args[2][0]);
                    if off + cnt > u64::from(w) {
                        return None;
                    }
                    if cnt == 0 {
                        return Some(0);
                    }
                    let v = (a(0, l) >> off) & ((1u64 << cnt) - 1);
                    Some(if opc == op::OpBitFieldSExtract {
                        sext(v, cnt as u32) as u64
                    } else {
                        v
                    })
                }),
                op::OpBitReverse => lanes(&|l| Some(a(0, l).reverse_bits() >> (64 - w))),
                op::OpBitCount => lanes(&|l| Some(u64::from(a(0, l).count_ones()))),
                op::OpUConvert => lanes(&|l| Some(a(0, l))),
                op::OpSConvert => lanes(&|l| Some(sa(0, l) as u64)),
                op::OpConvertFToU => lanes(&|l| {
                    let v = fa(0, l).trunc();
                    (v >= 0.0 && v < 2f64.powi(w as i32)).then_some(v as u64)
                }),
                op::OpConvertFToS => lanes(&|l| {
                    let v = fa(0, l).trunc();
                    let lim = 2f64.powi(w as i32 - 1);
                    (v >= -lim && v < lim).then_some(v as i64 as u64)
                }),
                op::OpIEqual | op::OpLogicalEqual => lanes(&|l| Some(fbool(a(0, l) == a(1, l)))),
                op::OpINotEqual | op::OpLogicalNotEqual => {
                    lanes(&|l| Some(fbool(a(0, l) != a(1, l))))
                }
                op::OpUGreaterThan => lanes(&|l| Some(fbool(a(0, l) > a(1, l)))),
                op::OpUGreaterThanEqual => lanes(&|l| Some(fbool(a(0, l) >= a(1, l)))),
                op::OpULessThan => lanes(&|l| Some(fbool(a(0, l) < a(1, l)))),
                op::OpULessThanEqual => lanes(&|l| Some(fbool(a(0, l) <= a(1, l)))),
                op::OpSGreaterThan => lanes(&|l| Some(fbool(sa(0, l) > sa(1, l)))),
                op::OpSGreaterThanEqual => lanes(&|l| Some(fbool(sa(0, l) >= sa(1, l)))),
                op::OpSLessThan => lanes(&|l| Some(fbool(sa(0, l) < sa(1, l)))),
                op::OpSLessThanEqual => lanes(&|l| Some(fbool(sa(0, l) <= sa(1, l)))),
                op::OpLogicalAnd => lanes(&|l| Some(a(0, l) & a(1, l))),
                op::OpLogicalOr => lanes(&|l| Some(a(0, l) | a(1, l))),
                op::OpLogicalNot => lanes(&|l| Some(1 - a(0, l))),
                op::OpAny => Some(vec![fbool(args[0].iter().any(|&b| b != 0))]),
                op::OpAll => Some(vec![fbool(args[0].iter().all(|&b| b != 0))]),
                op::OpIsNan => lanes(&|l| Some(fbool(fa(0, l).is_nan()))),
                op::OpIsInf => lanes(&|l| Some(fbool(fa(0, l).is_infinite()))),
                op::OpFOrdEqual
                | op::OpFUnordEqual
                | op::OpFOrdNotEqual
                | op::OpFUnordNotEqual
                | op::OpFOrdLessThan
                | op::OpFUnordLessThan
                | op::OpFOrdGreaterThan
                | op::OpFUnordGreaterThan
                | op::OpFOrdLessThanEqual
                | op::OpFUnordLessThanEqual
                | op::OpFOrdGreaterThanEqual
                | op::OpFUnordGreaterThanEqual => lanes(&|l| {
                    let (x, y) = (fa(0, l), fa(1, l));
                    let unord = x.is_nan() || y.is_nan();
                    let cmp = |x: f64, y: f64| match opc {
                        op::OpFOrdEqual | op::OpFUnordEqual => x == y,
                        op::OpFOrdNotEqual | op::OpFUnordNotEqual => x != y,
                        op::OpFOrdLessThan | op::OpFUnordLessThan => x < y,
                        op::OpFOrdGreaterThan | op::OpFUnordGreaterThan => x > y,
                        op::OpFOrdLessThanEqual | op::OpFUnordLessThanEqual => x <= y,
                        _ => x >= y,
                    };
                    // The GPU may flush denormal operands (Metal does not require denormal support): no single
                    // answer when flushing changes the result.
                    let fs = aty(0).s;
                    let r = cmp(x, y);
                    if r != cmp(flush_denormal(fs, x), flush_denormal(fs, y)) {
                        return None;
                    }
                    let is_unord_op = matches!(
                        opc,
                        op::OpFUnordEqual
                            | op::OpFUnordNotEqual
                            | op::OpFUnordLessThan
                            | op::OpFUnordGreaterThan
                            | op::OpFUnordLessThanEqual
                            | op::OpFUnordGreaterThanEqual
                    );
                    Some(fbool(if unord { is_unord_op } else { r }))
                }),
                op::OpFNegate => lanes(&|l| Some(a(0, l) ^ (1u64 << (w - 1)))),
                op::OpSelect => lanes(&|l| {
                    let c = if aty(0).n == 1 {
                        args[0][0]
                    } else {
                        args[0][l]
                    };
                    Some(if c != 0 { a(1, l) } else { a(2, l) })
                }),
                op::OpCopyObject => lanes(&|l| Some(a(0, l))),
                op::OpBitcast => {
                    let from = aty(0);
                    let fw = from.s.width();
                    let mut bits: u128 = 0;
                    for (k, &v) in args[0].iter().enumerate() {
                        bits |= u128::from(v) << (k as u32 * fw);
                    }
                    lanes(&|l| Some((bits >> (l as u32 * w)) as u64))
                }
                op::OpCompositeExtract => Some(vec![args[0][lits[0] as usize]]),
                op::OpCompositeInsert => lanes(&|l| {
                    Some(if l == lits[0] as usize {
                        args[0][0]
                    } else {
                        a(1, l)
                    })
                }),
                op::OpCompositeConstruct => {
                    let all: Vec<u64> = args.iter().flatten().copied().collect();
                    (all.len() == n).then_some(all)
                }
                op::OpVectorShuffle => {
                    let all: Vec<u64> = args[0].iter().chain(args[1].iter()).copied().collect();
                    lits.iter().map(|&c| all.get(c as usize).copied()).collect()
                }
                op::OpVectorExtractDynamic => args[0].get(args[1][0] as usize).map(|&v| vec![v]),
                op::OpVectorInsertDynamic => {
                    let i = args[2][0] as usize;
                    (i < n).then(|| {
                        (0..n)
                            .map(|l| if l == i { args[1][0] } else { args[0][l] })
                            .collect()
                    })
                }
                _ => None,
            }
        }
    }
}

/// The real-number value of an approximate float node's lane, computed in f64 from the argument lanes (denormal
/// arguments flushed when `flush`, zero arguments given the sign of `zero` unless it is NaN), or `None` when not
/// modelled. It arbitrates a divergence between ours and the
/// reference: the side within the node's tolerance of it is right.
pub fn host_float(
    prog: &Program,
    i: usize,
    args: &[Vec<u64>],
    lane: usize,
    flush: bool,
    zero: f64,
) -> Option<f64> {
    let node = &prog.nodes[i];
    let s = node.ty.s;
    if !s.is_float() {
        return None;
    }
    let aty = |k: usize| prog.nodes[node.args()[k]].ty;
    let get = |k: usize, l: usize| -> f64 {
        let mut v = lane_f64(aty(k).s, args[k][l]);
        if flush && aty(k).s.is_float() {
            v = flush_denormal(aty(k).s, v);
        }
        // `zero` (+0.0 or -0.0) replaces float zero operands: without SignedZeroInfNanPreserve the sign of a zero
        // may be ignored (NaN `zero` keeps them).
        if v == 0.0 && aty(k).s.is_float() && !zero.is_nan() {
            zero
        } else {
            v
        }
    };
    // Lane `lane` of argument k (scalars broadcast).
    let f = |k: usize| get(k, if aty(k).n == 1 { 0 } else { lane });
    let all = |k: usize| -> Vec<f64> { (0..aty(k).n as usize).map(|l| get(k, l)).collect() };
    let dot = |a: &[f64], b: &[f64]| -> f64 { a.iter().zip(b).map(|(x, y)| x * y).sum() };
    let frem = |x: f64, y: f64| x % y;
    let v = match &node.kind {
        Kind::Glsl { ext, .. } => match *ext {
            glsl::RoundEven => f(0).round_ties_even(),
            glsl::Trunc => f(0).trunc(),
            glsl::FSign => {
                let x = f(0);
                if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }
            glsl::Floor => f(0).floor(),
            glsl::Ceil => f(0).ceil(),
            glsl::Fract => f(0) - f(0).floor(),
            glsl::Radians => f(0).to_radians(),
            glsl::Degrees => f(0).to_degrees(),
            glsl::Sin => f(0).sin(),
            glsl::Cos => f(0).cos(),
            glsl::Tan => f(0).tan(),
            glsl::Asin => f(0).asin(),
            glsl::Acos => f(0).acos(),
            glsl::Atan => f(0).atan(),
            glsl::Sinh => f(0).sinh(),
            glsl::Cosh => f(0).cosh(),
            glsl::Tanh => f(0).tanh(),
            glsl::Asinh => f(0).asinh(),
            glsl::Acosh => f(0).acosh(),
            glsl::Atanh => f(0).atanh(),
            glsl::Exp => f(0).exp(),
            glsl::Log => f(0).ln(),
            glsl::Exp2 => f(0).exp2(),
            glsl::Log2 => f(0).log2(),
            glsl::Sqrt => f(0).sqrt(),
            glsl::InverseSqrt => 1.0 / f(0).sqrt(),
            glsl::Atan2 => f(0).atan2(f(1)),
            glsl::Pow => f(0).powf(f(1)),
            glsl::FMin | glsl::NMin => f(0).min(f(1)),
            glsl::FMax | glsl::NMax => f(0).max(f(1)),
            glsl::FClamp | glsl::NClamp => f(0).max(f(1)).min(f(2)),
            glsl::FMix => f(0) * (1.0 - f(2)) + f(1) * f(2),
            glsl::SmoothStep => {
                let t = ((f(2) - f(0)) / (f(1) - f(0))).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            }
            glsl::Fma => f(0).mul_add(f(1), f(2)),
            glsl::Ldexp => {
                let et = aty(1);
                let bits = args[1][if et.n == 1 { 0 } else { lane }];
                let e = if et.s.signed() {
                    sext(bits, et.s.width())
                } else {
                    bits as i64
                };
                f(0) * 2f64.powi(e.clamp(-2000, 2000) as i32)
            }
            glsl::Length => dot(&all(0), &all(0)).sqrt(),
            glsl::Distance => {
                let d: Vec<f64> = all(0).iter().zip(all(1)).map(|(a, b)| a - b).collect();
                dot(&d, &d).sqrt()
            }
            glsl::Cross => {
                let (a, b) = (all(0), all(1));
                let (j, k) = ((lane + 1) % 3, (lane + 2) % 3);
                a[j] * b[k] - a[k] * b[j]
            }
            glsl::Normalize => f(0) / dot(&all(0), &all(0)).sqrt(),
            glsl::FaceForward => {
                if dot(&all(2), &all(1)) < 0.0 {
                    f(0)
                } else {
                    -f(0)
                }
            }
            glsl::Reflect => f(0) - 2.0 * dot(&all(1), &all(0)) * f(1),
            glsl::Refract => {
                let (d, eta) = (dot(&all(1), &all(0)), get(2, 0));
                let k = 1.0 - eta * eta * (1.0 - d * d);
                if k < 0.0 {
                    0.0
                } else {
                    eta * f(0) - (eta * d + k.sqrt()) * f(1)
                }
            }
            _ => return None,
        },
        Kind::Core { op: opc, .. } => match *opc {
            op::OpFAdd => f(0) + f(1),
            op::OpFSub => f(0) - f(1),
            op::OpFMul | op::OpVectorTimesScalar => f(0) * f(1),
            op::OpFDiv => f(0) / f(1),
            op::OpFRem => frem(f(0), f(1)),
            op::OpFMod => {
                let r = frem(f(0), f(1));
                if r != 0.0 && (r < 0.0) != (f(1) < 0.0) {
                    r + f(1)
                } else {
                    r
                }
            }
            op::OpDot => dot(&all(0), &all(1)),
            op::OpConvertSToF => sext(args[0][lane], aty(0).s.width()) as f64,
            op::OpConvertUToF => args[0][lane] as f64,
            op::OpFConvert => f(0),
            op::OpQuantizeToF16 => f64::from(f16_to_f32(f32_to_f16_bits(f(0) as f32))),
            _ => return None,
        },
        _ => return None,
    };
    Some(v)
}

/// Whether SPIR-V leaves this integer (or float-to-integer) lane undefined: shift by >= the width, bit-field range
/// past the width, division by 0 or INT_MIN / -1, conversion out of range, dynamic index out of range.
fn int_undefined(prog: &Program, i: usize, args: &[Vec<u64>], lane: usize, opc: u16) -> bool {
    let node = &prog.nodes[i];
    let w = u64::from(node.ty.s.width());
    let at = |k: usize| prog.nodes[node.args()[k]].ty;
    let a = |k: usize| args[k][if at(k).n == 1 { 0 } else { lane }];
    match opc {
        op::OpShiftLeftLogical | op::OpShiftRightLogical | op::OpShiftRightArithmetic => a(1) >= w,
        op::OpBitFieldInsert => a(2) + a(3) > w,
        op::OpBitFieldSExtract | op::OpBitFieldUExtract => a(1) + a(2) > w,
        op::OpUDiv | op::OpUMod => a(1) == 0,
        op::OpSDiv | op::OpSRem | op::OpSMod => {
            let bw = at(1).s.width();
            a(1) == 0 || (sext(a(1), bw) == -1 && a(0) == 1u64 << (bw - 1))
        }
        op::OpConvertFToU | op::OpConvertFToS => {
            let v = lane_f64(at(0).s, a(0)).trunc();
            let (lo, hi) = if opc == op::OpConvertFToS {
                (-(2f64.powi(w as i32 - 1)), 2f64.powi(w as i32 - 1))
            } else {
                (0.0, 2f64.powi(w as i32))
            };
            !(v >= lo && v < hi)
        }
        op::OpVectorExtractDynamic => args[1][0] >= u64::from(at(0).n),
        op::OpVectorInsertDynamic => args[2][0] >= u64::from(node.ty.n),
        _ => false,
    }
}

const INTERMEDIATE_OVERFLOW: &str = "a product or partial sum overflows the type (Vulkan: precision inherited from the component operations)";

/// Whether a product or partial sum of a dot-product-shaped operation (Dot, Length, Distance, Normalize, Reflect,
/// Refract, FaceForward, Cross) or of FMix's `x * (1 - a) + y * a` leaves the type's finite range.
fn intermediate_overflow(prog: &Program, i: usize, args: &[Vec<u64>], flush: bool) -> bool {
    let node = &prog.nodes[i];
    let s = node.ty.s;
    let max = max_finite(s);
    let vals = |k: usize| -> Vec<f64> {
        let at = prog.nodes[node.args()[k]].ty;
        args[k]
            .iter()
            .map(|&b| {
                let v = lane_f64(at.s, b);
                if flush { flush_denormal(at.s, v) } else { v }
            })
            .collect()
    };
    let dot_over = |a: &[f64], b: &[f64]| -> bool {
        let mut acc = 0.0f64;
        a.iter().zip(b).any(|(x, y)| {
            acc += x * y;
            (x * y).abs() > max || acc.abs() > max
        })
    };
    match &node.kind {
        Kind::Glsl { ext, .. } => match *ext {
            glsl::Length | glsl::Normalize => dot_over(&vals(0), &vals(0)),
            glsl::Distance => {
                let d: Vec<f64> = vals(0).iter().zip(vals(1)).map(|(a, b)| a - b).collect();
                d.iter().any(|v| v.abs() > max) || dot_over(&d, &d)
            }
            glsl::Reflect | glsl::Refract => {
                let (iv, nv) = (vals(0), vals(1));
                let d: f64 = iv.iter().zip(&nv).map(|(a, b)| a * b).sum();
                dot_over(&nv, &iv)
                    || nv.iter().any(|n| (2.0 * d * n).abs() > max)
                    || (d * d).abs() > max
            }
            glsl::FaceForward => dot_over(&vals(2), &vals(1)),
            glsl::Cross => {
                let (a, b) = (vals(0), vals(1));
                (0..3).any(|j| (0..3).any(|k| (a[j] * b[k]).abs() > max))
            }
            glsl::FMix => {
                let (x, y, a) = (vals(0), vals(1), vals(2));
                (0..x.len()).any(|l| {
                    let p = [x[l] * (1.0 - a[l]), y[l] * a[l], 1.0 - a[l]];
                    p.iter().any(|v| v.abs() > max)
                })
            }
            _ => false,
        },
        Kind::Core { op: op::OpDot, .. } => dot_over(&vals(0), &vals(1)),
        _ => false,
    }
}

/// Why SPIR-V or GLSL.std.450 leaves this lane's result undefined or implementation-defined, if it does (`args`: the
/// argument lanes both sides agree on). A divergent lane with a reason is excluded, not reported.
pub fn spec_exclusion(
    prog: &Program,
    i: usize,
    args: &[Vec<u64>],
    lane: usize,
) -> Option<&'static str> {
    // A domain rule applies to the operands the GPU really used: as given, or with denormals flushed.
    spec_exclusion_as(prog, i, args, lane, false)
        .or_else(|| spec_exclusion_as(prog, i, args, lane, true))
}

fn spec_exclusion_as(
    prog: &Program,
    i: usize,
    args: &[Vec<u64>],
    lane: usize,
    flush: bool,
) -> Option<&'static str> {
    let node = &prog.nodes[i];
    let s = node.ty.s;
    let arg_f = |k: usize| -> f64 {
        let at = prog.nodes[node.args()[k]].ty;
        let l = if at.n == 1 { 0 } else { lane };
        let v = lane_f64(at.s, args[k][l]);
        if flush && at.s.is_float() {
            flush_denormal(at.s, v)
        } else {
            v
        }
    };
    let any_nan = |ks: &[usize]| ks.iter().any(|&k| arg_f(k).is_nan());
    match &node.kind {
        Kind::Glsl { ext, .. } => match *ext {
            // "Which operand is the result is undefined if one of the operands is a NaN."
            glsl::FMin | glsl::FMax if any_nan(&[0, 1]) => Some("FMin/FMax with a NaN operand"),
            glsl::FClamp if any_nan(&[0, 1, 2]) => Some("FClamp with a NaN operand"),
            glsl::FClamp | glsl::NClamp if arg_f(1) > arg_f(2) => {
                Some("clamp with minVal > maxVal")
            }
            glsl::SmoothStep
                if arg_f(0).partial_cmp(&arg_f(1)) != Some(std::cmp::Ordering::Less) =>
            {
                Some("SmoothStep with edge0 >= edge1")
            }
            glsl::Pow if arg_f(0) < 0.0 || (arg_f(0) == 0.0 && arg_f(1) <= 0.0) => {
                Some("Pow with x < 0, or x = 0 and y <= 0")
            }
            glsl::Log | glsl::Log2 if arg_f(0) < 0.0 => Some("Log of x < 0"),
            glsl::Sqrt if arg_f(0) < 0.0 => Some("Sqrt of x < 0"),
            glsl::InverseSqrt if arg_f(0) <= 0.0 => Some("InverseSqrt of x <= 0"),
            glsl::Asin | glsl::Acos if arg_f(0).abs() > 1.0 => Some("Asin/Acos with |x| > 1"),
            glsl::Acosh if arg_f(0) < 1.0 => Some("Acosh with x < 1"),
            glsl::Atanh if arg_f(0).abs() >= 1.0 => Some("Atanh with |x| >= 1"),
            glsl::Atan2 if arg_f(0) == 0.0 && arg_f(1) == 0.0 => Some("Atan2(0, 0)"),
            glsl::Length
            | glsl::Distance
            | glsl::Normalize
            | glsl::Reflect
            | glsl::FaceForward
            | glsl::Cross
            | glsl::FMix
                if intermediate_overflow(prog, i, args, flush) =>
            {
                Some(INTERMEDIATE_OVERFLOW)
            }
            glsl::Refract if intermediate_overflow(prog, i, args, flush) => {
                Some(INTERMEDIATE_OVERFLOW)
            }
            glsl::FaceForward => {
                // The sign of dot(Nref, I) picks the result: undecidable when it is within rounding of 0.
                let at = prog.nodes[node.args()[1]].ty;
                let fv = |k: usize, l: usize| lane_f64(at.s, args[k][l]);
                let prods: Vec<f64> = (0..at.n as usize).map(|l| fv(2, l) * fv(1, l)).collect();
                let sum: f64 = prods.iter().sum();
                let mag: f64 = prods.iter().map(|p| p.abs()).sum();
                (sum.abs() <= 4.0 * at.n as f64 * ulp(s, mag) || flush_denormal(s, sum) == 0.0)
                    .then_some("FaceForward whose dot(Nref, I) is within rounding of 0")
            }
            glsl::FMix => {
                // x * (1 - a) and y * a may flush to 0 when denormal (Vulkan: denormals may be flushed).
                let (x, y, a) = (arg_f(0), arg_f(1), arg_f(2));
                [x * (1.0 - a), y * a]
                    .iter()
                    .any(|p| *p != 0.0 && p.abs() < min_normal(s))
                    .then_some("FMix with a denormal product (may be flushed)")
            }
            glsl::Refract => {
                // k = 1 - eta^2 (1 - dot(N, I)^2) overflowing the type: the result is NaN or not depending on how
                // the implementation orders the products (only half vectors reach it under san_geom).
                let at = prog.nodes[node.args()[0]].ty;
                let fv = |k: usize, l: usize| lane_f64(at.s, args[k][l]);
                let dot: f64 = (0..at.n as usize).map(|l| fv(0, l) * fv(1, l)).sum();
                let eta = lane_f64(prog.nodes[node.args()[2]].ty.s, args[2][0]);
                let t = eta * eta * (1.0 - dot * dot);
                (dot * dot > max_finite(s) || t.abs() > max_finite(s))
                    .then_some("Refract whose k overflows the type")
            }
            glsl::Ldexp => {
                // The exponent is read with its declared signedness.
                let at = prog.nodes[node.args()[1]].ty;
                let bits = args[1][if at.n == 1 { 0 } else { lane }];
                let e = if at.s.signed() {
                    sext(bits, at.s.width())
                } else {
                    bits as i64
                };
                if e > 128 {
                    // "If exp is greater than +128 (single precision) ... the value returned is undefined."
                    return Some("Ldexp with exp > 128");
                }
                let v = arg_f(0) * 2f64.powi(e.clamp(-2000, 2000) as i32);
                (arg_f(0).is_finite()
                    && !matches!(
                        v.abs().partial_cmp(&max_finite(s)),
                        Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
                    ))
                .then_some("Ldexp result too large to represent")
            }
            _ => None,
        },
        Kind::Core { op: op::OpDot, .. } if intermediate_overflow(prog, i, args, flush) => {
            Some(INTERMEDIATE_OVERFLOW)
        }
        // Integer and conversion domains the generator's sanitizers normally keep (a Metal defect upstream can
        // defeat a sanitizer, e.g. a wrong UMod feeding a bit-field count).
        Kind::Core { op: opc, .. } if int_undefined(prog, i, args, lane, *opc) => {
            Some("integer operation outside its defined domain")
        }
        Kind::Core {
            op: op::OpFRem | op::OpFMod,
            ..
        } => {
            let (x, y) = (arg_f(0), arg_f(1));
            let digits = if s == Sc::F16 { 11 } else { 24 };
            if flush_denormal(s, y) == 0.0 {
                // "The resulting value is undefined if Operand 2 is 0"; a denormal divisor the GPU flushes is a 0.
                Some("FRem/FMod with a zero (or flushed denormal) divisor")
            } else if (x / y).abs() >= 2f64.powi(digits) {
                // Vulkan: precision "inherited from x - y * trunc(x / y)" (floor for FMod): once the quotient has no
                // fractional bits in the type, any remainder in [-|y|, |y|] (or an overflowed y * q) is allowed.
                Some("FRem/FMod whose quotient exceeds the type's precision")
            } else {
                // The same when rounding the quotient (computed in float, also for half) crosses an integer.
                let q = x / y;
                let qr = f64::from(q as f32);
                let int = |v: f64| {
                    if matches!(node.kind, Kind::Core { op: op::OpFMod, .. }) {
                        v.floor()
                    } else {
                        v.trunc()
                    }
                };
                (int(q) != int(qr)).then_some("FRem/FMod whose rounded quotient crosses an integer")
            }
        }
        _ => None,
    }
}

// ---- Running a case ---------------------------------------------------------------------------------------------

/// External tools the fuzzer needs, or why it cannot run.
pub fn tools_available() -> Result<(), String> {
    for tool in ["spirv-val", "spirv-cross"] {
        let ok = Command::new(tool)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok();
        if !ok {
            return Err(format!("{tool} is not installed"));
        }
    }
    // A tiny run proves the Metal device works.
    let msl = "#include <metal_stdlib>\nusing namespace metal;\nkernel void main0(device const uint* s [[buffer(0)]], \
               device uint* d [[buffer(1)]], uint g [[thread_position_in_grid]]) { d[g] = s[g] + 1; }\n";
    let out =
        crate::oracle_run_compute_words(None, Some(msl), MslMathMode::Relaxed, &[41; 64], 64, 64)?;
    if out[0] != 42 {
        return Err("Metal device returned a wrong value for the probe kernel".into());
    }
    Ok(())
}

fn pipe(tool: &str, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Write as _;
    let mut child = Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{tool}: {e}"))?;
    let mut stdin = child.stdin.take().expect("stdin");
    let data = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{tool}: {e}"))?;
    let _ = writer.join();
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        ))
    }
}

pub fn spirv_val(spv: &[u8]) -> Result<(), String> {
    pipe("spirv-val", &["--target-env", "spv1.3", "-"], spv).map(|_| ())
}

pub fn reference_msl(spv: &[u8]) -> Result<String, String> {
    pipe(
        "spirv-cross",
        &[
            "-",
            "--msl",
            "--msl-version",
            "30100",
            "--msl-decoration-binding",
        ],
        spv,
    )
    .map(|o| String::from_utf8_lossy(&o).into_owned())
}

pub fn translate(spv: &[u8]) -> Result<Vec<u8>, (i32, String)> {
    crate::translate_spirv_rc(
        spv,
        &TranslateOptions {
            platform: TargetPlatform::MacOS,
            min_major: 14,
            min_minor: 0,
            entry_name: "main0".into(),
            binding_mode: BindingMode::Direct,
            ..Default::default()
        },
    )
}

/// One mismatching lane.
#[derive(Clone, Debug)]
pub struct Mismatch {
    pub node: usize,
    pub thread: usize,
    pub lane: usize,
    pub ours: u64,
    pub reference: u64,
    /// The host model's value (exact `cpu_eval`, or the f64 `host_float` rounded), when the node has one.
    pub cpu: Option<u64>,
    /// Which pair disagrees: "ours/cpu" (exact model), "ours/host" (f64 model) or "ours/ref" (no model).
    pub what: &'static str,
}

#[derive(Clone, Debug)]
pub enum Status {
    Ok,
    /// spirv-val rejected the generated module: a generator bug.
    Invalid(String),
    /// The translator reports the (valid) module unsupported (status 2): it would fall back to `.metal`.
    Unsupported(String),
    /// The translator fails the valid module otherwise (claims it malformed, or an internal error).
    TranslatorError(i32, String),
    /// SPIRV-Cross or the Metal compiler could not produce the reference.
    NoReference(String),
    /// The translated library does not load or run.
    RunError(String),
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub seed: u64,
    pub status: Status,
    pub mismatches: Vec<Mismatch>,
    /// Excluded divergent lanes, by reason.
    pub excluded: BTreeMap<&'static str, usize>,
    /// Lanes where ours matches the host model and the reference does not, by operation.
    pub reference_defects: BTreeMap<&'static str, usize>,
    /// Lanes where ours and the reference agree bit for bit on a value the exact model rejects: a Metal compiler
    /// defect both paths hit (not a translator failure, but worth a workaround).
    pub platform: Vec<Mismatch>,
    pub nodes: usize,
}

impl Outcome {
    /// A finding: a translator divergence, a translator error on valid input, a load failure, or a generator bug.
    pub fn failed(&self) -> bool {
        !self.mismatches.is_empty()
            || matches!(
                self.status,
                Status::Invalid(_) | Status::TranslatorError(..) | Status::RunError(_)
            )
    }
}

/// Runs `prog` over `input` both ways and compares node by node.
pub fn run_program(seed: u64, prog: &Program, input: &[u32]) -> (Outcome, Option<Evidence>) {
    let mut outcome = Outcome {
        seed,
        status: Status::Ok,
        mismatches: Vec::new(),
        excluded: BTreeMap::new(),
        reference_defects: BTreeMap::new(),
        platform: Vec::new(),
        nodes: prog.nodes.len(),
    };
    let (words, layout) = emit(prog);
    let spv = words_to_bytes(&words);
    if let Err(e) = spirv_val(&spv) {
        outcome.status = Status::Invalid(e);
        return (outcome, None);
    }
    let lib = match translate(&spv) {
        Ok(l) => l,
        Err((2, e)) => {
            outcome.status = Status::Unsupported(e);
            return (outcome, None);
        }
        Err((rc, e)) => {
            outcome.status = Status::TranslatorError(rc, e);
            return (outcome, None);
        }
    };
    let (msl, mut no_ref) = match reference_msl(&spv) {
        Ok(m) => (m, None),
        Err(e) => (String::new(), Some(format!("spirv-cross: {e}"))),
    };
    let out_words = layout.words_per_thread * THREADS;
    // The Metal compiler service can drop its XPC connection under load: retry those, not real failures.
    let run = |lib: Option<&[u8]>, msl: Option<&str>| {
        let mut r = crate::oracle_run_compute_words(
            lib,
            msl,
            MslMathMode::Relaxed,
            input,
            out_words,
            THREADS,
        );
        for attempt in 0..5 {
            match &r {
                Err(e) if e.contains("XPC_ERROR") => {
                    std::thread::sleep(std::time::Duration::from_millis(250 << attempt));
                    r = crate::oracle_run_compute_words(
                        lib,
                        msl,
                        MslMathMode::Relaxed,
                        input,
                        out_words,
                        THREADS,
                    );
                }
                _ => break,
            }
        }
        r
    };
    let refv = if no_ref.is_some() {
        None
    } else {
        match run(None, Some(&msl)) {
            Ok(v) => Some(v),
            Err(e) => {
                no_ref = Some(format!("reference MSL: {e}"));
                None
            }
        }
    };
    let ours = match run(Some(&lib), None) {
        Ok(v) => v,
        Err(e) => {
            outcome.status = Status::RunError(e);
            return (outcome, None);
        }
    };
    // Without a reference, ours is still judged by the exact host model (`compare` with `has_reference` false).
    let has_reference = refv.is_some();
    let reference = refv.unwrap_or_else(|| ours.clone());
    let ev = Evidence {
        spv,
        lib,
        msl,
        ours,
        reference,
        has_reference,
        layout,
        input: input.to_vec(),
    };
    compare(prog, &ev, &mut outcome);
    if let Some(e) = no_ref {
        outcome.status = Status::NoReference(e);
    }
    (outcome, Some(ev))
}

/// Everything a case produced.
pub struct Evidence {
    pub spv: Vec<u8>,
    /// The translated `.metallib`.
    pub lib: Vec<u8>,
    pub msl: String,
    pub ours: Vec<u32>,
    /// The reference's words (a copy of ours when SPIRV-Cross or Metal could not build it: `has_reference`).
    pub reference: Vec<u32>,
    pub has_reference: bool,
    pub layout: Layout,
    pub input: Vec<u32>,
}

impl Evidence {
    pub fn lanes(&self, side: &[u32], node: usize, thread: usize, n: u8) -> Vec<u64> {
        let base = thread * self.layout.words_per_thread + self.layout.first_word[node];
        (0..n as usize).map(|l| u64::from(side[base + l])).collect()
    }
}

fn expected_leaf(prog: &Program, i: usize, input: &[u32], thread: usize) -> Option<Vec<u64>> {
    let node = &prog.nodes[i];
    match &node.kind {
        Kind::Leaf(words) => Some(
            words
                .iter()
                .map(|&wi| {
                    let w = u64::from(input[thread * IN_WORDS + wi as usize]);
                    if node.ty.s == Sc::Bool {
                        u64::from(w != 0)
                    } else {
                        w & node.ty.s.mask()
                    }
                })
                .collect(),
        ),
        Kind::Const(l) => Some(
            l.iter()
                .map(|&b| {
                    if node.ty.s == Sc::Bool {
                        u64::from(b != 0)
                    } else {
                        b
                    }
                })
                .collect(),
        ),
        _ => None,
    }
}

/// The magnitude a node's float error is judged against: the largest finite float input, or for FMix the size of
/// its products (`x * (1 - a) + y * a` and `x + a * (y - x)` are both valid and differ by a rounding of `a * x`).
fn error_scale(prog: &Program, i: usize, args: &[Vec<u64>]) -> f64 {
    let node = &prog.nodes[i];
    let fvals = |k: usize| -> Vec<f64> {
        let at = prog.nodes[node.args()[k]].ty;
        args[k]
            .iter()
            .map(|&b| lane_f64(at.s, b))
            .filter(|v| v.is_finite())
            .collect()
    };
    let max_abs = |v: &[f64]| v.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    if let Kind::Glsl { ext, .. } = node.kind {
        match ext {
            glsl::FMix => {
                return (max_abs(&fvals(0)) + max_abs(&fvals(1))) * (1.0 + max_abs(&fvals(2)));
            }
            // I - 2 dot(N, I) N: judged on the size of the product.
            glsl::Reflect => {
                let (i, nn) = (max_abs(&fvals(0)), max_abs(&fvals(1)));
                let dot = i * nn * args[0].len() as f64;
                return i + 2.0 * dot * nn;
            }
            // Products of components: judged on their size (a - b of two equal products is 0 or an FMA residue).
            glsl::Cross => return 2.0 * max_abs(&fvals(0)) * max_abs(&fvals(1)),
            // eta I - (eta dot(N, I) + sqrt(k)) N: the two terms in parentheses cancel when |eta dot| ~ sqrt(k).
            glsl::Refract => {
                let (i, nn, eta) = (max_abs(&fvals(0)), max_abs(&fvals(1)), max_abs(&fvals(2)));
                let dot = i * nn * args[0].len() as f64;
                // k = 1 - eta^2 (1 - dot^2) near 0 is a difference of numbers near 1: off by an ulp of 1, so sqrt(k)
                // is off by up to sqrt(2 ulp(1)); `scale` enters the tolerance times 1/512.
                let s = node.ty.s;
                let sqrt_err = (2.0 * ulp(s, 1.0)).sqrt() * (1.0 + eta) * nn * 512.0;
                return eta * i
                    + (eta * dot + (1.0 + eta * eta * dot * dot).sqrt()) * nn
                    + sqrt_err;
            }
            _ => {}
        }
    }
    if let Kind::Core { op: op::OpDot, .. } = node.kind {
        return args[0].len() as f64 * max_abs(&fvals(0)) * max_abs(&fvals(1));
    }
    (0..node.args().len())
        .filter(|&k| prog.nodes[node.args()[k]].ty.s.is_float())
        .map(|k| max_abs(&fvals(k)))
        .fold(0.0f64, f64::max)
}

const FROM_UNDEFINED: &str =
    "operand derived from an undefined result (the compiler may assume it away)";

/// Per result lane of node `i`: whether an operand lane it reads is undefined (`undefined`, filled for earlier nodes).
/// Elementwise operands taint their own lane, scalar and reshaped (dot, shuffle, extract...) operands every lane, and
/// select / phi only through the condition and the operand they pick.
fn undefined_operands(
    prog: &Program,
    i: usize,
    args: &[Vec<u64>],
    undefined: &[Vec<Vec<bool>>],
    th: usize,
) -> Vec<bool> {
    let node = &prog.nodes[i];
    let n = node.ty.n as usize;
    let u = |k: usize, l: usize| -> bool {
        let a = node.args()[k];
        let ul = &undefined[a][th];
        if prog.nodes[a].ty.n as usize == n && n > 1 {
            ul[l]
        } else {
            ul.iter().any(|&b| b)
        }
    };
    match &node.kind {
        Kind::Core {
            op: op::OpSelect, ..
        } => (0..n)
            .map(|l| {
                let cl = if prog.nodes[node.args()[0]].ty.n == 1 {
                    0
                } else {
                    l
                };
                u(0, l) || if args[0][cl] != 0 { u(1, l) } else { u(2, l) }
            })
            .collect(),
        Kind::Phi { .. } => (0..n)
            .map(|l| u(0, l) || if args[0][0] != 0 { u(1, l) } else { u(2, l) })
            .collect(),
        _ => (0..n)
            .map(|l| (0..node.args().len()).any(|k| u(k, l)))
            .collect(),
    }
}

const NONFINITE_EXCLUSION: &str = "NaN/Inf operand of an approximate float operation (no SignedZeroInfNanPreserve: Vulkan lets both sides assume none)";

/// Whether a float operand lane feeding result lane `lane` is NaN or infinite. Without the SignedZeroInfNanPreserve
/// execution mode Vulkan lets an implementation assume operands are neither, so for an operation without an exact host
/// model a divergence there is not a translator finding (an exact model still judges it: see `compare`).
fn nonfinite_operand(prog: &Program, i: usize, args: &[Vec<u64>], lane: usize) -> bool {
    let node = &prog.nodes[i];
    node.args().iter().enumerate().any(|(k, &a)| {
        let at = prog.nodes[a].ty;
        if !at.s.is_float() {
            return false;
        }
        let nonfinite = |b: u64| !lane_f64(at.s, b).is_finite();
        if at.n == node.ty.n && at.n > 1 {
            nonfinite(args[k][lane])
        } else {
            args[k].iter().any(|&b| nonfinite(b))
        }
    })
}

/// Compares every node of every thread. A node is judged only on the inputs it really got:
/// - with a host model (`cpu_eval`: integer, boolean, data-movement and IEEE-exact float operations), our lanes must
///   equal the model applied to our own argument lanes, so a node is checked even downstream of an earlier
///   (tolerated) float difference; when ours matches the model but the reference does not, the reference is wrong
///   (SPIRV-Cross or Metal defect), counted in `reference_defects`, not a failure;
/// - without one, only when both sides fed it bit-identical arguments: then ours must match the reference within the
///   node's tolerance.
///
/// A divergent lane that SPIR-V leaves undefined (`spec_exclusion`) is counted in `excluded` instead.
fn compare(prog: &Program, ev: &Evidence, outcome: &mut Outcome) {
    let nn = prog.nodes.len();
    // same[i][t]: node i's lanes are bit-identical on both sides for thread t.
    let mut same = vec![vec![false; THREADS]; nn];
    // undefined[i][t][l]: lane l of node i holds (or derives from) a value SPIR-V leaves undefined.
    let mut undefined = vec![vec![Vec::new(); THREADS]; nn];
    let mut platform = Vec::new();
    for (i, node) in prog.nodes.iter().enumerate() {
        let t = node.ty;
        for th in 0..THREADS {
            let o = ev.lanes(&ev.ours, i, th, t.n);
            let r = ev.lanes(&ev.reference, i, th, t.n);
            same[i][th] = o == r;
            let args_same = node.args().iter().all(|&a| same[a][th]);
            let args: Vec<Vec<u64>> = node
                .args()
                .iter()
                .map(|&a| ev.lanes(&ev.ours, a, th, prog.nodes[a].ty.n))
                .collect();
            let from_undefined = undefined_operands(prog, i, &args, &undefined, th);
            undefined[i][th] = (0..t.n as usize)
                .map(|l| from_undefined[l] || spec_exclusion(prog, i, &args, l).is_some())
                .collect();
            let cpu = expected_leaf(prog, i, &ev.input, th).or_else(|| cpu_eval(prog, i, &args));
            if cpu.is_none() && !args_same {
                continue; // fed by an earlier divergence and not modelled: not judged
            }
            let scale = error_scale(prog, i, &args);
            for lane in 0..t.n as usize {
                let c = cpu.as_ref().map(|c| c[lane]);
                let mut record = |what: &'static str, model: Option<u64>| {
                    if from_undefined[lane] {
                        // The compiler may exploit an undefined operand (e.g. fold fabs(rsqrt(x)) to rsqrt(x)).
                        *outcome.excluded.entry(FROM_UNDEFINED).or_default() += 1;
                    } else if let Some(reason) = spec_exclusion(prog, i, &args, lane) {
                        *outcome.excluded.entry(reason).or_default() += 1;
                    } else {
                        outcome.mismatches.push(Mismatch {
                            node: i,
                            thread: th,
                            lane,
                            ours: o[lane],
                            reference: r[lane],
                            cpu: model,
                            what,
                        });
                    }
                };
                match c {
                    Some(c) => {
                        // Exact models: integers / bools / data movement bit for bit, float results as values.
                        let cok = |x: u64| {
                            if t.s.is_float() {
                                float_ok(Tol::Exact, t.s, x, c, 0.0)
                            } else {
                                x == c
                            }
                        };
                        if !cok(o[lane])
                            && ev.has_reference
                            && args_same
                            && o[lane] == r[lane]
                            && !from_undefined[lane]
                        {
                            // SPIRV-Cross's MSL computes the same wrong bits: the Metal compiler, not the translator
                            // (kept apart, and saved for triage: a workaround may still be wanted).
                            platform.push(Mismatch {
                                node: i,
                                thread: th,
                                lane,
                                ours: o[lane],
                                reference: r[lane],
                                cpu: Some(c),
                                what: "ours=ref/cpu",
                            });
                        } else if !cok(o[lane]) {
                            record("ours/cpu", Some(c));
                        } else if ev.has_reference
                            && args_same
                            && !cok(r[lane])
                            && !undefined[i][th][lane]
                        {
                            *outcome.reference_defects.entry(node.name).or_default() += 1;
                        }
                    }
                    None => {
                        let ok = if t.s.is_float() {
                            float_ok(node.tol, t.s, o[lane], r[lane], scale)
                        } else {
                            o[lane] == r[lane]
                        };
                        if !ok {
                            // Arbitrate with the f64 host value (operands as given or flushed): the side within the
                            // node's tolerance of it is right.
                            let hosts: Vec<u64> = [false, true]
                                .iter()
                                .flat_map(|&fl| [f64::NAN, 0.0, -0.0].map(|z| (fl, z)))
                                .filter_map(|(fl, z)| host_float(prog, i, &args, lane, fl, z))
                                .map(|h| float_bits(t.s, h))
                                .collect();
                            let near = |x: u64| {
                                hosts.iter().any(|&h| float_ok(node.tol, t.s, x, h, scale))
                            };
                            if nonfinite_operand(prog, i, &args, lane) {
                                *outcome.excluded.entry(NONFINITE_EXCLUSION).or_default() += 1;
                            } else if hosts.is_empty() {
                                record("ours/ref", None);
                            } else if near(o[lane]) {
                                if !near(r[lane]) {
                                    *outcome.reference_defects.entry(node.name).or_default() += 1;
                                }
                            } else {
                                record("ours/host", hosts.first().copied());
                            }
                        }
                    }
                }
            }
        }
    }
    outcome.platform = platform;
}

/// Builds a program by hand (regression tests pin a found bug this way, independent of the generator).
#[derive(Default)]
pub struct ProgBuilder {
    pub prog: Program,
}

impl ProgBuilder {
    fn push(&mut self, ty: Ty, kind: Kind, tol: Tol, name: &'static str) -> usize {
        self.prog.nodes.push(Node {
            ty,
            kind,
            tol,
            name,
            sanitizer: false,
        });
        self.prog.nodes.len() - 1
    }
    /// Lanes read from input words `words` (one per lane, low bits).
    pub fn leaf(&mut self, ty: Ty, words: &[u16]) -> usize {
        self.push(ty, Kind::Leaf(words.to_vec()), Tol::Move, "Leaf")
    }
    /// Constant lanes (bits).
    pub fn konst(&mut self, ty: Ty, lanes: &[u64]) -> usize {
        self.push(ty, Kind::Const(lanes.to_vec()), Tol::Move, "Const")
    }
    pub fn core(
        &mut self,
        ty: Ty,
        opc: u16,
        args: &[usize],
        tol: Tol,
        name: &'static str,
    ) -> usize {
        self.push(
            ty,
            Kind::Core {
                op: opc,
                args: args.to_vec(),
                lits: Vec::new(),
            },
            tol,
            name,
        )
    }
    pub fn glsl(
        &mut self,
        ty: Ty,
        ext: u32,
        args: &[usize],
        tol: Tol,
        name: &'static str,
    ) -> usize {
        self.push(
            ty,
            Kind::Glsl {
                ext,
                args: args.to_vec(),
            },
            tol,
            name,
        )
    }
    pub fn part(
        &mut self,
        ty: Ty,
        opc: u16,
        args: &[usize],
        member: u32,
        name: &'static str,
    ) -> usize {
        self.push(
            ty,
            Kind::StructPart {
                op: opc,
                args: args.to_vec(),
                member,
            },
            Tol::Exact,
            name,
        )
    }
}

/// Translates and runs `prog` on `input` (THREADS * IN_WORDS words) with this crate only, then checks every lane
/// against the host models (`cpu_eval` exactly, `host_float` within the node's tolerance), skipping lanes SPIR-V
/// leaves undefined. `Ok(None)` when the GPU is unavailable; `Ok(Some(violations))` otherwise.
pub fn check_ours_against_models(
    prog: &Program,
    input: &[u32],
) -> Result<Option<Vec<String>>, String> {
    assert_eq!(
        input.len(),
        THREADS * IN_WORDS,
        "input must hold THREADS * IN_WORDS words"
    );
    let (words, layout) = emit(prog);
    let spv = words_to_bytes(&words);
    if let Ok(Err(e)) = Command::new("spirv-val")
        .arg("--version")
        .output()
        .map(|_| spirv_val(&spv))
    {
        return Err(format!("generated module is invalid: {e}"));
    }
    let lib = translate(&spv).map_err(|(rc, e)| format!("translate failed ({rc}): {e}"))?;
    let out_words = layout.words_per_thread * THREADS;
    let ours = match crate::oracle_run_compute_words(
        Some(&lib),
        None,
        MslMathMode::Relaxed,
        input,
        out_words,
        THREADS,
    ) {
        Ok(v) => v,
        Err(e) if e.contains("no Metal device") || e.contains("MTLCreateSystemDefaultDevice") => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let ev = Evidence {
        spv,
        lib,
        msl: String::new(),
        reference: ours.clone(),
        ours,
        has_reference: false,
        layout,
        input: input.to_vec(),
    };
    let mut bad = Vec::new();
    let nn = prog.nodes.len();
    let mut undefined = vec![vec![Vec::new(); THREADS]; nn];
    for (i, node) in prog.nodes.iter().enumerate() {
        let t = node.ty;
        for th in 0..THREADS {
            let o = ev.lanes(&ev.ours, i, th, t.n);
            let args: Vec<Vec<u64>> = node
                .args()
                .iter()
                .map(|&a| ev.lanes(&ev.ours, a, th, prog.nodes[a].ty.n))
                .collect();
            let from_undefined = undefined_operands(prog, i, &args, &undefined, th);
            undefined[i][th] = (0..t.n as usize)
                .map(|l| from_undefined[l] || spec_exclusion(prog, i, &args, l).is_some())
                .collect();
            let cpu = expected_leaf(prog, i, &ev.input, th).or_else(|| cpu_eval(prog, i, &args));
            let scale = error_scale(prog, i, &args);
            for lane in 0..t.n as usize {
                if undefined[i][th][lane]
                    || (cpu.is_none() && nonfinite_operand(prog, i, &args, lane))
                {
                    continue;
                }
                let model = if let Some(c) = &cpu {
                    let ok = if t.s.is_float() {
                        float_ok(Tol::Exact, t.s, o[lane], c[lane], 0.0)
                    } else {
                        o[lane] == c[lane]
                    };
                    (!ok).then_some(c[lane])
                } else {
                    let hosts: Vec<u64> = [false, true]
                        .iter()
                        .flat_map(|&fl| [f64::NAN, 0.0, -0.0].map(|z| (fl, z)))
                        .filter_map(|(fl, z)| host_float(prog, i, &args, lane, fl, z))
                        .map(|h| float_bits(t.s, h))
                        .collect();
                    (!hosts.is_empty()
                        && !hosts
                            .iter()
                            .any(|&h| float_ok(node.tol, t.s, o[lane], h, scale)))
                    .then(|| hosts[0])
                };
                if let Some(m) = model {
                    let argv: Vec<String> = node
                        .args()
                        .iter()
                        .zip(&args)
                        .map(|(&a, v)| {
                            let at = prog.nodes[a].ty;
                            format!(
                                "[{}]",
                                v.iter()
                                    .map(|&b| fmt_lane(at.s, b))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        })
                        .collect();
                    bad.push(format!(
                        "{} thread {th} lane {lane}: args {} -> ours {}, model {}",
                        prog.describe_node(i),
                        argv.join(" "),
                        fmt_lane(t.s, o[lane]),
                        fmt_lane(t.s, m)
                    ));
                }
            }
        }
    }
    Ok(Some(bad))
}

/// The case for `seed`.
pub fn run_case(seed: u64) -> (Program, Outcome, Option<Evidence>) {
    let prog = generate(seed);
    let input = random_inputs(seed);
    let (o, ev) = run_program(seed, &prog, &input);
    (prog, o, ev)
}

/// Every node's lanes for `thread` on both sides (and the host model's), for triage.
pub fn dump(seed: u64, thread: usize) -> String {
    let (prog, o, ev) = run_case(seed);
    let mut s = format!(
        "seed {seed}: {:?}, {} mismatches\n",
        o.status,
        o.mismatches.len()
    );
    let Some(ev) = ev else { return s };
    for (i, node) in prog.nodes.iter().enumerate() {
        let f = |side: &[u32]| {
            ev.lanes(side, i, thread, node.ty.n)
                .iter()
                .map(|&b| fmt_lane(node.ty.s, b))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let args: Vec<Vec<u64>> = node
            .args()
            .iter()
            .map(|&a| ev.lanes(&ev.ours, a, thread, prog.nodes[a].ty.n))
            .collect();
        let cpu = expected_leaf(&prog, i, &ev.input, thread).or_else(|| cpu_eval(&prog, i, &args));
        let _ = writeln!(
            s,
            "{}\n    ours [{}]\n    ref  [{}]",
            prog.describe_node(i),
            f(&ev.ours),
            f(&ev.reference)
        );
        if let Some(c) = cpu {
            let _ = writeln!(
                s,
                "    cpu  [{}]",
                c.iter()
                    .map(|&b| fmt_lane(node.ty.s, b))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    s
}

// ---- Reporting and minimisation ---------------------------------------------------------------------------------

/// A program holding only node `i` of `prog`, its arguments turned into leaves fed with the argument values thread
/// `thread` saw; and the matching input.
pub fn isolate(prog: &Program, ev: &Evidence, i: usize, threads: &[usize]) -> (Program, Vec<u32>) {
    let node = &prog.nodes[i];
    let mut p = Program::default();
    let mut input = vec![0u32; THREADS * IN_WORDS];
    let mut next_word = 0u16;
    let mut new_args = Vec::new();
    for &a in node.args() {
        let at = prog.nodes[a].ty;
        let words: Vec<u16> = (0..at.n).map(|k| next_word + u16::from(k)).collect();
        for (slot, th) in (0..THREADS).zip(threads.iter().cycle()) {
            let lanes = ev.lanes(&ev.ours, a, *th, at.n);
            for (k, &v) in lanes.iter().enumerate() {
                input[slot * IN_WORDS + usize::from(next_word) + k] = v as u32;
            }
        }
        next_word += u16::from(at.n);
        new_args.push(p.nodes.len());
        p.nodes.push(Node {
            ty: at,
            kind: Kind::Leaf(words),
            tol: Tol::Move,
            name: "Leaf",
            sanitizer: false,
        });
    }
    let mut n = node.clone();
    if let Some(args) = n.args_mut() {
        *args = new_args;
    }
    p.nodes.push(n);
    (p, input)
}

/// `prog` without node `k` (which nothing uses), indices renumbered.
fn without(prog: &Program, k: usize) -> Program {
    let mut p = prog.clone();
    p.nodes.remove(k);
    for n in &mut p.nodes {
        if let Some(args) = n.args_mut() {
            for a in args.iter_mut() {
                if *a > k {
                    *a -= 1;
                }
            }
        }
    }
    p
}

/// Deletes every node it can (nodes nothing uses, one at a time) while node `target` still shows a mismatch of the
/// same kind on the same input: the smallest program in which the divergence keeps its context.
pub fn shrink(
    seed: u64,
    prog: &Program,
    input: &[u32],
    target: usize,
    what: &str,
) -> (Program, usize) {
    let mut cur = prog.clone();
    let mut t = target;
    loop {
        let mut changed = false;
        let mut k = cur.nodes.len();
        while k > 0 {
            k -= 1;
            if k == t || cur.nodes.iter().any(|n| n.args().contains(&k)) {
                continue;
            }
            let cand = without(&cur, k);
            let nt = if k < t { t - 1 } else { t };
            let (o, _) = run_program(seed, &cand, input);
            if o.mismatches
                .iter()
                .chain(&o.platform)
                .any(|m| m.node == nt && m.what == what)
            {
                cur = cand;
                t = nt;
                changed = true;
            }
        }
        if !changed {
            return (cur, t);
        }
    }
}

fn report(prog: &Program, ev: Option<&Evidence>, o: &Outcome) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "seed {}: {:?}", o.seed, o.status);
    for i in 0..prog.nodes.len() {
        let _ = writeln!(s, "  {}", prog.describe_node(i));
    }
    let Some(ev) = ev else { return s };
    for m in o.mismatches.iter().chain(&o.platform).take(32) {
        let node = &prog.nodes[m.node];
        let _ = writeln!(
            s,
            "mismatch ({}) at node {} thread {} lane {}:",
            m.what, m.node, m.thread, m.lane
        );
        let _ = writeln!(s, "  {}", prog.describe_node(m.node));
        for &a in node.args() {
            let at = prog.nodes[a].ty;
            let v: Vec<String> = ev
                .lanes(&ev.ours, a, m.thread, at.n)
                .iter()
                .map(|&b| fmt_lane(at.s, b))
                .collect();
            let _ = writeln!(s, "    n{a} = [{}]", v.join(", "));
        }
        let _ = writeln!(
            s,
            "    ours = {}\n    ref  = {}\n    cpu  = {}",
            fmt_lane(node.ty.s, m.ours),
            fmt_lane(node.ty.s, m.reference),
            m.cpu.map_or("-".into(), |c| fmt_lane(node.ty.s, c))
        );
    }
    s
}

/// Writes a failing case under `dir`: the full case, and (for a divergence) the culprit node alone when it still
/// diverges in isolation.
pub fn save_failure(
    dir: &Path,
    prog: &Program,
    o: &Outcome,
    ev: Option<&Evidence>,
) -> std::io::Result<PathBuf> {
    let first = o.mismatches.first().or(o.platform.first());
    let tag = match (first, &o.status) {
        (Some(m), _) if o.mismatches.is_empty() => format!(
            "platform-seed{}-n{}-{}",
            o.seed, m.node, prog.nodes[m.node].name
        ),
        (Some(m), _) => format!("seed{}-n{}-{}", o.seed, m.node, prog.nodes[m.node].name),
        (None, Status::Invalid(_)) => format!("seed{}-invalid", o.seed),
        (None, _) => format!("seed{}-error", o.seed),
    };
    let d = dir.join(tag);
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join("report.txt"), report(prog, ev, o))?;
    let (words, _) = emit(prog);
    let spv = words_to_bytes(&words);
    std::fs::write(d.join("case.spv"), &spv)?;
    if let Ok(dis) = pipe("spirv-dis", &["-"], &spv) {
        std::fs::write(d.join("case.spvasm"), dis)?;
    }
    if let Some(ev) = ev {
        std::fs::write(d.join("reference.msl"), &ev.msl)?;
        std::fs::write(d.join("ours.metallib"), &ev.lib)?;
        if let Some(m) = first {
            let threads: Vec<usize> = {
                let mut t: Vec<usize> = o
                    .mismatches
                    .iter()
                    .chain(&o.platform)
                    .filter(|x| x.node == m.node)
                    .map(|x| x.thread)
                    .collect();
                t.dedup();
                t
            };
            let (mini, input) = isolate(prog, ev, m.node, &threads);
            let (mo, mev) = run_program(o.seed, &mini, &input);
            let reproduces = !mo.mismatches.is_empty() || !mo.platform.is_empty();
            let (mw, _) = emit(&mini);
            let mspv = words_to_bytes(&mw);
            std::fs::write(d.join("min.spv"), &mspv)?;
            if let Ok(dis) = pipe("spirv-dis", &["-"], &mspv) {
                std::fs::write(d.join("min.spvasm"), dis)?;
            }
            let mut r = format!("isolated node reproduces: {reproduces}\n");
            r.push_str(&report(&mini, mev.as_ref(), &mo));
            std::fs::write(d.join("min-report.txt"), r)?;
            if let Some(mev) = mev {
                std::fs::write(d.join("min-reference.msl"), &mev.msl)?;
                std::fs::write(d.join("min-ours.metallib"), &mev.lib)?;
            }
            if !reproduces {
                // Context matters: shrink the whole program around the culprit instead.
                let (small, _) = shrink(o.seed, prog, &ev.input, m.node, m.what);
                let (so, sev) = run_program(o.seed, &small, &ev.input);
                std::fs::write(
                    d.join("shrunk-report.txt"),
                    report(&small, sev.as_ref(), &so),
                )?;
                let (sw, _) = emit(&small);
                let sspv = words_to_bytes(&sw);
                std::fs::write(d.join("shrunk.spv"), &sspv)?;
                if let Ok(dis) = pipe("spirv-dis", &["-"], &sspv) {
                    std::fs::write(d.join("shrunk.spvasm"), dis)?;
                }
                if let Some(sev) = sev {
                    std::fs::write(d.join("shrunk-reference.msl"), &sev.msl)?;
                    std::fs::write(d.join("shrunk-ours.metallib"), &sev.lib)?;
                }
            }
        }
    }
    Ok(d)
}

/// Totals of a campaign.
#[derive(Default, Debug)]
pub struct Summary {
    pub cases: usize,
    pub ok: usize,
    pub failed: Vec<u64>,
    pub unsupported: BTreeMap<String, usize>,
    pub no_reference: usize,
    /// Why the reference could not be built, by first error line.
    pub no_reference_why: BTreeMap<String, usize>,
    pub excluded: BTreeMap<&'static str, usize>,
    /// Reference (SPIRV-Cross / Metal) lanes that disagree with the host model where ours agrees, by operation.
    pub reference_defects: BTreeMap<&'static str, usize>,
    /// Metal compiler defects both paths hit (ours == reference != spec): seed and first lane, per case.
    pub platform: Vec<String>,
    pub nodes: usize,
    /// Failure messages, first per seed.
    pub failures: Vec<String>,
}

/// Runs seeds `seeds` on `jobs` threads; failing cases go under `out_dir` when given.
pub fn campaign(
    seeds: std::ops::Range<u64>,
    jobs: usize,
    out_dir: Option<&Path>,
    verbose: bool,
) -> Summary {
    let next = std::sync::atomic::AtomicU64::new(seeds.start);
    let summary = std::sync::Mutex::new(Summary::default());
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1) {
            sc.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= seeds.end {
                        break;
                    }
                    let (prog, o, ev) = run_case(seed);
                    let mut saved = None;
                    if (o.failed() || !o.platform.is_empty())
                        && let Some(dir) = out_dir
                    {
                        saved = save_failure(dir, &prog, &o, ev.as_ref()).ok();
                    }
                    let mut s = summary.lock().unwrap();
                    s.cases += 1;
                    s.nodes += o.nodes;
                    for (k, v) in &o.excluded {
                        *s.excluded.entry(k).or_default() += v;
                    }
                    for (k, v) in &o.reference_defects {
                        *s.reference_defects.entry(k).or_default() += v;
                    }
                    if let Some(m) = o.platform.first() {
                        s.platform.push(format!(
                            "seed {seed}: {} lane(s), first at {}",
                            o.platform.len(),
                            prog.describe_node(m.node)
                        ));
                    }
                    match &o.status {
                        Status::Unsupported(e) => {
                            let key = e.split(" (").next().unwrap_or(e).chars().take(90).collect::<String>();
                            *s.unsupported.entry(key).or_default() += 1;
                        }
                        Status::NoReference(e) => {
                            s.no_reference += 1;
                            let line = e.lines().find(|l| l.contains("error")).unwrap_or(e);
                            // Drop the source position so equal errors group.
                            let line = line.split_once(": error: ").map_or(line, |(_, msg)| msg);
                            let key = if line.contains("cannot initialize a variable of type")
                                || line.contains("implicit conversions between vector types")
                            {
                                "SPIRV-Cross MSL mixes signed and unsigned vector types (does not compile)".to_string()
                            } else {
                                line.chars().take(110).collect::<String>()
                            };
                            *s.no_reference_why.entry(key).or_default() += 1;
                        }
                        _ => {}
                    }
                    if o.failed() {
                        s.failed.push(seed);
                        let msg = match (o.mismatches.first(), &o.status) {
                            (Some(m), _) => format!(
                                "seed {seed}: {} mismatch(es), first {} at {}",
                                o.mismatches.len(),
                                m.what,
                                prog.describe_node(m.node)
                            ),
                            (None, st) => format!("seed {seed}: {st:?}"),
                        };
                        if verbose {
                            eprintln!("{msg}{}", saved.map_or(String::new(), |p| format!(" -> {}", p.display())));
                        }
                        s.failures.push(msg);
                    } else if matches!(o.status, Status::Ok) && o.platform.is_empty() {
                        s.ok += 1;
                    }
                }
            });
        }
    });
    let mut s = summary.into_inner().unwrap();
    // The Metal compiler service drops connections under parallel load: re-run those cases alone.
    let transient: Vec<u64> = s
        .failed
        .iter()
        .copied()
        .filter(|&seed| {
            s.failures
                .iter()
                .any(|f| f.starts_with(&format!("seed {seed}:")) && f.contains("XPC_ERROR"))
        })
        .collect();
    for seed in transient {
        let (_, o, _) = run_case(seed);
        if !o.failed() {
            s.failed.retain(|&x| x != seed);
            s.failures
                .retain(|f| !f.starts_with(&format!("seed {seed}:")));
            if matches!(o.status, Status::Ok) && o.platform.is_empty() {
                s.ok += 1;
            }
        }
    }
    s.failed.sort_unstable();
    s
}

// =================================================================================================================
// Extended GPU differential fuzz suites:
//   1. `Suite::ArgbufTex`        -- `BindingMode::ArgumentBuffer` compute kernels with 2D-array color & depth
//                                   textures/samplers (single and descriptor arrays): OpImageSampleExplicitLod,
//                                   OpImageSampleDrefExplicitLod, OpImageFetch, OpImageGather, OpImageDrefGather,
//                                   OpImageQuerySizeLod, OpImageQueryLevels.
//   2. `Suite::AtomicsSubgroups` -- Direct-mode 64-thread compute kernels exercising OpAtomic* on both
//                                   StorageBuffer (device) and Workgroup (threadgroup) memory with OpControlBarrier,
//                                   plus OpGroupNonUniform* (vote, ballot, broadcast, shuffle, quad, arithmetic,
//                                   bitwise, logical reductions & scans).
// =================================================================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    /// Existing direct-mode SSA ALU/control-flow/GLSL.std.450 fuzzer.
    Core,
    /// `BindingMode::ArgumentBuffer` with color & depth 2D-array textures/samplers.
    ArgbufTex,
    /// `OpAtomic*` (StorageBuffer + Workgroup) and `OpGroupNonUniform*` subgroups.
    AtomicsSubgroups,
}

impl Suite {
    pub fn as_str(self) -> &'static str {
        match self {
            Suite::Core => "core",
            Suite::ArgbufTex => "argbuf-tex",
            Suite::AtomicsSubgroups => "atomics-subgroups",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "core" => Some(Suite::Core),
            "argbuf-tex" | "argbuf" => Some(Suite::ArgbufTex),
            "atomics-subgroups" | "atomics" | "subgroups" => Some(Suite::AtomicsSubgroups),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExtendedMismatch {
    pub slot: usize,
    pub label: String,
    pub thread: usize,
    pub ours: u32,
    pub reference: u32,
}

#[derive(Clone, Debug)]
pub struct ExtendedOutcome {
    pub suite: Suite,
    pub seed: u64,
    pub status: Status,
    pub mismatches: Vec<ExtendedMismatch>,
    pub ops: usize,
    pub spv: Vec<u8>,
    pub msl: String,
    pub lib: Vec<u8>,
    pub labels: Vec<String>,
}

impl ExtendedOutcome {
    pub fn failed(&self) -> bool {
        !self.mismatches.is_empty()
            || matches!(
                self.status,
                Status::Invalid(_) | Status::TranslatorError(..) | Status::RunError(_)
            )
    }
}

#[derive(Debug)]
pub struct ExtendedSummary {
    pub suite: Suite,
    pub cases: usize,
    pub ok: usize,
    pub failed: Vec<u64>,
    pub unsupported: BTreeMap<String, usize>,
    pub no_reference: usize,
    pub no_reference_why: BTreeMap<String, usize>,
    pub ops: usize,
    pub failures: Vec<String>,
}

impl ExtendedSummary {
    fn new(suite: Suite) -> Self {
        Self {
            suite,
            cases: 0,
            ok: 0,
            failed: Vec::new(),
            unsupported: BTreeMap::new(),
            no_reference: 0,
            no_reference_why: BTreeMap::new(),
            ops: 0,
            failures: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotCmp {
    Exact,
    Float(u32), // max ULPs tolerance (with NaN / ±0 equivalence)
}

#[derive(Clone, Debug)]
struct SlotMeta {
    label: String,
    cmp: SlotCmp,
}

fn words_match(cmp: SlotCmp, a: u32, b: u32) -> bool {
    match cmp {
        SlotCmp::Exact => a == b,
        SlotCmp::Float(max_ulps) => {
            if a == b {
                return true;
            }
            let fa = f32::from_bits(a);
            let fb = f32::from_bits(b);
            if fa.is_nan() && fb.is_nan() {
                return true;
            }
            if fa == 0.0 && fb == 0.0 {
                return true;
            }
            if !fa.is_finite() || !fb.is_finite() {
                return false;
            }
            let tol = if max_ulps == 0 {
                Tol::Exact
            } else {
                Tol::Ulps(max_ulps)
            };
            float_ok(tol, Sc::F32, u64::from(a), u64::from(b), 1.0)
        }
    }
}

/// Parses SPIRV-Cross's `struct spvDescriptorSetBuffer0` into `(ArgSlot list, slot count)`.
pub fn parse_msl_argbuf0_layout(msl: &str) -> Result<(Vec<crate::ArgSlot>, u32), String> {
    let body = msl
        .split("struct spvDescriptorSetBuffer0")
        .nth(1)
        .and_then(|s| s.split("};").next())
        .ok_or_else(|| "spvDescriptorSetBuffer0 not found in reference MSL".to_string())?;
    let mut slots = Vec::new();
    let mut end = 0u32;
    for line in body.lines() {
        let Some((decl, rest)) = line.trim().split_once(" [[id(") else {
            continue;
        };
        let aid: u32 = rest
            .split(')')
            .next()
            .ok_or_else(|| "bad [[id(...)]]".to_string())?
            .parse()
            .map_err(|e| format!("bad arg_id: {e}"))?;
        let (ty, name) = decl
            .rsplit_once(' ')
            .ok_or_else(|| format!("bad argbuf member: {decl}"))?;
        let n: u32 = ty
            .strip_prefix("array<")
            .and_then(|t| t.strip_suffix('>'))
            .and_then(|t| t.rsplit_once(", "))
            .map_or(Ok(0u32), |(_, n)| {
                n.parse().map_err(|e| format!("bad array length: {e}"))
            })?;
        end = end.max(aid + n.max(1));
        slots.push(crate::ArgSlot {
            name: name.to_string(),
            arg_id: aid,
            n,
        });
    }
    Ok((slots, end))
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct OracleTexArrayFfi {
    tex_id: u32,
    smp_id: u32,
    n: u32,
    layers: u32,
    depth: u32,
    values: *const f32,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn ibuilder_air_oracle_run_compute_tex_arrays(
        metallib: *const u8,
        len: usize,
        msl_src: *const std::ffi::c_char,
        arrays: *const OracleTexArrayFfi,
        n_arrays: usize,
        ubo_id: u32,
        ubo: *const u8,
        ubo_len: usize,
        out_id: u32,
        out: *mut u32,
        out_words: usize,
        err_buf: *mut std::ffi::c_char,
        err_cap: usize,
    ) -> i32;
}

#[cfg(target_os = "macos")]
static TEX_ORACLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "macos")]
fn run_oracle_tex_arrays(
    metallib: Option<&[u8]>,
    msl_src: Option<&str>,
    arrays: &[OracleTexArrayFfi],
    ubo_id: u32,
    ubo: &[u8],
    out_id: u32,
    out_words: usize,
) -> Result<Vec<u32>, String> {
    // Serialize calls until `gpu_oracle.mm` retains `MTLSamplerState` across the GPU dispatch.
    let _guard = TEX_ORACLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let msl_c = msl_src
        .map(std::ffi::CString::new)
        .transpose()
        .map_err(|_| "msl contains NUL".to_string())?;
    let mut out = vec![0u32; out_words];
    let mut err = [0 as std::ffi::c_char; 1024];
    for attempt in 0..5 {
        // SAFETY: `metallib`, `msl_c`, `arrays`, `ubo`, `out`, `err` are valid for the duration of the FFI call.
        let rc = unsafe {
            ibuilder_air_oracle_run_compute_tex_arrays(
                metallib.map_or(std::ptr::null(), <[u8]>::as_ptr),
                metallib.map_or(0, <[u8]>::len),
                msl_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                arrays.as_ptr(),
                arrays.len(),
                ubo_id,
                ubo.as_ptr(),
                ubo.len(),
                out_id,
                out.as_mut_ptr(),
                out.len(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc == 0 {
            return Ok(out);
        }
        let msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if msg.contains("XPC_ERROR") && attempt < 4 {
            std::thread::sleep(std::time::Duration::from_millis(250 << attempt));
            continue;
        }
        return Err(format!("run_compute_tex_arrays rc={rc}: {msg}"));
    }
    unreachable!()
}

/// Lightweight SPIR-V 1.3 builder for the extended suites.
struct SpvMod {
    bound: u32,
    caps: BTreeSet<u32>,
    names: Vec<u32>,
    decorations: Vec<u32>,
    types_consts_vars: Vec<u32>,
    body: Vec<u32>,
    interfaces: Vec<u32>,
    u32_consts: HashMap<u32, u32>,
    i32_consts: HashMap<i32, u32>,
    f32_consts: HashMap<u32, u32>,
    t_void: u32,
    t_fn: u32,
    t_bool: u32,
    t_u32: u32,
    t_i32: u32,
    t_f32: u32,
    t_uvec2: u32,
    t_uvec3: u32,
    t_uvec4: u32,
    t_ivec2: u32,
    t_ivec3: u32,
    t_vec2: u32,
    t_vec3: u32,
    t_vec4: u32,
    t_bvec2: u32,
    c_true: u32,
    c_false: u32,
    main_id: u32,
}

impl SpvMod {
    fn new() -> Self {
        let mut m = Self {
            bound: 1,
            caps: BTreeSet::from([1]), // Shader
            names: Vec::new(),
            decorations: Vec::new(),
            types_consts_vars: Vec::new(),
            body: Vec::new(),
            interfaces: Vec::new(),
            u32_consts: HashMap::new(),
            i32_consts: HashMap::new(),
            f32_consts: HashMap::new(),
            t_void: 0,
            t_fn: 0,
            t_bool: 0,
            t_u32: 0,
            t_i32: 0,
            t_f32: 0,
            t_uvec2: 0,
            t_uvec3: 0,
            t_uvec4: 0,
            t_ivec2: 0,
            t_ivec3: 0,
            t_vec2: 0,
            t_vec3: 0,
            t_vec4: 0,
            t_bvec2: 0,
            c_true: 0,
            c_false: 0,
            main_id: 0,
        };
        m.main_id = m.id();
        m.t_void = m.id();
        ins(&mut m.types_consts_vars, op::OpTypeVoid, &[m.t_void]);
        m.t_fn = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeFunction,
            &[m.t_fn, m.t_void],
        );
        m.t_bool = m.id();
        ins(&mut m.types_consts_vars, op::OpTypeBool, &[m.t_bool]);
        m.t_u32 = m.id();
        ins(&mut m.types_consts_vars, op::OpTypeInt, &[m.t_u32, 32, 0]);
        m.t_i32 = m.id();
        ins(&mut m.types_consts_vars, op::OpTypeInt, &[m.t_i32, 32, 1]);
        m.t_f32 = m.id();
        ins(&mut m.types_consts_vars, op::OpTypeFloat, &[m.t_f32, 32]);
        m.t_uvec2 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_uvec2, m.t_u32, 2],
        );
        m.t_uvec3 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_uvec3, m.t_u32, 3],
        );
        m.t_uvec4 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_uvec4, m.t_u32, 4],
        );
        m.t_ivec2 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_ivec2, m.t_i32, 2],
        );
        m.t_ivec3 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_ivec3, m.t_i32, 3],
        );
        m.t_vec2 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_vec2, m.t_f32, 2],
        );
        m.t_vec3 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_vec3, m.t_f32, 3],
        );
        m.t_vec4 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_vec4, m.t_f32, 4],
        );
        m.t_bvec2 = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeVector,
            &[m.t_bvec2, m.t_bool, 2],
        );
        m.c_true = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpConstantTrue,
            &[m.t_bool, m.c_true],
        );
        m.c_false = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpConstantFalse,
            &[m.t_bool, m.c_false],
        );
        m
    }
    fn id(&mut self) -> u32 {
        let r = self.bound;
        self.bound += 1;
        r
    }
    fn name(&mut self, target: u32, s: &str) {
        let mut w = vec![target];
        w.extend(str_words(s));
        ins(&mut self.names, op::OpName, &w);
    }
    fn dec(&mut self, target: u32, ops: &[u32]) {
        let mut w = vec![target];
        w.extend_from_slice(ops);
        ins(&mut self.decorations, op::OpDecorate, &w);
    }
    fn mdec(&mut self, target: u32, member: u32, ops: &[u32]) {
        let mut w = vec![target, member];
        w.extend_from_slice(ops);
        ins(&mut self.decorations, op::OpMemberDecorate, &w);
    }
    fn cu32(&mut self, v: u32) -> u32 {
        if let Some(&id) = self.u32_consts.get(&v) {
            return id;
        }
        let id = self.id();
        ins(
            &mut self.types_consts_vars,
            op::OpConstant,
            &[self.t_u32, id, v],
        );
        self.u32_consts.insert(v, id);
        id
    }
    fn ci32(&mut self, v: i32) -> u32 {
        if let Some(&id) = self.i32_consts.get(&v) {
            return id;
        }
        let id = self.id();
        ins(
            &mut self.types_consts_vars,
            op::OpConstant,
            &[self.t_i32, id, v as u32],
        );
        self.i32_consts.insert(v, id);
        id
    }
    fn cf32(&mut self, v: f32) -> u32 {
        let bits = v.to_bits();
        if let Some(&id) = self.f32_consts.get(&bits) {
            return id;
        }
        let id = self.id();
        ins(
            &mut self.types_consts_vars,
            op::OpConstant,
            &[self.t_f32, id, bits],
        );
        self.f32_consts.insert(bits, id);
        id
    }
    fn civec2(&mut self, x: i32, y: i32) -> u32 {
        let cx = self.ci32(x);
        let cy = self.ci32(y);
        let id = self.id();
        ins(
            &mut self.types_consts_vars,
            op::OpConstantComposite,
            &[self.t_ivec2, id, cx, cy],
        );
        id
    }
    fn ptr_ty(&mut self, storage_class: u32, pointee: u32) -> u32 {
        let id = self.id();
        ins(
            &mut self.types_consts_vars,
            op::OpTypePointer,
            &[id, storage_class, pointee],
        );
        id
    }
    fn add_builtin_in(&mut self, ty: u32, builtin: u32) -> u32 {
        let ptr = self.ptr_ty(1, ty); // Input
        let var = self.id();
        ins(&mut self.types_consts_vars, op::OpVariable, &[ptr, var, 1]);
        self.dec(var, &[11, builtin]); // BuiltIn
        self.interfaces.push(var);
        var
    }
    fn finish(self) -> Vec<u8> {
        let mut out = vec![0x0723_0203u32, 0x0001_0300, 0, self.bound, 0];
        for &c in &self.caps {
            ins(&mut out, op::OpCapability, &[c]);
        }
        ins(&mut out, op::OpMemoryModel, &[0, 1]); // Logical GLSL450
        let mut ep = vec![5, self.main_id]; // GLCompute
        ep.extend(str_words("main0"));
        ep.extend(&self.interfaces);
        ins(&mut out, op::OpEntryPoint, &ep);
        ins(
            &mut out,
            op::OpExecutionMode,
            &[self.main_id, 17, THREADS as u32, 1, 1],
        ); // LocalSize 64 1 1
        out.extend(&self.names);
        out.extend(&self.decorations);
        out.extend(&self.types_consts_vars);
        ins(
            &mut out,
            op::OpFunction,
            &[self.t_void, self.main_id, 0, self.t_fn],
        );
        out.extend(&self.body);
        ins(&mut out, op::OpReturn, &[]);
        ins(&mut out, op::OpFunctionEnd, &[]);
        words_to_bytes(&out)
    }
}

// ---- Suite 1: ArgumentBuffer + textures/samplers ----------------------------------------------------------------

struct ArgbufTexCase {
    spv: Vec<u8>,
    n_color: u32,
    n_depth: u32,
    layers: u32,
    color_vals: Vec<f32>,
    depth_vals: Vec<f32>,
    ubo_bytes: Vec<u8>,
    slots: Vec<SlotMeta>,
}

fn generate_argbuf_tex_case(seed: u64) -> ArgbufTexCase {
    let mut rng = Rng::new(seed ^ 0xA1B2_C3D4_E5F6_0718);
    let n_color = [1u32, 1, 2, 4, 8][rng.below(5)];
    let n_depth = [1u32, 1, 2, 4][rng.below(4)];
    let layers = [2u32, 3, 4, 6][rng.below(4)];

    let mut color_vals = Vec::with_capacity((n_color * layers * 4) as usize);
    for k in 0..n_color {
        for l in 0..layers {
            for c in 0..4u32 {
                // Distinct exact binary floats so any wrong texture/layer/component stands out immediately.
                let base = ((k * 37 + l * 11 + c * 3 + (rng.below(19) as u32)) as f32) / 32.0 - 1.5;
                color_vals.push(base);
            }
        }
    }
    let mut depth_vals = Vec::with_capacity((n_depth * layers) as usize);
    for k in 0..n_depth {
        for l in 0..layers {
            let d = ((k * 7 + l * 3 + 1 + (rng.below(5) as u32)) as f32) / 64.0;
            depth_vals.push(d.clamp(0.015625, 0.984375));
        }
    }

    // UBO: 64 * uvec4 (1024 bytes): [color_idx, depth_idx, layer, dref_f32_bits]
    let mut ubo_bytes = Vec::with_capacity(THREADS * 16);
    for t in 0..THREADS as u32 {
        let ci = (t.wrapping_mul(5).wrapping_add(rng.below(17) as u32)) % n_color;
        let di = (t.wrapping_mul(3).wrapping_add(rng.below(13) as u32)) % n_depth;
        let lay = (t.wrapping_add(rng.below(7) as u32)) % layers;
        let d = depth_vals[(di * layers + lay) as usize];
        let dref = match t % 3 {
            0 => d,                                  // equal -> LessEqual passes (1.0)
            1 => f32::from_bits(d.to_bits() + 1024), // slightly above -> LessEqual fails (0.0)
            _ => (d - 0.0078125).max(0.0),           // below -> LessEqual passes (1.0)
        };
        for w in [ci, di, lay, dref.to_bits()] {
            ubo_bytes.extend_from_slice(&w.to_le_bytes());
        }
    }

    let mut m = SpvMod::new();
    m.caps.insert(50); // ImageQuery
    if n_color > 1 || n_depth > 1 {
        m.caps.insert(29); // SampledImageArrayDynamicIndexing
    }

    let gid_var = m.add_builtin_in(m.t_uvec3, 28); // GlobalInvocationId

    // Uniform block `cp_c0` at binding 0: struct { uvec4[64] }
    let c64 = m.cu32(THREADS as u32);
    let t_ubo_arr = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeArray,
        &[t_ubo_arr, m.t_uvec4, c64],
    );
    m.dec(t_ubo_arr, &[6, 16]); // ArrayStride 16
    let t_ubo_blk = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeStruct,
        &[t_ubo_blk, t_ubo_arr],
    );
    m.dec(t_ubo_blk, &[2]); // Block
    m.mdec(t_ubo_blk, 0, &[35, 0]); // Offset 0
    let t_ptr_ubo_blk = m.ptr_ty(2, t_ubo_blk); // Uniform
    let t_ptr_ubo_v4 = m.ptr_ty(2, m.t_uvec4);
    let ubo_var = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpVariable,
        &[t_ptr_ubo_blk, ubo_var, 2],
    );
    m.name(ubo_var, "cp_c0");
    m.dec(ubo_var, &[34, 0]);
    m.dec(ubo_var, &[33, 0]);

    // StorageBuffer `cp_s0` at binding 1: struct { u32[] }
    let t_rt_u32 = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeRuntimeArray,
        &[t_rt_u32, m.t_u32],
    );
    m.dec(t_rt_u32, &[6, 4]); // ArrayStride 4
    let t_out_blk = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeStruct,
        &[t_out_blk, t_rt_u32],
    );
    m.dec(t_out_blk, &[2]); // Block
    m.mdec(t_out_blk, 0, &[35, 0]); // Offset 0
    let t_ptr_sb_blk = m.ptr_ty(12, t_out_blk); // StorageBuffer
    let t_ptr_sb_u32 = m.ptr_ty(12, m.t_u32);
    let out_var = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpVariable,
        &[t_ptr_sb_blk, out_var, 12],
    );
    m.name(out_var, "cp_s0");
    m.dec(out_var, &[34, 0]);
    m.dec(out_var, &[33, 1]);

    // Color 2DArray sampled image (binding 2): `cp_t2da_0`
    let t_img_c = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeImage,
        &[t_img_c, m.t_f32, 1, 0, 1, 0, 1, 0],
    );
    let t_simg_c = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeSampledImage,
        &[t_simg_c, t_img_c],
    );
    let t_ptr_simg_c = m.ptr_ty(0, t_simg_c); // UniformConstant
    let color_var = if n_color == 1 {
        let v = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpVariable,
            &[t_ptr_simg_c, v, 0],
        );
        v
    } else {
        let cn = m.cu32(n_color);
        let t_arr = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeArray,
            &[t_arr, t_simg_c, cn],
        );
        let t_ptr_arr = m.ptr_ty(0, t_arr);
        let v = m.id();
        ins(&mut m.types_consts_vars, op::OpVariable, &[t_ptr_arr, v, 0]);
        v
    };
    m.name(color_var, "cp_t2da_0");
    m.dec(color_var, &[34, 0]);
    m.dec(color_var, &[33, 2]);

    // Depth 2DArray sampled image (binding 3): `cp_t2das_0`
    let t_img_d = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeImage,
        &[t_img_d, m.t_f32, 1, 1, 1, 0, 1, 0],
    );
    let t_simg_d = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeSampledImage,
        &[t_simg_d, t_img_d],
    );
    let t_ptr_simg_d = m.ptr_ty(0, t_simg_d);
    let depth_var = if n_depth == 1 {
        let v = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpVariable,
            &[t_ptr_simg_d, v, 0],
        );
        v
    } else {
        let dn = m.cu32(n_depth);
        let t_arr = m.id();
        ins(
            &mut m.types_consts_vars,
            op::OpTypeArray,
            &[t_arr, t_simg_d, dn],
        );
        let t_ptr_arr = m.ptr_ty(0, t_arr);
        let v = m.id();
        ins(&mut m.types_consts_vars, op::OpVariable, &[t_ptr_arr, v, 0]);
        v
    };
    m.name(depth_var, "cp_t2das_0");
    m.dec(depth_var, &[34, 0]);
    m.dec(depth_var, &[33, 3]);

    // Entry block
    let entry_bb = m.id();
    ins(&mut m.body, op::OpLabel, &[entry_bb]);
    let c0_u = m.cu32(0);
    let c0_i = m.ci32(0);
    let c0_f = m.cf32(0.0);
    let c05_f = m.cf32(0.5);

    let gid_v = m.id();
    ins(&mut m.body, op::OpLoad, &[m.t_uvec3, gid_v, gid_var]);
    let gid = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, gid, gid_v, 0],
    );

    let p_param = m.id();
    ins(
        &mut m.body,
        op::OpAccessChain,
        &[t_ptr_ubo_v4, p_param, ubo_var, c0_u, gid],
    );
    let param = m.id();
    ins(&mut m.body, op::OpLoad, &[m.t_uvec4, param, p_param]);

    let color_idx_dyn = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, color_idx_dyn, param, 0],
    );
    let depth_idx_dyn = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, depth_idx_dyn, param, 1],
    );
    let layer_u = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, layer_u, param, 2],
    );
    let dref_u = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, dref_u, param, 3],
    );

    let layer_i = m.id();
    ins(&mut m.body, op::OpBitcast, &[m.t_i32, layer_i, layer_u]);
    let layer_f = m.id();
    ins(&mut m.body, op::OpConvertUToF, &[m.t_f32, layer_f, layer_u]);
    let dref_f = m.id();
    ins(&mut m.body, op::OpBitcast, &[m.t_f32, dref_f, dref_u]);

    // Helper: load color/depth sampled image (constant or dynamic index)
    let load_color = |m: &mut SpvMod, use_const: bool, const_k: u32| -> u32 {
        let p = if n_color == 1 {
            color_var
        } else {
            let idx = if use_const {
                m.cu32(const_k % n_color)
            } else {
                color_idx_dyn
            };
            let ptr = m.id();
            ins(
                &mut m.body,
                op::OpAccessChain,
                &[t_ptr_simg_c, ptr, color_var, idx],
            );
            ptr
        };
        let v = m.id();
        ins(&mut m.body, op::OpLoad, &[t_simg_c, v, p]);
        v
    };
    let load_depth = |m: &mut SpvMod, use_const: bool, const_k: u32| -> u32 {
        let p = if n_depth == 1 {
            depth_var
        } else {
            let idx = if use_const {
                m.cu32(const_k % n_depth)
            } else {
                depth_idx_dyn
            };
            let ptr = m.id();
            ins(
                &mut m.body,
                op::OpAccessChain,
                &[t_ptr_simg_d, ptr, depth_var, idx],
            );
            ptr
        };
        let v = m.id();
        ins(&mut m.body, op::OpLoad, &[t_simg_d, v, p]);
        v
    };

    let mut out_ids: Vec<(u32, SlotMeta)> = Vec::new();
    let n_ops = 6 + rng.below(5); // 6..10 texture ops per shader
    for op_i in 0..n_ops {
        let kind = match op_i {
            // Ensure every shader exercises SampleExplicitLod, Fetch, Gather, and Dref at least once!
            0 => 0,
            1 => 2,
            2 => 3,
            3 => 1,
            4 => 4,
            _ => rng.below(7),
        };
        let use_const = rng.pct(40);
        let ck = rng.below(8) as u32;
        let with_offset = rng.pct(45);
        let dx = (rng.below(3) as i32) - 1;
        let dy = (rng.below(3) as i32) - 1;
        let u_coord = m.cf32([0.5f32, 0.25, 0.75, 0.0, 1.0][rng.below(5)]);
        let v_coord = m.cf32([0.5f32, 0.25, 0.75, 0.0, 1.0][rng.below(5)]);
        let coord_f3 = m.id();
        ins(
            &mut m.body,
            op::OpCompositeConstruct,
            &[m.t_vec3, coord_f3, u_coord, v_coord, layer_f],
        );

        match kind {
            0 => {
                // OpImageSampleExplicitLod (color 2DArray)
                let si = load_color(&mut m, use_const, ck);
                let res = m.id();
                if with_offset {
                    let off = m.civec2(dx, dy);
                    ins(
                        &mut m.body,
                        op::OpImageSampleExplicitLod,
                        &[m.t_vec4, res, si, coord_f3, 0x2 | 0x8, c0_f, off],
                    );
                } else {
                    ins(
                        &mut m.body,
                        op::OpImageSampleExplicitLod,
                        &[m.t_vec4, res, si, coord_f3, 0x2, c0_f],
                    );
                }
                for c in 0..4u32 {
                    let f = m.id();
                    ins(&mut m.body, op::OpCompositeExtract, &[m.t_f32, f, res, c]);
                    let w = m.id();
                    ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, f]);
                    out_ids.push((w, SlotMeta {
                        label: format!("op{op_i}:SampleExplicitLod(n={n_color},dyn={},off={with_offset}).c{c}", !use_const && n_color > 1),
                        cmp: SlotCmp::Float(2),
                    }));
                }
            }
            1 => {
                // OpImageSampleDrefExplicitLod (depth 2DArray)
                let si = load_depth(&mut m, use_const, ck);
                let res = m.id();
                if with_offset {
                    let off = m.civec2(dx, dy);
                    ins(
                        &mut m.body,
                        op::OpImageSampleDrefExplicitLod,
                        &[m.t_f32, res, si, coord_f3, dref_f, 0x2 | 0x8, c0_f, off],
                    );
                } else {
                    ins(
                        &mut m.body,
                        op::OpImageSampleDrefExplicitLod,
                        &[m.t_f32, res, si, coord_f3, dref_f, 0x2, c0_f],
                    );
                }
                let w = m.id();
                ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, res]);
                out_ids.push((
                    w,
                    SlotMeta {
                        label: format!(
                            "op{op_i}:SampleDrefExplicitLod(n={n_depth},dyn={},off={with_offset})",
                            !use_const && n_depth > 1
                        ),
                        cmp: SlotCmp::Float(1),
                    },
                ));
            }
            2 => {
                // OpImageFetch (color 2DArray via OpImage)
                let si = load_color(&mut m, use_const, ck);
                let img = m.id();
                ins(&mut m.body, op::OpImage, &[t_img_c, img, si]);
                let ic = m.id();
                ins(
                    &mut m.body,
                    op::OpCompositeConstruct,
                    &[m.t_ivec3, ic, c0_i, c0_i, layer_i],
                );
                let res = m.id();
                // Keep offset (0, 0) for 1x1 fetch so coordinates stay in-bounds (OOB fetch is undefined in SPIR-V).
                if with_offset {
                    let off0 = m.civec2(0, 0);
                    ins(
                        &mut m.body,
                        op::OpImageFetch,
                        &[m.t_vec4, res, img, ic, 0x2 | 0x8, c0_i, off0],
                    );
                } else {
                    ins(
                        &mut m.body,
                        op::OpImageFetch,
                        &[m.t_vec4, res, img, ic, 0x2, c0_i],
                    );
                }
                for c in 0..4u32 {
                    let f = m.id();
                    ins(&mut m.body, op::OpCompositeExtract, &[m.t_f32, f, res, c]);
                    let w = m.id();
                    ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, f]);
                    out_ids.push((
                        w,
                        SlotMeta {
                            label: format!(
                                "op{op_i}:ImageFetch(n={n_color},dyn={},off={with_offset}).c{c}",
                                !use_const && n_color > 1
                            ),
                            cmp: SlotCmp::Exact,
                        },
                    ));
                }
            }
            3 => {
                // OpImageGather (color 2DArray, component 0..3)
                let si = load_color(&mut m, use_const, ck);
                let comp_v = rng.below(4) as u32;
                let comp = m.cu32(comp_v);
                let res = m.id();
                if with_offset {
                    let off = m.civec2(dx, dy);
                    ins(
                        &mut m.body,
                        op::OpImageGather,
                        &[m.t_vec4, res, si, coord_f3, comp, 0x8, off],
                    );
                } else {
                    ins(
                        &mut m.body,
                        op::OpImageGather,
                        &[m.t_vec4, res, si, coord_f3, comp],
                    );
                }
                for c in 0..4u32 {
                    let f = m.id();
                    ins(&mut m.body, op::OpCompositeExtract, &[m.t_f32, f, res, c]);
                    let w = m.id();
                    ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, f]);
                    out_ids.push((w, SlotMeta {
                        label: format!("op{op_i}:ImageGather(comp={comp_v},n={n_color},dyn={},off={with_offset}).c{c}", !use_const && n_color > 1),
                        cmp: SlotCmp::Float(2),
                    }));
                }
            }
            4 => {
                // OpImageDrefGather (depth 2DArray)
                let si = load_depth(&mut m, use_const, ck);
                let res = m.id();
                if with_offset {
                    let off = m.civec2(dx, dy);
                    ins(
                        &mut m.body,
                        op::OpImageDrefGather,
                        &[m.t_vec4, res, si, coord_f3, dref_f, 0x8, off],
                    );
                } else {
                    ins(
                        &mut m.body,
                        op::OpImageDrefGather,
                        &[m.t_vec4, res, si, coord_f3, dref_f],
                    );
                }
                for c in 0..4u32 {
                    let f = m.id();
                    ins(&mut m.body, op::OpCompositeExtract, &[m.t_f32, f, res, c]);
                    let w = m.id();
                    ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, f]);
                    out_ids.push((w, SlotMeta {
                        label: format!("op{op_i}:ImageDrefGather(n={n_depth},dyn={},off={with_offset}).c{c}", !use_const && n_depth > 1),
                        cmp: SlotCmp::Float(1),
                    }));
                }
            }
            5 => {
                // OpImageQuerySizeLod (color 2DArray)
                let si = load_color(&mut m, use_const, ck);
                let img = m.id();
                ins(&mut m.body, op::OpImage, &[t_img_c, img, si]);
                let sz = m.id();
                ins(
                    &mut m.body,
                    op::OpImageQuerySizeLod,
                    &[m.t_uvec3, sz, img, c0_i],
                );
                for c in 0..3u32 {
                    let w = m.id();
                    ins(&mut m.body, op::OpCompositeExtract, &[m.t_u32, w, sz, c]);
                    out_ids.push((
                        w,
                        SlotMeta {
                            label: format!(
                                "op{op_i}:ImageQuerySizeLod(n={n_color},dyn={}).c{c}",
                                !use_const && n_color > 1
                            ),
                            cmp: SlotCmp::Exact,
                        },
                    ));
                }
            }
            _ => {
                // OpImageQueryLevels (color or depth 2DArray)
                let is_depth = rng.pct(50);
                let img = if is_depth {
                    let si = load_depth(&mut m, use_const, ck);
                    let im = m.id();
                    ins(&mut m.body, op::OpImage, &[t_img_d, im, si]);
                    im
                } else {
                    let si = load_color(&mut m, use_const, ck);
                    let im = m.id();
                    ins(&mut m.body, op::OpImage, &[t_img_c, im, si]);
                    im
                };
                let lv = m.id();
                ins(&mut m.body, op::OpImageQueryLevels, &[m.t_u32, lv, img]);
                out_ids.push((
                    lv,
                    SlotMeta {
                        label: format!("op{op_i}:ImageQueryLevels(depth={is_depth})"),
                        cmp: SlotCmp::Exact,
                    },
                ));
            }
        }
    }

    // Also include one explicit coord-0.5 sample just to silence unused c05_f if needed
    let _ = c05_f;

    let stride = m.cu32(out_ids.len() as u32);
    let base = m.id();
    ins(&mut m.body, op::OpIMul, &[m.t_u32, base, gid, stride]);
    for (slot_i, &(val_id, _)) in out_ids.iter().enumerate() {
        let off = m.cu32(slot_i as u32);
        let idx = m.id();
        ins(&mut m.body, op::OpIAdd, &[m.t_u32, idx, base, off]);
        let ptr = m.id();
        ins(
            &mut m.body,
            op::OpAccessChain,
            &[t_ptr_sb_u32, ptr, out_var, c0_u, idx],
        );
        ins(&mut m.body, op::OpStore, &[ptr, val_id]);
    }

    let slots = out_ids.into_iter().map(|(_, meta)| meta).collect();
    ArgbufTexCase {
        spv: m.finish(),
        n_color,
        n_depth,
        layers,
        color_vals,
        depth_vals,
        ubo_bytes,
        slots,
    }
}

fn run_argbuf_tex_case(seed: u64) -> ExtendedOutcome {
    let case = generate_argbuf_tex_case(seed);
    let labels: Vec<String> = case.slots.iter().map(|s| s.label.clone()).collect();
    let mut out = ExtendedOutcome {
        suite: Suite::ArgbufTex,
        seed,
        status: Status::Ok,
        mismatches: Vec::new(),
        ops: case.slots.len(),
        spv: case.spv,
        msl: String::new(),
        lib: Vec::new(),
        labels,
    };
    if let Err(e) = spirv_val(&out.spv) {
        out.status = Status::Invalid(e);
        return out;
    }
    let msl = match pipe(
        "spirv-cross",
        &[
            "-",
            "--msl",
            "--msl-version",
            "30200",
            "--msl-argument-buffers",
            "--msl-texture-buffer-native",
        ],
        &out.spv,
    ) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            out.status = Status::NoReference(format!("spirv-cross: {e}"));
            return out;
        }
    };
    out.msl = msl;
    let (layout, total_slots) = match parse_msl_argbuf0_layout(&out.msl) {
        Ok(v) => v,
        Err(e) => {
            out.status = Status::NoReference(e);
            return out;
        }
    };
    let find_id = |name: &str| -> Result<u32, String> {
        layout
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.arg_id)
            .ok_or_else(|| format!("argbuf0 slot `{name}` missing in reference MSL"))
    };
    let (ubo_id, out_id, ct_id, cs_id, dt_id, ds_id) = match (
        find_id("cp_c0"),
        find_id("cp_s0"),
        find_id("cp_t2da_0"),
        find_id("cp_t2da_0Smplr"),
        find_id("cp_t2das_0"),
        find_id("cp_t2das_0Smplr"),
    ) {
        (Ok(a), Ok(b), Ok(c), Ok(d), Ok(e), Ok(f)) => (a, b, c, d, e, f),
        (Err(e), ..)
        | (_, Err(e), ..)
        | (_, _, Err(e), ..)
        | (_, _, _, Err(e), ..)
        | (_, _, _, _, Err(e), _)
        | (_, _, _, _, _, Err(e)) => {
            out.status = Status::NoReference(e);
            return out;
        }
    };

    let opts = TranslateOptions {
        platform: TargetPlatform::MacOS,
        min_major: 14,
        min_minor: 0,
        entry_name: "main0".into(),
        binding_mode: BindingMode::ArgumentBuffer,
        expected_argbuf0_slots: Some(total_slots),
        argbuf0_layout: Some(layout),
        ..Default::default()
    };
    match crate::translate_spirv_rc(&out.spv, &opts) {
        Ok(lib) => out.lib = lib,
        Err((2, e)) => {
            out.status = Status::Unsupported(e);
            return out;
        }
        Err((rc, e)) => {
            out.status = Status::TranslatorError(rc, e);
            return out;
        }
    }

    #[cfg(target_os = "macos")]
    {
        let arrays = [
            OracleTexArrayFfi {
                tex_id: ct_id,
                smp_id: cs_id,
                n: case.n_color,
                layers: case.layers,
                depth: 0,
                values: case.color_vals.as_ptr(),
            },
            OracleTexArrayFfi {
                tex_id: dt_id,
                smp_id: ds_id,
                n: case.n_depth,
                layers: case.layers,
                depth: 1,
                values: case.depth_vals.as_ptr(),
            },
        ];
        let out_words = case.slots.len() * THREADS;
        let ref_v = match run_oracle_tex_arrays(
            None,
            Some(&out.msl),
            &arrays,
            ubo_id,
            &case.ubo_bytes,
            out_id,
            out_words,
        ) {
            Ok(v) => v,
            Err(e) => {
                out.status = Status::NoReference(format!("reference MSL: {e}"));
                return out;
            }
        };
        let our_v = match run_oracle_tex_arrays(
            Some(&out.lib),
            None,
            &arrays,
            ubo_id,
            &case.ubo_bytes,
            out_id,
            out_words,
        ) {
            Ok(v) => v,
            Err(e) => {
                out.status = Status::RunError(e);
                return out;
            }
        };
        let n_slots = case.slots.len();
        for th in 0..THREADS {
            for (s, slot) in case.slots.iter().enumerate() {
                let idx = th * n_slots + s;
                if !words_match(slot.cmp, our_v[idx], ref_v[idx]) {
                    out.mismatches.push(ExtendedMismatch {
                        slot: s,
                        label: slot.label.clone(),
                        thread: th,
                        ours: our_v[idx],
                        reference: ref_v[idx],
                    });
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (ubo_id, out_id, ct_id, cs_id, dt_id, ds_id);
        out.status = Status::RunError("macOS Metal GPU required".into());
    }
    out
}

// ---- Suite 2: Atomics (StorageBuffer + Workgroup) & Subgroups (OpGroupNonUniform*) ------------------------------

struct AtomicsSubgroupsCase {
    spv: Vec<u8>,
    input: Vec<u32>,
    slots: Vec<SlotMeta>,
    total_out_words: usize,
}

fn generate_atomics_subgroups_case(seed: u64, include_cas: bool) -> AtomicsSubgroupsCase {
    let mut rng = Rng::new(seed ^ 0x55AA_33CC_9966_1234);
    let input = random_inputs(seed ^ 0x1020_3040);

    let mut m = SpvMod::new();
    // GroupNonUniform capabilities (SPIR-V 1.3):
    // 61 GroupNonUniform, 62 Vote, 63 Arithmetic, 64 Ballot, 65 Shuffle, 66 ShuffleRelative, 68 Quad
    for cap in [61u32, 62, 63, 64, 65, 66, 68] {
        m.caps.insert(cap);
    }

    let gid_var = m.add_builtin_in(m.t_uvec3, 28); // GlobalInvocationId
    let sg_size_var = m.add_builtin_in(m.t_u32, 36); // SubgroupSize
    let sg_lane_var = m.add_builtin_in(m.t_u32, 41); // SubgroupLocalInvocationId

    // StorageBuffer runtime array type
    let t_rt_u32 = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeRuntimeArray,
        &[t_rt_u32, m.t_u32],
    );
    m.dec(t_rt_u32, &[6, 4]);
    let t_blk = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeStruct,
        &[t_blk, t_rt_u32],
    );
    m.dec(t_blk, &[2]);
    m.mdec(t_blk, 0, &[35, 0]);
    let t_ptr_sb_blk = m.ptr_ty(12, t_blk);
    let t_ptr_sb_u32 = m.ptr_ty(12, m.t_u32);

    let src_var = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpVariable,
        &[t_ptr_sb_blk, src_var, 12],
    );
    m.dec(src_var, &[34, 0]);
    m.dec(src_var, &[33, 0]);

    let dst_var = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpVariable,
        &[t_ptr_sb_blk, dst_var, 12],
    );
    m.dec(dst_var, &[34, 0]);
    m.dec(dst_var, &[33, 1]);

    // Workgroup memory array: u32[96] (0..64 per-thread, 64..96 shared reduction slots)
    let c96 = m.cu32(96);
    let t_wg_arr = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpTypeArray,
        &[t_wg_arr, m.t_u32, c96],
    );
    let t_ptr_wg_arr = m.ptr_ty(4, t_wg_arr); // Workgroup
    let t_ptr_wg_u32 = m.ptr_ty(4, m.t_u32);
    let wg_var = m.id();
    ins(
        &mut m.types_consts_vars,
        op::OpVariable,
        &[t_ptr_wg_arr, wg_var, 4],
    );

    let entry_bb = m.id();
    ins(&mut m.body, op::OpLabel, &[entry_bb]);

    let c0_u = m.cu32(0);
    let c1_u = m.cu32(1);
    let c2_u = m.cu32(2); // Scope::Workgroup
    let c3_u = m.cu32(3); // Scope::Subgroup
    let c_dev_scope = m.cu32(1); // Scope::Device
    let c_relaxed = m.cu32(0); // MemorySemantics::None (Relaxed)
    let c_barrier_sem = m.cu32(0x148); // AcquireRelease (0x8) | UniformMemory (0x40) | WorkgroupMemory (0x100)
    let c31_u = m.cu32(31);
    let c63_u = m.cu32(63);
    let c_in_stride = m.cu32(IN_WORDS as u32);

    let gid_v = m.id();
    ins(&mut m.body, op::OpLoad, &[m.t_uvec3, gid_v, gid_var]);
    let gid = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, gid, gid_v, 0],
    );
    let lane = m.id();
    ins(&mut m.body, op::OpLoad, &[m.t_u32, lane, sg_lane_var]);
    let sg_size = m.id();
    ins(&mut m.body, op::OpLoad, &[m.t_u32, sg_size, sg_size_var]);

    // Load 6 per-thread input words from src
    let in_base = m.id();
    ins(
        &mut m.body,
        op::OpIMul,
        &[m.t_u32, in_base, gid, c_in_stride],
    );
    let mut in_u = Vec::with_capacity(6);
    for k in 0..6u32 {
        let ck = m.cu32(k);
        let idx = m.id();
        ins(&mut m.body, op::OpIAdd, &[m.t_u32, idx, in_base, ck]);
        let ptr = m.id();
        ins(
            &mut m.body,
            op::OpAccessChain,
            &[t_ptr_sb_u32, ptr, src_var, c0_u, idx],
        );
        let val = m.id();
        ins(&mut m.body, op::OpLoad, &[m.t_u32, val, ptr]);
        in_u.push(val);
    }
    // Derive well-behaved finite floats from integers (`(i32(in_u & 0xFF) - 128) / 16.0`) so subgroup float ops
    // never produce NaN/Inf nondeterminism, while also testing negative/zero/fractional values.
    let c_ff = m.cu32(0xFF);
    let c_128_i = m.ci32(128);
    let c_16_f = m.cf32(16.0);
    let mut in_f = Vec::with_capacity(2);
    for &u in &in_u[..2] {
        let masked = m.id();
        ins(&mut m.body, op::OpBitwiseAnd, &[m.t_u32, masked, u, c_ff]);
        let as_i = m.id();
        ins(&mut m.body, op::OpBitcast, &[m.t_i32, as_i, masked]);
        let shifted = m.id();
        ins(&mut m.body, op::OpISub, &[m.t_i32, shifted, as_i, c_128_i]);
        let as_f = m.id();
        ins(&mut m.body, op::OpConvertSToF, &[m.t_f32, as_f, shifted]);
        let scaled = m.id();
        ins(&mut m.body, op::OpFDiv, &[m.t_f32, scaled, as_f, c_16_f]);
        in_f.push(scaled);
    }

    let mut out_ids: Vec<(u32, SlotMeta)> = Vec::new();
    let push_bool = |m: &mut SpvMod, b: u32, label: String, out: &mut Vec<(u32, SlotMeta)>| {
        let w = m.id();
        ins(&mut m.body, op::OpSelect, &[m.t_u32, w, b, c1_u, c0_u]);
        out.push((
            w,
            SlotMeta {
                label,
                cmp: SlotCmp::Exact,
            },
        ));
    };

    // ---- Part 1: Subgroup ops (`OpGroupNonUniform*`) ----
    let pred_mask = m.cu32(1u32 << (rng.below(16) as u32));
    let pred_bits = m.id();
    ins(
        &mut m.body,
        op::OpBitwiseAnd,
        &[m.t_u32, pred_bits, in_u[0], pred_mask],
    );
    let pred0 = m.id();
    ins(
        &mut m.body,
        op::OpINotEqual,
        &[m.t_bool, pred0, pred_bits, c0_u],
    );

    let pred_k = m.cu32(rng.below(32) as u32);
    let pred1 = m.id();
    ins(
        &mut m.body,
        op::OpUGreaterThanEqual,
        &[m.t_bool, pred1, lane, pred_k],
    );

    // Always emit Elect + Ballot (and BallotBitExtract/BitCount/FindLSB/FindMSB)
    let elect = m.id();
    ins(
        &mut m.body,
        op::OpGroupNonUniformElect,
        &[m.t_bool, elect, c3_u],
    );
    push_bool(&mut m, elect, "sg:Elect".into(), &mut out_ids);

    let ballot = m.id();
    ins(
        &mut m.body,
        op::OpGroupNonUniformBallot,
        &[m.t_uvec4, ballot, c3_u, pred0],
    );
    let bal_x = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, bal_x, ballot, 0],
    );
    let bal_y = m.id();
    ins(
        &mut m.body,
        op::OpCompositeExtract,
        &[m.t_u32, bal_y, ballot, 1],
    );
    out_ids.push((
        bal_x,
        SlotMeta {
            label: "sg:Ballot.x".into(),
            cmp: SlotCmp::Exact,
        },
    ));
    out_ids.push((
        bal_y,
        SlotMeta {
            label: "sg:Ballot.y".into(),
            cmp: SlotCmp::Exact,
        },
    ));

    // Ensure non-zero ballot for FindLSB/FindMSB (set bit 0 on word 0)
    let nz_x = m.id();
    ins(&mut m.body, op::OpBitwiseOr, &[m.t_u32, nz_x, bal_x, c1_u]);
    let ballot_nz = m.id();
    ins(
        &mut m.body,
        op::OpCompositeInsert,
        &[m.t_uvec4, ballot_nz, nz_x, ballot, 0],
    );

    let n_sg_ops = 8 + rng.below(6);
    for op_i in 0..n_sg_ops {
        let pick = match op_i {
            0 => 0, // All/Any
            1 => 1, // AllEqual
            2 => 2, // BallotBitExtract / BitCount / FindLSB / FindMSB
            3 => 3, // Broadcast / BroadcastFirst
            4 => 4, // Shuffle / ShuffleXor
            5 => 5, // ShuffleUp / ShuffleDown
            6 => 6, // QuadBroadcast / QuadSwap
            7 => 7, // Int/Bitwise Reduce/Scan
            _ => rng.below(10),
        };
        match pick {
            0 => {
                let p = if rng.pct(50) { pred0 } else { pred1 };
                let opc = if rng.pct(50) {
                    op::OpGroupNonUniformAll
                } else {
                    op::OpGroupNonUniformAny
                };
                let r = m.id();
                ins(&mut m.body, opc, &[m.t_bool, r, c3_u, p]);
                let tag = if opc == op::OpGroupNonUniformAll {
                    "All"
                } else {
                    "Any"
                };
                push_bool(&mut m, r, format!("sg{op_i}:{tag}"), &mut out_ids);
            }
            1 => {
                // AllEqual on uniform or varying u32/f32/bool/uvec2
                let uniform_val = rng.pct(40);
                let mode = rng.below(4);
                let r = m.id();
                let tag = match mode {
                    0 => {
                        let v = if uniform_val {
                            m.cu32(0x1234_5678)
                        } else {
                            in_u[1]
                        };
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformAllEqual,
                            &[m.t_bool, r, c3_u, v],
                        );
                        "AllEqual(u32)"
                    }
                    1 => {
                        let v = if uniform_val { m.cf32(3.5) } else { in_f[0] };
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformAllEqual,
                            &[m.t_bool, r, c3_u, v],
                        );
                        "AllEqual(f32)"
                    }
                    2 => {
                        let v = if uniform_val { m.c_true } else { pred0 };
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformAllEqual,
                            &[m.t_bool, r, c3_u, v],
                        );
                        "AllEqual(bool)"
                    }
                    _ => {
                        let a = if uniform_val { m.cu32(7) } else { in_u[0] };
                        let b = if uniform_val { m.cu32(9) } else { in_u[1] };
                        let v = m.id();
                        ins(&mut m.body, op::OpCompositeConstruct, &[m.t_uvec2, v, a, b]);
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformAllEqual,
                            &[m.t_bool, r, c3_u, v],
                        );
                        "AllEqual(uvec2)"
                    }
                };
                push_bool(&mut m, r, format!("sg{op_i}:{tag}"), &mut out_ids);
            }
            2 => {
                match rng.below(4) {
                    0 => {
                        let idx = if rng.pct(50) {
                            lane
                        } else {
                            m.cu32(rng.below(32) as u32)
                        };
                        let r = m.id();
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformBallotBitExtract,
                            &[m.t_bool, r, c3_u, ballot, idx],
                        );
                        push_bool(
                            &mut m,
                            r,
                            format!("sg{op_i}:BallotBitExtract"),
                            &mut out_ids,
                        );
                    }
                    1 => {
                        let gop = [0u32, 1, 2][rng.below(3)]; // Reduce, InclusiveScan, ExclusiveScan
                        let r = m.id();
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformBallotBitCount,
                            &[m.t_u32, r, c3_u, gop, ballot],
                        );
                        out_ids.push((
                            r,
                            SlotMeta {
                                label: format!("sg{op_i}:BallotBitCount(gop={gop})"),
                                cmp: SlotCmp::Exact,
                            },
                        ));
                    }
                    2 => {
                        let r = m.id();
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformBallotFindLSB,
                            &[m.t_u32, r, c3_u, ballot_nz],
                        );
                        out_ids.push((
                            r,
                            SlotMeta {
                                label: format!("sg{op_i}:BallotFindLSB"),
                                cmp: SlotCmp::Exact,
                            },
                        ));
                    }
                    _ => {
                        let r = m.id();
                        ins(
                            &mut m.body,
                            op::OpGroupNonUniformBallotFindMSB,
                            &[m.t_u32, r, c3_u, ballot_nz],
                        );
                        out_ids.push((
                            r,
                            SlotMeta {
                                label: format!("sg{op_i}:BallotFindMSB"),
                                cmp: SlotCmp::Exact,
                            },
                        ));
                    }
                }
            }
            3 => {
                let first = rng.pct(45);
                let src_lane = m.cu32(rng.below(32) as u32);
                match rng.below(3) {
                    0 => {
                        let r = m.id();
                        if first {
                            ins(
                                &mut m.body,
                                op::OpGroupNonUniformBroadcastFirst,
                                &[m.t_u32, r, c3_u, in_u[1]],
                            );
                        } else {
                            ins(
                                &mut m.body,
                                op::OpGroupNonUniformBroadcast,
                                &[m.t_u32, r, c3_u, in_u[1], src_lane],
                            );
                        }
                        out_ids.push((
                            r,
                            SlotMeta {
                                label: format!("sg{op_i}:Broadcast(first={first},u32)"),
                                cmp: SlotCmp::Exact,
                            },
                        ));
                    }
                    1 => {
                        let r = m.id();
                        if first {
                            ins(
                                &mut m.body,
                                op::OpGroupNonUniformBroadcastFirst,
                                &[m.t_f32, r, c3_u, in_f[0]],
                            );
                        } else {
                            ins(
                                &mut m.body,
                                op::OpGroupNonUniformBroadcast,
                                &[m.t_f32, r, c3_u, in_f[0], src_lane],
                            );
                        }
                        let w = m.id();
                        ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, r]);
                        out_ids.push((
                            w,
                            SlotMeta {
                                label: format!("sg{op_i}:Broadcast(first={first},f32)"),
                                cmp: SlotCmp::Exact,
                            },
                        ));
                    }
                    _ => {
                        let r = m.id();
                        if first {
                            ins(
                                &mut m.body,
                                op::OpGroupNonUniformBroadcastFirst,
                                &[m.t_bool, r, c3_u, pred0],
                            );
                        } else {
                            ins(
                                &mut m.body,
                                op::OpGroupNonUniformBroadcast,
                                &[m.t_bool, r, c3_u, pred0, src_lane],
                            );
                        }
                        push_bool(
                            &mut m,
                            r,
                            format!("sg{op_i}:Broadcast(first={first},bool)"),
                            &mut out_ids,
                        );
                    }
                }
            }
            4 => {
                let is_xor = rng.pct(50);
                let arg = m.id();
                ins(
                    &mut m.body,
                    op::OpBitwiseAnd,
                    &[m.t_u32, arg, in_u[2], c31_u],
                );
                let opc = if is_xor {
                    op::OpGroupNonUniformShuffleXor
                } else {
                    op::OpGroupNonUniformShuffle
                };
                let tag = if is_xor { "ShuffleXor" } else { "Shuffle" };
                if rng.pct(50) {
                    let r = m.id();
                    ins(&mut m.body, opc, &[m.t_u32, r, c3_u, in_u[0], arg]);
                    out_ids.push((
                        r,
                        SlotMeta {
                            label: format!("sg{op_i}:{tag}(u32)"),
                            cmp: SlotCmp::Exact,
                        },
                    ));
                } else {
                    let v = m.id();
                    ins(
                        &mut m.body,
                        op::OpCompositeConstruct,
                        &[m.t_vec2, v, in_f[0], in_f[1]],
                    );
                    let r = m.id();
                    ins(&mut m.body, opc, &[m.t_vec2, r, c3_u, v, arg]);
                    for c in 0..2u32 {
                        let e = m.id();
                        ins(&mut m.body, op::OpCompositeExtract, &[m.t_f32, e, r, c]);
                        let w = m.id();
                        ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, e]);
                        out_ids.push((
                            w,
                            SlotMeta {
                                label: format!("sg{op_i}:{tag}(vec2).c{c}"),
                                cmp: SlotCmp::Exact,
                            },
                        ));
                    }
                }
            }
            5 => {
                let is_up = rng.pct(50);
                let delta_v = 1 + (rng.below(7) as u32);
                let delta = m.cu32(delta_v);
                let opc = if is_up {
                    op::OpGroupNonUniformShuffleUp
                } else {
                    op::OpGroupNonUniformShuffleDown
                };
                let raw = m.id();
                ins(&mut m.body, opc, &[m.t_u32, raw, c3_u, in_u[1], delta]);
                // Mask out-of-bounds lanes to 0 so undefined lanes never cause false mismatches.
                let valid = if is_up {
                    let b = m.id();
                    ins(
                        &mut m.body,
                        op::OpUGreaterThanEqual,
                        &[m.t_bool, b, lane, delta],
                    );
                    b
                } else {
                    let sum = m.id();
                    ins(&mut m.body, op::OpIAdd, &[m.t_u32, sum, lane, delta]);
                    let b = m.id();
                    ins(&mut m.body, op::OpULessThan, &[m.t_bool, b, sum, sg_size]);
                    b
                };
                let masked = m.id();
                ins(
                    &mut m.body,
                    op::OpSelect,
                    &[m.t_u32, masked, valid, raw, c0_u],
                );
                let tag = if is_up { "ShuffleUp" } else { "ShuffleDown" };
                out_ids.push((
                    masked,
                    SlotMeta {
                        label: format!("sg{op_i}:{tag}(d={delta_v})"),
                        cmp: SlotCmp::Exact,
                    },
                ));
            }
            6 => {
                if rng.pct(50) {
                    let qidx = rng.below(4) as u32;
                    let cq = m.cu32(qidx);
                    let r = m.id();
                    ins(
                        &mut m.body,
                        op::OpGroupNonUniformQuadBroadcast,
                        &[m.t_u32, r, c3_u, in_u[0], cq],
                    );
                    out_ids.push((
                        r,
                        SlotMeta {
                            label: format!("sg{op_i}:QuadBroadcast(q={qidx})"),
                            cmp: SlotCmp::Exact,
                        },
                    ));
                } else {
                    let dir = rng.below(3) as u32;
                    let cd = m.cu32(dir);
                    let r = m.id();
                    ins(
                        &mut m.body,
                        op::OpGroupNonUniformQuadSwap,
                        &[m.t_u32, r, c3_u, in_u[1], cd],
                    );
                    out_ids.push((
                        r,
                        SlotMeta {
                            label: format!("sg{op_i}:QuadSwap(dir={dir})"),
                            cmp: SlotCmp::Exact,
                        },
                    ));
                }
            }
            7 => {
                // Integer / Bitwise subgroup reductions & scans (ibuilder-air supports scans on IAdd/IMul and reduce on all).
                let which = rng.below(9);
                let gop = if which <= 1 {
                    [0u32, 1, 2][rng.below(3)]
                } else {
                    0
                };
                let (opc, signed, name) = match which {
                    0 => (op::OpGroupNonUniformIAdd, false, "IAdd"),
                    1 => (op::OpGroupNonUniformIMul, false, "IMul"),
                    2 => (op::OpGroupNonUniformSMin, true, "SMin"),
                    3 => (op::OpGroupNonUniformUMin, false, "UMin"),
                    4 => (op::OpGroupNonUniformSMax, true, "SMax"),
                    5 => (op::OpGroupNonUniformUMax, false, "UMax"),
                    6 => (op::OpGroupNonUniformBitwiseAnd, false, "BitwiseAnd"),
                    7 => (op::OpGroupNonUniformBitwiseOr, false, "BitwiseOr"),
                    _ => (op::OpGroupNonUniformBitwiseXor, false, "BitwiseXor"),
                };
                let w = if signed {
                    let v = m.id();
                    ins(&mut m.body, op::OpBitcast, &[m.t_i32, v, in_u[which % 4]]);
                    let r = m.id();
                    ins(&mut m.body, opc, &[m.t_i32, r, c3_u, gop, v]);
                    let u = m.id();
                    ins(&mut m.body, op::OpBitcast, &[m.t_u32, u, r]);
                    u
                } else {
                    let r = m.id();
                    ins(&mut m.body, opc, &[m.t_u32, r, c3_u, gop, in_u[which % 4]]);
                    r
                };
                out_ids.push((
                    w,
                    SlotMeta {
                        label: format!("sg{op_i}:{name}(gop={gop})"),
                        cmp: SlotCmp::Exact,
                    },
                ));
            }
            8 => {
                // Float subgroup reductions & scans (ibuilder-air supports scans on FAdd/FMul and reduce on FMin/FMax).
                let which = rng.below(4);
                let gop = if which <= 1 {
                    [0u32, 1, 2][rng.below(3)]
                } else {
                    0
                };
                let (opc, name, ulps) = match which {
                    0 => (op::OpGroupNonUniformFAdd, "FAdd", 8),
                    1 => (op::OpGroupNonUniformFMul, "FMul", 16),
                    2 => (op::OpGroupNonUniformFMin, "FMin", 0),
                    _ => (op::OpGroupNonUniformFMax, "FMax", 0),
                };
                // For FMul keep inputs near 1.0 (e.g. 0.875..1.125) so 32-lane product doesn't overflow/underflow.
                let val = if which == 1 {
                    let c_small = m.cf32(0.015625);
                    let c_one = m.cf32(1.0);
                    let t = m.id();
                    ins(&mut m.body, op::OpFMul, &[m.t_f32, t, in_f[0], c_small]);
                    let s = m.id();
                    ins(&mut m.body, op::OpFAdd, &[m.t_f32, s, t, c_one]);
                    s
                } else {
                    in_f[which % 2]
                };
                let r = m.id();
                ins(&mut m.body, opc, &[m.t_f32, r, c3_u, gop, val]);
                let w = m.id();
                ins(&mut m.body, op::OpBitcast, &[m.t_u32, w, r]);
                out_ids.push((
                    w,
                    SlotMeta {
                        label: format!("sg{op_i}:{name}(gop={gop})"),
                        cmp: SlotCmp::Float(ulps),
                    },
                ));
            }
            _ => {
                // Logical subgroup reductions (Reduce)
                let gop = 0u32;
                let which = rng.below(3);
                let (opc, name) = match which {
                    0 => (op::OpGroupNonUniformLogicalAnd, "LogicalAnd"),
                    1 => (op::OpGroupNonUniformLogicalOr, "LogicalOr"),
                    _ => (op::OpGroupNonUniformLogicalXor, "LogicalXor"),
                };
                let p = if rng.pct(50) { pred0 } else { pred1 };
                let r = m.id();
                ins(&mut m.body, opc, &[m.t_bool, r, c3_u, gop, p]);
                push_bool(
                    &mut m,
                    r,
                    format!("sg{op_i}:{name}(gop={gop})"),
                    &mut out_ids,
                );
            }
        }
    }

    // ---- Part 2: Atomics (`OpAtomic*`) on BOTH Workgroup and StorageBuffer memory ----
    // Reserve a fixed scratch region at the end of `dst` (after the max output slots).
    // We compute the exact `scratch_base` right after emitting all ops? No: we need `scratch_base` while emitting
    // device atomics, so pick a safe fixed `SCRATCH_BASE = 64 * 64 = 4096` words (64 words/thread max) and keep
    // total emitted slots <= 64!
    const MAX_SLOTS_PER_THREAD: usize = 64;
    let scratch_base_u = (THREADS * MAX_SLOTS_PER_THREAD) as u32;
    let c_scratch_base = m.cu32(scratch_base_u);
    let dev_my_idx = m.id();
    ins(
        &mut m.body,
        op::OpIAdd,
        &[m.t_u32, dev_my_idx, c_scratch_base, gid],
    );
    let dev_my_ptr = m.id();
    ins(
        &mut m.body,
        op::OpAccessChain,
        &[t_ptr_sb_u32, dev_my_ptr, dst_var, c0_u, dev_my_idx],
    );

    let wg_my_ptr = m.id();
    ins(
        &mut m.body,
        op::OpAccessChain,
        &[t_ptr_wg_u32, wg_my_ptr, wg_var, gid],
    );

    // Initialize per-thread atomic slots on both device and workgroup memory
    ins(
        &mut m.body,
        op::OpAtomicStore,
        &[dev_my_ptr, c_dev_scope, c_relaxed, in_u[0]],
    );
    ins(
        &mut m.body,
        op::OpAtomicStore,
        &[wg_my_ptr, c2_u, c_relaxed, in_u[1]],
    );

    // Initialize 8 shared reduction slots (indices 64..72) by thread 0 (via AtomicStore in branch or all threads
    // writing the identical initial constant before a barrier — all threads writing the same constant is uniform!).
    let mut wg_shared_ptrs = Vec::with_capacity(8);
    let mut dev_shared_ptrs = Vec::with_capacity(8);
    let init_consts = [
        0u32,
        0xFFFF_FFFF,
        0x7FFF_FFFF,
        0x8000_0000,
        0xFFFF_FFFF,
        0,
        0,
        0xA5A5_5A5A,
    ];
    for s in 0..8u32 {
        let wi = m.cu32(64 + s);
        let wp = m.id();
        ins(
            &mut m.body,
            op::OpAccessChain,
            &[t_ptr_wg_u32, wp, wg_var, wi],
        );
        wg_shared_ptrs.push(wp);

        let di = m.cu32(scratch_base_u + 64 + s);
        let dp = m.id();
        ins(
            &mut m.body,
            op::OpAccessChain,
            &[t_ptr_sb_u32, dp, dst_var, c0_u, di],
        );
        dev_shared_ptrs.push(dp);

        let ci = m.cu32(init_consts[s as usize]);
        ins(&mut m.body, op::OpAtomicStore, &[wp, c2_u, c_relaxed, ci]);
        ins(
            &mut m.body,
            op::OpAtomicStore,
            &[dp, c_dev_scope, c_relaxed, ci],
        );
    }
    ins(
        &mut m.body,
        op::OpControlBarrier,
        &[c2_u, c2_u, c_barrier_sem],
    );

    // Pattern A: deterministic per-thread RMW + CAS + Load/Store on BOTH device & workgroup memory
    let rmw_ops: &[(u16, &str)] = &[
        (op::OpAtomicIAdd, "IAdd"),
        (op::OpAtomicISub, "ISub"),
        (op::OpAtomicSMin, "SMin"),
        (op::OpAtomicUMin, "UMin"),
        (op::OpAtomicSMax, "SMax"),
        (op::OpAtomicUMax, "UMax"),
        (op::OpAtomicAnd, "And"),
        (op::OpAtomicOr, "Or"),
        (op::OpAtomicXor, "Xor"),
        (op::OpAtomicExchange, "Exchange"),
    ];
    for step in 0..6 {
        let on_wg = (step % 2) == 0;
        let ptr = if on_wg { wg_my_ptr } else { dev_my_ptr };
        let scope = if on_wg { c2_u } else { c_dev_scope };
        let space = if on_wg { "wg" } else { "dev" };
        let (opc, name) = rmw_ops[rng.below(rmw_ops.len())];
        let arg = in_u[(step + 2) % 6];
        let old = m.id();
        ins(
            &mut m.body,
            opc,
            &[m.t_u32, old, ptr, scope, c_relaxed, arg],
        );
        let after = m.id();
        ins(
            &mut m.body,
            op::OpAtomicLoad,
            &[m.t_u32, after, ptr, scope, c_relaxed],
        );
        out_ids.push((
            old,
            SlotMeta {
                label: format!("at{step}:{space}:{name}.old"),
                cmp: SlotCmp::Exact,
            },
        ));
        out_ids.push((
            after,
            SlotMeta {
                label: format!("at{step}:{space}:{name}.after"),
                cmp: SlotCmp::Exact,
            },
        ));
    }

    // Pattern A2: AtomicCompareExchange (both matching and non-matching comparator!) on device & workgroup
    if include_cas {
        for (ci, on_wg) in [(0, true), (1, false)] {
            let ptr = if on_wg { wg_my_ptr } else { dev_my_ptr };
            let scope = if on_wg { c2_u } else { c_dev_scope };
            let space = if on_wg { "wg" } else { "dev" };
            let cur = m.id();
            ins(
                &mut m.body,
                op::OpAtomicLoad,
                &[m.t_u32, cur, ptr, scope, c_relaxed],
            );
            // Non-matching CAS: comparator = cur ^ 1 -> must NOT swap, must return cur
            let wrong_cmp = m.id();
            ins(
                &mut m.body,
                op::OpBitwiseXor,
                &[m.t_u32, wrong_cmp, cur, c1_u],
            );
            let cas_miss = m.id();
            ins(
                &mut m.body,
                op::OpAtomicCompareExchange,
                &[
                    m.t_u32, cas_miss, ptr, scope, c_relaxed, c_relaxed, in_u[4], wrong_cmp,
                ],
            );
            let after_miss = m.id();
            ins(
                &mut m.body,
                op::OpAtomicLoad,
                &[m.t_u32, after_miss, ptr, scope, c_relaxed],
            );
            // Matching CAS: comparator = cur -> MUST swap to in_u[5], must return cur
            let cas_hit = m.id();
            ins(
                &mut m.body,
                op::OpAtomicCompareExchange,
                &[
                    m.t_u32, cas_hit, ptr, scope, c_relaxed, c_relaxed, in_u[5], cur,
                ],
            );
            let after_hit = m.id();
            ins(
                &mut m.body,
                op::OpAtomicLoad,
                &[m.t_u32, after_hit, ptr, scope, c_relaxed],
            );

            out_ids.push((
                cas_miss,
                SlotMeta {
                    label: format!("cas{ci}:{space}:miss.ret"),
                    cmp: SlotCmp::Exact,
                },
            ));
            out_ids.push((
                after_miss,
                SlotMeta {
                    label: format!("cas{ci}:{space}:miss.mem"),
                    cmp: SlotCmp::Exact,
                },
            ));
            out_ids.push((
                cas_hit,
                SlotMeta {
                    label: format!("cas{ci}:{space}:hit.ret"),
                    cmp: SlotCmp::Exact,
                },
            ));
            out_ids.push((
                after_hit,
                SlotMeta {
                    label: format!("cas{ci}:{space}:hit.mem"),
                    cmp: SlotCmp::Exact,
                },
            ));
        }
    }

    // Pattern B: Cross-thread commutative reductions into shared slots on BOTH workgroup & device memory
    let shared_ops: &[(u16, &str, usize)] = &[
        (op::OpAtomicIAdd, "IAdd", 0),
        (op::OpAtomicUMin, "UMin", 1),
        (op::OpAtomicSMin, "SMin", 2),
        (op::OpAtomicSMax, "SMax", 3),
        (op::OpAtomicAnd, "And", 4),
        (op::OpAtomicOr, "Or", 5),
        (op::OpAtomicUMax, "UMax", 6),
        (op::OpAtomicXor, "Xor", 7),
    ];
    let mut chosen_shared = Vec::new();
    for k in 0..4 {
        let idx = (rng.below(shared_ops.len()) + k) % shared_ops.len();
        let (opc, name, slot_i) = shared_ops[idx];
        let on_wg = (k % 2) == 0;
        let ptr = if on_wg {
            wg_shared_ptrs[slot_i]
        } else {
            dev_shared_ptrs[slot_i]
        };
        let scope = if on_wg { c2_u } else { c_dev_scope };
        let space = if on_wg { "wg" } else { "dev" };
        let _old = m.id();
        ins(
            &mut m.body,
            opc,
            &[m.t_u32, _old, ptr, scope, c_relaxed, in_u[k % 6]],
        );
        chosen_shared.push((ptr, scope, format!("shared{k}:{space}:{name}")));
    }
    ins(
        &mut m.body,
        op::OpControlBarrier,
        &[c2_u, c2_u, c_barrier_sem],
    );
    for (ptr, scope, label) in chosen_shared {
        let final_v = m.id();
        ins(
            &mut m.body,
            op::OpAtomicLoad,
            &[m.t_u32, final_v, ptr, scope, c_relaxed],
        );
        out_ids.push((
            final_v,
            SlotMeta {
                label,
                cmp: SlotCmp::Exact,
            },
        ));
    }

    // Pattern C: Cross-thread partner handoff via workgroup memory + barrier
    let shift = m.cu32(1 + (rng.below(63) as u32));
    let sum_g = m.id();
    ins(&mut m.body, op::OpIAdd, &[m.t_u32, sum_g, gid, shift]);
    let partner = m.id();
    ins(
        &mut m.body,
        op::OpBitwiseAnd,
        &[m.t_u32, partner, sum_g, c63_u],
    );
    let wg_partner_ptr = m.id();
    ins(
        &mut m.body,
        op::OpAccessChain,
        &[t_ptr_wg_u32, wg_partner_ptr, wg_var, partner],
    );
    ins(
        &mut m.body,
        op::OpAtomicStore,
        &[wg_partner_ptr, c2_u, c_relaxed, in_u[3]],
    );
    ins(
        &mut m.body,
        op::OpControlBarrier,
        &[c2_u, c2_u, c_barrier_sem],
    );
    let handoff = m.id();
    ins(
        &mut m.body,
        op::OpAtomicExchange,
        &[m.t_u32, handoff, wg_my_ptr, c2_u, c_relaxed, in_u[2]],
    );
    out_ids.push((
        handoff,
        SlotMeta {
            label: "wg:handoff:Exchange".into(),
            cmp: SlotCmp::Exact,
        },
    ));

    assert!(
        out_ids.len() <= MAX_SLOTS_PER_THREAD,
        "exceeded MAX_SLOTS_PER_THREAD: {}",
        out_ids.len()
    );

    // Write every recorded op output into `dst[gid * n_slots + slot]`
    let n_slots = out_ids.len();
    let c_stride = m.cu32(n_slots as u32);
    let out_base = m.id();
    ins(&mut m.body, op::OpIMul, &[m.t_u32, out_base, gid, c_stride]);
    for (slot_i, &(val_id, _)) in out_ids.iter().enumerate() {
        let off = m.cu32(slot_i as u32);
        let idx = m.id();
        ins(&mut m.body, op::OpIAdd, &[m.t_u32, idx, out_base, off]);
        let ptr = m.id();
        ins(
            &mut m.body,
            op::OpAccessChain,
            &[t_ptr_sb_u32, ptr, dst_var, c0_u, idx],
        );
        ins(&mut m.body, op::OpStore, &[ptr, val_id]);
    }

    let slots = out_ids.into_iter().map(|(_, meta)| meta).collect();
    AtomicsSubgroupsCase {
        spv: m.finish(),
        input,
        slots,
        total_out_words: (scratch_base_u as usize) + 96,
    }
}

fn run_atomics_subgroups_case(seed: u64, include_cas: bool) -> ExtendedOutcome {
    let case = generate_atomics_subgroups_case(seed, include_cas);
    let labels: Vec<String> = case.slots.iter().map(|s| s.label.clone()).collect();
    let mut out = ExtendedOutcome {
        suite: Suite::AtomicsSubgroups,
        seed,
        status: Status::Ok,
        mismatches: Vec::new(),
        ops: case.slots.len(),
        spv: case.spv,
        msl: String::new(),
        lib: Vec::new(),
        labels,
    };
    if let Err(e) = spirv_val(&out.spv) {
        out.status = Status::Invalid(e);
        return out;
    }
    match translate(&out.spv) {
        Ok(lib) => out.lib = lib,
        Err((2, e)) => {
            out.status = Status::Unsupported(e);
            return out;
        }
        Err((rc, e)) => {
            out.status = Status::TranslatorError(rc, e);
            return out;
        }
    }
    let msl = match reference_msl(&out.spv) {
        Ok(m) => m,
        Err(e) => {
            out.status = Status::NoReference(format!("spirv-cross: {e}"));
            return out;
        }
    };
    out.msl = msl;

    #[cfg(target_os = "macos")]
    {
        let run = |lib: Option<&[u8]>, msl: Option<&str>| {
            let mut r = crate::oracle_run_compute_words(
                lib,
                msl,
                MslMathMode::Relaxed,
                &case.input,
                case.total_out_words,
                THREADS,
            );
            for attempt in 0..5 {
                match &r {
                    Err(e) if e.contains("XPC_ERROR") => {
                        std::thread::sleep(std::time::Duration::from_millis(250 << attempt));
                        r = crate::oracle_run_compute_words(
                            lib,
                            msl,
                            MslMathMode::Relaxed,
                            &case.input,
                            case.total_out_words,
                            THREADS,
                        );
                    }
                    _ => break,
                }
            }
            r
        };
        let ref_v = match run(None, Some(&out.msl)) {
            Ok(v) => v,
            Err(e) => {
                out.status = Status::NoReference(format!("reference MSL: {e}"));
                return out;
            }
        };
        let our_v = match run(Some(&out.lib), None) {
            Ok(v) => v,
            Err(e) => {
                out.status = Status::RunError(e);
                return out;
            }
        };
        let n_slots = case.slots.len();
        for th in 0..THREADS {
            for (s, slot) in case.slots.iter().enumerate() {
                let idx = th * n_slots + s;
                if !words_match(slot.cmp, our_v[idx], ref_v[idx]) {
                    out.mismatches.push(ExtendedMismatch {
                        slot: s,
                        label: slot.label.clone(),
                        thread: th,
                        ours: our_v[idx],
                        reference: ref_v[idx],
                    });
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        out.status = Status::RunError("macOS Metal GPU required".into());
    }
    out
}

pub fn run_extended_case(suite: Suite, seed: u64) -> ExtendedOutcome {
    run_extended_case_opts(suite, seed, true)
}

pub fn run_extended_case_opts(suite: Suite, seed: u64, include_cas: bool) -> ExtendedOutcome {
    match suite {
        Suite::ArgbufTex => run_argbuf_tex_case(seed),
        Suite::AtomicsSubgroups => run_atomics_subgroups_case(seed, include_cas),
        Suite::Core => panic!("use run_case(seed) for Suite::Core"),
    }
}

pub fn save_extended_failure(dir: &Path, o: &ExtendedOutcome) -> std::io::Result<PathBuf> {
    let tag = match (o.mismatches.first(), &o.status) {
        (Some(m), _) => {
            let safe: String = m
                .label
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .take(48)
                .collect();
            format!("{}-seed{}-s{}-{safe}", o.suite.as_str(), o.seed, m.slot)
        }
        (None, Status::Invalid(_)) => format!("{}-seed{}-invalid", o.suite.as_str(), o.seed),
        (None, _) => format!("{}-seed{}-error", o.suite.as_str(), o.seed),
    };
    let d = dir.join(tag);
    std::fs::create_dir_all(&d)?;
    let mut rep = format!(
        "suite: {}\nseed: {}\nstatus: {:?}\nops: {}\nmismatches: {}\n",
        o.suite.as_str(),
        o.seed,
        o.status,
        o.ops,
        o.mismatches.len()
    );
    for m in o.mismatches.iter().take(24) {
        let _ = writeln!(
            rep,
            "  slot {} ({}) thread {}: ours={:#010x} ({}) ref={:#010x} ({})",
            m.slot,
            m.label,
            m.thread,
            m.ours,
            f32::from_bits(m.ours),
            m.reference,
            f32::from_bits(m.reference),
        );
    }
    std::fs::write(d.join("report.txt"), rep)?;
    std::fs::write(d.join("case.spv"), &o.spv)?;
    if let Ok(dis) = pipe("spirv-dis", &["-"], &o.spv) {
        std::fs::write(d.join("case.spvasm"), dis)?;
    }
    if !o.msl.is_empty() {
        std::fs::write(d.join("reference.msl"), &o.msl)?;
    }
    if !o.lib.is_empty() {
        std::fs::write(d.join("ours.metallib"), &o.lib)?;
    }
    Ok(d)
}

pub fn campaign_extended(
    suite: Suite,
    seeds: std::ops::Range<u64>,
    jobs: usize,
    out_dir: Option<&Path>,
    verbose: bool,
) -> ExtendedSummary {
    campaign_extended_opts(suite, seeds, jobs, out_dir, verbose, true)
}

pub fn campaign_extended_opts(
    suite: Suite,
    seeds: std::ops::Range<u64>,
    jobs: usize,
    out_dir: Option<&Path>,
    verbose: bool,
    include_cas: bool,
) -> ExtendedSummary {
    let next = std::sync::atomic::AtomicU64::new(seeds.start);
    let summary = std::sync::Mutex::new(ExtendedSummary::new(suite));
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1) {
            sc.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= seeds.end {
                        break;
                    }
                    let o = run_extended_case_opts(suite, seed, include_cas);
                    let mut saved = None;
                    if o.failed()
                        && let Some(dir) = out_dir
                    {
                        saved = save_extended_failure(dir, &o).ok();
                    }
                    let mut s = summary.lock().unwrap();
                    s.cases += 1;
                    s.ops += o.ops;
                    match &o.status {
                        Status::Unsupported(e) => {
                            let key = e.split(" (").next().unwrap_or(e).chars().take(110).collect::<String>();
                            *s.unsupported.entry(key).or_default() += 1;
                        }
                        Status::NoReference(e) => {
                            s.no_reference += 1;
                            let line = e.lines().find(|l| l.contains("error")).unwrap_or(e);
                            let key = line.chars().take(110).collect::<String>();
                            *s.no_reference_why.entry(key).or_default() += 1;
                        }
                        _ => {}
                    }
                    if o.failed() {
                        s.failed.push(seed);
                        let msg = match (o.mismatches.first(), &o.status) {
                            (Some(m), _) => format!(
                                "[{}] seed {seed}: {} mismatch(es), first at slot {} ({}) thread {}: ours={:#010x} ref={:#010x}",
                                suite.as_str(),
                                o.mismatches.len(),
                                m.slot,
                                m.label,
                                m.thread,
                                m.ours,
                                m.reference
                            ),
                            (None, st) => format!("[{}] seed {seed}: {st:?}", suite.as_str()),
                        };
                        if verbose {
                            eprintln!("{msg}{}", saved.map_or(String::new(), |p| format!(" -> {}", p.display())));
                        }
                        s.failures.push(msg);
                    } else if matches!(o.status, Status::Ok) {
                        s.ok += 1;
                    }
                }
            });
        }
    });
    let mut s = summary.into_inner().unwrap();
    s.failed.sort_unstable();
    s
}

#[cfg(test)]
mod extended_tests {
    use super::*;

    #[test]
    fn parse_argbuf0_layout_parses_single_and_array_slots() {
        let sample = r#"
struct spvDescriptorSetBuffer0
{
    constant Ubo* cp_c0 [[id(0)]];
    device Out* cp_s0 [[id(1)]];
    array<texture2d_array<float>, 4> cp_t2da_0 [[id(2)]];
    array<sampler, 4> cp_t2da_0Smplr [[id(6)]];
    depth2d_array<float> cp_t2das_0 [[id(10)]];
    sampler cp_t2das_0Smplr [[id(11)]];
};
"#;
        let (slots, end) = parse_msl_argbuf0_layout(sample).unwrap();
        assert_eq!(end, 12);
        assert_eq!(slots.len(), 6);
        assert_eq!(slots[2].name, "cp_t2da_0");
        assert_eq!(slots[2].arg_id, 2);
        assert_eq!(slots[2].n, 4);
        assert_eq!(slots[4].name, "cp_t2das_0");
        assert_eq!(slots[4].arg_id, 10);
        assert_eq!(slots[4].n, 0);
    }

    #[test]
    fn generated_extended_modules_pass_spirv_val() {
        if tools_available().is_err() {
            return;
        }
        for seed in 0..8u64 {
            let a = generate_argbuf_tex_case(seed);
            spirv_val(&a.spv)
                .unwrap_or_else(|e| panic!("argbuf-tex seed {seed} invalid SPIR-V: {e}"));
            let b = generate_atomics_subgroups_case(seed, true);
            spirv_val(&b.spv)
                .unwrap_or_else(|e| panic!("atomics-subgroups seed {seed} invalid SPIR-V: {e}"));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn argbuf_tex_smoke_matches_msl_on_gpu() {
        if tools_available().is_err() {
            return;
        }
        for seed in 0..4u64 {
            let o = run_extended_case(Suite::ArgbufTex, seed);
            assert!(
                !o.failed() && matches!(o.status, Status::Ok),
                "argbuf-tex seed {seed} failed: status={:?}, mismatches={:?}",
                o.status,
                o.mismatches.first()
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn atomics_subgroups_non_cas_smoke_matches_msl_on_gpu() {
        if tools_available().is_err() {
            return;
        }
        for seed in 0..4u64 {
            let o = run_extended_case_opts(Suite::AtomicsSubgroups, seed, false);
            assert!(
                !o.failed() && matches!(o.status, Status::Ok),
                "atomics-subgroups (non-CAS) seed {seed} failed: status={:?}, mismatches={:?}",
                o.status,
                o.mismatches.first()
            );
        }
    }

    /// OpAtomicCompareExchange (device and threadgroup, hit and miss) against SPIRV-Cross's MSL on the GPU. The seeds are the
    /// campaign's: 2, 12 and 15 hung the GPU (a successful exchange whose desired value equals the comparator retried
    /// forever) and 1, 3, 4 returned the desired value instead of the old one, before the CAS lowering was fixed.
    #[cfg(target_os = "macos")]
    #[test]
    fn atomics_cas_matches_msl_on_gpu() {
        if tools_available().is_err() {
            return;
        }
        for seed in [1u64, 2, 3, 4, 12, 15] {
            let o = run_extended_case_opts(Suite::AtomicsSubgroups, seed, true);
            assert!(
                !o.failed() && matches!(o.status, Status::Ok),
                "atomics-subgroups (CAS) seed {seed} failed: status={:?}, mismatches={:?}",
                o.status,
                o.mismatches.first()
            );
        }
    }
}
