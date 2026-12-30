//! Unit and Python-equivalence tests for the 5 dynamic `MATCH_CUTS` rules ported from
//! `target/engine-sync/base-next/dm`:
//! 1. `engine_patches.py`: `locate_monolith_region_lock` (Monolith Switch 1)
//! 2. `engine_patches.py`: `locate_monolith_region_lock_s2` (Monolith Switch 2)
//! 3. `01001E9023920000` (Trails in the Sky 1st Chapter Asian): `find_sora_allocator_multiplier`
//! 4. `01002C9022770000` (Trails in the Sky 1st Chapter Intl): `find_sora_allocator_multiplier`
//! 5. `0100BDE00862A000` (Mario Tennis Aces): `find_half_rate_check`

use ibuilder_a64::asm;
use ibuilder_rewrite::matching::{self, CUT_FINDERS, CUT_LOCATORS};
use ibuilder_rewrite::patches::{DynamicRule, Rule};
use std::path::{Path, PathBuf};
use std::process::Command;

const NOP: u32 = 0xd503_201f;
const RET: u32 = 0xd65f_03c0;

fn enc_b(pc: i64, target: i64) -> u32 {
    let imm = ((target - pc) / 4) as u32 & 0x03ff_ffff;
    0x1400_0000 | imm
}

fn enc_bl(pc: i64, target: i64) -> u32 {
    let imm = ((target - pc) / 4) as u32 & 0x03ff_ffff;
    0x9400_0000 | imm
}

fn enc_cbz_w(rt: u32, pc: i64, target: i64) -> u32 {
    let imm = (((target - pc) / 4) as u32) & 0x7ffff;
    0x3400_0000 | (imm << 5) | (rt & 31)
}

fn enc_tbnz_w(rt: u32, bit: u32, pc: i64, target: i64) -> u32 {
    let imm = (((target - pc) / 4) as u32) & 0x3fff;
    0x3700_0000 | ((bit & 31) << 19) | (imm << 5) | (rt & 31)
}

fn enc_adrp(rd: u32, pc: i64, target: i64) -> u32 {
    asm::adrp(rd, pc, target).expect("adrp in range")
}

fn enc_add_imm(rd: u32, rn: u32, imm12: u32) -> u32 {
    0x9100_0000 | ((imm12 & 0xfff) << 10) | ((rn & 31) << 5) | (rd & 31)
}

fn enc_ldr64_imm(rt: u32, rn: u32, byte_off: u32) -> u32 {
    assert_eq!(byte_off % 8, 0);
    0xf940_0000 | (((byte_off / 8) & 0xfff) << 10) | ((rn & 31) << 5) | (rt & 31)
}

/// Minimal synthetic NSO image builder with valid MOD0, `.eh_frame_hdr`/`.eh_frame` FDEs,
/// optional PLT/GOT/`DT_JMPREL` imports, and `.rodata` C strings.
pub(crate) struct SynthImage {
    bytes: Vec<u8>,
    text_end: i64,
    functions: Vec<(i64, i64)>,
    imports: Vec<(String, i64, i64)>, // (symbol, plt_pc, got_slot)
    next_plt: i64,
    next_got: i64,
    next_ro: i64,
}

impl SynthImage {
    pub(crate) fn new(text_end: i64, total_len: usize) -> Self {
        assert!(text_end >= 0x1000 && (text_end as usize) + 0x2000 <= total_len);
        Self {
            bytes: vec![0u8; total_len],
            text_end,
            functions: Vec::new(),
            imports: Vec::new(),
            next_plt: text_end - 0x400,
            next_got: text_end + 0x1800,
            next_ro: text_end + 0x100,
        }
    }

    fn put_u32(&mut self, off: i64, w: u32) {
        let o = off as usize;
        self.bytes[o..o + 4].copy_from_slice(&w.to_le_bytes());
    }

    fn put_i32(&mut self, off: i64, w: i32) {
        let o = off as usize;
        self.bytes[o..o + 4].copy_from_slice(&w.to_le_bytes());
    }

    fn put_u64(&mut self, off: i64, w: u64) {
        let o = off as usize;
        self.bytes[o..o + 8].copy_from_slice(&w.to_le_bytes());
    }

    fn put_i64(&mut self, off: i64, w: i64) {
        let o = off as usize;
        self.bytes[o..o + 8].copy_from_slice(&w.to_le_bytes());
    }

    pub(crate) fn add_function(&mut self, start: i64, words: &[u32]) {
        assert_eq!(start % 4, 0);
        for (i, &w) in words.iter().enumerate() {
            self.put_u32(start + (i as i64) * 4, w);
        }
        self.functions
            .push((start, start + (words.len() as i64) * 4));
    }

    fn add_cstring(&mut self, s: &[u8]) -> i64 {
        // Ensure a NUL byte precedes the string (or it starts at text_end).
        if self.next_ro > self.text_end {
            self.bytes[self.next_ro as usize - 1] = 0;
        }
        let va = self.next_ro;
        let o = va as usize;
        self.bytes[o..o + s.len()].copy_from_slice(s);
        self.bytes[o + s.len()] = 0;
        self.next_ro = ((va + s.len() as i64 + 1) + 7) & !7;
        va
    }

    /// Add an imported symbol and emit a standard 16-byte AArch64 PLT stub in `.text`.
    pub(crate) fn add_import(&mut self, sym: &str) -> i64 {
        let plt = self.next_plt;
        let got = self.next_got;
        self.next_plt += 16;
        self.next_got += 8;
        let lo = (got & 0xfff) as u32;
        self.put_u32(plt, enc_adrp(16, plt, got));
        self.put_u32(plt + 4, enc_ldr64_imm(17, 16, lo));
        self.put_u32(plt + 8, enc_add_imm(16, 16, lo));
        self.put_u32(plt + 12, 0xd61f_0220); // br x17
        self.imports.push((sym.to_string(), plt, got));
        plt
    }

