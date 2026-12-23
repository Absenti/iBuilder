//! The AArch32 SIMD, saturating and crypto words the translator maps to AArch64, run on this Mac against a model written from the ARM ARM.
//! Each form makes a random word with its own model: random and edge operands, D and Q registers, sources and destinations that overlap, conditions
//! on the core words. A word the translator leaves to `arm32_fallback_insn` (which ends the game) fails the test.
//! `IBUILDER_ARM32_EXEC_WORDS=<n>` changes how many words each form runs (default 300).
#![cfg(all(target_arch = "aarch64", target_os = "macos"))]

use std::path::PathBuf;

// void ib_a32_go(ctx, code): the guest registers of `arm32_ctx_t` in the translated code's places, `code`, and back. `bx lr` leaves by x27, the
// fallback, SVC and counter trampolines clear their own slot first.
std::arch::global_asm!(
    ".p2align 4",
    ".globl _ib_a32_go",
    "_ib_a32_go:",
    "stp x29, x30, [sp, #-176]!",
    "stp x19, x20, [sp, #16]",
    "stp x21, x22, [sp, #32]",
    "stp x23, x24, [sp, #48]",
    "stp x25, x26, [sp, #64]",
    "stp x27, x28, [sp, #80]",
    "stp d8, d9, [sp, #96]",
    "stp d10, d11, [sp, #112]",
    "stp d12, d13, [sp, #128]",
    "stp d14, d15, [sp, #144]",
    "mov x19, x0",
    "mov x16, x1",
    "adr x27, 2f",
    "adr x15, 1f",
    "str x15, [x19, #0x160]",
    "str x15, [x19, #0x168]",
    "str x15, [x19, #0x170]",
    "ldp q0, q1, [x19, #0x60]",
    "ldp q2, q3, [x19, #0x80]",
    "ldp q4, q5, [x19, #0xa0]",
    "ldp q6, q7, [x19, #0xc0]",
    "ldp q8, q9, [x19, #0xe0]",
    "ldp q10, q11, [x19, #0x100]",
    "ldp q12, q13, [x19, #0x120]",
    "ldp q14, q15, [x19, #0x140]",
    "ldr w21, [x19, #0x44]",
    "ldr w15, [x19, #0x40]",
    "msr nzcv, x15",
    "ldp w0, w1, [x19]",
    "ldp w2, w3, [x19, #8]",
    "ldp w4, w5, [x19, #16]",
    "ldp w6, w7, [x19, #24]",
    "ldp w8, w9, [x19, #32]",
    "ldp w10, w11, [x19, #40]",
    "ldp w12, w13, [x19, #48]",
    "ldr w14, [x19, #56]",
    "br x16",
    "1: str xzr, [x19, #0x168]",
    "2: mrs x25, nzcv",
    "stp w0, w1, [x19]",
    "stp w2, w3, [x19, #8]",
    "stp w4, w5, [x19, #16]",
    "stp w6, w7, [x19, #24]",
    "stp w8, w9, [x19, #32]",
    "stp w10, w11, [x19, #40]",
    "stp w12, w13, [x19, #48]",
    "stp w14, w17, [x19, #56]",
    "str w25, [x19, #0x40]",
    "str w21, [x19, #0x44]",
    "stp q0, q1, [x19, #0x60]",
    "stp q2, q3, [x19, #0x80]",
    "stp q4, q5, [x19, #0xa0]",
    "stp q6, q7, [x19, #0xc0]",
    "stp q8, q9, [x19, #0xe0]",
    "stp q10, q11, [x19, #0x100]",
    "stp q12, q13, [x19, #0x120]",
    "stp q14, q15, [x19, #0x140]",
    "ldp d14, d15, [sp, #144]",
    "ldp d12, d13, [sp, #128]",
    "ldp d10, d11, [sp, #112]",
    "ldp d8, d9, [sp, #96]",
    "ldp x27, x28, [sp, #80]",
    "ldp x25, x26, [sp, #64]",
    "ldp x23, x24, [sp, #48]",
    "ldp x21, x22, [sp, #32]",
    "ldp x19, x20, [sp, #16]",
    "ldp x29, x30, [sp], #176",
    "ret",
);
unsafe extern "C" {
    fn ib_a32_go(ctx: *mut Ctx, code: *const u8);
    fn sys_icache_invalidate(start: *const u8, len: usize);
}

/// The part of the engine's `arm32_ctx_t` the translated code reaches (dm/host/arm32.h)
#[repr(C, align(16))]
#[derive(Clone, PartialEq, Debug)]
struct Ctx {
    r: [u32; 16],
    nzcv: u32,
    q_ge: u32,
    fpscr_nzcv: u32,
    fpscr: u32,
    tls: [u32; 4],
    d: [u64; 32],
    tramp: [u64; 8],
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u32) -> u32 {
        (self.next() % n as u64) as u32
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as u32) as usize]
    }
    /// A D register, or an even one for a Q operand; half of the time one of the first four, so that operands overlap
    fn dreg(&mut self, q: bool) -> usize {
        let n = if self.below(2) == 0 { 4 } else { 32 };
        let v = self.below(n) as usize;
        if q { v & !1 } else { v }
    }
    /// A core register, r0..r14
    fn reg(&mut self) -> usize {
        let n = if self.below(2) == 0 { 4 } else { 15 };
        self.below(n) as usize
    }
}

type Model = Box<dyn Fn(&mut Ctx)>;
type Make = Box<dyn Fn(&mut Rng) -> (u32, Model)>;

// ---- lanes -------------------------------------------------------------------------------------------------------------------------------

