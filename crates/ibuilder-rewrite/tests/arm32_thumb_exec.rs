//! Translated 32-bit code that reaches guest memory or leaves by an indirect branch, run on this Mac: what the PC is written with in Thumb state,
//! a table branch and a trap inside an `IT` block, and the PC as the base of an ARM load. `arm32_simd_exec.rs` covers the words that stay in
//! registers.
#![cfg(all(target_arch = "aarch64", target_os = "macos"))]

use std::path::PathBuf;

// void ib_t32_go(ctx, code, window): as ib_a32_go, with x28 on the guest's memory and w17 (where an indirect branch goes) left in r15. The fallback
// trampoline leaves too, and says so in `trapped`.
std::arch::global_asm!(
    ".p2align 4",
    ".globl _ib_t32_go",
    "_ib_t32_go:",
    "stp x29, x30, [sp, #-96]!",
    "stp x19, x20, [sp, #16]",
    "stp x21, x22, [sp, #32]",
    "stp x25, x26, [sp, #48]",
    "stp x27, x28, [sp, #64]",
    "mov x19, x0",
    "mov x16, x1",
    "mov x28, x2",
    "adr x27, 2f",
    "adr x15, 1f",
    "str x15, [x19, #0x160]",
    "str x15, [x19, #0x168]",
    "str x15, [x19, #0x170]",
    "ldr q0, [x19, #0x60]",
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
    "1: mov w15, #1",
    "str w15, [x19, #0x1a0]",
    "2: stp w0, w1, [x19]",
    "stp w2, w3, [x19, #8]",
    "stp w4, w5, [x19, #16]",
    "stp w6, w7, [x19, #24]",
    "stp w8, w9, [x19, #32]",
    "stp w10, w11, [x19, #40]",
    "stp w12, w13, [x19, #48]",
    "stp w14, w17, [x19, #56]",
    "str q0, [x19, #0x60]",
    "ldp x27, x28, [sp, #64]",
    "ldp x25, x26, [sp, #48]",
    "ldp x21, x22, [sp, #32]",
    "ldp x19, x20, [sp, #16]",
    "ldp x29, x30, [sp], #96",
    "ret",
);
unsafe extern "C" {
    fn ib_t32_go(ctx: *mut Ctx, code: *const u8, window: *mut u8);
    fn sys_icache_invalidate(start: *const u8, len: usize);
}

/// The part of the engine's `arm32_ctx_t` the translated code reaches (dm/host/arm32.h), then what this harness adds
#[repr(C, align(16))]
#[derive(Clone)]
struct Ctx {
    r: [u32; 16],
    nzcv: u32,
    q_ge: u32,
    fpscr_nzcv: u32,
    fpscr: u32,
    tls: [u32; 4],
    d: [u64; 32],
    tramp: [u64; 8],
    trapped: u32,
}

/// Where the module's text sits in the guest's addresses
const MOD: u32 = 0x40_0000;
const STACK: u32 = 0x60_0000;
/// The first Thumb instruction of `thumb_module`: its `push {lr}` is at `MOD + 0x10`
const BODY: u32 = MOD + 0x12;
const Z: u32 = 1 << 30;
const C: u32 = 1 << 29;

/// An ARM `blx` to a Thumb function at 0x10, which starts with `push {lr}` and goes on with `halves`
fn thumb_module(halves: &[u16]) -> Vec<u8> {
    let mut text = [0xFA00_0002u32, 0xE12F_FF1E, 0, 0]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect::<Vec<u8>>();
    for h in [0xB500u16].iter().chain(halves) {
        text.extend_from_slice(&h.to_le_bytes());
    }
    text.resize(text.len().next_multiple_of(4), 0);
    text
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_le_bytes()).collect()
}

struct Run {
    code: memmap2::Mmap,
    /// where the Thumb function at 0x10, or else the ARM word at 0, was translated to
    entry: usize,
    window: memmap2::MmapMut,
}