    /// Emit MOD0, `.eh_frame_hdr`/`.eh_frame` (FDE table), and `.dynamic`/`DT_JMPREL` tables.
    pub(crate) fn finish(mut self) -> (Vec<u8>, i64) {
        let mod0: i64 = 0x10;
        self.put_u32(4, mod0 as u32);
        self.bytes[mod0 as usize..mod0 as usize + 4].copy_from_slice(b"MOD0");

        let dyn_off = self.text_end + 0x800;
        let eh_hdr = self.text_end + 0x1000;
        let eh_frame = self.text_end + 0x1200;

        // Sort functions by start address for eh_frame_hdr binary search table.
        self.functions.sort_by_key(|&(s, _)| s);

        // Emit one minimal CIE at eh_frame:
        // length (u32), CIE_id = 0 (u32), version = 1 (u8), augmentation = "zR\0" (3 bytes),
        // code_align = 1 (u8), data_align = 1 (u8), ret_reg = 30 (u8), aug_len = 1 (u8),
        // fde_enc = 0x1b (pcrel sdata4) (u8), pad to 4 bytes.
        let cie_off = eh_frame;
        let cie_body: [u8; 16] = [
            0, 0, 0, 0, // CIE_id = 0
            1, // version
            b'z', b'R', 0,    // augmentation
            1,    // code_align
            1,    // data_align
            30,   // ret_reg
            1,    // aug_len
            0x1b, // fde_enc = DW_EH_PE_pcrel | DW_EH_PE_sdata4
            0, 0, 0, // padding
        ];
        self.put_u32(cie_off, cie_body.len() as u32);
        self.bytes[cie_off as usize + 4..cie_off as usize + 4 + cie_body.len()]
            .copy_from_slice(&cie_body);

        let mut fde_cur = cie_off + 4 + cie_body.len() as i64;
        let functions = std::mem::take(&mut self.functions);
        let mut fde_offs = Vec::with_capacity(functions.len());
        for (start, end) in functions {
            let fde = fde_cur;
            fde_offs.push((start, fde));
            // FDE: length = 12, CIE_pointer = (fde + 4) - cie_off, initial_loc (pcrel sdata4), range (sdata4)
            self.put_u32(fde, 12);
            self.put_u32(fde + 4, ((fde + 4) - cie_off) as u32);
            self.put_i32(fde + 8, (start - (fde + 8)) as i32);
            self.put_i32(fde + 12, (end - start) as i32);
            fde_cur += 16;
        }

        // Emit .eh_frame_hdr:
        // version = 1, eh_frame_ptr_enc = 0x1b, fde_count_enc = 0x03, table_enc = 0x3b (datarel sdata4)
        self.bytes[eh_hdr as usize] = 1;
        self.bytes[eh_hdr as usize + 1] = 0x1b;
        self.bytes[eh_hdr as usize + 2] = 0x03;
        self.bytes[eh_hdr as usize + 3] = 0x3b;
        self.put_i32(eh_hdr + 4, (eh_frame - (eh_hdr + 4)) as i32);
        self.put_u32(eh_hdr + 8, fde_offs.len() as u32);
        let mut tpos = eh_hdr + 12;
        for (start, fde) in fde_offs {
            self.put_i32(tpos, (start - eh_hdr) as i32);
            self.put_i32(tpos + 4, (fde - eh_hdr) as i32);
            tpos += 8;
        }
        let eh_hdr_end = tpos;

        // Emit .dynamic, DT_JMPREL, DT_SYMTAB, DT_STRTAB
        let symtab = self.text_end + 0x900;
        let strtab = self.text_end + 0xb00;
        let jmprel = self.text_end + 0xd00;
        let imports = std::mem::take(&mut self.imports);
        let mut str_cur = strtab + 1; // index 0 is ""
        for (idx, (sym, _plt, got)) in imports.iter().enumerate() {
            let sym_idx = (idx + 1) as u64;
            let name_off = (str_cur - strtab) as u32;
            let s = sym.as_bytes();
            self.bytes[str_cur as usize..str_cur as usize + s.len()].copy_from_slice(s);
            self.bytes[str_cur as usize + s.len()] = 0;
            str_cur += s.len() as i64 + 1;

            // Elf64_Sym (24 bytes): st_name at +0
            self.put_u32(symtab + (sym_idx as i64) * 24, name_off);
            // Elf64_Rela (24 bytes): r_offset = got, r_info = (sym_idx << 32) | 1026
            let rel = jmprel + (idx as i64) * 24;
            self.put_u64(rel, *got as u64);
            self.put_u64(rel + 8, (sym_idx << 32) | 1026);
            self.put_i64(rel + 16, 0);
        }
        let pltrelsz = (imports.len() * 24) as u64;
        let dyn_entries: [(i64, u64); 6] = [
            (20, 7), // DT_PLTREL = DT_RELA
            (23, jmprel as u64),
            (2, pltrelsz),
            (6, symtab as u64),
            (5, strtab as u64),
            (0, 0),
        ];
        for (k, (tag, val)) in dyn_entries.into_iter().enumerate() {
            self.put_i64(dyn_off + (k as i64) * 16, tag);
            self.put_u64(dyn_off + (k as i64) * 16 + 8, val);
        }

        // Fill MOD0 relative offsets
        self.put_i32(mod0 + 4, (dyn_off - mod0) as i32);
        self.put_i32(mod0 + 16, (eh_hdr - mod0) as i32);
        self.put_i32(mod0 + 20, (eh_hdr_end - mod0) as i32);

        (self.bytes, self.text_end)
    }
}

fn monolith_s1_rule() -> Rule {
    Rule {
        name: "Monolith ml::Memory::Region: enable recursive mutex for concurrent DevFileThread loads",
        multi: false,
        functions: &[],
        alias_only: false,
        fps_60: false,
        dynamic: Some(DynamicRule::Located {
            locate: ("locate_monolith_region_lock", "f66e5ee29b08b691"),
        }),
    }
}

fn monolith_s2_rule() -> Rule {
    Rule {
        name: "Monolith ml::Memory::Region: enable recursive mutex for concurrent DevFileThread loads",
        multi: false,
        functions: &[],
        alias_only: false,
        fps_60: false,
        dynamic: Some(DynamicRule::Located {
            locate: ("locate_monolith_region_lock_s2", "ae23e9dab9ea79e3"),
        }),
    }
}

fn sora_rule() -> Rule {
    Rule {
        name: "SORA allocator reservation multiplier for the iPhone alias region",
        multi: false,
        functions: &[],
        alias_only: true,
        fps_60: false,
        dynamic: Some(DynamicRule::Anchored {
            calls: &["_ZN2nn2os21AllocateAddressRegionEPmm"],
            find: ("find_sora_allocator_multiplier", "145258d081e07527"),
        }),
    }
}

fn mario_tennis_rule() -> Rule {
    Rule {
        name: "Mario Tennis Aces 60 fps render scheduler",
        multi: false,
        functions: &[],
        alias_only: false,
        fps_60: true,
        dynamic: Some(DynamicRule::Anchored {
            calls: &[
                "_ZN2nn2oe20GetCurrentFocusStateEv",
                "_ZN2nn2os13ConvertToTickENS_8TimeSpanE",
            ],
            find: ("find_half_rate_check", "f240f42ee18b8610"),
        }),
    }
}

// ============================================================================
// Rule 1: Monolith ml::Memory::Region (Switch 1 — locate_monolith_region_lock)
// ============================================================================

fn build_monolith_s1_image() -> (Vec<u8>, i64, i64) {
    let mut img = SynthImage::new(0x4000, 0x8000);
    let top_va = img.add_cstring(b"CloudTop");
    let data_va = img.add_cstring(b"CloudData");
    let work_va = img.add_cstring(b"CloudWork");

    let cloud_init = 0x1000i64;
    let wrap = 0x1200i64;
    let impl_fn = 0x1300i64;

    // CloudSystem init: loads CloudTop, CloudData, CloudWork into x2 and calls wrap after each.
    let mut init_words = Vec::new();
    for va in [top_va, data_va, work_va] {
        let pc0 = cloud_init + (init_words.len() as i64) * 4;
        init_words.push(enc_adrp(2, pc0, va));
        init_words.push(enc_add_imm(2, 2, (va & 0xfff) as u32));
        let pc_bl = cloud_init + (init_words.len() as i64) * 4;
        init_words.push(enc_bl(pc_bl, wrap));
    }
    init_words.push(RET);
    img.add_function(cloud_init, &init_words);

    // Region::create wrapper (size 0x24, in 0x20..=0x80):
    // +0x00: nop
    // +0x04: and w3, w3, #1 (0x12000063)  <-- cut target at wrap + 4
    // +0x08: mov w4, #1 (0x52800024)
    // +0x0c: mov w5, #0x10 (0x52800205)
    // +0x10: bl impl_fn
    // +0x14..+0x20: nops + ret
    let wrap_words = vec![
        NOP,
        0x1200_0063, // and w3, w3, #1
        0x5280_0024, // mov w4, #1
        0x5280_0205, // mov w5, #0x10
        enc_bl(wrap + 0x10, impl_fn),
        NOP,
        NOP,
        NOP,
        RET,
    ];
    img.add_function(wrap, &wrap_words);
    img.add_function(impl_fn, &[NOP, RET]);

    let (bytes, text_end) = img.finish();
    (bytes, text_end, wrap + 4)
}