fn mask(b: u32) -> u64 {
    u64::MAX >> (64 - b)
}
fn get(d: &[u64], i: usize, b: u32) -> u64 {
    let at = i as u32 * b;
    d[(at / 64) as usize] >> (at % 64) & mask(b)
}
fn put(d: &mut [u64], i: usize, b: u32, v: i128) {
    let at = i as u32 * b;
    let w = &mut d[(at / 64) as usize];
    *w = *w & !(mask(b) << (at % 64)) | (v as u64 & mask(b)) << (at % 64);
}
fn ext(v: u64, b: u32, unsigned: bool) -> i128 {
    if unsigned {
        v as i128
    } else {
        ((v << (64 - b)) as i64 >> (64 - b)) as i128
    }
}
fn sat(v: i128, b: u32, unsigned: bool) -> i128 {
    if unsigned {
        v.clamp(0, (1 << b) - 1)
    } else {
        v.clamp(-(1 << (b - 1)), (1 << (b - 1)) - 1)
    }
}
/// `v` shifted left by `n`, or right by `-n` with rounding or not; a left shift past the width gives a value that saturates or whose low bits are 0
fn shl(v: i128, n: i32, round: bool) -> i128 {
    if n >= 0 {
        // past 63 no bit of the lane is left: any multiple of 2^64 of the same sign stands for it
        return if n > 63 { v.signum() << 120 } else { v << n };
    }
    let n = -n;
    if n > 100 {
        return if round || v >= 0 { 0 } else { -1 };
    }
    (v + if round { 1 << (n - 1) } else { 0 }) >> n
}
fn poly(n: u64, m: u64, b: u32) -> u128 {
    (0..b)
        .filter(|&k| m >> k & 1 == 1)
        .fold(0, |a, k| a ^ (n as u128) << k)
}
fn read(c: &Ctx, r: usize, q: bool) -> Vec<u64> {
    c.d[r..r + 1 + q as usize].to_vec()
}
fn write(c: &mut Ctx, r: usize, v: &[u64]) {
    c.d[r..r + v.len()].copy_from_slice(v);
}
/// The register fields of a NEON word
fn regs(vd: usize, vn: usize, vm: usize) -> u32 {
    let f = |r: usize, lo: u32, hi: u32| (r as u32 & 15) << lo | (r as u32 >> 4) << hi;
    f(vd, 12, 22) | f(vn, 16, 7) | f(vm, 0, 5)
}

/// What bit 24 is: the signedness of the lanes, or a part of the opcode over signed lanes
#[derive(Clone, Copy)]
enum U {
    Sign,
    Is(u32),
}
impl U {
    fn make(self, r: &mut Rng) -> (u32, bool) {
        match self {
            U::Sign => {
                let u = r.below(2);
                (u, u == 1)
            }
            U::Is(u) => (u, false),
        }
    }
}

/// f(n, m, d, bits, unsigned)
type F3 = fn(i128, i128, i128, u32, bool) -> i128;