impl Run {
    fn new(case: &str, text: &[u8], thumb: bool) -> Run {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("thumb-exec-{}-{case}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tr, ix) = (dir.join("t.tr"), dir.join("t.idx"));
        ibuilder_rewrite::arm32::translate_raw(text, &tr, &ix).unwrap();
        let (code, idx) = (std::fs::read(&tr).unwrap(), std::fs::read(&ix).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        let word = |o: usize| u32::from_le_bytes(idx[o..o + 4].try_into().unwrap());
        let entry = if thumb {
            let pairs = 16 + text.len() / 4 * 4;
            (pairs..idx.len())
                .step_by(8)
                .find(|&o| word(o) == 0x11)
                .map(|o| word(o + 4) as usize)
                .expect("the Thumb function")
        } else {
            word(16) as usize
        };
        // the 16 KB page in front of the code holds the module's guest base
        let mut map = memmap2::MmapMut::map_anon(0x4000 + code.len()).unwrap();
        map[..4].copy_from_slice(&MOD.to_le_bytes());
        map[0x4000..].copy_from_slice(&code);
        let map = map.make_exec().unwrap();
        // SAFETY: the range is the mapping's
        unsafe { sys_icache_invalidate(map.as_ptr(), map.len()) };
        let mut window = memmap2::MmapMut::map_anon(0x80_0000).unwrap();
        window[MOD as usize..][..text.len()].copy_from_slice(text);
        Run {
            code: map,
            entry,
            window,
        }
    }

    /// From the entry with these registers and flags, until an indirect branch or a trap
    fn go(&mut self, regs: &[(usize, u32)], nzcv: u32) -> Ctx {
        let mut ctx = Ctx {
            r: [0; 16],
            nzcv,
            q_ge: 0,
            fpscr_nzcv: 0,
            fpscr: 0,
            tls: [0; 4],
            d: [0; 32],
            tramp: [0; 8],
            trapped: 0,
        };
        ctx.r[13] = STACK;
        ctx.r[14] = 0x1234_5679;
        for &(i, v) in regs {
            ctx.r[i] = v;
        }
        // SAFETY: the code and its guest window are alive, every guest address of these programs is inside the window, the routine keeps what
        // the ABI asks
        unsafe {
            ib_t32_go(
                &mut ctx,
                self.code.as_ptr().add(0x4000 + self.entry),
                self.window.as_mut_ptr(),
            )
        };
        ctx
    }
}

/// In Thumb state a write of the PC by `add` or `mov` stays in Thumb state (ARM ARM, ALUWritePC: BranchWritePC): the dispatcher must be asked
/// for the Thumb code at that address, bit 0 set.
#[test]
fn a_thumb_add_or_mov_into_the_pc_stays_in_thumb() {
    // add pc, r0; nop; pop {pc}
    let mut run = Run::new("add_pc", &thumb_module(&[0x4487, 0xBF00, 0xBD00]), true);
    // the PC reads as the instruction's address + 4
    assert_eq!(run.go(&[(0, 2)], 0).r[15], (BODY + 4 + 2) | 1);

    // mov pc, r1
    let mut run = Run::new("mov_pc", &thumb_module(&[0x468F]), true);
    assert_eq!(run.go(&[(1, MOD + 0x20)], 0).r[15], MOD + 0x21);
    assert_eq!(run.go(&[(1, MOD + 0x21)], 0).r[15], MOD + 0x21);

    // mov pc, lr: the host's own return address is compared whole by the dispatcher (arm32_entry.S, ARM32_RETURN_SENTINEL)
    let mut run = Run::new("mov_pc_lr", &thumb_module(&[0x46F7]), true);
    assert_eq!(run.go(&[(14, 0x08FF_FFFC)], 0).r[15], 0x08FF_FFFC);

    // it eq; addeq pc, r0; movs r2, #7; pop {pc}: nothing when the condition is false
    let mut run = Run::new(
        "it_add_pc",
        &thumb_module(&[0xBF08, 0x4487, 0x2207, 0xBD00]),
        true,
    );
    let out = run.go(&[(0, 2)], 0);
    assert_eq!((out.r[2], out.r[15]), (7, 0x1234_5679));
    assert_eq!(run.go(&[(0, 2)], Z).r[15], (BODY + 2 + 4 + 2) | 1);
}

/// `tbb` as the last instruction of an `IT` block goes on to the next instruction when its condition is false.
#[test]
fn a_table_branch_in_an_it_block_obeys_its_condition() {
    // cmp r0, #1; it ls; tbbls [r1, r0]; movs r2, #7; pop {pc}
    let mut run = Run::new(
        "it_tbb",
        &thumb_module(&[0x2801, 0xBF98, 0xE8D1, 0xF000, 0x2207, 0xBD00]),
        true,
    );
    let table = MOD + 0x100;
    run.window[table as usize..][..2].copy_from_slice(&[5, 9]);
    // HI: not taken
    let out = run.go(&[(0, 5), (1, table)], C);
    assert_eq!((out.r[2], out.r[15]), (7, 0x1234_5679));
    // LS: the table's second entry, halfwords from the instruction's address + 4
    let tbb = BODY + 4;
    let out = run.go(&[(0, 1), (1, table)], 0);
    assert_eq!((out.r[2], out.r[15]), (0, (tbb + 4 + 2 * 9) | 1));
}

/// A trap inside an `IT` block traps only when its condition holds.
#[test]
fn a_trap_in_an_it_block_obeys_its_condition() {
    for (case, udf) in [
        ("it_udf", &[0xDE00u16][..]),
        ("it_udf_w", &[0xF7F0, 0xA000]),
    ] {
        // cmp r0, #0; it eq; udfeq; movs r2, #7; pop {pc}
        let halves: Vec<u16> = [0x2800, 0xBF08]
            .iter()
            .chain(udf)
            .chain(&[0x2207, 0xBD00])
            .copied()
            .collect();
        let mut run = Run::new(case, &thumb_module(&halves), true);
        let out = run.go(&[(0, 1)], 0);
        assert_eq!((out.trapped, out.r[2]), (0, 7), "{case}: the trap ran");
        assert_eq!(run.go(&[(0, 0)], 0).trapped, 1, "{case}: no trap");
    }
}

/// `vldmia pc, {s0, s1}` reads 8 bytes after its own address, as `vldr` does: the PC is no AArch64 register.
#[test]
fn an_arm_vldm_from_the_pc_reads_after_the_instruction() {
    // vldmia pc, {s0, s1}; bx lr; two words
    let text = words(&[0xEC9F_0A02, 0xE12F_FF1E, 0x1111_2222, 0x3333_4444]);
    let mut run = Run::new("vldm_pc", &text, false);
    assert_eq!(run.go(&[], 0).d[0], 0x3333_4444_1111_2222);
}

/// `ldr r0, [pc, r1, rrx]`: the rotate through carry must not take the place of the base it was computed from.
#[test]
fn an_arm_load_from_the_pc_by_a_rotate_through_carry_keeps_its_base() {
    // ldr r0, [pc, r1, rrx]; bx lr; three words
    let text = words(&[
        0xE79F_0061,
        0xE12F_FF1E,
        0x1111_1111,
        0x2222_2222,
        0x3333_3333,
    ]);
    let mut run = Run::new("ldr_rrx", &text, false);
    assert_eq!(run.go(&[(1, 8)], 0).r[0], 0x2222_2222);
    // carry set: the offset is 0x80000000 | r1 >> 1, here back to guest address 0x0C
    run.window[0xC..0x10].copy_from_slice(&0x4444_4444u32.to_le_bytes());
    let r1 = 0x0Cu32.wrapping_sub(MOD + 8).wrapping_sub(0x8000_0000) << 1;
    assert_eq!(run.go(&[(1, r1)], C).r[0], 0x4444_4444);
    // str r2, [pc, r1, rrx]
    let text = words(&[
        0xE78F_2061,
        0xE12F_FF1E,
        0x1111_1111,
        0x2222_2222,
        0x3333_3333,
    ]);
    let mut run = Run::new("str_rrx", &text, false);
    run.go(&[(1, 8), (2, 0x5555_5555)], 0);
    assert_eq!(
        &run.window[(MOD + 12) as usize..][..4],
        &0x5555_5555u32.to_le_bytes()
    );
}