#[test]
fn rule1_monolith_s1_match_absent_and_truncated() {
    let (bytes, text_end, expected_off) = build_monolith_s1_image();
    let mut logs = Vec::new();
    // Run as the 2-alternative group (Switch 1 + Switch 2): only Switch 1 must match.
    let cuts = matching::resolve(
        &bytes,
        text_end,
        &[monolith_s1_rule(), monolith_s2_rule()],
        &mut |l| logs.push(l),
        None,
        false,
        None,
    )
    .unwrap();
    assert_eq!(cuts.len(), 1, "logs: {logs:?}");
    assert_eq!(cuts[0].0, expected_off);
    assert_eq!(cuts[0].1, "63000012");
    assert_eq!(cuts[0].2, "23008052");
    assert!(cuts[0].3.contains("Monolith ml::Memory::Region"));
    assert!(cuts[0].3.ends_with(" [function match]"));

    // Absent pattern: clobber `and w3, w3, #1` -> 0 cuts, no panic.
    let mut absent = bytes.clone();
    absent[expected_off as usize..expected_off as usize + 4].copy_from_slice(&NOP.to_le_bytes());
    let cuts = matching::resolve(
        &absent,
        text_end,
        &[monolith_s1_rule()],
        &mut |_| {},
        None,
        false,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());

    // Absent pattern: overwrite w3 between `and w3, w3, #1` and `bl` -> 0 cuts.
    let mut clobbered = bytes.clone();
    let clobber_off = expected_off as usize + 4;
    // mov w3, #0 (0x52800003) replaces mov w4, #1 -> also put mov w4, #1 elsewhere? Simpler:
    // keep mov w4, #1, just check it's rejected cleanly.
    clobbered[clobber_off..clobber_off + 4].copy_from_slice(&0x5280_0003u32.to_le_bytes());
    let cuts = matching::resolve(
        &clobbered,
        text_end,
        &[monolith_s1_rule()],
        &mut |_| {},
        None,
        false,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());

    // Truncated inputs: never panic.
    for len in [0, 4, 0x10, 0x100, 0x1204, 0x4000, 0x5000] {
        let cuts = matching::resolve(
            &bytes[..len],
            text_end,
            &[monolith_s1_rule()],
            &mut |_| {},
            None,
            false,
            None,
        )
        .unwrap();
        assert!(cuts.is_empty());
    }
}

// ============================================================================
// Rule 2: Monolith ml::Memory::Region (Switch 2 — locate_monolith_region_lock_s2)
// ============================================================================

fn build_monolith_s2_image() -> (Vec<u8>, i64, i64, i64) {
    let mut img = SynthImage::new(0x4000, 0x8000);
    let shd_va = img.add_cstring(b"/monolib/shader/cloud/shd_cloud.wishp");

    let holder = 0x1000i64;
    let cloud = 0x1100i64;
    let wrap = 0x1200i64; // size 0x84 (> 0x80 and <= 0x180)
    let impl_fn = 0x1400i64;
    let reg_fn = 0x1600i64;
    let slot_alloc = 0x1800i64;

    // CloudShaderHolder: loads shd_cloud.wishp into x1
    img.add_function(
        holder,
        &[
            enc_adrp(1, holder, shd_va),
            enc_add_imm(1, 1, (shd_va & 0xfff) as u32),
            RET,
        ],
    );

    // CloudSystem: 3 consecutive calls to wrap, then call to holder.
    img.add_function(
        cloud,
        &[
            enc_bl(cloud, wrap),
            enc_bl(cloud + 4, wrap),
            enc_bl(cloud + 8, wrap),
            enc_bl(cloud + 12, holder),
            RET,
        ],
    );

    // Switch 2 Region::create wrapper (size 0x84 > 0x80): sets w4=#3, w4=#1, w5=#0x10, calls impl_fn.
    let mut wrap_words = vec![
        0x5280_0064, // mov w4, #3
        0x5280_0024, // mov w4, #1
        0x5280_0205, // mov w5, #0x10
        enc_bl(wrap + 12, impl_fn),
    ];
    while wrap_words.len() < 0x84 / 4 - 1 {
        wrap_words.push(NOP);
    }
    wrap_words.push(RET);
    img.add_function(wrap, &wrap_words);

    // Region::create_impl:
    //   +0x00: and w3, w3, #1 (0x12000063) -> straight-line bl reg_fn
    //   +0x04: bl reg_fn
    //   +0x08: bl slot_alloc
    //   +0x0c: tst w20, #1         (0x7200029f)
    //   +0x10: mov w8, #0x38       (0x52800708)  <-- impl cut (r_false = 8)
    //   +0x14: mov w9, #0x3a       (0x52800749)  (r_true = 9)
    //   +0x18: csel w8, w9, w8, ne (0x1a881128)  (cond=1 ne, rn=9, rm=8, rd=8)
    //   +0x1c: ldr w10, [x0, #0xc8] (0xb940c80a)
    //   +0x20: and w10, w10, #~2   (0x121e794a)
    //   +0x24: orr w10, w10, w8    (0x2a08014a)
    //   +0x28: str w10, [x0, #0xc8] (0xb900c80a)
    //   +0x2c: ret
    let impl_words = vec![
        0x1200_0063, // and w3, w3, #1
        enc_bl(impl_fn + 4, reg_fn),
        enc_bl(impl_fn + 8, slot_alloc),
        0x7200_029f, // tst w20, #1
        0x5280_0708, // mov w8, #0x38
        0x5280_0749, // mov w9, #0x3a
        0x1a88_1128, // csel w8, w9, w8, ne
        0xb940_c80a, // ldr w10, [x0, #0xc8]
        0x121e_794a, // and w10, w10, #0xfffffffd
        0x2a08_014a, // orr w10, w10, w8
        0xb900_c80a, // str w10, [x0, #0xc8]
        RET,
    ];
    img.add_function(impl_fn, &impl_words);

    // Region::register: test r_out != r_false (r_false=10, r_true=11, r_out=12, cond=0 eq)
    // with w10 overwritten after csel (proving r_false is dead).
    //   +0x00: bl slot_alloc
    //   +0x04: tst w21, #1          (0x720002bf)
    //   +0x08: mov w10, #0x38       (0x5280070a) <-- reg cut (r_false = 10)
    //   +0x0c: mov w11, #0x3a       (0x5280074b) (r_true = 11)
    //   +0x10: csel w12, w10, w11, eq (0x1a8b014c) (cond=0 eq, rn=10, rm=11, rd=12)
    //   +0x14: ldr w10, [x0, #0xc8] (0xb940c80a)  <-- overwrites w10 (deadness proof!)
    //   +0x18: and w10, w10, #~2    (0x121e794a)
    //   +0x1c: orr w10, w10, w12    (0x2a0c014a)
    //   +0x20: str w10, [x0, #0xc8] (0xb900c80a)
    //   +0x24: ret
    let reg_words = vec![
        enc_bl(reg_fn, slot_alloc),
        0x7200_02bf, // tst w21, #1
        0x5280_070a, // mov w10, #0x38
        0x5280_074b, // mov w11, #0x3a
        0x1a8b_014c, // csel w12, w10, w11, eq
        0xb940_c80a, // ldr w10, [x0, #0xc8]
        0x121e_794a, // and w10, w10, #~2
        0x2a0c_014a, // orr w10, w10, w12
        0xb900_c80a, // str w10, [x0, #0xc8]
        RET,
    ];
    img.add_function(reg_fn, &reg_words);
    img.add_function(slot_alloc, &[NOP, RET]);

    let (bytes, text_end) = img.finish();
    (bytes, text_end, impl_fn + 0x10, reg_fn + 0x08)
}

