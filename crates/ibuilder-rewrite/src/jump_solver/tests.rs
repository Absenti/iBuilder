//! The solver against its witness, [`crate::jump_solver_ref`]: the same answer, down to the order of the tables, the text
//! of the reasons and the exception that stops a module.

use super::*;
use crate::jump_solver_ref as witness;

/// xorshift64*: the same cases on every machine
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as u64) as usize]
    }
}

/// Where the text of a made-up function starts in its image, and where the tables follow it
const TEXT: usize = 0x2000;
/// Small functions for a `bl` to land on, after `at`: ones that return, trap or loop, write through or keep a pointer
/// they are given, call each other deeper than the caps allow, jump to a trap, or go to an import. Returns their
/// addresses; `MOD0`, the relocations and the symbols go in the image's first page
fn callees_of(img: &mut Vec<u8>, at: usize) -> Vec<i64> {
    const RET: u32 = 0xd65f_03c0;
    const BRK: u32 = 0xd420_0000;
    let mut words: Vec<u32> = Vec::new();
    let mut entries: Vec<i64> = Vec::new();
    let here = |words: &Vec<u32>| (at + 4 * words.len()) as i64;
    let bl = |from: i64, to: i64| 0x9400_0000 | (((to - from) >> 2) as u32 & 0x3ff_ffff);
    let b = |from: i64, to: i64| 0x1400_0000 | (((to - from) >> 2) as u32 & 0x3ff_ffff);
    // the imports' PLT stubs
    let names = ["abort", "sinf", "memcpy", "__cxa_throw", "frexp"];
    let slot = |i: usize| 0x800 + 8 * i;
    let mut plt = Vec::new();
    for i in 0..names.len() {
        let pc = here(&words);
        plt.push(pc);
        let pages = (slot(i) as i64 >> 12) - (pc >> 12);
        let lo = (slot(i) & 0xfff) as u32;
        words.push(0x9000_0010 | (pages as u32 & 3) << 29 | ((pages >> 2) as u32 & 0x7ffff) << 5);
        words.push(0xf940_0211 | (lo / 8) << 10);
        words.push(0x9100_0210 | lo << 10);
        words.push(0xd61f_0220);
    }
    let mut add = |words: &mut Vec<u32>, f: &dyn Fn(i64) -> Vec<u32>| -> i64 {
        let pc = here(words);
        words.extend(f(pc));
        entries.push(pc);
        pc
    };
    add(&mut words, &|_| vec![RET]);
    let trap = add(&mut words, &|_| vec![BRK]);
    let forever = add(&mut words, &|_| vec![0x1400_0000]); // b .
    let write = add(&mut words, &|_| vec![0xf900_0001, RET]); // str x1, [x0]
    add(&mut words, &|_| vec![0xf900_0020, RET]); // str x0, [x1]
    add(&mut words, &|_| vec![0xf900_0401, 0xf900_0802, RET]); // str x1, [x0, #8]; str x2, [x0, #16]
    add(&mut words, &|_| vec![0xf940_0000, RET]); // ldr x0, [x0]
    add(&mut words, &|_| vec![0x9100_4000, RET]); // add x0, x0, #16
    // a chain of calls that writes through x0, deeper than a summary goes
    let mut to = write;
    for _ in 0..5 {
        to = add(&mut words, &|pc| vec![bl(pc, to), RET]);
    }
    // a chain that never returns, deeper than one walk of it goes: what was asked before changes the answer
    let mut to = forever;
    for _ in 0..7 {
        to = add(&mut words, &|pc| vec![bl(pc, to), RET]);
    }
    // a jump to a trap: the walk takes it for the end, while the trap asked for itself is no function
    add(&mut words, &|pc| vec![b(pc, trap)]);
    add(&mut words, &|pc| vec![0xb400_0040, RET, bl(pc + 8, plt[0])]); // cbz x0; ret; bl abort
    add(&mut words, &|pc| vec![bl(pc, plt[0])]);
    add(&mut words, &|pc| vec![b(pc, plt[3])]);
    add(&mut words, &|pc| vec![bl(pc, plt[1]), RET]);
    // past the instruction cap: with and without a way back
    add(&mut words, &|_| {
        let mut w = vec![0xd503_201f; 520];
        w.push(RET);
        w
    });
    let long = add(&mut words, &|_| {
        let mut w = vec![0xd503_201f; 520];
        w.push(BRK);
        w
    });
    add(&mut words, &|pc| vec![bl(pc, long), RET]);
    // a frame of its own that keeps the pointer, and hands it to a callee
    add(&mut words, &|pc| {
        vec![
            0xa9be_7bfd, // stp x29, x30, [sp, #-32]!
            0x9100_03fd, // mov x29, sp
            0xf900_0be0, // str x0, [sp, #16]
            bl(pc + 12, write),
            0xf940_0be0, // ldr x0, [sp, #16]
            0xa8c2_7bfd, // ldp x29, x30, [sp], #32
            RET,
        ]
    });
    add(&mut words, &|pc| vec![bl(pc, plt[2]), RET]);
    add(&mut words, &|pc| vec![bl(pc, plt[4]), RET]);
    // recursion
    add(&mut words, &|pc| {
        vec![0xb400_0040, RET, bl(pc + 8, pc), RET]
    });
    entries.extend(plt);
    img.resize(img.len().max(at + 4 * words.len() + 16), 0);
    for (i, w) in words.iter().enumerate() {
        img[at + 4 * i..at + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    // MOD0, the dynamic section, the jump slots and their names
    let put = |img: &mut Vec<u8>, o: usize, v: &[u8]| img[o..o + v.len()].copy_from_slice(v);
    put(img, 4, &0x100u32.to_le_bytes());
    put(img, 0x100, b"MOD0");
    put(img, 0x104, &0x100i32.to_le_bytes());
    let tags: [(u64, u64); 5] = [
        (20, 7),
        (23, 0x300),
        (2, 24 * names.len() as u64),
        (6, 0x400),
        (5, 0x600),
    ];
    for (i, (t, v)) in tags.iter().enumerate() {
        put(img, 0x200 + 16 * i, &t.to_le_bytes());
        put(img, 0x208 + 16 * i, &v.to_le_bytes());
    }
    let mut name_at = 1u32;
    for (i, n) in names.iter().enumerate() {
        put(img, 0x300 + 24 * i, &(slot(i) as u64).to_le_bytes());
        put(
            img,
            0x308 + 24 * i,
            &(((i as u64 + 1) << 32) | 1026).to_le_bytes(),
        );
        put(img, 0x400 + 24 * (i + 1), &name_at.to_le_bytes());
        put(img, 0x600 + name_at as usize, n.as_bytes());
        name_at += n.len() as u32 + 1;
    }
    entries
}

/// A made-up function: its image, and the bounds of its text
struct Made {
    img: Vec<u8>,
    /// the code ranges of its module
    code: Vec<(i64, i64)>,
    end: usize,
    entries: PySet,
    outside: PySet,
    landing: Vec<(i64, Vec<(i64, i64)>)>,
    unwound: bool,
}

/// Random code around what the analysis reads: compares, guards, table loads, dispatches (whole ones and pieces of them),
/// calls (to itself and to [`callees_of`]), moves, the stack, holes of undecodable words, padding
fn made(seed: u64, words: u64) -> Made {
    let mut r = Rng::new(seed);
    let n = words;
    let tables = TEXT + 4 * n as usize + 64;
    let mut img = vec![0u8; tables + 0x1000];
    let at = img.len();
    let callees = callees_of(&mut img, at);
    let code = vec![
        (TEXT as i64, TEXT as i64 + 4 * n as i64),
        (at as i64, img.len() as i64),
    ];
    // few registers, so that values meet
    let few = [0u32, 1, 2, 3, 8, 9, 18, 19];
    let mut ws: Vec<u32> = Vec::new();
    // where a branch goes: mostly near, sometimes anywhere, rarely out
    let to = |r: &mut Rng, i: u64| -> i64 {
        match r.below(20) {
            0 => r.below(2 * n) as i64 - n as i64 / 2 - i as i64,
            1..5 => r.below(n) as i64 - i as i64,
            _ => (r.below(24) as i64 - 9).clamp(-(i as i64), n as i64 - 1 - i as i64),
        }
    };
    let plain = r.chance(50); // without calls to registers' unknowns: longer straight runs
    // how much of it works on the stack and calls out
    let stack = r.pick(&[0, 0, 0, 0, 12, 30]);
    let calls = r.pick(&[0, 0, 0, 2, 8]);
    if stack > 0 && r.chance(60) {
        ws.push(r.pick(&[0xa9ba_7bfdu32, 0xd101_83ff, 0xd102_03ff])); // stp x29, x30, [sp, #-96]! / sub sp
        if r.chance(50) {
            ws.push(0x9100_03fd); // mov x29, sp
        }
    }
    while (ws.len() as u64) < n {
        let i = ws.len() as u64;
        let (d, a, b) = (r.pick(&few), r.pick(&few), r.pick(&few));
        let sf = (r.below(2) as u32) << 31;
        let small = match r.below(6) {
            0 => r.below(0x1000) as u32,
            1 => 0,
            _ => r.below(12) as u32,
        };
        let cond = if r.chance(80) {
            r.pick(&[0u32, 1, 2, 3, 8, 9, 10, 11, 12, 13])
        } else {
            r.below(16) as u32
        };
        let imm19 = |d: i64| ((d as u32) & 0x7ffff) << 5;
        if r.chance(calls) {
            let to = r.pick(&callees);
            let from = TEXT as i64 + 4 * i as i64;
            // often a stack pointer as an argument
            if stack > 0 && r.chance(50) {
                ws.push(0x9100_03e0 | (r.below(8) as u32) << 13 | r.pick(&[0u32, 0, 1])); // add x0, sp, #k
                ws.push(0x9400_0000 | (((to - from - 4) >> 2) as u32 & 0x3ff_ffff));
            } else {
                ws.push(0x9400_0000 | (((to - from) >> 2) as u32 & 0x3ff_ffff));
            }
            continue;
        }
        if r.chance(stack) {
            stack_word(&mut r, &mut ws, a, b, d, cond);
            continue;
        }
        if r.chance(2) {
            // a loop whose rounds do not all copy the byte they read: values of an earlier round stay in the copies
            let copy = |r: &mut Rng, ws: &mut Vec<u32>, a: u32| {
                ws.push(0x3860_4800 | 9 << 16 | 8 << 5 | a); // ldrb wA, [x8, w9, uxtw]
                for d in [19u32, 20, 21, 2, 3] {
                    if r.chance(45) {
                        ws.push(0x2a00_03e0 | a << 16 | d);
                    }
                }
            };
            copy(&mut r, &mut ws, a);
            let head = ws.len();
            for _ in 0..1 + r.below(4) {
                let at = ws.len();
                ws.push(0); // b.cond over the copies
                let (a, k) = (r.pick(&[a, a, b]), 1 + r.below(2));
                for _ in 0..k {
                    copy(&mut r, &mut ws, a);
                }
                ws[at] = 0x5400_0000 | imm19((ws.len() - at) as i64) | cond;
            }
            ws.push(
                0x3400_0000 | (r.below(2) as u32) << 24 | imm19(head as i64 - ws.len() as i64) | b,
            );
            continue;
        }
        // dispatches more often than one draw in eleven: calls that never return end many paths before them
        let kind = if r.chance(6) {
            0
        } else {
            r.below(if plain { 60 } else { 66 })
        };
        match kind {
            // a whole dispatch: compare, guard, base, load, add, br
            0..6 => {
                let (size, load) = r.pick(&[
                    (4u32, 0xb8a0_0800u32),
                    (4, 0xb8a0_0800),
                    (1, 0x3860_0800),
                    (2, 0x7860_0800),
                    (1, 0x38a0_0800),
                    (2, 0x78a0_0800),
                ]);
                let count = 1 + r.below(9) as u32;
                let table = tables as u64 + r.below(0x800) / 4 * 4;
                let (ix, base, e, t) = (
                    a,
                    r.pick(&[8u32, 9, 3]),
                    r.pick(&[10u32, 1, 2]),
                    r.pick(&[18u32, 18, 9, 11]),
                );
                let at = |k: u64| TEXT as u64 + 4 * (i + k);
                ws.push(0x7100_001f | (count - 1) << 10 | ix << 5); // cmp wI, #count - 1
                let w = if r.chance(90) {
                    0x5400_0008
                } else {
                    0x5400_000c
                };
                ws.push(w | imm19(to(&mut r, i + 1))); // b.hi
                let mut pc = 2;
                if stack > 0 && r.chance(50) {
                    let k = r.below(8) as u32;
                    let wide = (r.below(2) as u32) << 30;
                    ws.push(0xb900_03e0 | wide | k << 11 | ix); // str wI, [sp, #..]
                    ws.push(
                        0x9400_0000
                            | ((((r.pick(&callees) - at(pc + 1) as i64) >> 2) as u32) & 0x3ff_ffff),
                    );
                    ws.push(0xb940_03e0 | wide | k << 11 | ix); // ldr wI, [sp, #..]
                    pc += 3;
                }
                // the table's address: adrp + add, or adr
                if r.chance(50) {
                    let page = (table >> 12) as i64 - (at(pc) >> 12) as i64;
                    ws.push(0x9000_0000 | ((page as u32) & 3) << 29 | imm19(page >> 2) | base);
                    ws.push(0x9100_0000 | ((table & 0xfff) as u32) << 10 | base << 5 | base);
                    pc += 2;
                } else {
                    let o = table as i64 - at(pc) as i64;
                    ws.push(0x1000_0000 | ((o as u32) & 3) << 29 | imm19(o >> 2) | base);
                    pc += 1;
                }
                let option = r.pick(&[2u32, 2, 3, 6]);
                let scaled = ((size > 1) as u32) << 12;
                ws.push(load | ix << 16 | option << 13 | scaled | base << 5 | e);
                pc += 1;
                // the targets' base: the table's own, or an adr of code
                let shift = if size == 4 { 0 } else { 2 };
                let mut from = (table, base);
                let first = r.below(n);
                if size < 4 || r.chance(30) {
                    let c = first as i64 - (i + pc) as i64;
                    ws.push(0x1000_0000 | imm19(c) | 12);
                    from = ((at(pc) as i64 + 4 * c) as u64, 12);
                }
                ws.push(0x8b00_0000 | e << 16 | shift << 10 | from.1 << 5 | t);
                ws.push(0xd61f_0000 | t << 5);
                // its entries: instructions of the function, one of them sometimes not
                for k in 0..count as usize + 2 {
                    let target = (TEXT as i64 + 4 * r.below(n) as i64) - from.0 as i64;
                    let o = table as usize + size as usize * k;
                    match size {
                        4 => img[o..o + 4].copy_from_slice(&(target as i32).to_le_bytes()),
                        1 => img[o] = r.below((n - first).min(200)) as u8,
                        _ => {
                            let e = r.below(n - first) as u16;
                            img[o..o + 2].copy_from_slice(&e.to_le_bytes())
                        }
                    }
                }
            }
            6..9 => ws.push(sf | 0x7100_001f | small << 10 | a << 5), // cmp
            9 => ws.push(sf | 0x3100_001f | small << 10 | a << 5),    // cmn
            10 => ws
                .push(0x7200_001f | (r.below(6) as u32) << 10 | (r.below(4) as u32) << 16 | a << 5), // tst w
            11 => ws.push(
                0xf240_001f | (r.below(63) as u32) << 10 | (r.below(64) as u32) << 16 | a << 5,
            ), // tst x
            12 => ws.push(sf | r.pick(&[0x7100_0000u32, 0x3100_0000]) | small << 10 | a << 5 | d), // subs / adds
            13 => ws.push(0x7200_0000 | (r.below(6) as u32) << 10 | a << 5 | d), // ands
            14..19 => {
                let t = to(&mut r, i);
                ws.push(0x5400_0000 | imm19(t) | cond)
            }
            19..21 => {
                let t = to(&mut r, i);
                ws.push(sf | 0x3400_0000 | (r.below(2) as u32) << 24 | imm19(t) | a)
            }
            21..23 => {
                let t = to(&mut r, i).clamp(-8000, 8000);
                let bit = if r.chance(20) {
                    r.pick(&[31u32, 63])
                } else {
                    r.below(14) as u32
                };
                ws.push(
                    0x3600_0000
                        | (bit >> 5) << 31
                        | (r.below(2) as u32) << 24
                        | (bit & 31) << 19
                        | ((t as u32) & 0x3fff) << 5
                        | a,
                )
            }
            23..25 => {
                let t = to(&mut r, i);
                ws.push(0x1400_0000 | (t as u32) & 0x3ff_ffff)
            }
            25 => ws.push(r.pick(&[0xd65f_03c0u32, 0xd420_0000, 0xd65f_03c0])),
            26..30 => ws.push(sf | 0x5280_0000 | small << 5 | d), // mov #imm
            30 => ws.push(sf | 0x1280_0000 | small << 5 | d),     // mov #~imm
            31..35 => ws.push(sf | 0x2a00_03e0 | r.pick(&[a, a, a, 31]) << 16 | d), // mov reg
            35 => ws.push(sf | 0x2a20_03e0 | a << 16 | d),        // mvn
            36..39 => ws.push(
                sf | r.pick(&[0x1100_0000u32, 0x5100_0000])
                    | (r.below(12) as u32 / 11) << 22
                    | small << 10
                    | a << 5
                    | d,
            ), // add / sub
            39..41 => ws.push(0x1200_0000 | (r.below(9) as u32) << 10 | a << 5 | d), // and w, #low mask
            41 => ws.push(
                0x9240_0000 | (r.below(63) as u32) << 10 | (r.below(64) as u32) << 16 | a << 5 | d,
            ), // and x
            42 => ws.push(r.pick(&[0x5300_1c00u32, 0x5300_3c00]) | a << 5 | d),      // uxtb / uxth
            43..45 => {
                let lsb = r.below(16) as u32;
                ws.push(
                    0x5300_0000
                        | lsb << 16
                        | r.pick(&[31, lsb, (lsb + 3).min(31)]) << 10
                        | a << 5
                        | d,
                ) // ubfx / lsr
            }
            45 => ws.push(0xd340_0000 | (r.below(60) as u32) << 16 | 63 << 10 | a << 5 | d), // lsr x
            46 => ws.push(0x9340_7c00 | a << 5 | d),                                         // sxtw
            47 => ws.push(sf | r.pick(&[0x1a9f_07e0u32, 0x5a9f_03e0]) | (cond & 13) << 12 | d), // cset / csetm
            48 => ws.push(sf | 0x1a80_0400 | b << 16 | (cond & 13) << 12 | a << 5 | d), // csinc
            49..51 => ws.push(sf | 0x1a80_0000 | b << 16 | (cond & 13) << 12 | a << 5 | d), // csel
            51..53 => {
                let load = r.pick(&[
                    0x3860_0800u32,
                    0x7860_0800,
                    0xb8a0_0800,
                    0x38a0_0800,
                    0x78e0_0800,
                ]);
                ws.push(
                    load | b << 16
                        | r.pick(&[2u32, 3, 6, 7]) << 13
                        | (r.below(2) as u32) << 12
                        | a << 5
                        | d,
                )
            }
            53 => ws.push(0x8b00_0000 | b << 16 | r.pick(&[0u32, 0, 2]) << 10 | a << 5 | d), // add x, x, x
            54 => {
                let c = r.below(n) as i64 - i as i64;
                ws.push(0x1000_0000 | imm19(c) | d) // adr
            }
            55 => ws.push(0xd61f_0000 | r.pick(&[a, 18]) << 5), // br
            56 => ws.push(
                r.pick(&[
                    0xf940_0000u32,
                    0xa940_0000,
                    0xa8c1_0000,
                    0xf900_0000,
                    0x9b00_7c00,
                ]) | a << 5
                    | d
                    | (b & 7) << 10,
            ),
            57 => ws.push(
                sf | r.pick(&[0x7a40_0800u32, 0x3a40_0800])
                    | (small & 31) << 16
                    | cond << 12
                    | a << 5
                    | (b & 15),
            ), // ccmp / ccmn
            58 => {
                // padding, and what no edge reaches after it
                ws.push(r.pick(&[0xd65f_03c0u32, 0x1400_0000 | (n as u32 / 2)]));
                for _ in 0..r.below(4) {
                    ws.push(r.pick(&[0, 0, 0xd503_201f, 0xffff_ffff]));
                }
            }
            59 => ws.push(if r.chance(6) {
                r.next() as u32
            } else {
                0xd503_201f
            }),
            60..64 => {
                let t = to(&mut r, i);
                ws.push(0x9400_0000 | (t as u32) & 0x3ff_ffff) // bl
            }
            64 => ws.push(0xd63f_0000 | a << 5),
            _ => ws.push(0xd400_0001), // svc
        }
    }
    ws.truncate(n as usize);
    for (i, w) in ws.iter().enumerate() {
        img[TEXT + 4 * i..TEXT + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    let place = |r: &mut Rng| (TEXT as u64 + 4 * r.below(n)) as i64;
    let set = |r: &mut Rng, most: u64| {
        let k = r.below(most + 1);
        PySet::from_iter_ordered((0..k).map(|_| place(r) as u64).collect::<Vec<_>>())
    };
    let entries = set(&mut r, 3);
    let outside = if r.chance(30) {
        set(&mut r, 2)
    } else {
        PySet::new()
    };
    let mut landing: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
    if r.chance(25) {
        for _ in 0..1 + r.below(3) {
            let a = place(&mut r);
            let e = landing.entry(place(&mut r)).or_default();
            e.push((a, a + 4 * r.below(n) as i64));
        }
    }
    Made {
        img,
        code,
        end: TEXT + 4 * n as usize,
        entries,
        outside,
        landing: landing.into_iter().collect(),
        unwound: r.chance(40),
    }
}

/// One instruction of a function that works on its stack
fn stack_word(r: &mut Rng, ws: &mut Vec<u32>, a: u32, b: u32, d: u32, cond: u32) {
    let k = r.below(10) as u32;
    let wide = (r.below(2) as u32) << 30;
    let x29 = |r: &mut Rng, v: u32| if r.chance(20) { 29 } else { v };
    let word = match r.below(24) {
        0 => 0xd100_03ff | r.pick(&[16u32, 32, 96]) << 10, // sub sp, sp, #
        1 => 0x9100_03ff | r.pick(&[16u32, 32, 96]) << 10, // add sp, sp, #
        2 => 0x9100_03e0 | (8 * k) << 10 | x29(r, d),      // add xD, sp, #
        3 => r.pick(&[
            0x9100_03fdu32,
            0x9100_03bf,
            0x9100_001f | a << 5,
            0x9100_03e0 | d,
        ]), // mov x29, sp ...
        4 | 5 => 0xb900_03e0 | wide | k << 11 | x29(r, a), // str [sp]
        6 | 7 => 0xb940_03e0 | wide | k << 11 | x29(r, d), // ldr [sp]
        8 => r.pick(&[0xa900_03e0u32, 0x2900_03e0]) | k << 15 | b << 10 | a, // stp [sp]
        9 => r.pick(&[0xa940_03e0u32, 0x2940_03e0]) | k << 15 | b << 10 | d, // ldp [sp]
        10 => 0xa980_03e0 | (0x80 - 1 - r.below(4) as u32) << 15 | b << 10 | a, // stp [sp, #-]!
        11 => 0xa8c0_03e0 | (1 + r.below(4) as u32) << 15 | b << 10 | d, // ldp [sp], #
        12 => r.pick(&[
            0xf81f_0fe0u32 | a,
            0xf841_07e0 | d,
            0xf900_03ff,
            0xb900_03ff,
        ]), // str! / ldr post / zr
        13 => 0x9100_0000 | (8 * k) << 10 | x29(r, a) << 5 | d, // add xD, xA, #
        14 => r.pick(&[0xf900_0000u32, 0xb900_0000]) | k << 10 | x29(r, b) << 5 | a, // str [xB]
        15 => r.pick(&[0xf940_0000u32, 0xb940_0000]) | k << 10 | x29(r, b) << 5 | d, // ldr [xB]
        16 => 0xaa00_03e0 | x29(r, a) << 16 | x29(r, d),   // mov xD, xA
        17 => 0xf100_001f | x29(r, a) << 5,                // cmp xA, #0
        18 => 0xf100_0000 | (8 * k) << 10 | x29(r, a) << 5 | d, // subs xD, xA, #
        19 => {
            r.pick(&[
                0x3900_03e0u32 | a,
                0x3940_03e0 | d,
                0x7900_03e0 | a,
                0x7940_03e0 | d,
            ]) | k << 10
        } // strb/ldrb/strh/ldrh [sp]
        20 => 0x7a40_0800 | (k & 7) << 16 | cond << 12 | a << 5 | b, // ccmp w
        21 => r.pick(&[
            0xcb20_63ffu32 | a << 16,
            0xf860_6be0 | b << 16 | d,
            0xf820_6be0 | b << 16 | a,
        ]), // sub sp, xM / ldr, str [sp, xM]
        22 => 0x3940_0000 | k << 10 | a << 5 | d,          // ldrb wD, [xA, #]
        _ => r.pick(&[
            0x9100_83e1u32,
            0xaa01_03e0,
            0xf900_0fe1,
            0xd400_0001,
            0xd503_233f,
            0xa9bf_03e0,
        ]),
    };
    ws.push(word);
}

type Ends = Result<(Found, Failed), String>;

/// The witness' answer for `insl`, with the module's cache
fn old_way(callees: &mut witness::Callees, insl: &[Ins], m: &Made, limit: u64) -> Ends {
    witness::solve(
        insl, &m.img, &m.code, &m.entries, &m.outside, &m.landing, m.unwound, limit, callees,
    )
    .map(|s| (s.found, s.failed))
}

/// The fast answer: solved ahead, then committed, as `solve` does
fn new_way(callees: &mut Callees, insl: &[Ins], m: &Made, limit: u64) -> Ends {
    let ahead = run_solve(
        callees, None, insl, &m.img, &m.entries, &m.outside, &m.landing, m.unwound, limit,
    );
    match callees.commit(&m.img, ahead) {
        Some(r) => r,
        None => callees.solve_in_order_within(
            insl, &m.img, &m.entries, &m.outside, &m.landing, m.unwound, limit,
        ),
    }
    .map(|s| (s.found, s.failed))
}

/// Whether both kept the same answers about the module's callees
fn same_cache(new: &Callees, old: &witness::Callees) -> bool {
    new.noret.len() == old.noret.len() && new.noret.iter().all(|(t, v)| old.noret.get(t) == Some(v))
}

#[derive(Default, Debug)]
struct Seen {
    cases: usize,
    found: usize,
    failed: usize,
    no_fixpoint: usize,
}

/// Words of the text changed at random: a bit, or a register field that becomes one `made` never names (29, 30, 31). What comes out is any instruction near those the analysis reads,
/// with operands no compiler writes, or none at all
fn spoil(m: &mut Made, seed: u64) {
    let mut r = Rng::new(seed ^ 0x5bd1_e995);
    let share = 1 + r.below(12);
    for w in m.img[TEXT..m.end].as_chunks_mut::<4>().0 {
        if !r.chance(share) {
            continue;
        }
        let v = u32::from_le_bytes(*w);
        let at = r.pick(&[0u32, 5, 16]);
        let v = if r.chance(50) {
            v ^ 1 << r.below(32)
        } else {
            v & !(31 << at) | r.pick(&[29u32, 30, 31, 31]) << at
        };
        *w = v.to_le_bytes();
    }
}

/// `count` made-up functions from `seed` on, each under a limit of `limit(seed)` steps; `spoiled`: with some words changed at random
fn compare(seeds: std::ops::Range<u64>, limit: impl Fn(u64) -> u64 + Sync, spoiled: bool) -> Seen {
    let one = |seed: u64| {
        let words = 4 + Rng::new(!seed).below(if seed.is_multiple_of(16) { 700 } else { 120 });
        let mut m = made(seed, words);
        if spoiled {
            spoil(&mut m, seed);
        }
        let insl = crate::scan::disasm_fn(&m.img, TEXT as i64, m.end as i64);
        let (mut new_cache, mut old_cache) =
            (Callees::new(m.code.clone()), witness::Callees::default());
        let new = new_way(&mut new_cache, &insl, &m, limit(seed));
        let old = old_way(&mut old_cache, &insl, &m, limit(seed));
        assert_eq!(new, old, "seed {seed}, {words} words");
        assert!(
            same_cache(&new_cache, &old_cache),
            "seed {seed}: the caches differ"
        );
        old
    };
    let mut s = Seen::default();
    for r in seeds.into_par_iter().map(one).collect::<Vec<_>>() {
        s.cases += 1;
        // no made-up function stops with the Python's TypeError: the roots it needs side by side never are
        let (found, failed) = r.unwrap();
        s.found += found.len();
        s.failed += failed.len();
        s.no_fixpoint += failed.first().is_some_and(|f| f.1 == "no fixpoint") as usize;
    }
    eprintln!("{s:?}");
    s
}

/// Random code: the tables, the reasons and their order are the witness's. `IBR_SOLVER_CASES=<n>` runs n of them
#[test]
fn made_up_functions_are_solved_as_the_witness_solves_them() {
    let s = compare(0..cases(), |_| STEPS, false);
    // the cases are worth something only if they reach both kinds of answer
    assert!(s.found > s.cases / 4 && s.failed > s.cases / 4, "{s:?}");
}

/// The same with words no compiler writes: the zero register and x30 as operands, shifts, extenders and conditions the analysis does not read, instructions it does not know
#[test]
fn spoiled_functions_are_solved_as_the_witness_solves_them() {
    let s = compare(1 << 33..(1 << 33) + cases(), |_| STEPS, true);
    assert!(s.found > s.cases / 16 && s.failed > s.cases / 4, "{s:?}");
}

/// The steps of the parts are added up as the single stack of the witness counts them: the same functions give up, and the
/// others do not
#[test]
fn a_function_gives_up_at_the_step_the_witness_does() {
    let s = compare(
        1 << 32..(1 << 32) + cases(),
        |seed| 1 + Rng::new(seed).below(400),
        false,
    );
    assert!(
        s.no_fixpoint > s.cases / 10 && s.no_fixpoint < s.cases,
        "{s:?}"
    );
}

/// The functions of one module are all solved ahead, then taken in their order, as `scan` does: what the witness asks of
/// its cache and in which order is what the answers must come out of
#[test]
fn functions_solved_ahead_take_their_answers_in_the_pythons_order() {
    let (mut again, mut taken) = (0, 0);
    for seed in 0..cases() / 5 {
        let mut r = Rng::new(seed ^ 0x1234_5678);
        // several made-up functions over one image: the same words, read from different places
        let mut m = made(seed | 1 << 40, 200 + r.below(300));
        if seed % 2 == 0 {
            spoil(&mut m, seed);
        }
        let insl = crate::scan::disasm_fn(&m.img, TEXT as i64, m.end as i64);
        let mut cuts: Vec<usize> = (0..4)
            .map(|_| r.below(insl.len().max(1) as u64) as usize)
            .collect();
        cuts.push(0);
        cuts.push(insl.len());
        cuts.sort_unstable();
        cuts.dedup();
        let functions: Vec<&[Ins]> = cuts.windows(2).map(|w| &insl[w[0]..w[1]]).collect();
        let (mut new, mut old) = (Callees::new(m.code.clone()), witness::Callees::default());
        let ahead: Vec<Pending> = functions
            .iter()
            .map(|f| {
                solve_ahead(
                    &new, f, &m.img, &m.entries, &m.outside, &m.landing, m.unwound,
                )
            })
            .collect();
        for (f, ahead) in functions.iter().zip(ahead) {
            let answer = match new.commit(&m.img, ahead) {
                Some(a) => {
                    taken += 1;
                    a
                }
                None => {
                    again += 1;
                    new.solve_in_order(f, &m.img, &m.entries, &m.outside, &m.landing, m.unwound)
                }
            };
            let want = old_way(&mut old, f, &m, STEPS);
            assert_eq!(answer.map(|s| (s.found, s.failed)), want, "seed {seed}");
            assert!(same_cache(&new, &old), "seed {seed}: the caches differ");
        }
    }
    eprintln!("{taken} taken as solved ahead, {again} solved again");
    assert!(taken > 0 && again > 0, "{taken} taken, {again} again");
}

/// A callee that only counts as never returning once another was asked about: the second function's answer is the one
/// the module's cache gives at its turn, not the one of an empty cache
#[test]
fn a_callee_asked_about_before_changes_the_next_function() {
    let mut img = vec![0u8; 0x3000];
    let entries = callees_of(&mut img, 0x3000);
    // the seventh link of the chain that never returns (0x14 callees before it, see `callees_of`)
    let chain: Vec<i64> = entries[13..20].to_vec();
    let word =
        |img: &mut Vec<u8>, at: usize, w: u32| img[at..at + 4].copy_from_slice(&w.to_le_bytes());
    let bl = |from: usize, to: i64| 0x9400_0000 | (((to - from as i64) >> 2) as u32 & 0x3ff_ffff);
    // one function calls the third link, the other the sixth; each then returns
    word(&mut img, 0x2000, bl(0x2000, chain[2]));
    word(&mut img, 0x2004, 0xd65f_03c0);
    word(&mut img, 0x2008, bl(0x2008, chain[5]));
    word(&mut img, 0x200c, 0xd65f_03c0);
    let code = vec![(0x2000, 0x2010), (0x3000, img.len() as i64)];
    let (a, b) = (
        crate::scan::disasm_fn(&img, 0x2000, 0x2008),
        crate::scan::disasm_fn(&img, 0x2008, 0x2010),
    );
    let none = PySet::new();
    let ask = |callees: &mut Callees, f: &[Ins]| {
        solve(callees, f, &img, &none, &none, &[], true).unwrap();
    };
    let mut alone = Callees::new(code.clone());
    ask(&mut alone, &b);
    let mut after = Callees::new(code);
    ask(&mut after, &a);
    ask(&mut after, &b);
    assert_eq!(HashMap::get(&alone.noret, &chain[5]), Some(&false));
    assert_eq!(HashMap::get(&after.noret, &chain[5]), Some(&true));
}

thread_local! {
    /// The parts run by the solves of this thread
    pub(super) static RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A made-up function at 0, what it calls at 0x200, its table of offsets at 0x400. Its words are followed by four `ret`,
/// the table's targets; `b.hi` and its like may name the fifth place, `words.len() + 4`, also a `ret`.
fn dispatch(words: &[u32], callee: &[u32]) -> (Option<Vec<i64>>, Option<String>) {
    let mut img = vec![0u8; 0x600];
    let put =
        |img: &mut Vec<u8>, at: usize, w: u32| img[at..at + 4].copy_from_slice(&w.to_le_bytes());
    for (i, &w) in words.iter().chain(&[0xd65f_03c0; 5]).enumerate() {
        put(&mut img, 4 * i, w);
    }
    for (i, &w) in callee.iter().enumerate() {
        put(&mut img, 0x200 + 4 * i, w);
    }
    for i in 0..4 {
        put(
            &mut img,
            0x400 + 4 * i,
            (4 * (words.len() + i) as i32 - 0x400) as u32,
        );
    }
    // then a word that is no entry of the table
    put(&mut img, 0x410, 0x1000);
    let insl = crate::scan::disasm_fn(&img, 0, 4 * (words.len() + 5) as i64);
    let br = 4 * words.iter().position(|&w| w == 0xd61f_0240).unwrap() as i64;
    let none = PySet::new();
    let mut callees = Callees::new(vec![(0, 0x300)]);
    let s = solve(&mut callees, &insl, &img, &none, &none, &[], true).unwrap();
    (s.targets(br).cloned(), s.why(br).map(str::to_string))
}

/// `b.cond` from word `at` to word `to`
fn b_cond(cond: u32, at: usize, to: usize) -> u32 {
    0x5400_0000 | (((to as i64 - at as i64) as u32) & 0x7ffff) << 5 | cond
}

/// `adr x9, table; ldrsw x10, [x9, w<index>, uxtw #2]; add x18, x9, x10; br x18`, the `adr` at word `at`
fn table_of(at: usize, index: u32) -> [u32; 4] {
    let off = 0x400 - 4 * at as u32;
    [
        0x1000_0009 | (off & 3) << 29 | (off >> 2) << 5,
        0xb8a0_5920 | index << 16 | 10,
        0x8b0a_0132,
        0xd61f_0240,
    ]
}

/// One path gives the index 4, whose word is no target, the other an address under the image: the second try reads the entries from the lowest index on, and there is none
/// before the image. Refused, not read
#[test]
fn an_index_under_0_is_refused_not_read() {
    // cbz x1, word 3; mov x8, #4; b word 4; adr x8, #-2052
    let mut w = vec![0xb400_0061, 0xd280_0088, 0x1400_0002, 0x10ff_bfe8];
    let mut table = table_of(4, 8);
    table[1] = 0xb8a8_792a; // ldrsw x10, [x9, x8, lsl #2]
    w.extend(table);
    let (targets, why) = dispatch(&w, &[]);
    assert_eq!(targets, None);
    assert_eq!(
        why.as_deref(),
        Some("a target is not an instruction of the function")
    );
}

/// `bl 0x200` at word `at`
fn call(at: usize) -> u32 {
    0x9400_0000 | (0x200 - 4 * at as u32) >> 2
}

/// The forms the older prover refused, one a proof it lacked, and beside each what must still be refused
#[test]
fn an_index_is_followed_through_the_stack_the_flags_and_the_callees() {
    const HI: u32 = 8;
    const LS: u32 = 9;
    let targets = |words: &[u32]| {
        (0..4)
            .map(|i| 4 * (words.len() + i) as i64)
            .collect::<Vec<_>>()
    };
    let refused = |r: (Option<Vec<i64>>, Option<String>)| {
        assert_eq!(r.0, None);
        assert!(
            r.1.as_deref()
                .is_some_and(|w| w.starts_with("the index reaches ")),
            "{r:?}"
        );
    };

    // the index waits in a stack slot across a call: sub sp; ldr w8, [x0]; cmp w8, #3; b.hi; str x8, [sp, #32]; bl;
    // ldr x8, [sp, #32]
    let spilled = |arg: u32| {
        let mut w = vec![0xd101_03ff, 0xb940_0008, 0x7100_0d1f, 0, 0xf900_13e8, arg];
        w.extend([call(6), 0xf940_13e8]);
        w.extend(table_of(8, 8));
        w[3] = b_cond(HI, 3, w.len() + 4);
        w
    };
    let w = spilled(0xd503_201f);
    assert_eq!(dispatch(&w, &[0xd65f_03c0]).0, Some(targets(&w)));
    // not when the callee is given the slot's address (add x0, sp, #32) and writes there (str x1, [x0]) or keeps it
    // (str x0, [x1])
    let w = spilled(0x9100_83e0);
    refused(dispatch(&w, &[0xf900_0001, 0xd65f_03c0]));
    refused(dispatch(&w, &[0xf900_0020, 0xd65f_03c0]));
    // and yes when it only reads there (ldr x1, [x0])
    assert_eq!(
        dispatch(&w, &[0xf940_0001, 0xd65f_03c0]).0,
        Some(targets(&w))
    );

    // a guard on 16 bits of a value, the index masked the same way later: ldr x8, [x0]; and w9, w8, #0xffff;
    // cmp w9, #3; b.hi; and x11, x8, #0xffff
    let masked = |guarded: u32| {
        let mut w = vec![0xf940_0008, 0x1200_3d09, 0x7100_0d3f, 0, guarded];
        w.extend(table_of(5, 11));
        w[3] = b_cond(HI, 3, w.len() + 4);
        w
    };
    let w = masked(0x9240_3d0b);
    assert_eq!(dispatch(&w, &[]).0, Some(targets(&w)));
    // not an index of 17 bits
    refused(dispatch(&masked(0x9240_410b), &[]));

    // a compare that may be skipped: ldr w8, [x0]; cmp w0, #0; ccmp w8, #3, #nzcv, ne; b.hi
    let conditional = |nzcv: u32| {
        let mut w = vec![0xb940_0008, 0x7100_001f, 0x7a43_1900 | nzcv, 0];
        w.extend(table_of(4, 8));
        w[3] = b_cond(HI, 3, w.len() + 4);
        w
    };
    // skipped, the flags read "higher": the branch leaves, so past it the compare was made
    let w = conditional(2);
    assert_eq!(dispatch(&w, &[]).0, Some(targets(&w)));
    // skipped, they read "lower or same": the table is reached with any index
    refused(dispatch(&conditional(0), &[]));

    // a byte load holds a byte: ldrb w8, [x0]; lsr w8, w8, #6
    let mut w = vec![0x3940_0008, 0x5306_7d08];
    w.extend(table_of(2, 8));
    assert_eq!(dispatch(&w, &[]).0, Some(targets(&w)));

    // what falls through a call that never returns is not a path: ldr w19, [x0]; cmp w19, #3; b.ls; bl
    let mut w = vec![0xb940_0013, 0x7100_0e7f, b_cond(LS, 2, 4), call(3)];
    w.extend(table_of(4, 19));
    assert_eq!(dispatch(&w, &[0x1400_0000]).0, Some(targets(&w)));
    // it is when the callee returns
    refused(dispatch(&w, &[0xd65f_03c0]));
}

/// A table found in one function of a big range does not have the others analysed again
#[test]
fn a_part_whose_control_flow_did_not_change_is_not_run_again() {
    let mut ws: Vec<u32> = Vec::new();
    let functions = 300;
    for f in 0..functions {
        if f == 100 {
            // cmp w0, #3; b.hi; adr x9, table; ldrsw x10, [x9, w0, uxtw #2]; add x18, x9, x10; br x18; the table; ret x 4
            ws.extend([
                0x7100_0c1f,
                0x5400_0128,
                0x1000_0089,
                0xb8a0_592a,
                0x8b0a_0132,
                0xd61f_0240,
            ]);
            ws.extend([
                16,
                20,
                24,
                28,
                0xd65f_03c0,
                0xd65f_03c0,
                0xd65f_03c0,
                0xd65f_03c0,
            ]);
        } else {
            // a loop and its return
            ws.extend([0x5280_0140, 0x5100_0400, 0x35ff_ffe0, 0xd65f_03c0]);
        }
        ws.push(0); // the padding a start without unwind entries is known by
    }
    let img: Vec<u8> = ws.iter().flat_map(|w| w.to_le_bytes()).collect();
    let insl = crate::scan::disasm_fn(&img, 0, img.len() as i64);
    let none = PySet::new();
    RUNS.set(0);
    let mut callees = Callees::new(vec![(0, img.len() as i64)]);
    let s = solve(&mut callees, &insl, &img, &none, &none, &[], false).unwrap();
    assert_eq!(s.found.len(), 1);
    assert_eq!(s.found[0].1.len(), 4);
    // both readings run each function once, and the one with the table once more when it is found; the witness runs the
    // whole range again each time a start or a table is found
    assert_eq!(RUNS.get(), 2 * functions + 1);
}

fn cases() -> u64 {
    std::env::var("IBR_SOLVER_CASES").map_or(500, |n| n.parse().unwrap())
}

/// Every function and piece of real modules, whatever the rewriter would ask about them: `IBR_SOLVER_MODULES=<file>:<file>`,
/// `IBR_SOLVER_MAX=<instructions>` leaves the longer ones to the comparison of whole rewrites (the witness is slow),
/// `IBR_SOLVER_OUT=<folder>` writes what was proved, to compare with the Python
#[test]
#[ignore = "needs a game's modules"]
fn real_functions_are_solved_as_the_witness_solves_them() {
    let max = std::env::var("IBR_SOLVER_MAX").map_or(1 << 16, |n| n.parse::<i64>().unwrap());
    for path in std::env::var("IBR_SOLVER_MODULES").unwrap().split(':') {
        let module = ibuilder_nso::read(std::path::Path::new(path)).unwrap();
        let (img, text) = (&module.image, module.text_end() as i64);
        let mut starts: Vec<i64> = crate::fde::fde_table(img)
            .unwrap()
            .into_iter()
            .map(|(a, _)| a)
            .filter(|a| *a < text)
            .collect();
        starts.extend([0x100, text]);
        starts.sort_unstable();
        starts.dedup();
        let mut ranges: Vec<(i64, i64, bool)> = Vec::new();
        for w in starts.windows(2) {
            if w[1] - w[0] > crate::scan::BIG_FN {
                let (pieces, _) = crate::scan::pieces(img, w[0], w[1]);
                ranges.extend(pieces.into_iter().map(|(a, b)| (a, b, false)));
            } else {
                ranges.push((w[0], w[1], true));
            }
        }
        let funcs: Vec<(i64, i64)> = ranges.iter().map(|r| (r.0, r.1)).collect();
        // only a function with a br has something to solve
        let want: Vec<usize> = (0..ranges.len())
            .filter(|&i| {
                let (a, b, _) = ranges[i];
                b - a <= 4 * max
                    && img[a as usize..b as usize]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|w| u32::from_le_bytes(*w) & 0xffff_fc1f == 0xd61f_0000)
            })
            .collect();
        let pads = crate::fde::landing_pads(img).unwrap();
        let mut code = Vec::new();
        let mut prev = 0i64;
        for (s, e) in crate::fde::data_blocks(img, text).unwrap() {
            code.push((prev, s));
            prev = e;
        }
        code.push((prev, text));
        let entries = crate::scan::branch_entries(img, &code, &funcs, &want);
        // the two caches, each asked in the order of the functions, as a rewrite asks
        let (mut new_cache, mut old_cache) =
            (Callees::new(code.clone()), witness::Callees::default());
        let mut clocks = [0f64; 2];
        let mut out = String::new();
        let seen: Vec<(usize, usize)> = want
            .iter()
            .map(|&i| {
                let (a, b, unwound) = ranges[i];
                let insl = crate::scan::disasm_fn(img, a, b);
                let mut landing: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
                for &(pad, r) in pads.iter().filter(|p| a <= p.0 && p.0 < b) {
                    landing.entry(pad).or_default().push(r);
                }
                let landing: Vec<_> = landing.into_iter().collect();
                let none = PySet::new();
                let t = std::time::Instant::now();
                let new = solve(
                    &mut new_cache,
                    &insl,
                    img,
                    &entries[&i],
                    &none,
                    &landing,
                    unwound,
                );
                let t1 = t.elapsed().as_secs_f64();
                let old = witness::solve(
                    &insl,
                    img,
                    &code,
                    &entries[&i],
                    &none,
                    &landing,
                    unwound,
                    STEPS,
                    &mut old_cache,
                );
                let t2 = t.elapsed().as_secs_f64() - t1;
                (clocks[0], clocks[1]) = (clocks[0] + t1, clocks[1] + t2);
                let (new, old) = (new.unwrap(), old.unwrap());
                assert_eq!(new.found, old.found, "{path} {a:#x}..{b:#x}");
                assert_eq!(new.failed, old.failed, "{path} {a:#x}..{b:#x}");
                use std::fmt::Write;
                let mut found = new.found.clone();
                found.sort();
                for (at, ts) in found {
                    let ts: Vec<String> = ts.iter().map(|t| format!("{t:x}")).collect();
                    writeln!(out, "{a:x} {at:x} ok {}", ts.join(",")).unwrap();
                }
                let mut failed = new.failed.clone();
                failed.sort();
                for (at, why) in failed {
                    writeln!(out, "{a:x} {at:x} no {why}").unwrap();
                }
                (new.found.len(), new.failed.len())
            })
            .collect();
        assert!(
            same_cache(&new_cache, &old_cache),
            "{path}: the caches differ"
        );
        if let Ok(dir) = std::env::var("IBR_SOLVER_OUT") {
            let name = std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap();
            std::fs::write(format!("{dir}/{name}.rust.txt"), out).unwrap();
        }
        let c = clocks;
        println!(
            "{path}: {} functions, {} tables found, {} not; {:.2} s against {:.2}",
            seen.len(),
            seen.iter().map(|s| s.0).sum::<usize>(),
            seen.iter().map(|s| s.1).sum::<usize>(),
            c[0],
            c[1]
        );
    }
}

#[derive(Debug, Clone)]
enum Lit {
    S(String),
    N(i128),
    T(Vec<Lit>),
}

/// A Python literal of nested tuples, strings and ints (`repr` of a root)
fn parse(s: &[u8], i: &mut usize) -> Lit {
    while s[*i] == b' ' {
        *i += 1;
    }
    match s[*i] {
        b'(' => {
            *i += 1;
            let mut v = Vec::new();
            loop {
                while s[*i] == b' ' || s[*i] == b',' {
                    *i += 1;
                }
                if s[*i] == b')' {
                    *i += 1;
                    return Lit::T(v);
                }
                v.push(parse(s, i));
            }
        }
        b'\'' => {
            let j = *i + 1 + s[*i + 1..].iter().position(|&c| c == b'\'').unwrap();
            let t = String::from_utf8(s[*i + 1..j].to_vec()).unwrap();
            *i = j + 1;
            Lit::S(t)
        }
        _ => {
            let j = *i
                + s[*i..]
                    .iter()
                    .position(|&c| c == b',' || c == b')')
                    .unwrap();
            let n = std::str::from_utf8(&s[*i..j]).unwrap().trim();
            *i = j;
            Lit::N(n.parse().unwrap())
        }
    }
}

fn num(l: &Lit) -> i128 {
    match l {
        Lit::N(n) => *n,
        _ => panic!("{l:?}"),
    }
}

fn op(l: &Lit) -> Op {
    let Lit::T(v) = l else { panic!() };
    let Lit::S(k) = &v[0] else { panic!() };
    match k.as_str() {
        "w" => Op::W,
        "and" => Op::And(num(&v[1])),
        "not" => Op::Not(num(&v[1]) as u32),
        _ => Op::Add(num(&v[1]), num(&v[2]) as u32),
    }
}

fn root(a: &mut Roots, t: &mut Tab, l: &Lit) -> RootId {
    let Lit::T(v) = l else { panic!() };
    let Lit::S(k) = &v[0] else { panic!() };
    let n = |i: usize| num(&v[i]);
    let r = match (k.as_str(), v.len()) {
        ("seed", _) => RootData::Seed(n(1) as i32, n(2) as u8),
        ("z", _) => RootData::Z,
        ("d", _) => RootData::D(n(1) as i32, n(2) as u8, n(3) as u8),
        ("e", _) => RootData::E(n(1) as i32, n(2) as u8, n(3) as u8),
        ("k", _) => RootData::K(n(1) as i32, n(2) as u8),
        ("p", _) => RootData::P(n(1) as i32, n(2) as u8, n(3) as u8),
        ("ps", _) => RootData::Ps(n(1) as i32, n(2) as i64, n(3) as u8),
        ("es", _) => RootData::Es(n(1) as i32, n(2) as u8),
        ("x", 4) => RootData::Xd(root(a, t, &v[1]), n(2) as u8, n(3) as u8),
        ("x", _) => RootData::Xj(n(1) as i32, root(a, t, &v[2]), n(3) as u8, n(4) as u8),
        ("xs", 4) => RootData::Xsd(root(a, t, &v[1]), n(2) as i64, n(3) as u8),
        ("xs", _) => RootData::Xsj(n(1) as i32, root(a, t, &v[2]), n(3) as i64, n(4) as u8),
        _ => {
            let inner = root(a, t, &v[1]);
            let Lit::T(ops) = &v[2] else { panic!() };
            let ops: Vec<Op> = ops.iter().map(op).collect();
            RootData::R(inner, t.chain(&ops), n(3) as u8)
        }
    };
    a.get(r).0
}

/// The replay of CPython's sort raises exactly when the Python's sorted() does, with its message
/// (tests/fixtures/solver/sort_cases.txt, written by tools/sortcases.py with the reference Python 3.14.1)
#[test]
fn the_sort_of_the_constraints_raises_where_the_python_does() {
    let text = include_str!("../../tests/fixtures/solver/sort_cases.txt");
    let (mut n, mut raised) = (0, 0);
    for l in text.lines() {
        let (want, roots) = l.split_once('\t').unwrap();
        let (mut a, mut t) = (Roots::default(), Tab::new());
        let ids: Vec<RootId> = roots
            .split(';')
            .map(|r| root(&mut a, &mut t, &parse(r.as_bytes(), &mut 0)))
            .collect();
        let got = match py_sort_check(&PyOrder(&a, &t), &ids) {
            Ok(()) => "ok".to_string(),
            Err(m) => format!("TypeError: {m}"),
        };
        // past 63 keys CPython merges runs: it raises as the replay does, maybe naming the types the other way round
        if ids.len() < 64 {
            assert_eq!(got, want, "{roots}");
        } else {
            assert_eq!(got == "ok", want == "ok", "{roots}");
        }
        if want != "ok" {
            raised += 1;
            // only the two shapes of one tag can be unordered: the shortcut of State::key_check is sound
            let x = ids.iter().fold(0u8, |m, r| m | a.v[*r as usize].x);
            assert!(unordered(x), "{roots}");
        }
        n += 1;
    }
    assert!(n >= 400 && raised >= 100, "{n} cases, {raised} raise");
}