/// 3 registers of the same length
fn same(base: u32, sizes: &'static [u32], u: U, q_form: bool, f: F3) -> Make {
    Box::new(move |r| {
        let (sz, q) = (r.pick(sizes), q_form && r.below(2) == 1);
        let ((ub, uns), b) = (u.make(r), 8 << sz);
        let (vd, vn, vm) = (r.dreg(q), r.dreg(q), r.dreg(q));
        let w = 0xF200_0000 | base | ub << 24 | sz << 20 | (q as u32) << 6 | regs(vd, vn, vm);
        let model = move |c: &mut Ctx| {
            let (n, m, mut d) = (read(c, vn, q), read(c, vm, q), read(c, vd, q));
            for i in 0..d.len() * 64 / b as usize {
                let e = |v: &[u64]| ext(get(v, i, b), b, uns);
                let x = f(e(&n), e(&m), e(&d), b, uns);
                put(&mut d, i, b, x);
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// VPMAX / VPMIN
fn pairwise(base: u32, f: fn(i128, i128) -> i128) -> Make {
    Box::new(move |r| {
        let (sz, u) = (r.below(3), r.below(2));
        let (vd, vn, vm, b) = (r.dreg(false), r.dreg(false), r.dreg(false), 8 << sz);
        let w = 0xF200_0000 | base | u << 24 | sz << 20 | regs(vd, vn, vm);
        let model = move |c: &mut Ctx| {
            let (src, mut d) = ([c.d[vn], c.d[vm]], [0]);
            for i in 0..64 / b as usize {
                let e = |k| ext(get(&src, k, b), b, u == 1);
                put(&mut d, i, b, f(e(2 * i), e(2 * i + 1)));
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// 2 registers and a shift amount: f(m, d, amount, bits, unsigned); `left` for the forms whose amount counts from 0
fn shift(base: u32, u: U, left: bool, f: fn(i128, i128, i32, u32, bool) -> i128) -> Make {
    Box::new(move |r| {
        let (sz, q) = (r.below(4), r.below(2) == 1);
        let ((ub, uns), b) = (u.make(r), 8u32 << sz);
        let (vd, vm, k) = (r.dreg(q), r.dreg(q), r.pick(&[0, b - 1, r.0 as u32 % b]));
        let (imm7, n) = if left { (b + k, k) } else { (b + k, b - k) };
        let w = 0xF280_0010
            | base
            | ub << 24
            | (imm7 & 63) << 16
            | (imm7 >> 6) << 7
            | (q as u32) << 6
            | regs(vd, 0, vm);
        let model = move |c: &mut Ctx| {
            let (m, mut d) = (read(c, vm, q), read(c, vd, q));
            for i in 0..d.len() * 64 / b as usize {
                let e = |v: &[u64]| ext(get(v, i, b), b, uns);
                let x = f(e(&m), e(&d), n as i32, b, uns);
                put(&mut d, i, b, x);
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// VRSHRN, VQSHRUN, VQRSHRUN: Qm to Dd
fn shift_narrow(base: u32, f: fn(i128, i32, u32) -> i128) -> Make {
    Box::new(move |r| {
        let b = 8u32 << r.below(3);
        let (vd, vm, k) = (r.dreg(false), r.dreg(true), r.below(b));
        let w = base | (b + k) << 16 | regs(vd, 0, vm);
        let model = move |c: &mut Ctx| {
            let (m, mut d) = (read(c, vm, true), [0]);
            for i in 0..64 / b as usize {
                put(
                    &mut d,
                    i,
                    b,
                    f(ext(get(&m, i, 2 * b), 2 * b, false), (b - k) as i32, b),
                );
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// 3 registers of different lengths, to Qd; `wide`: Qn, not Dn; `scalar`: Dm is one lane of a low register
fn long(base: u32, sizes: &'static [u32], u: U, wide: bool, scalar: bool, f: F3) -> Make {
    Box::new(move |r| {
        let sz = r.pick(sizes);
        let ((ub, uns), b) = (u.make(r), 8 << sz);
        let (vd, vn, mut vm) = (r.dreg(true), r.dreg(wide), r.dreg(false));
        let mut lane = None;
        let field = vm;
        if scalar {
            let (l, d) = if sz == 1 {
                (vm >> 4 << 1 | vm >> 3 & 1, vm & 7)
            } else {
                (vm >> 4, vm & 15)
            };
            (lane, vm) = (Some(l), d);
        }
        let w = 0xF280_0000 | base | ub << 24 | sz << 20 | regs(vd, vn, field);
        let model = move |c: &mut Ctx| {
            let (n, m, mut d) = (read(c, vn, wide), read(c, vm, false), read(c, vd, true));
            for i in 0..64 / b as usize {
                let nb = if wide { 2 * b } else { b };
                let x = f(
                    ext(get(&n, i, nb), nb, uns),
                    ext(get(&m, lane.unwrap_or(i), b), b, uns),
                    ext(get(&d, i, 2 * b), 2 * b, false),
                    b,
                    uns,
                );
                put(&mut d, i, 2 * b, x);
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// VADDHN, VSUBHN and their rounding forms: the high half of Qn +/- Qm to Dd
fn high_half(base: u32, sub: bool) -> Make {
    Box::new(move |r| {
        let (sz, round) = (r.below(3), r.below(2));
        let (vd, vn, vm, b) = (r.dreg(false), r.dreg(true), r.dreg(true), 8u32 << sz);
        let w = 0xF280_0000 | base | round << 24 | sz << 20 | regs(vd, vn, vm);
        let model = move |c: &mut Ctx| {
            let (n, m, mut d) = (read(c, vn, true), read(c, vm, true), [0]);
            for i in 0..64 / b as usize {
                let (x, y) = (get(&n, i, 2 * b) as i128, get(&m, i, 2 * b) as i128);
                let s = if sub { x - y } else { x + y } + ((round as i128) << (b - 1));
                put(&mut d, i, b, s >> b);
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// VQDMULH / VQRDMULH by a scalar, D and Q (bit 24)
fn mulh_scalar(base: u32, round: bool) -> Make {
    Box::new(move |r| {
        let (sz, q) = (1 + r.below(2), r.below(2) == 1);
        let (vd, vn, vm, b) = (r.dreg(q), r.dreg(q), r.dreg(false), 8 << sz);
        let (lane, dm) = if sz == 1 {
            (vm >> 4 << 1 | vm >> 3 & 1, vm & 7)
        } else {
            (vm >> 4, vm & 15)
        };
        let w = 0xF280_0040 | base | (q as u32) << 24 | sz << 20 | regs(vd, vn, vm);
        let model = move |c: &mut Ctx| {
            let (n, m, mut d) = (
                read(c, vn, q),
                ext(get(&c.d, dm * (64 / b as usize) + lane, b), b, false),
                read(c, vd, q),
            );
            for i in 0..d.len() * 64 / b as usize {
                let x = mulh(ext(get(&n, i, b), b, false), m, b, round);
                put(&mut d, i, b, x);
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}
fn mulh(n: i128, m: i128, b: u32, round: bool) -> i128 {
    sat((2 * n * m + ((round as i128) << (b - 1))) >> b, b, false)
}

/// 2 registers, lane by lane: f(m, bits)
fn misc(base: u32, sizes: &'static [u32], f: fn(i128, u32) -> i128) -> Make {
    Box::new(move |r| {
        let (sz, q) = (r.pick(sizes), r.below(2) == 1);
        let (vd, vm, b) = (r.dreg(q), r.dreg(q), 8 << sz);
        let w = 0xF3B0_0000 | base | sz << 18 | (q as u32) << 6 | regs(vd, 0, vm);
        let model = move |c: &mut Ctx| {
            let (m, mut d) = (read(c, vm, q), read(c, vd, q));
            for i in 0..d.len() * 64 / b as usize {
                put(&mut d, i, b, f(ext(get(&m, i, b), b, false), b));
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// VPADDL, VPADAL
fn pair_long(base: u32, acc: bool) -> Make {
    Box::new(move |r| {
        let (sz, q, u) = (r.below(3), r.below(2) == 1, r.below(2));
        let (vd, vm, b) = (r.dreg(q), r.dreg(q), 8 << sz);
        let w = 0xF3B0_0000 | base | sz << 18 | u << 7 | (q as u32) << 6 | regs(vd, 0, vm);
        let model = move |c: &mut Ctx| {
            let (m, mut d) = (read(c, vm, q), read(c, vd, q));
            for i in 0..d.len() * 32 / b as usize {
                let e = |k| ext(get(&m, k, b), b, u == 1);
                let a = if acc { get(&d, i, 2 * b) as i128 } else { 0 };
                put(&mut d, i, 2 * b, a + e(2 * i) + e(2 * i + 1));
            }
            write(c, vd, &d);
        };
        (w, Box::new(model))
    })
}

/// A Q-register word over whole vectors: f(d, n, m)
fn whole(base: u32, f: fn([u32; 4], [u32; 4], [u32; 4]) -> [u32; 4], has_n: bool) -> Make {
    Box::new(move |r| {
        let (vd, vn, vm) = (r.dreg(true), r.dreg(true), r.dreg(true));
        let w = base | regs(vd, if has_n { vn } else { 0 }, vm);
        let model = move |c: &mut Ctx| {
            let q = |v: usize| std::array::from_fn(|i| get(&c.d[v..v + 2], i, 32) as u32);
            let x = f(q(vd), q(vn), q(vm));
            for (i, v) in x.iter().enumerate() {
                put(&mut c.d[vd..vd + 2], i, 32, *v as i128);
            }
        };
        (w, Box::new(model))
    })
}

// ---- AES and SHA, from the pseudocode ------------------------------------------------------------------------------------------------------

fn gf(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    while b != 0 {
        p ^= if b & 1 == 1 { a } else { 0 };
        a = a << 1 ^ if a & 0x80 != 0 { 0x1b } else { 0 };
        b >>= 1;
    }
    p
}
/// The S-box, built once: the inverse in GF(2^8), then the affine step
fn sbox(x: u8) -> u8 {
    static BOX: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
    BOX.get_or_init(|| {
        std::array::from_fn(|x| {
            let i = (0..=255).find(|&y| gf(x as u8, y) == 1).unwrap_or(0);
            (0..5).fold(0x63, |a, k| a ^ i.rotate_left(k))
        })
    })[x as usize]
}
fn by_byte(v: [u32; 4], f: impl Fn(&[u8; 16], usize) -> u8) -> [u32; 4] {
    let b: [u8; 16] = std::array::from_fn(|i| (v[i / 4] >> (8 * (i % 4))) as u8);
    std::array::from_fn(|i| u32::from_le_bytes(std::array::from_fn(|k| f(&b, 4 * i + k))))
}
fn xor(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    std::array::from_fn(|i| a[i] ^ b[i])
}
fn aese(d: [u32; 4], _: [u32; 4], m: [u32; 4]) -> [u32; 4] {
    by_byte(xor(d, m), |b, i| sbox(b[(i + 4 * (i % 4)) % 16]))
}
fn aesd(d: [u32; 4], _: [u32; 4], m: [u32; 4]) -> [u32; 4] {
    by_byte(xor(d, m), |b, i| {
        let v = b[(i + 16 - 4 * (i % 4)) % 16];
        (0..=255).find(|&x| sbox(x) == v).unwrap()
    })
}
fn mix(m: [u32; 4], k: [u8; 4]) -> [u32; 4] {
    by_byte(m, |b, i| {
        (0..4).fold(0, |a, j| a ^ gf(b[i / 4 * 4 + (i + j) % 4], k[j]))
    })
}
fn sha1(mut x: [u32; 4], n: [u32; 4], w: [u32; 4], f: fn(u32, u32, u32) -> u32) -> [u32; 4] {
    let mut y = n[0];
    for wi in w {
        y = y
            .wrapping_add(x[0].rotate_left(5))
            .wrapping_add(f(x[1], x[2], x[3]))
            .wrapping_add(wi);
        (x, y) = ([y, x[0], x[1].rotate_left(30), x[2]], x[3]);
    }
    x
}
fn choose(x: u32, y: u32, z: u32) -> u32 {
    (y ^ z) & x ^ z
}
fn majority(x: u32, y: u32, z: u32) -> u32 {
    x & y | (x | y) & z
}
fn sha256(mut x: [u32; 4], mut y: [u32; 4], w: [u32; 4], part1: bool) -> [u32; 4] {
    for wi in w {
        let s1 = y[0].rotate_right(6) ^ y[0].rotate_right(11) ^ y[0].rotate_right(25);
        let s0 = x[0].rotate_right(2) ^ x[0].rotate_right(13) ^ x[0].rotate_right(22);
        let t = y[3]
            .wrapping_add(s1)
            .wrapping_add(choose(y[0], y[1], y[2]))
            .wrapping_add(wi);
        let a = t.wrapping_add(s0).wrapping_add(majority(x[0], x[1], x[2]));
        (x, y) = (
            [a, x[0], x[1], x[2]],
            [t.wrapping_add(x[3]), y[0], y[1], y[2]],
        );
    }
    if part1 { x } else { y }
}
fn sha256su1(d: [u32; 4], n: [u32; 4], m: [u32; 4]) -> [u32; 4] {
    let t0 = [n[1], n[2], n[3], m[0]];
    let mut r = [0; 4];
    for e in 0..4 {
        let v = if e < 2 { m[2 + e] } else { r[e - 2] };
        let s = v.rotate_right(17) ^ v.rotate_right(19) ^ v >> 10;
        r[e] = s.wrapping_add(d[e]).wrapping_add(t0[e]);
    }
    r
}

// ---- core registers ------------------------------------------------------------------------------------------------------------------------

fn cond_holds(cond: u32, nzcv: u32) -> bool {
    let (n, z, c, v) = (
        nzcv >> 31 & 1 == 1,
        nzcv >> 30 & 1 == 1,
        nzcv >> 29 & 1 == 1,
        nzcv >> 28 & 1 == 1,
    );
    let t = [z, c, n, v, c && !z, n == v, !z && n == v, true][(cond >> 1) as usize];
    cond == 14 || t ^ (cond & 1 == 1)
}
/// A core word under a condition
fn core(make: impl Fn(&mut Rng) -> (u32, Model) + 'static) -> Make {
    Box::new(move |r| {
        let cond = if r.below(3) == 0 { r.below(15) } else { 14 };
        let (w, m) = make(r);
        let model = move |c: &mut Ctx| {
            if cond_holds(cond, c.nzcv) {
                m(c)
            }
        };
        (cond << 28 | w, Box::new(model))
    })
}
/// {S,Q,SH,U,UQ,UH}{ADD16,ASX,SAX,SUB16,ADD8,SUB8}
fn parallel(r: &mut Rng) -> (u32, Model) {
    let (op1, op2) = (
        r.pick(&[1u32, 2, 3, 5, 6, 7]),
        r.pick(&[0u32, 1, 2, 3, 4, 7]),
    );
    let (rd, rn, rm) = (r.reg(), r.reg(), r.reg());
    let w = 0x0600_0F10 | op1 << 20 | op2 << 5 | (rn as u32) << 16 | (rd as u32) << 12 | rm as u32;
    let model = move |c: &mut Ctx| {
        let (uns, b) = (op1 & 4 != 0, if op2 >= 4 { 8 } else { 16 });
        let (n, m) = ([c.r[rn] as u64], [c.r[rm] as u64]);
        let (mut out, mut ge) = ([0], 0);
        for i in 0..32 / b as usize {
            let cross = op2 == 1 || op2 == 2;
            let sub = [false, i == 0, i == 1, true, false, false, false, true][op2 as usize];
            let y = ext(get(&m, if cross { 1 - i } else { i }, b), b, uns);
            let x = ext(get(&n, i, b), b, uns);
            let t = if sub { x - y } else { x + y };
            if if uns && !sub { t >= 1 << b } else { t >= 0 } {
                ge |= if b == 8 { 1 << i } else { 3 << (2 * i) };
            }
            put(
                &mut out,
                i,
                b,
                [t, sat(t, b, uns), t >> 1][(op1 as usize & 3) - 1],
            );
        }
        if op1 & 3 == 1 {
            c.q_ge = c.q_ge & !0xF_0000 | ge << 16;
        }
        c.r[rd] = out[0] as u32;
    };
    (w, Box::new(model))
}
fn sel(r: &mut Rng) -> (u32, Model) {
    let (rd, rn, rm) = (r.reg(), r.reg(), r.reg());
    let w = 0x0680_0FB0 | (rn as u32) << 16 | (rd as u32) << 12 | rm as u32;
    let model = move |c: &mut Ctx| {
        let m = (0..4).fold(0u32, |a, i| {
            a | if c.q_ge >> (16 + i) & 1 == 1 {
                0xFF << (8 * i)
            } else {
                0
            }
        });
        c.r[rd] = c.r[rn] & m | c.r[rm] & !m;
    };
    (w, Box::new(model))
}
fn usad8(r: &mut Rng) -> (u32, Model) {
    let (rd, ra, rm, rn) = (
        r.reg(),
        if r.below(2) == 0 { 15 } else { r.reg() },
        r.reg(),
        r.reg(),
    );
    let w = 0x0780_0010 | (rd as u32) << 16 | (ra as u32) << 12 | (rm as u32) << 8 | rn as u32;
    let model = move |c: &mut Ctx| {
        let by = |v: u32, i: u32| (v >> (8 * i) & 255) as i32;
        let s: u32 = (0..4)
            .map(|i| (by(c.r[rn], i) - by(c.r[rm], i)).unsigned_abs())
            .sum();
        c.r[rd] = s.wrapping_add(if ra == 15 { 0 } else { c.r[ra] });
    };
    (w, Box::new(model))
}
/// SMUAD, SMUSD, SMLAD, SMLSD, SMLALD, SMLSLD and their X forms
fn dual_mul(r: &mut Rng) -> (u32, Model) {
    let (is_long, sub, x) = (r.below(2) == 1, r.below(2) == 1, r.below(2) == 1);
    let (rd, mut ra, rm, rn) = (r.reg(), r.reg(), r.reg(), r.reg());
    if is_long && ra == rd {
        ra = (rd + 1) % 15;
    } else if !is_long && r.below(3) == 0 {
        ra = 15;
    }
    let w = 0x0700_0010
        | (is_long as u32) << 22
        | (sub as u32) << 6
        | (x as u32) << 5
        | (rd as u32) << 16
        | (ra as u32) << 12
        | (rm as u32) << 8
        | rn as u32;
    let model = move |c: &mut Ctx| {
        let m = c.r[rm].rotate_left(if x { 16 } else { 0 });
        let half = |v: u32| (v as i16 as i64, (v as i32 >> 16) as i64);
        let ((n0, n1), (m0, m1)) = (half(c.r[rn]), half(m));
        let p = if sub {
            n0 * m0 - n1 * m1
        } else {
            n0 * m0 + n1 * m1
        };
        if is_long {
            let t = ((c.r[rd] as u64) << 32 | c.r[ra] as u64).wrapping_add(p as u64);
            (c.r[ra], c.r[rd]) = (t as u32, (t >> 32) as u32);
        } else {
            c.r[rd] = (p as u32).wrapping_add(if ra == 15 { 0 } else { c.r[ra] });
        }
    };
    (w, Box::new(model))
}
fn sat16(r: &mut Rng) -> (u32, Model) {
    let (u, bits, rd, rm) = (r.below(2) == 1, r.below(16), r.reg(), r.reg());
    let w = 0x06A0_0F30 | (u as u32) << 22 | bits << 16 | (rd as u32) << 12 | rm as u32;
    let model = move |c: &mut Ctx| {
        let (m, mut d) = ([c.r[rm] as u64], [0]);
        for i in 0..2 {
            let v = ext(get(&m, i, 16), 16, false);
            put(
                &mut d,
                i,
                16,
                if u {
                    v.clamp(0, (1 << bits) - 1)
                } else {
                    sat(v, bits + 1, false)
                },
            );
        }
        c.r[rd] = d[0] as u32;
    };
    (w, Box::new(model))
}
fn qadd(r: &mut Rng) -> (u32, Model) {
    let (op, rd, rn, rm) = (r.below(4), r.reg(), r.reg(), r.reg());
    let w = 0x0100_0050 | op << 21 | (rn as u32) << 16 | (rd as u32) << 12 | rm as u32;
    let model = move |c: &mut Ctx| {
        let s = |v: i128| sat(v, 32, false);
        let (n, m) = (c.r[rn] as i32 as i128, c.r[rm] as i32 as i128);
        let n = if op & 2 != 0 { s(2 * n) } else { n };
        c.r[rd] = s(if op & 1 != 0 { m - n } else { m + n }) as u32;
    };
    (w, Box::new(model))
}

// ---- fixed point and float -----------------------------------------------------------------------------------------------------------------

fn to_fixed(x: f64, fbits: u32, bits: u32, uns: bool) -> i128 {
    sat((x * 2f64.powi(fbits as i32)).trunc() as i128, bits, uns) // NaN is 0
}
fn some_f32(r: &mut Rng) -> f32 {
    match r.below(8) {
        0 => r.pick(&[
            0.0,
            -0.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1e30,
            -1e30,
            2147483648.0,
        ]),
        1 => f32::from_bits(r.next() as u32),
        _ => (r.below(200_001) as f32 - 100_000.0) / r.pick(&[1.0, 3.0, 256.0, 65536.0]),
    }
}
/// VCVT between float and fixed point in a VFP register, 16 and 32-bit, F32 and F64
fn vfp_fixed(r: &mut Rng) -> (u32, Model) {
    let (dp, to_fx, uns, wide) = (
        r.below(2) == 1,
        r.below(2) == 1,
        r.below(2) == 1,
        r.below(2) == 1,
    );
    let bits = if wide { 32 } else { 16 };
    // imm5 has no room for 32: a 32-bit fixed-point value has at least one fraction bit
    let lowest = wide as u32;
    let (fbits, reg) = (
        r.pick(&[lowest, 1, bits, (r.0 as u32 % (bits + 1)).max(lowest)]),
        r.below(32),
    );
    let imm5 = bits - fbits;
    let (vd, d) = if dp {
        (reg & 15, reg >> 4)
    } else {
        (reg >> 1, reg & 1)
    };
    let w = 0x0EBA_0A40
        | d << 22
        | vd << 12
        | (to_fx as u32) << 18
        | (uns as u32) << 16
        | (dp as u32) << 8
        | (wide as u32) << 7
        | (imm5 & 1) << 5
        | imm5 >> 1;
    let model = move |c: &mut Ctx| {
        let bank = &mut c.d[..];
        let i = reg as usize;
        if to_fx {
            let x = if dp {
                f64::from_bits(bank[i])
            } else {
                f32::from_bits(get(bank, i, 32) as u32) as f64
            };
            let v = to_fixed(x, fbits, bits, uns);
            if dp {
                bank[i] = v as u64
            } else {
                put(bank, i, 32, v)
            }
        } else {
            let raw = if dp { bank[i] } else { get(bank, i, 32) };
            let x = ext(raw & mask(bits), bits, uns) as f64 / 2f64.powi(fbits as i32);
            if dp {
                bank[i] = x.to_bits()
            } else {
                put(bank, i, 32, (x as f32).to_bits() as i128)
            }
        }
    };
    (w, Box::new(model))
}
fn neon_fixed(r: &mut Rng) -> (u32, Model) {
    let (u, q, fbits) = (r.below(2), r.below(2) == 1, 1 + r.below(32));
    let (vd, vm) = (r.dreg(q), r.dreg(q));
    let w = 0xF280_0E10 | u << 24 | (64 - fbits) << 16 | (q as u32) << 6 | regs(vd, 0, vm);
    let model = move |c: &mut Ctx| {
        let mut m = read(c, vm, q);
        for i in 0..m.len() * 2 {
            let x = ext(get(&m, i, 32), 32, u == 1) as f64 / 2f64.powi(fbits as i32);
            put(&mut m, i, 32, (x as f32).to_bits() as i128);
        }
        write(c, vd, &m);
    };
    (w, Box::new(model))
}
/// VABD.F32, VACGE, VACGT
fn float3(base: u32, f: fn(f32, f32) -> u32) -> Make {
    Box::new(move |r| {
        let q = r.below(2) == 1;
        let (vd, vn, vm) = (r.dreg(q), r.dreg(q), r.dreg(q));
        let model = move |c: &mut Ctx| {
            let (n, m, mut d) = (read(c, vn, q), read(c, vm, q), read(c, vd, q));
            for i in 0..d.len() * 2 {
                let e = |v: &[u64]| f32::from_bits(get(v, i, 32) as u32);
                put(&mut d, i, 32, f(e(&n), e(&m)) as i128);
            }
            write(c, vd, &d);
        };
        (base | (q as u32) << 6 | regs(vd, vn, vm), Box::new(model))
    })
}

fn vtbx(r: &mut Rng) -> (u32, Model) {
    let (len, vd, vm) = (1 + r.below(4) as usize, r.dreg(false), r.dreg(false));
    let vn = r.dreg(false).min(32 - len);
    let w = 0xF3B0_0840 | (len as u32 - 1) << 8 | regs(vd, vn, vm);
    let model = move |c: &mut Ctx| {
        let (t, ix, mut d) = (c.d[vn..vn + len].to_vec(), [c.d[vm]], [c.d[vd]]);
        for i in 0..8 {
            let j = get(&ix, i, 8) as usize;
            if j < 8 * len {
                put(&mut d, i, 8, get(&t, j, 8) as i128);
            }
        }
        c.d[vd] = d[0];
    };
    (w, Box::new(model))
}
fn vswp(r: &mut Rng) -> (u32, Model) {
    let q = r.below(2) == 1;
    let (vd, vm) = (r.dreg(q), r.dreg(q));
    let model = move |c: &mut Ctx| {
        let (a, b) = (read(c, vd, q), read(c, vm, q));
        write(c, vd, &b);
        write(c, vm, &a);
    };
    (
        0xF3B2_0000 | (q as u32) << 6 | regs(vd, 0, vm),
        Box::new(model),
    )
}
fn vshll_max(r: &mut Rng) -> (u32, Model) {
    let (sz, vd, vm) = (r.below(3), r.dreg(true), r.dreg(false));
    let model = move |c: &mut Ctx| {
        let (m, mut d, b) = ([c.d[vm]], [0, 0], 8 << sz);
        for i in 0..64 / b as usize {
            put(&mut d, i, 2 * b, (get(&m, i, b) as i128) << b);
        }
        write(c, vd, &d);
    };
    (0xF3B2_0300 | sz << 18 | regs(vd, 0, vm), Box::new(model))
}
fn vmull_p64(r: &mut Rng) -> (u32, Model) {
    let (vd, vn, vm) = (r.dreg(true), r.dreg(false), r.dreg(false));
    let model = move |c: &mut Ctx| {
        let p = poly(c.d[vn], c.d[vm], 64);
        write(c, vd, &[p as u64, (p >> 64) as u64]);
    };
    (0xF2A0_0E00 | regs(vd, vn, vm), Box::new(model))
}

/// What the operands of a form look like
#[derive(Clone, Copy, PartialEq)]
enum Data {
    Int,
    /// F32 lanes (F64 in a word of the F64 bank)
    Float,
}

fn forms() -> Vec<(&'static str, Data, Make)> {
    const ALL: &[u32] = &[0, 1, 2];
    const HS: &[u32] = &[1, 2];
    const D64: &[u32] = &[0, 1, 2, 3];
    use Data::{Float, Int};
    vec![
        (
            "vhadd",
            Int,
            same(0x000, ALL, U::Sign, true, |n, m, _, _, _| (n + m) >> 1),
        ),
        (
            "vrhadd",
            Int,
            same(0x100, ALL, U::Sign, true, |n, m, _, _, _| (n + m + 1) >> 1),
        ),
        (
            "vhsub",
            Int,
            same(0x200, ALL, U::Sign, true, |n, m, _, _, _| (n - m) >> 1),
        ),
        (
            "vabd",
            Int,
            same(0x700, ALL, U::Sign, true, |n, m, _, _, _| (n - m).abs()),
        ),
        (
            "vaba",
            Int,
            same(0x710, ALL, U::Sign, true, |n, m, d, _, _| d + (n - m).abs()),
        ),
        (
            "vqshl reg",
            Int,
            same(0x410, D64, U::Sign, true, |n, m, _, b, u| {
                sat(shl(m, n as i8 as i32, false), b, u)
            }),
        ),
        (
            "vrshl reg",
            Int,
            same(0x500, D64, U::Sign, true, |n, m, _, _, _| {
                shl(m, n as i8 as i32, true)
            }),
        ),
        (
            "vqrshl reg",
            Int,
            same(0x510, D64, U::Sign, true, |n, m, _, b, u| {
                sat(shl(m, n as i8 as i32, true), b, u)
            }),
        ),
        (
            "vqdmulh",
            Int,
            same(0xB00, HS, U::Is(0), true, |n, m, _, b, _| {
                mulh(n, m, b, false)
            }),
        ),
        (
            "vqrdmulh",
            Int,
            same(0xB00, HS, U::Is(1), true, |n, m, _, b, _| {
                mulh(n, m, b, true)
            }),
        ),
        (
            "vmul.p8",
            Int,
            same(0x910, &[0], U::Is(1), true, |n, m, _, _, _| {
                poly(n as u8 as u64, m as u8 as u64, 8) as i128
            }),
        ),
        ("vpmax", Int, pairwise(0xA00, |a, b| a.max(b))),
        ("vpmin", Int, pairwise(0xA10, |a, b| a.min(b))),
        (
            "vrshr",
            Int,
            shift(0x200, U::Sign, false, |m, _, n, _, _| shl(m, -n, true)),
        ),
        (
            "vrsra",
            Int,
            shift(0x300, U::Sign, false, |m, d, n, _, _| d + shl(m, -n, true)),
        ),
        (
            "vsri",
            Int,
            shift(0x400, U::Is(1), false, |m, d, n, b, _| {
                let keep = if n as u32 == b {
                    mask(b)
                } else {
                    mask(b) ^ mask(b) >> n
                };
                (d as u64 & keep
                    | if n as u32 == b {
                        0
                    } else {
                        (m as u64 & mask(b)) >> n
                    }) as i128
            }),
        ),
        (
            "vsli",
            Int,
            shift(0x500, U::Is(1), true, |m, d, n, _, _| {
                d & ((1 << n) - 1) | m << n
            }),
        ),
        (
            "vqshlu",
            Int,
            shift(0x600, U::Is(1), true, |m, _, n, b, _| sat(m << n, b, true)),
        ),
        (
            "vqshl imm",
            Int,
            shift(0x700, U::Sign, true, |m, _, n, b, u| sat(m << n, b, u)),
        ),
        (
            "vrshrn",
            Int,
            shift_narrow(0xF280_0850, |m, n, _| shl(m, -n, true)),
        ),
        (
            "vqshrun",
            Int,
            shift_narrow(0xF380_0810, |m, n, b| sat(shl(m, -n, false), b, true)),
        ),
        (
            "vqrshrun",
            Int,
            shift_narrow(0xF380_0850, |m, n, b| sat(shl(m, -n, true), b, true)),
        ),
        (
            "vaddl",
            Int,
            long(0x000, ALL, U::Sign, false, false, |n, m, _, _, _| n + m),
        ),
        (
            "vaddw",
            Int,
            long(0x100, ALL, U::Sign, true, false, |n, m, _, _, _| n + m),
        ),
        (
            "vsubw",
            Int,
            long(0x300, ALL, U::Sign, true, false, |n, m, _, _, _| n - m),
        ),
        (
            "vabal",
            Int,
            long(0x500, ALL, U::Sign, false, false, |n, m, d, _, _| {
                d + (n - m).abs()
            }),
        ),
        (
            "vabdl",
            Int,
            long(0x700, ALL, U::Sign, false, false, |n, m, _, _, _| {
                (n - m).abs()
            }),
        ),
        (
            "vqdmlal",
            Int,
            long(0x900, HS, U::Is(0), false, false, |n, m, d, b, _| {
                sat(d + sat(2 * n * m, 2 * b, false), 2 * b, false)
            }),
        ),
        (
            "vqdmlsl",
            Int,
            long(0xB00, HS, U::Is(0), false, false, |n, m, d, b, _| {
                sat(d - sat(2 * n * m, 2 * b, false), 2 * b, false)
            }),
        ),
        (
            "vqdmull",
            Int,
            long(0xD00, HS, U::Is(0), false, false, |n, m, _, b, _| {
                sat(2 * n * m, 2 * b, false)
            }),
        ),
        (
            "vmull.p8",
            Int,
            long(0xE00, &[0], U::Is(0), false, false, |n, m, _, _, _| {
                poly(n as u8 as u64, m as u8 as u64, 8) as i128
            }),
        ),
        ("vmull.p64", Int, Box::new(vmull_p64)),
        ("vaddhn, vraddhn", Int, high_half(0x400, false)),
        ("vsubhn, vrsubhn", Int, high_half(0x600, true)),
        (
            "vmlal scalar",
            Int,
            long(0x240, HS, U::Sign, false, true, |n, m, d, _, _| d + n * m),
        ),
        (
            "vmlsl scalar",
            Int,
            long(0x640, HS, U::Sign, false, true, |n, m, d, _, _| d - n * m),
        ),
        (
            "vmull scalar",
            Int,
            long(0xA40, HS, U::Sign, false, true, |n, m, _, _, _| n * m),
        ),
        (
            "vqdmlal scalar",
            Int,
            long(0x340, HS, U::Is(0), false, true, |n, m, d, b, _| {
                sat(d + sat(2 * n * m, 2 * b, false), 2 * b, false)
            }),
        ),
        (
            "vqdmlsl scalar",
            Int,
            long(0x740, HS, U::Is(0), false, true, |n, m, d, b, _| {
                sat(d - sat(2 * n * m, 2 * b, false), 2 * b, false)
            }),
        ),
        (
            "vqdmull scalar",
            Int,
            long(0xB40, HS, U::Is(0), false, true, |n, m, _, b, _| {
                sat(2 * n * m, 2 * b, false)
            }),
        ),
        ("vqdmulh scalar", Int, mulh_scalar(0xC00, false)),
        ("vqrdmulh scalar", Int, mulh_scalar(0xD00, true)),
        (
            "vcls",
            Int,
            misc(0x400, ALL, |m, b| {
                (if m < 0 { !m } else { m }).leading_zeros() as i128 - (128 - b as i128) - 1
            }),
        ),
        (
            "vclz",
            Int,
            misc(0x480, ALL, |m, b| {
                (m as u64 & mask(b)).leading_zeros() as i128 - (64 - b as i128)
            }),
        ),
        (
            "vcnt",
            Int,
            misc(0x500, &[0], |m, _| (m as u8).count_ones() as i128),
        ),
        (
            "vqabs",
            Int,
            misc(0x700, ALL, |m, b| sat(m.abs(), b, false)),
        ),
        ("vqneg", Int, misc(0x780, ALL, |m, b| sat(-m, b, false))),
        ("vpaddl", Int, pair_long(0x200, false)),
        ("vpadal", Int, pair_long(0x600, true)),
        ("vswp", Int, Box::new(vswp)),
        ("vtbx", Int, Box::new(vtbx)),
        ("vshll by the size", Int, Box::new(vshll_max)),
        ("aese", Int, whole(0xF3B0_0300, aese, false)),
        ("aesd", Int, whole(0xF3B0_0340, aesd, false)),
        (
            "aesmc",
            Int,
            whole(0xF3B0_0380, |_, _, m| mix(m, [2, 3, 1, 1]), false),
        ),
        (
            "aesimc",
            Int,
            whole(0xF3B0_03C0, |_, _, m| mix(m, [14, 11, 13, 9]), false),
        ),
        (
            "sha1c",
            Int,
            whole(0xF200_0C40, |d, n, m| sha1(d, n, m, choose), true),
        ),
        (
            "sha1p",
            Int,
            whole(
                0xF210_0C40,
                |d, n, m| sha1(d, n, m, |x, y, z| x ^ y ^ z),
                true,
            ),
        ),
        (
            "sha1m",
            Int,
            whole(0xF220_0C40, |d, n, m| sha1(d, n, m, majority), true),
        ),
        (
            "sha1su0",
            Int,
            whole(
                0xF230_0C40,
                |d, n, m| xor(xor([d[2], d[3], n[0], n[1]], d), m),
                true,
            ),
        ),
        (
            "sha1h",
            Int,
            whole(
                0xF3B9_02C0,
                |_, _, m| [m[0].rotate_left(30), 0, 0, 0],
                false,
            ),
        ),
        (
            "sha1su1",
            Int,
            whole(
                0xF3BA_0380,
                |d, _, m| {
                    let t = xor(d, [m[1], m[2], m[3], 0]);
                    [
                        t[0].rotate_left(1),
                        t[1].rotate_left(1),
                        t[2].rotate_left(1),
                        t[3].rotate_left(1) ^ t[0].rotate_left(2),
                    ]
                },
                false,
            ),
        ),
        (
            "sha256h",
            Int,
            whole(0xF300_0C40, |d, n, m| sha256(d, n, m, true), true),
        ),
        (
            "sha256h2",
            Int,
            whole(0xF310_0C40, |d, n, m| sha256(n, d, m, false), true),
        ),
        (
            "sha256su0",
            Int,
            whole(
                0xF3BA_03C0,
                |d, _, m| {
                    let t = [d[1], d[2], d[3], m[0]];
                    std::array::from_fn(|i| {
                        (t[i].rotate_right(7) ^ t[i].rotate_right(18) ^ t[i] >> 3)
                            .wrapping_add(d[i])
                    })
                },
                false,
            ),
        ),
        ("sha256su1", Int, whole(0xF320_0C40, sha256su1, true)),
        (
            "vabd.f32",
            Float,
            float3(0xF320_0D00, |n, m| (n - m).abs().to_bits()),
        ),
        (
            "vacge.f32",
            Float,
            float3(0xF300_0E10, |n, m| if n.abs() >= m.abs() { !0 } else { 0 }),
        ),
        (
            "vacgt.f32",
            Float,
            float3(0xF320_0E10, |n, m| if n.abs() > m.abs() { !0 } else { 0 }),
        ),
        ("vcvt.f32 #fbits", Int, Box::new(neon_fixed)),
        ("vcvt fixed point", Float, core(vfp_fixed)),
        ("parallel add, sub", Int, core(parallel)),
        ("sel", Int, core(sel)),
        ("usad8, usada8", Int, core(usad8)),
        ("smlad family", Int, core(dual_mul)),
        ("ssat16, usat16", Int, core(sat16)),
        ("qadd family", Int, core(qadd)),
    ]
}

fn operands(r: &mut Rng, data: Data, f64_bank: bool) -> Ctx {
    let edge = [
        0u32,
        1,
        !0,
        0x8000_0000,
        0x7FFF_FFFF,
        0x8000_8000,
        0x7FFF_7FFF,
        0x8080_8080,
        0x7F7F_7F7F,
        0x0001_FFFF,
    ];
    let one = |r: &mut Rng| {
        if r.below(3) == 0 {
            r.pick(&edge)
        } else {
            r.next() as u32
        }
    };
    Ctx {
        r: std::array::from_fn(|i| if i < 15 { one(r) } else { 0 }),
        nzcv: r.below(16) << 28,
        q_ge: r.below(2) << 27 | r.below(16) << 16,
        fpscr_nzcv: r.below(16) << 28,
        fpscr: 0,
        tls: [0; 4],
        d: std::array::from_fn(|_| match data {
            Data::Int if r.below(6) == 0 => 1 << r.below(64),
            Data::Int if r.below(4) == 0 => {
                (r.next() & 0x3F3F_3F3F_3F3F_3F3F).wrapping_sub(0x1010_1010_1010_1010)
            } // small shift counts and indexes
            Data::Int => (one(r) as u64) << 32 | one(r) as u64,
            Data::Float if f64_bank => (some_f32(r) as f64).to_bits(),
            Data::Float => (some_f32(r).to_bits() as u64) << 32 | some_f32(r).to_bits() as u64,
        }),
        tramp: [0; 8],
    }
}

fn is_nan_lane(a: &Ctx, b: &Ctx) -> bool {
    // two NaNs: the model does not say which payload
    a.d.iter().zip(&b.d).all(|(x, y)| {
        x == y
            || f64::from_bits(*x).is_nan() && f64::from_bits(*y).is_nan()
            || [0, 32].iter().all(|s| {
                let (p, q) = ((x >> s) as u32, (y >> s) as u32);
                p == q || f32::from_bits(p).is_nan() && f32::from_bits(q).is_nan()
            })
    })
}

#[test]
fn simd_words_do_what_the_arm_does() {
    let words = std::env::var("IBUILDER_ARM32_EXEC_WORDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300usize);
    let seed = std::env::var("IBUILDER_ARM32_EXEC_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1u64);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("arm32-exec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (tr, ix) = (dir.join("t.tr"), dir.join("t.idx"));
    let mut bad = Vec::new();
    for (name, data, make) in forms() {
        let mut r = Rng(name
            .bytes()
            .fold(seed, |a, b| a.wrapping_mul(131).wrapping_add(b as u64)));
        let cases: Vec<(u32, Model)> = (0..words).map(|_| make(&mut r)).collect();
        // each word, then `bx lr`
        let text: Vec<u8> = cases
            .iter()
            .flat_map(|c| [c.0, 0xE12F_FF1E])
            .flat_map(u32::to_le_bytes)
            .collect();
        ibuilder_rewrite::arm32::translate_raw(&text, &tr, &ix).unwrap();
        let (code, idx) = (std::fs::read(&tr).unwrap(), std::fs::read(&ix).unwrap());
        // the 16 KB page in front of the code holds the module's guest base, 0 here
        let mut map = memmap2::MmapMut::map_anon(0x4000 + code.len()).unwrap();
        map[0x4000..].copy_from_slice(&code);
        let map = map.make_exec().unwrap();
        // SAFETY: the range is the mapping's
        unsafe { sys_icache_invalidate(map.as_ptr(), map.len()) };
        let mut errors = 0;
        for (i, (w, model)) in cases.iter().enumerate() {
            let at = u32::from_le_bytes(idx[16 + 8 * i..][..4].try_into().unwrap()) as usize;
            for _ in 0..4 {
                let was = operands(&mut r, data, w >> 24 & 15 == 14 && w >> 8 & 1 == 1);
                let (mut want, mut got) = (was.clone(), was.clone());
                model(&mut want);
                // SAFETY: translated register-only words, then `bx lr`; the routine keeps what the ABI asks
                unsafe { ib_a32_go(&mut got, map.as_ptr().add(0x4000 + at)) };
                let fell_back = got.tramp[1] == 0;
                (got.tramp, got.r[15]) = (want.tramp, want.r[15]);
                let same = got == want || {
                    let mut g = got.clone();
                    g.d = want.d;
                    data == Data::Float && g == want && is_nan_lane(&got, &want)
                };
                if fell_back || !same {
                    if errors == 0 {
                        let why = if fell_back {
                            "left to the fallback".into()
                        } else {
                            format!("\n was {was:x?}\n arm {want:x?}\n got {got:x?}")
                        };
                        bad.push(format!("{name}: {w:08x}: {why}"));
                    }
                    errors += 1;
                    break;
                }
            }
        }
        if errors > 1 {
            bad.push(format!("{name}: {errors} of {words} words"));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