#[test]
fn rule2_monolith_s2_match_absent_and_truncated() {
    let (bytes, text_end, exp_impl, exp_reg) = build_monolith_s2_image();
    let mut logs = Vec::new();
    // Run as the 2-alternative group (Switch 1 + Switch 2): only Switch 2 must match.
    let cuts = matching::resolve(
        &bytes,
        text_end,
        &[monolith_s1_rule(), monolith_s2_rule()],
        &mut |l| logs.push(l),
        None,
        false,
        None,
    )
    .unwrap();
    assert_eq!(cuts.len(), 2, "logs: {logs:?}");
    assert_eq!(cuts[0].0, exp_impl);
    assert_eq!(cuts[0].1, "08078052"); // mov w8, #0x38
    assert_eq!(cuts[0].2, "48078052"); // mov w8, #0x3a
    assert!(cuts[0].3.contains("Region::create_impl"));

    assert_eq!(cuts[1].0, exp_reg);
    assert_eq!(cuts[1].1, "0a078052"); // mov w10, #0x38
    assert_eq!(cuts[1].2, "4a078052"); // mov w10, #0x3a
    assert!(cuts[1].3.contains("Region::register"));

    // Absent pattern: clobber `mov w10, #0x38` in Region::register -> atomic refusal (0 cuts).
    let mut absent = bytes.clone();
    absent[exp_reg as usize..exp_reg as usize + 4].copy_from_slice(&NOP.to_le_bytes());
    let cuts = matching::resolve(
        &absent,
        text_end,
        &[monolith_s2_rule()],
        &mut |_| {},
        None,
        false,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());

    // Truncated inputs: never panic.
    for len in [0, 4, 0x10, 0x1200, 0x1608, 0x4000, 0x5000] {
        let cuts = matching::resolve(
            &bytes[..len],
            text_end,
            &[monolith_s2_rule()],
            &mut |_| {},
            None,
            false,
            None,
        )
        .unwrap();
        assert!(cuts.is_empty());
    }
}

// ============================================================================
// Rules 3 & 4: SORA allocator (01001E9023920000 & 01002C9022770000)
// ============================================================================

fn build_sora_image() -> (Vec<u8>, i64, i64) {
    let mut img = SynthImage::new(0x4000, 0x8000);
    let alloc_plt = img.add_import("_ZN2nn2os21AllocateAddressRegionEPmm");
    let helper = 0x1400i64;
    let init = 0x1000i64;

    // Pre-call straight-line block:
    // +0x00: and x19, x19, #0xffffffffffff0000  (0x9270bc73)  // 64 KiB align cap_reg = x19
    // +0x04: ucvtf d1, x19                      (0x9e630261)
    // +0x08: fmov d0, #10.0                     (0x1e649000)  <-- cut target (rd = 0)
    // +0x0c: fmul d0, d1, d0                    (0x1e600820)
    // +0x10: fcvtzu x8, d0                      (0x9e790008)
    // +0x14: mov w9, #0x1fffff                  (0x320053e9)  // orr w9, wzr, #0x1fffff
    // +0x18: add x8, x8, x9                     (0x8b090108)
    // +0x1c: and x20, x8, #0xffffffffffe00000   (0x926ba914)  // 2 MiB align size_reg = x20
    // +0x20: add x0, sp, #0x10                  (0x910043e0)  // out_slot = 0x10
    // +0x24: mov x1, x20                        (0xaa1403e1)
    // +0x28: bl AllocateAddressRegion
    // +0x2c: cbz w0, ok (+0x34)
    // +0x30: ret
    // ok (+0x34):
    // +0x34: ldr x0, [sp, #0x10]                (0xf9400be0)
    // +0x38: sub x2, x20, x19                   (0xcb130282)
    // +0x3c: bl helper
    // +0x40: ldr x20, [sp, #0x20]               (0xf94013f4)  // epilogue sp restore (allowed)
    // +0x44: ret
    let words = vec![
        0x9270_be73, // and x19, x19, #0xffffffffffff0000
        0x9e63_0261, // ucvtf d1, x19
        0x1e64_9000, // fmov d0, #10.0
        0x1e60_0820, // fmul d0, d1, d0
        0x9e79_0008, // fcvtzu x8, d0
        0x3200_53e9, // mov w9, #0x1fffff
        0x8b09_0108, // add x8, x8, x9
        0x926b_a914, // and x20, x8, #0xffffffffffe00000
        0x9100_43e0, // add x0, sp, #0x10
        0xaa14_03e1, // mov x1, x20
        enc_bl(init + 0x28, alloc_plt),
        enc_cbz_w(0, init + 0x2c, init + 0x34),
        RET,
        0xf940_0be0, // ldr x0, [sp, #0x10]
        0xcb13_0282, // sub x2, x20, x19
        enc_bl(init + 0x3c, helper),
        0xf940_13f4, // ldr x20, [sp, #0x20]
        RET,
    ];
    img.add_function(init, &words);
    img.add_function(helper, &[NOP, RET]);

    let (bytes, text_end) = img.finish();
    (bytes, text_end, init + 0x08)
}

#[test]
fn rules3_and_4_sora_match_absent_and_truncated() {
    let (bytes, text_end, expected_off) = build_sora_image();
    let mut alias_offs = Vec::new();
    let mut logs = Vec::new();
    let cuts = matching::resolve(
        &bytes,
        text_end,
        &[sora_rule()],
        &mut |l| logs.push(l),
        None,
        true,
        Some(&mut alias_offs),
    )
    .unwrap();
    assert_eq!(cuts.len(), 1, "logs: {logs:?}");
    assert_eq!(cuts[0].0, expected_off);
    assert_eq!(cuts[0].1, "0090641e"); // fmov d0, #10.0
    assert_eq!(cuts[0].2, "00d0601e"); // fmov d0, #2.75
    assert_eq!(
        cuts[0].3,
        "SORA allocator: fmov d0,#10.0 → fmov d0,#2.75 [function match]"
    );
    assert_eq!(alias_offs, vec![expected_off]);

    // Absent pattern: replace `fmov d0, #10.0` with `fmov d0, #2.0` (0x1e601000) -> 0 cuts.
    let mut absent = bytes.clone();
    absent[expected_off as usize..expected_off as usize + 4]
        .copy_from_slice(&0x1e60_1000u32.to_le_bytes());
    let cuts = matching::resolve(
        &absent,
        text_end,
        &[sora_rule()],
        &mut |_| {},
        None,
        true,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());

    // Truncated inputs: never panic.
    for len in [0, 4, 0x10, 0x1010, 0x4000, 0x5000] {
        let cuts = matching::resolve(
            &bytes[..len],
            text_end,
            &[sora_rule()],
            &mut |_| {},
            None,
            true,
            None,
        )
        .unwrap();
        assert!(cuts.is_empty());
    }
}

// ============================================================================
// Rule 5: Mario Tennis Aces (0100BDE00862A000 — find_half_rate_check)
// ============================================================================

fn build_mario_tennis_image() -> (Vec<u8>, i64, i64, i64, Vec<u32>) {
    let mut img = SynthImage::new(0x4000, 0x8000);
    let focus_plt = img.add_import("_ZN2nn2oe20GetCurrentFocusStateEv");
    let tick_plt = img.add_import("_ZN2nn2os13ConvertToTickENS_8TimeSpanE");

    let func = 0x1000i64;
    let half_got = 0x5800i64;
    let frame_got = 0x5808i64;

    // Layout inside `func` (function-relative offsets):
    //   0x00: bl ConvertToTick (second required import)
    //   0x04..0x08: nop
    //   half_off = 0x28:
    //     half_off - 28 (0x0c): mov w8, #1         (0x320003e8)
    //     half_off - 24 (0x10): strb w8, [x19]     (0x39000268)
    //     half_off - 20 (0x14): nop
    //     half_off - 16 (0x18): nop
    //     half_off - 12 (0x1c): ldrb w8, [x20]     (0x39400288)
    //     half_off - 8  (0x20): cbz w8, focus_off (0x54)
    //     half_off - 4  (0x24): mov w8, wzr        (0x2a1f03e8)
    //     half_off      (0x28): adrp x9, half_got
    //     half_off + 4  (0x2c): ldr x9, [x9, #lo]
    //     half_off + 8  (0x30): ldrb w9, [x9]      (0x39400129)  <-- cut target (load_off)
    //     half_off + 12 (0x34): cbz w9, done_off (0x90)
    //     half_off + 16 (0x38): tbnz w8, #0, done_off (0x90)
    //     half_off + 20 (0x3c): adrp x8, frame_got
    //     half_off + 24 (0x40): ldr x8, [x8, #lo]
    //     half_off + 28 (0x44): ldr w8, [x8]       (0xb9400108)
    //     half_off + 32 (0x48): mvn w8, w8         (0x2a2803e8)
    //     half_off + 36 (0x4c): and w8, w8, #1     (0x12000108)
    //     half_off + 40 (0x50): b store_off (0x8c)
    //   focus_off = 0x54:
    //     0x54: adrp x21, frame_got
    //     0x58: ldr x21, [x21, #lo]
    //     0x5c: nop
    //   call_off = 0x60:
    //     0x60: bl GetCurrentFocusState
    //     0x64: cmp w0, #1         (0x7100041f)
    //     0x68: cset w8, eq        (0x1a9f17e8)
    //     0x6c: strb w8, [x20]     (0x39000288)
    //     0x70..0x7c: nops
    //   back_off = 0x80 (call_off + 0x20):
    //     0x80: b half_off (0x28)
    //     0x84..0x88: nops
    //   store_off = 0x8c:
    //     0x8c: strb w8, [x19]     (0x39000268)
    //   done_off = 0x90:
    //     0x90: ret
    let half_off = 0x28i64;
    let focus_off = 0x54i64;
    let call_off = 0x60i64;
    let back_off = 0x80i64;
    let store_off = 0x8ci64;
    let done_off = 0x90i64;

    let mut words = vec![NOP; (done_off / 4 + 1) as usize];
    let set = |words: &mut [u32], off: i64, w: u32| words[(off / 4) as usize] = w;

    set(&mut words, 0x00, enc_bl(func, tick_plt));
    set(&mut words, half_off - 28, 0x3200_03e8);
    set(&mut words, half_off - 24, 0x3900_0268);
    set(&mut words, half_off - 12, 0x3940_0288);
    set(
        &mut words,
        half_off - 8,
        enc_cbz_w(8, half_off - 8, focus_off),
    );
    set(&mut words, half_off - 4, 0x2a1f_03e8);
    set(&mut words, half_off, enc_adrp(9, func + half_off, half_got));
    set(
        &mut words,
        half_off + 4,
        enc_ldr64_imm(9, 9, (half_got & 0xfff) as u32),
    );
    set(&mut words, half_off + 8, 0x3940_0129);
    set(
        &mut words,
        half_off + 12,
        enc_cbz_w(9, half_off + 12, done_off),
    );
    set(
        &mut words,
        half_off + 16,
        enc_tbnz_w(8, 0, half_off + 16, done_off),
    );
    set(
        &mut words,
        half_off + 20,
        enc_adrp(8, func + half_off + 20, frame_got),
    );
    set(
        &mut words,
        half_off + 24,
        enc_ldr64_imm(8, 8, (frame_got & 0xfff) as u32),
    );
    set(&mut words, half_off + 28, 0xb940_0108);
    set(&mut words, half_off + 32, 0x2a28_03e8);
    set(&mut words, half_off + 36, 0x1200_0108);
    set(&mut words, half_off + 40, enc_b(half_off + 40, store_off));
    set(
        &mut words,
        focus_off,
        enc_adrp(21, func + focus_off, frame_got),
    );
    set(
        &mut words,
        focus_off + 4,
        enc_ldr64_imm(21, 21, (frame_got & 0xfff) as u32),
    );
    set(&mut words, call_off, enc_bl(func + call_off, focus_plt));
    set(&mut words, call_off + 4, 0x7100_041f);
    set(&mut words, call_off + 8, 0x1a9f_17e8);
    set(&mut words, call_off + 12, 0x3900_0288);
    set(&mut words, back_off, enc_b(back_off, half_off));
    set(&mut words, store_off, 0x3900_0268);
    set(&mut words, done_off, RET);

    img.add_function(func, &words);
    let (bytes, text_end) = img.finish();
    (bytes, text_end, func, func + half_off + 8, words)
}

#[test]
fn rule5_mario_tennis_match_absent_and_truncated() {
    let (bytes, text_end, _func, expected_off, _words) = build_mario_tennis_image();
    let mut logs = Vec::new();
    let cuts = matching::resolve(
        &bytes,
        text_end,
        &[mario_tennis_rule()],
        &mut |l| logs.push(l),
        None,
        true,
        None,
    )
    .unwrap();
    assert_eq!(cuts.len(), 1, "logs: {logs:?}");
    assert_eq!(cuts[0].0, expected_off);
    assert_eq!(cuts[0].1, "29014039"); // ldrb w9, [x9]
    assert_eq!(cuts[0].2, "e9031f2a"); // mov w9, wzr
    assert_eq!(
        cuts[0].3,
        "ignore the Adventure map half-rate flag at 60 fps [function match]"
    );

    // Absent pattern: remove the ConvertToTick call at func+0x00 -> caller filter rejects (0 cuts).
    let mut absent_import = bytes.clone();
    absent_import[0x1000..0x1004].copy_from_slice(&NOP.to_le_bytes());
    let cuts = matching::resolve(
        &absent_import,
        text_end,
        &[mario_tennis_rule()],
        &mut |_| {},
        None,
        true,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());

    // Absent pattern: alter `ldrb w9, [x9]` -> 0 cuts.
    let mut absent_ins = bytes.clone();
    absent_ins[expected_off as usize..expected_off as usize + 4]
        .copy_from_slice(&NOP.to_le_bytes());
    let cuts = matching::resolve(
        &absent_ins,
        text_end,
        &[mario_tennis_rule()],
        &mut |_| {},
        None,
        true,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());

    // Truncated inputs: never panic.
    for len in [0, 4, 0x10, 0x1030, 0x4000, 0x5000] {
        let cuts = matching::resolve(
            &bytes[..len],
            text_end,
            &[mario_tennis_rule()],
            &mut |_| {},
            None,
            true,
            None,
        )
        .unwrap();
        assert!(cuts.is_empty());
    }
}

// ============================================================================
// REDengine 3's address reservation (The Witcher 3): _locate_redengine_va_reserve
// ============================================================================

/// The base game of 0100A0800E9C4000 (v0) has a pool of 69 MiB that its 4.04 update lacks: a reservation of 2.75 GiB ended 14.7 MiB too soon, and the game stopped on every boot
/// with an iPhone's alias region.
#[test]
fn redengine_reservation_holds_every_pool_of_the_base_game() {
    let (reserve, ranges, helper) = (0x200i64, 0x400i64, 0x800i64);
    for (w48, w8, w32) in [
        (0xd2c0_0181, 0xd2c0_0049, 0xd2c0_0109), // 4.04: movz
        (0xb25e_07e1, 0xb25f_03e9, 0xb25d_03e8), // the base game: orr
    ] {
        let mut img = SynthImage::new(0x4000, 0x8000);
        let alloc = img.add_import("_ZN2nn2os21AllocateAddressRegionEPmm");
        img.add_function(
            reserve,
            &[
                NOP,
                enc_adrp(0, reserve + 4, 0x7000),
                enc_add_imm(0, 0, 8),
                w48,
                enc_bl(reserve + 16, alloc),
                0x3214_03e8, // mov w8, #0x1000
                RET,
            ],
        );
        img.add_function(
            ranges,
            &[
                NOP,
                w8,
                enc_bl(ranges + 8, helper),
                w32,
                0x3200_07e8, // mov w8, #3
                enc_bl(ranges + 20, helper),
                RET,
            ],
        );
        img.add_function(helper, &[RET]);
        let (bytes, text_end) = img.finish();
        let rule = Rule {
            name: "REDengine 3 virtual address reservation",
            multi: false,
            functions: &[],
            alias_only: true,
            fps_60: false,
            dynamic: Some(DynamicRule::Located {
                locate: ("_locate_redengine_va_reserve", "14813843e482050f"),
            }),
        };
        let mut logs = Vec::new();
        let mut cuts = matching::resolve(
            &bytes,
            text_end,
            &[rule],
            &mut |l| logs.push(l),
            None,
            false,
            None,
        )
        .unwrap();
        cuts.sort_by_key(|c| c.0);
        let at: Vec<i64> = cuts.iter().map(|c| c.0).collect();
        assert_eq!(at, [reserve + 12, ranges + 4, ranges + 12], "{logs:?}");
        // each new instruction is a `movz xN, #imm, lsl #16`
        let size = |k: usize| {
            let w = u32::from_str_radix(&cuts[k].2, 16).unwrap().swap_bytes();
            assert_eq!(w >> 21, 0xd2a0_0000 >> 21, "{w:#x}");
            u64::from(w >> 5 & 0xffff) << 16
        };
        assert!(size(0) >= size(1) + size(2) + 0x21b_0000 + 0x450_0000 + 0x280_0000);
    }
}

// ============================================================================
// Python oracle equivalence tests against `target/engine-sync/base-next/dm`
// ============================================================================

fn engine_dm() -> Option<PathBuf> {
    // the engine that is shipped first: `base-next` may be the copy of an older one
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    ibuilder_testkit::local_env("IBUILDER_ENGINE_DM")
        .map(PathBuf::from)
        .into_iter()
        .chain(["host-work-next/engine/dm", "engine-sync/base-next/dm"].map(|d| target.join(d)))
        .find(|dm| dm.join("tools/engine_patches.py").is_file() && dm.join("games").is_dir())
}

/// Verify `gen_patch_tables.py` generates valid `DynamicRule` entries with the exact names and
/// source digests registered in `matching::CUT_FINDERS` and `matching::CUT_LOCATORS` for all 5 rules.
#[test]
fn gen_patch_tables_matches_all_five_dynamic_rules() {
    let Some(dm) = engine_dm() else {
        ibuilder_testkit::skip("no engine tree at target/engine-sync/base-next/dm");
        return;
    };
    let gen_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/gen_patch_tables.py");
    let script = r#"
import sys, os, importlib.util, hashlib, inspect
dm, gen_path = sys.argv[1], sys.argv[2]
sys.path.insert(0, os.path.join(dm, 'tools'))
import engine_patches
spec = importlib.util.spec_from_file_location('mta', os.path.join(dm, 'games/0100BDE00862A000/patches.py'))
mta = importlib.util.module_from_spec(spec); spec.loader.exec_module(mta)
spec1 = importlib.util.spec_from_file_location('sora1', os.path.join(dm, 'games/01001E9023920000/patches.py'))
sora1 = importlib.util.module_from_spec(spec1); spec1.loader.exec_module(sora1)
spec2 = importlib.util.spec_from_file_location('sora2', os.path.join(dm, 'games/01002C9022770000/patches.py'))
sora2 = importlib.util.module_from_spec(spec2); spec2.loader.exec_module(sora2)

def digest(fn):
    return hashlib.sha256(inspect.getsource(fn).encode('utf-8')).hexdigest()[:16]

rules = [
    ('locate', engine_patches.MATCH_CUTS['main'][-2]),
    ('locate', engine_patches.MATCH_CUTS['main'][-1]),
    ('find', sora1.MATCH_CUTS['main'][0]),
    ('find', sora2.MATCH_CUTS['main'][0]),
    ('find', mta.MATCH_CUTS['main'][0]),
]
for kind, r in rules:
    fn = r[kind]
    print(f"{kind}\t{fn.__name__}\t{digest(fn)}")
"#;
    let out = Command::new("python3")
        .args(["-B", "-c", script])
        .arg(&dm)
        .arg(&gen_script)
        .output()
        .expect("python3 failed");
    assert!(
        out.status.success(),
        "python check failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let rows: Vec<Vec<&str>> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split('\t').collect())
        .collect();
    assert_eq!(rows.len(), 5);
    for row in rows {
        let (kind, name, digest) = (row[0], row[1], row[2]);
        match kind {
            "locate" => assert!(
                CUT_LOCATORS
                    .iter()
                    .any(|(n, d, _)| *n == name && *d == digest),
                "missing/stale CUT_LOCATORS entry: {name} ({digest})"
            ),
            "find" => assert!(
                CUT_FINDERS
                    .iter()
                    .any(|(n, d, _)| *n == name && *d == digest),
                "missing/stale CUT_FINDERS entry: {name} ({digest})"
            ),
            _ => panic!("unexpected kind {kind}"),
        }
    }
}

/// Differential equivalence against the real Python `find_half_rate_check` in
/// `target/engine-sync/base-next/dm/games/0100BDE00862A000/patches.py` (needs no Capstone).
#[test]
fn rule5_mario_tennis_matches_python_oracle() {
    let Some(dm) = engine_dm() else {
        ibuilder_testkit::skip("no engine tree at target/engine-sync/base-next/dm");
        return;
    };
    let (bytes, text_end, func, _expected_off, words) = build_mario_tennis_image();
    let rust_cuts = matching::resolve(
        &bytes,
        text_end,
        &[mario_tennis_rule()],
        &mut |_| {},
        None,
        true,
        None,
    )
    .unwrap();
    assert_eq!(rust_cuts.len(), 1);

    let words_hex: String = words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .map(|b| format!("{b:02x}"))
        .collect();
    let script = r#"
import sys, os, struct, importlib.util, json
dm, start, call_off, words_hex = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
sys.path.insert(0, os.path.join(dm, 'tools'))
spec = importlib.util.spec_from_file_location('mta', os.path.join(dm, 'games/0100BDE00862A000/patches.py'))
mta = importlib.util.module_from_spec(spec); spec.loader.exec_module(mta)
raw = bytes.fromhex(words_hex)
class FakeFn:
    def __init__(self):
        self.start = start
        self.end = start + len(raw)
        self.calls = [call_off]
        self.words = list(struct.unpack('<' + 'I' * (len(raw) // 4), raw))
cuts = mta.find_half_rate_check(FakeFn())
print(json.dumps([[start + d, o, n, w + ' [function match]'] for d, o, n, w in cuts]))
"#;
    let out = Command::new("python3")
        .args(["-B", "-c", script])
        .arg(&dm)
        .arg(func.to_string())
        .arg(0x60i64.to_string())
        .arg(&words_hex)
        .output()
        .expect("python3 failed");
    assert!(
        out.status.success(),
        "python oracle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = format!(
        "[[{}, \"{}\", \"{}\", \"{}\"]]",
        rust_cuts[0].0, rust_cuts[0].1, rust_cuts[0].2, rust_cuts[0].3
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
}

/// Full Python `nso_match.resolve` differential equivalence for all 5 rules when Python `capstone`
/// is available on the host.
#[test]
fn all_five_rules_match_python_nso_match_when_capstone_present() {
    let Some(dm) = engine_dm() else {
        ibuilder_testkit::skip("no engine tree at target/engine-sync/base-next/dm");
        return;
    };
    let has_cs = Command::new("python3")
        .args(["-c", "import capstone"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_cs {
        ibuilder_testkit::skip("python3 capstone module is not installed on this machine");
        return;
    }

    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("dyn-match-oracle");
    let _ = std::fs::create_dir_all(&tmp);
    type OracleCase<'a> = (&'a str, Vec<u8>, i64, Vec<Rule>, &'a str);
    let cases: Vec<OracleCase<'_>> = vec![
        (
            "monolith_s1",
            build_monolith_s1_image().0,
            0x4000,
            vec![monolith_s1_rule(), monolith_s2_rule()],
            "engine_patches.MATCH_CUTS['main'][-2:]",
        ),
        (
            "monolith_s2",
            build_monolith_s2_image().0,
            0x4000,
            vec![monolith_s1_rule(), monolith_s2_rule()],
            "engine_patches.MATCH_CUTS['main'][-2:]",
        ),
        (
            "sora",
            build_sora_image().0,
            0x4000,
            vec![sora_rule()],
            "[engine_patches.sora_allocator_reservation]",
        ),
        (
            "mta",
            build_mario_tennis_image().0,
            0x4000,
            vec![mario_tennis_rule()],
            "mta.MATCH_CUTS['main']",
        ),
    ];
    for (tag, bytes, text_end, rules, expr) in cases {
        let rust_cuts =
            matching::resolve(&bytes, text_end, &rules, &mut |_| {}, None, false, None).unwrap();
        let img_path = tmp.join(format!("{tag}.bin"));
        std::fs::write(&img_path, &bytes).unwrap();
        let script = format!(
            r#"
import sys, os, json, importlib.util
dm, img_path, text_end = sys.argv[1], sys.argv[2], int(sys.argv[3])
sys.path.insert(0, os.path.join(dm, 'tools'))
import engine_patches, nso_match
spec = importlib.util.spec_from_file_location('mta', os.path.join(dm, 'games/0100BDE00862A000/patches.py'))
mta = importlib.util.module_from_spec(spec); spec.loader.exec_module(mta)
img = open(img_path, 'rb').read()
cuts = nso_match.resolve(img, text_end, {expr}, report=lambda *_: None)
print(json.dumps([[o, a, b, w] for o, a, b, w in cuts], ensure_ascii=False))
"#
        );
        let out = Command::new("python3")
            .args(["-B", "-c", &script])
            .arg(&dm)
            .arg(&img_path)
            .arg(text_end.to_string())
            .output()
            .expect("python3 failed");
        assert!(
            out.status.success(),
            "{tag}: python nso_match failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rust_json: Vec<String> = rust_cuts
            .iter()
            .map(|(o, a, b, w)| format!("[{o}, \"{a}\", \"{b}\", \"{w}\"]"))
            .collect();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("[{}]", rust_json.join(", ")),
            "{tag}: Rust vs Python cuts differ"
        );
    }
}

// ============================================================================
// Frostbite 2 GiB virtual arenas (engine-wide: any game whose main has the constructor)
// ============================================================================

fn frostbite_rule() -> Rule {
    ibuilder_rewrite::patches::extra_sdk_match_cuts("main")
        .into_iter()
        .find(|r| r.name.starts_with("Frostbite 2 GiB virtual arenas"))
        .expect("the Frostbite rule is engine-wide (extra_sdk_match_cuts), not tied to one title")
}

// `mov w1 / w20 / w2, #0x80000000` as ORR and as MOVZ
const FROSTBITE_ORR: [u32; 3] = [0x3201_03e1, 0x3201_03f4, 0x3201_03e2];
const FROSTBITE_MOVZ: [u32; 3] = [0x52b0_0001, 0x52b0_0014, 0x52b0_0002];

fn build_frostbite_image() -> (Vec<u8>, i64, i64) {
    build_frostbite_image_with(FROSTBITE_ORR)
}

fn build_frostbite_image_with(loads: [u32; 3]) -> (Vec<u8>, i64, i64) {
    let mut img = SynthImage::new(0x4000, 0x8000);
    let ctor = 0x1000i64;
    let callee = 0x1800i64;
    let words = vec![
        0x5280_0741, // mov w1, #0x3a (nvnDeviceGetInteger MEMORY_POOL_PAGE_SIZE)
        NOP,
        loads[0], // mov w1, #0x80000000 (AllocateAddressRegion size)
        enc_bl(ctor + 12, callee),
        loads[1], // mov w20, #0x80000000 (virtual NVN pool descriptor)
        loads[2], // mov w2, #0x80000000 (range tracker)
        enc_bl(ctor + 24, callee),
        NOP,
        RET,
    ];
    img.add_function(ctor, &words);
    img.add_function(callee, &[NOP, RET]);
    let (bytes, text_end) = img.finish();
    (bytes, text_end, ctor)
}

#[test]
fn frostbite_arenas_shrink_in_any_game_and_stay_quiet_elsewhere() {
    let (bytes, text_end, ctor) = build_frostbite_image();
    let rule = frostbite_rule();
    assert!(rule.alias_only, "Mac hosts with a 64 GiB alias keep 2 GiB");
    // no game profile carries it any more: it would run twice for Plants vs. Zombies
    assert!(
        ibuilder_rewrite::patches::profile_match_cuts("0100C56010FD8000", "main")
            .iter()
            .all(|r| !r.name.starts_with("Frostbite"))
    );
    let mut logs = Vec::new();
    let cuts = matching::resolve(
        &bytes,
        text_end,
        &[rule],
        &mut |l| logs.push(l),
        None,
        false,
        None,
    )
    .unwrap();
    assert_eq!(cuts.len(), 3, "logs: {logs:?}");
    let got: Vec<(i64, &str, &str)> = cuts
        .iter()
        .map(|c| (c.0, c.1.as_str(), c.2.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            (ctor + 8, "e1030132", "e1030332"),
            (ctor + 16, "f4030132", "f4030332"),
            (ctor + 20, "e2030132", "e2030332"),
        ]
    );

    // a game without the constructor: no cut, no error (engine-wide rules are quiet)
    let (other, other_end, _) = build_monolith_s1_image();
    let mut logs = Vec::new();
    let cuts = matching::resolve(
        &other,
        other_end,
        &[frostbite_rule()],
        &mut |l| logs.push(l),
        None,
        false,
        None,
    )
    .unwrap();
    assert!(cuts.is_empty());
    assert!(logs.iter().all(|l| !l.contains("[RED]")), "logs: {logs:?}");

    // the page-size query without the three 2 GiB loads: no cut
    let mut partial = bytes.clone();
    partial[(ctor + 20) as usize..(ctor + 24) as usize].copy_from_slice(&NOP.to_le_bytes());
    assert!(
        matching::resolve(
            &partial,
            text_end,
            &[frostbite_rule()],
            &mut |_| {},
            None,
            false,
            None
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn frostbite_arenas_are_found_with_movz_loads_and_each_keeps_its_form() {
    // the ORR words become ORR 512 MiB, the MOVZ ones `movz wN, #0x2000, lsl #16` (0x52a40000 | rd); a function may hold both
    let mixes = [
        (FROSTBITE_ORR, ["e1030332", "f4030332", "e2030332"]),
        (FROSTBITE_MOVZ, ["0100a452", "1400a452", "0200a452"]),
        (
            [FROSTBITE_MOVZ[0], FROSTBITE_ORR[1], FROSTBITE_MOVZ[2]],
            ["0100a452", "f4030332", "0200a452"],
        ),
        (
            [FROSTBITE_ORR[0], FROSTBITE_MOVZ[1], FROSTBITE_ORR[2]],
            ["e1030332", "1400a452", "e2030332"],
        ),
    ];
    for (loads, new) in mixes {
        let (bytes, text_end, ctor) = build_frostbite_image_with(loads);
        let cuts = matching::resolve(
            &bytes,
            text_end,
            &[frostbite_rule()],
            &mut |_| {},
            None,
            false,
            None,
        )
        .unwrap();
        let got: Vec<(i64, String, &str)> = cuts
            .iter()
            .map(|c| (c.0, c.1.clone(), c.2.as_str()))
            .collect();
        let old =
            |w: u32| -> String { w.to_le_bytes().iter().map(|b| format!("{b:02x}")).collect() };
        assert_eq!(
            got,
            vec![
                (ctor + 8, old(loads[0]), new[0]),
                (ctor + 16, old(loads[1]), new[1]),
                (ctor + 20, old(loads[2]), new[2]),
            ],
            "{loads:08x?}"
        );
    }

    // `movz wN, #0x4000, lsl #16` (1 GiB) is another size: no cut
    let (bytes, text_end, _) =
        build_frostbite_image_with([FROSTBITE_MOVZ[0], 0x52a8_0014, FROSTBITE_MOVZ[2]]);
    assert!(
        matching::resolve(
            &bytes,
            text_end,
            &[frostbite_rule()],
            &mut |_| {},
            None,
            false,
            None
        )
        .unwrap()
        .is_empty()
    );
}

// Atelier Lydie & Suelle (original edition): the boot banner wait, for that profile only
// ============================================================================

#[test]
fn atelier_lydie_original_gets_the_boot_banner_cut_and_dx_keeps_one() {
    let boot = |profile: &str| -> Vec<Rule> {
        ibuilder_rewrite::patches::profile_match_cuts(profile, "main")
            .into_iter()
            .filter(|r| r.name.contains("boot system-load banner"))
            .collect()
    };
    assert_eq!(boot("01001A5014220000").len(), 1, "DX: exactly once");
    assert_eq!(boot("0100512005AD2000").len(), 1, "the original edition");
    assert!(boot("0100E2D015DEA000").is_empty(), "no other game");
    assert!(
        ibuilder_rewrite::patches::extra_sdk_match_cuts("main")
            .iter()
            .all(|r| !r.name.contains("boot system-load banner"))
    );

    // the boot scene's state 2, synthetic
    let words = [
        0x710f_9c1f, // cmp w0, #0x3e7
        0x5400_0161, // b.ne <still loading>
        0xbd40_3661, // ldr s1, [x19, #0x34]
        0x1e2e_1000, // fmov s0, #1.0
        0x1e20_2020, // fcmp s1, s0
        0x5400_00a5, // b.pl +20
        0x9000_0008, // adrp x8, ...
        0xf940_0108, // ldr x8, [x8]
        0x3940_0108, // ldrb w8, [x8]
        0x3500_0088, // cbnz w8, <return>
        0xf940_2260, // ldr x0, [x19, #0x40]
        0x5280_0068, // mov w8, #3
        0xb900_3268, // str w8, [x19, #0x30]
        RET,
    ];
    let mut img = SynthImage::new(0x4000, 0x8000);
    img.add_function(0x1000, &words);
    let (bytes, text_end) = img.finish();
    let cuts = matching::resolve(
        &bytes,
        text_end,
        &boot("0100512005AD2000"),
        &mut |_| {},
        None,
        true,
        None,
    )
    .unwrap();
    let got: Vec<(i64, &str)> = cuts.iter().map(|c| (c.0, c.2.as_str())).collect();
    assert_eq!(got, vec![(0x1000 + 36, "1f2003d5")]);
}
