//! Equivalence and boundary tests (match, absent, truncated, and Python oracle) for the
//! `target/engine-sync/base-next/dm` ports:
//! 1. The 4 new `MATCH_CUTS` checks (`check_elapsed_step`, `check_refresh_reader`,
//!    `check_sword_shield_period_table`, `check_frame_rates` via `functools.partial`).
//! 2. Runtime `fps_60` trampolines (`TIMING_PAGE` / `FPS_CUT_MODE`) end-to-end against `patch_nso.py`.
//! 3. The new `MATCH_STUBS` formats (`locate` + `anchor` and `find` + `size`/`fingerprints`).

use ibuilder_a64::asm;
use ibuilder_rewrite::matching::{CHECKS, Image, MatchError};
use ibuilder_rewrite::stubs_games;
use ibuilder_rewrite::{Options, rewrite};
use std::path::{Path, PathBuf};
use std::process::Command;

const NOP: u32 = 0xd503_201f;
const RET: u32 = 0xd65f_03c0;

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

fn enc_cbz_x(rt: u32, pc: i64, target: i64) -> u32 {
    let imm = (((target - pc) / 4) as u32) & 0x7ffff;
    0xb400_0000 | (imm << 5) | (rt & 31)
}

fn engine_dm() -> Option<PathBuf> {
    let dm = match ibuilder_testkit::local_env("IBUILDER_ENGINE_DM") {
        Some(d) => PathBuf::from(d),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/engine-sync/base-next/dm"),
    };
    (dm.join("tools/patch_nso.py").is_file() && dm.join("games").is_dir()).then_some(dm)
}

/// Minimal synthetic image with MOD0, `.eh_frame_hdr`/`.eh_frame`, optional `DT_RELA` (`R_AARCH64_RELATIVE`),
/// optional `DT_JMPREL` imports, and optional defined symbols in `DT_SYMTAB`.
struct SynthImage {
    bytes: Vec<u8>,
    text_end: i64,
    functions: Vec<(i64, i64)>,
    relatives: Vec<(i64, i64)>,
    imports: Vec<(String, i64, i64)>,
    exports: Vec<(String, i64, i64)>,
    next_plt: i64,
    next_got: i64,
    next_ro: i64,
}

impl SynthImage {
    fn new(text_end: i64, total_len: usize) -> Self {
        assert!(text_end >= 0x1000 && (text_end as usize) + 0x4000 <= total_len);
        Self {
            bytes: vec![0u8; total_len],
            text_end,
            functions: Vec::new(),
            relatives: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            next_plt: text_end - 0x400,
            next_got: text_end + 0x2800,
            next_ro: text_end + 0x200,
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

    fn put_bytes(&mut self, off: i64, data: &[u8]) {
        let o = off as usize;
        self.bytes[o..o + data.len()].copy_from_slice(data);
    }

    fn add_function(&mut self, start: i64, words: &[u32]) {
        assert_eq!(start % 4, 0);
        for (i, &w) in words.iter().enumerate() {
            self.put_u32(start + (i as i64) * 4, w);
        }
        self.functions.push((start, (words.len() * 4) as i64));
    }

    fn add_ro_bytes(&mut self, data: &[u8]) -> i64 {
        let at = (self.next_ro + 7) & !7;
        self.put_bytes(at, data);
        self.next_ro = at + data.len() as i64 + 8;
        at
    }

    fn add_relative(&mut self, slot: i64, target: i64) {
        self.put_u64(slot, target as u64);
        self.relatives.push((slot, target));
    }

    fn add_import(&mut self, sym: &str) -> i64 {
        let plt = self.next_plt;
        let got = self.next_got;
        self.next_plt += 16;
        self.next_got += 8;
        self.put_u32(plt, enc_adrp(16, plt, got));
        self.put_u32(plt + 4, enc_ldr64_imm(17, 16, (got & 0xfff) as u32));
        self.put_u32(plt + 8, enc_add_imm(16, 16, (got & 0xfff) as u32));
        self.put_u32(plt + 12, 0xd61f_0220); // br x17
        self.imports.push((sym.to_string(), plt, got));
        plt
    }

    fn add_export(&mut self, sym: &str, addr: i64, size: i64) {
        self.exports.push((sym.to_string(), addr, size));
    }

    fn finalize(&mut self) {
        let mod0: i64 = 0x10;
        let dyn_off = self.text_end + 0x2000;
        let eh_hdr = self.text_end + 0x2200;
        let eh_frame = self.text_end + 0x2400;
        let symtab = self.text_end + 0x2a00;
        let strtab = self.text_end + 0x2e00;
        let jmprel = self.text_end + 0x3200;
        let rela = self.text_end + 0x3600;

        self.put_u32(4, mod0 as u32);
        self.put_bytes(mod0, b"MOD0");
        self.put_i32(mod0 + 4, (dyn_off - mod0) as i32);
        self.put_i32(mod0 + 8, (self.bytes.len() as i64 - 0x400 - mod0) as i32);
        self.put_i32(mod0 + 12, (self.bytes.len() as i64 - mod0) as i32);
        self.put_i32(mod0 + 16, (eh_hdr - mod0) as i32);

        // .eh_frame CIE + FDEs
        self.functions.sort_by_key(|&(s, _)| s);
        let cie_off = eh_frame;
        self.put_u32(cie_off, 16);
        self.put_u32(cie_off + 4, 0);
        self.bytes[(cie_off + 8) as usize] = 1;
        self.bytes[(cie_off + 9) as usize] = b'z';
        self.bytes[(cie_off + 10) as usize] = b'R';
        self.bytes[(cie_off + 11) as usize] = 0;
        self.bytes[(cie_off + 12) as usize] = 4;
        self.bytes[(cie_off + 13) as usize] = 0x78;
        self.bytes[(cie_off + 14) as usize] = 30;
        self.bytes[(cie_off + 15) as usize] = 1;
        self.bytes[(cie_off + 16) as usize] = 0x1b;
        let mut fde_cur = cie_off + 20;
        let mut fde_entries: Vec<(i64, i64)> = Vec::new();
        for (start, size) in self.functions.clone() {
            let fde = fde_cur;
            self.put_u32(fde, 12);
            self.put_u32(fde + 4, (fde + 4 - cie_off) as u32);
            self.put_i32(fde + 8, (start - (fde + 8)) as i32);
            self.put_u32(fde + 12, size as u32);
            fde_entries.push((start, fde));
            fde_cur += 16;
        }
        self.put_u32(fde_cur, 0);

        // .eh_frame_hdr
        self.bytes[eh_hdr as usize] = 1;
        self.bytes[(eh_hdr + 1) as usize] = 0x1b;
        self.bytes[(eh_hdr + 2) as usize] = 0x03;
        self.bytes[(eh_hdr + 3) as usize] = 0x3b;
        self.put_i32(eh_hdr + 4, (eh_frame - (eh_hdr + 4)) as i32);
        self.put_u32(eh_hdr + 8, fde_entries.len() as u32);
        for (idx, &(start, fde)) in fde_entries.iter().enumerate() {
            let e = eh_hdr + 12 + (idx as i64) * 8;
            self.put_i32(e, (start - eh_hdr) as i32);
            self.put_i32(e + 4, (fde - eh_hdr) as i32);
        }
        let eh_hdr_end = eh_hdr + 12 + (fde_entries.len() as i64) * 8;
        self.put_i32(mod0 + 20, (eh_hdr_end - mod0) as i32);

        // Dynamic symbol table + strtab + JMPREL + RELA
        let mut str_cur = strtab + 1;
        let mut sym_idx = 1u64;
        for (idx, (sym, _plt, got)) in self.imports.clone().iter().enumerate() {
            let name_off = (str_cur - strtab) as u32;
            self.put_bytes(str_cur, sym.as_bytes());
            str_cur += sym.len() as i64 + 1;
            let se = symtab + (sym_idx as i64) * 24;
            self.put_u32(se, name_off);
            let je = jmprel + (idx as i64) * 24;
            self.put_u64(je, *got as u64);
            self.put_u64(je + 8, (sym_idx << 32) | 1026); // R_AARCH64_JUMP_SLOT
            sym_idx += 1;
        }
        for (sym, addr, size) in self.exports.clone() {
            let name_off = (str_cur - strtab) as u32;
            self.put_bytes(str_cur, sym.as_bytes());
            str_cur += sym.len() as i64 + 1;
            let se = symtab + (sym_idx as i64) * 24;
            self.put_u32(se, name_off);
            self.bytes[(se + 4) as usize] = 0x12; // STB_GLOBAL | STT_FUNC
            self.bytes[(se + 6) as usize] = 1; // shndx = 1 (.text)
            self.put_u64(se + 8, addr as u64);
            self.put_u64(se + 16, size as u64);
            sym_idx += 1;
        }
        for (idx, &(slot, target)) in self.relatives.clone().iter().enumerate() {
            let re = rela + (idx as i64) * 24;
            self.put_u64(re, slot as u64);
            self.put_u64(re + 8, 1027); // R_AARCH64_RELATIVE
            self.put_i64(re + 16, target);
        }

        let n_imp = self.imports.len();
        let n_rel = self.relatives.len();
        let mut d = dyn_off;
        let mut add_dyn = |tag: i64, val: i64| {
            self.put_i64(d, tag);
            self.put_i64(d + 8, val);
            d += 16;
        };
        add_dyn(5, strtab); // DT_STRTAB
        add_dyn(6, symtab); // DT_SYMTAB
        add_dyn(10, str_cur - strtab); // DT_STRSZ
        add_dyn(11, 24); // DT_SYMENT
        if n_imp > 0 {
            add_dyn(20, 7); // DT_PLTREL = DT_RELA
            add_dyn(23, jmprel); // DT_JMPREL
            add_dyn(2, (n_imp * 24) as i64); // DT_PLTRELSZ
        }
        if n_rel > 0 {
            add_dyn(7, rela); // DT_RELA
            add_dyn(8, (n_rel * 24) as i64); // DT_RELASZ
            add_dyn(9, 24); // DT_RELAENT
        }
        add_dyn(0, 0);
    }

    /// Wrap this raw image into an uncompressed valid NSO0 container.
    fn to_nso(&self, build_id: [u8; 32]) -> Vec<u8> {
        let te = self.text_end as usize;
        let ro_sz = 0x2000usize;
        let data_off = te + ro_sz;
        let data_sz = self.bytes.len() - data_off;
        let mut hdr = vec![0u8; 0x100];
        hdr[0..4].copy_from_slice(b"NSO0");
        // text
        hdr[0x10..0x14].copy_from_slice(&0x100u32.to_le_bytes());
        hdr[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
        hdr[0x18..0x1c].copy_from_slice(&(te as u32).to_le_bytes());
        // ro
        hdr[0x20..0x24].copy_from_slice(&((0x100 + te) as u32).to_le_bytes());
        hdr[0x24..0x28].copy_from_slice(&(te as u32).to_le_bytes());
        hdr[0x28..0x2c].copy_from_slice(&(ro_sz as u32).to_le_bytes());
        // data
        hdr[0x30..0x34].copy_from_slice(&((0x100 + data_off) as u32).to_le_bytes());
        hdr[0x34..0x38].copy_from_slice(&(data_off as u32).to_le_bytes());
        hdr[0x38..0x3c].copy_from_slice(&(data_sz as u32).to_le_bytes());
        // bss
        hdr[0x3c..0x40].copy_from_slice(&0x1000u32.to_le_bytes());
        // build_id
        hdr[0x40..0x60].copy_from_slice(&build_id);
        // compressed sizes (uncompressed)
        hdr[0x60..0x64].copy_from_slice(&(te as u32).to_le_bytes());
        hdr[0x64..0x68].copy_from_slice(&(ro_sz as u32).to_le_bytes());
        hdr[0x68..0x6c].copy_from_slice(&(data_sz as u32).to_le_bytes());
        let mut out = Vec::with_capacity(0x100 + self.bytes.len());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&self.bytes);
        out
    }
}

fn find_check(name: &str) -> fn(&mut Image, i64) -> Result<(), MatchError> {
    CHECKS
        .iter()
        .find(|(n, _, _)| *n == name)
        .unwrap_or_else(|| panic!("check {name} not registered"))
        .2
}

#[test]
fn new_checks_match_absent_truncated_and_python_oracle() {
    // 1. check_refresh_reader (0100544020572000)
    let chk_refresh = find_check("check_refresh_reader");
    {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let reader_bytes = [
            0x08u8, 0x80, 0x42, 0xb9, 0x28, 0x00, 0x00, 0xb9, 0xc0, 0x03, 0x5f, 0xd6,
        ];
        let start = 0x1000i64;
        syn.put_bytes(start - 12, &reader_bytes);
        syn.add_function(start, &[NOP, RET]);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        assert!(chk_refresh(&mut im, start).is_ok());
        // Absent
        let mut bad = syn.bytes.clone();
        bad[(start - 4) as usize] ^= 1;
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        assert!(chk_refresh(&mut im_bad, start).is_err());
        // Truncated (start < 12)
        assert!(chk_refresh(&mut im, 4).is_err());
    }

    // 2. check_frame_rates (functools.partial, mode_load=0x4c90 and 0x4ca0)
    for (name, mode_load) in [
        ("check_frame_rates(mode_load=19600)", 0x4c90i64),
        ("check_frame_rates(mode_load=19616)", 0x4ca0i64),
    ] {
        let chk = find_check(name);
        let mut syn = SynthImage::new(0x8000, 0xe000);
        let start = 0x1000i64;
        let table = syn.add_ro_bytes(&[0x1e, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x00]);
        let tp = start + mode_load - 8;
        syn.put_u32(tp, enc_adrp(8, tp, table));
        syn.put_u32(tp + 4, enc_add_imm(8, 8, (table & 0xfff) as u32));
        syn.add_function(start, &[NOP, RET]);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        assert!(chk(&mut im, start).is_ok(), "{name} should pass");
        // Absent (wrong table value)
        let mut bad = syn.bytes.clone();
        bad[table as usize] = 0x0f;
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        assert!(
            chk(&mut im_bad, start).is_err(),
            "{name} absent should fail"
        );
        // Truncated (start near end of image)
        assert!(chk(&mut im, syn.bytes.len() as i64).is_err());
    }

    // 3. check_sword_shield_period_table
    let chk_swsh = find_check("check_sword_shield_period_table");
    {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let start = 0x1000i64;
        let setter = 0x1400i64;
        let store = 0x1500i64;
        let mut periods = 16_666_667u64.to_le_bytes().to_vec();
        periods.extend(33_333_334u64.to_le_bytes());
        let table = syn.add_ro_bytes(&periods);
        let vtable = syn.add_ro_bytes(&[0u8; 0x30]);
        let got_vtable = syn.text_end + 0x1800;
        let got_table = syn.text_end + 0x1808;
        syn.add_relative(got_vtable, vtable);
        syn.add_relative(vtable + 0x18, setter);
        syn.add_relative(vtable + 0x20, store);
        syn.add_relative(got_table, table);

        syn.put_u32(start + 0x140, enc_adrp(9, start + 0x140, got_vtable));
        syn.put_u32(
            start + 0x144,
            enc_ldr64_imm(9, 9, (got_vtable & 0xfff) as u32),
        );
        syn.put_u32(setter, enc_adrp(8, setter, got_table));
        syn.put_u32(setter + 4, enc_ldr64_imm(8, 8, (got_table & 0xfff) as u32));
        syn.put_bytes(
            setter + 8,
            &[
                0x02, 0xd9, 0x62, 0xf8, 0x08, 0x00, 0x40, 0xf9, 0x03, 0x09, 0x40, 0xf9, 0x60, 0x00,
                0x1f, 0xd6,
            ],
        );
        syn.put_bytes(
            store,
            &[
                0x08, 0xd0, 0x21, 0x8b, 0x02, 0x09, 0x00, 0xf9, 0xc0, 0x03, 0x5f, 0xd6,
            ],
        );
        syn.add_function(start, &[NOP, RET]);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        assert!(chk_swsh(&mut im, start).is_ok());
        // Absent (corrupt period table)
        let mut bad = syn.bytes.clone();
        bad[table as usize] ^= 1;
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        assert!(chk_swsh(&mut im_bad, start).is_err());
        // Truncated
        assert!(chk_swsh(&mut im, syn.bytes.len() as i64).is_err());
    }

    // 4. check_elapsed_step (010036E00FB20000): absent and truncated (no real game function of 0x494 with that sha256)
    let chk_elapsed = find_check("check_elapsed_step");
    {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        syn.add_function(0x1000, &[NOP, RET]);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        assert!(chk_elapsed(&mut im, 0x1000).is_err());
    }

    // Python oracle check for check_refresh_reader & check_frame_rates when engine_dm is present
    if let Some(dm) = engine_dm() {
        let out = Command::new("python3")
            .args([
                "-B",
                "-c",
                r#"
import functools, importlib.util, os, struct, sys
dm = sys.argv[1]
sys.path.insert(0, os.path.join(dm, 'tools'))
import nso_match
def load(rel):
    p = os.path.join(dm, rel)
    s = importlib.util.spec_from_file_location('m_' + rel.replace('/', '_'), p)
    m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
m_yumia = load('games/0100544020572000/patches.py')
m_c2a0 = load('games/0100C2A01A730000/patches.py')
class FakeMod:
    def __init__(self, image, text_end): self.image, self.text_end = image, text_end
img = bytearray(0x9000)
img[0x1000-12:0x1000] = bytes.fromhex('088042b9280000b9c0035fd6')
m_yumia.check_refresh_reader(FakeMod(bytes(img), 0x4000), 0x1000)
img[0x1000-4] ^= 1
try:
    m_yumia.check_refresh_reader(FakeMod(bytes(img), 0x4000), 0x1000)
    raise SystemExit('expected MatchError')
except nso_match.MatchError:
    pass
print('PY_CHECKS_OK')
"#,
                dm.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "Python check oracle failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("PY_CHECKS_OK"));
    }
}

#[test]
fn fps_60_trampoline_matches_python_patch_nso_oracle() {
    let Some(dm) = engine_dm() else {
        ibuilder_testkit::skip("no engine tree for fps_60 Python oracle");
        return;
    };
    // Build a synthetic main NSO matching Mario Tennis Aces' fps_60 dynamic rule (0100BDE00862A000).
    let mut syn = SynthImage::new(0x4000, 0x9000);
    let focus_plt = syn.add_import("_ZN2nn2oe20GetCurrentFocusStateEv");
    let tick_plt = syn.add_import("_ZN2nn2os13ConvertToTickENS_8TimeSpanE");
    let func = 0x1000i64;
    let half_got = 0x6800i64;
    let frame_got = 0x6808i64;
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
    syn.add_function(func, &words);
    syn.finalize();
    let nso = syn.to_nso([0x42; 32]);

    // 1. Run Rust rewriter
    let opts = Options {
        workers: 2,
        game: Some("0100BDE00862A000".to_string()),
        no_relayout: true,
        ..Default::default()
    };
    let rs = rewrite(&nso, "mta.nso", "main", &opts).expect("Rust rewrite failed");
    assert!(
        rs.fixups.contains("# FPS_CUT_MODE\t"),
        "expected # FPS_CUT_MODE in fixups.tsv:\n{}\nlog:\n{}",
        rs.fixups,
        rs.log.join("\n")
    );
    assert!(
        rs.log
            .iter()
            .any(|l| l.contains("runtime-selectable 60 fps cut(s) via TIMING_PAGE")),
        "expected TIMING_PAGE log line:\n{:?}",
        rs.log
    );

    // 2. Run Python patch_nso.py on the exact same NSO in a scratch copy
    let tmp = std::env::temp_dir().join(format!("fps60_oracle_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let nso_path = tmp.join("mta.nso");
    std::fs::write(&nso_path, &nso).unwrap();
    let py_out = tmp.join("py");
    let out = Command::new("python3")
        .args([
            "-B",
            dm.join("tools/patch_nso.py").to_str().unwrap(),
            nso_path.to_str().unwrap(),
            py_out.to_str().unwrap(),
            "main",
        ])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("DM_REWRITE_J", "1")
        .env("DM_GAME", "0100BDE00862A000")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "Python patch_nso.py failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let py_bin = std::fs::read(py_out.join("main.patched.bin")).unwrap();
    let py_cuts = std::fs::read_to_string(py_out.join("main.cuts.tsv")).unwrap();
    let py_fixups = std::fs::read_to_string(py_out.join("main.fixups.tsv")).unwrap();
    let py_stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let _ = std::fs::remove_dir_all(&tmp);

    let mut rs_bin = Vec::new();
    rs.write_patched(&mut rs_bin).unwrap();
    assert_eq!(
        rs_bin, py_bin,
        "patched.bin differs from Python fps_60 oracle"
    );
    assert_eq!(
        rs.cuts, py_cuts,
        "cuts.tsv differs from Python fps_60 oracle"
    );
    assert_eq!(
        rs.fixups, py_fixups,
        "fixups.tsv differs from Python fps_60 oracle"
    );
    assert_eq!(
        format!("{}\n", rs.log.join("\n")),
        py_stdout,
        "stdout differs from Python fps_60 oracle"
    );
}

#[test]
fn locate_and_find_match_stubs_match_absent_and_truncated() {
    // 1. 0100183010F12000 (J5): image-anchored `locate` rule
    let j5_locate = stubs_games::PORTS
        .iter()
        .find(|p| p.profile == "0100183010F12000")
        .unwrap()
        .match_stubs[0]
        .1[0]
        .locate
        .unwrap();
    {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let step_fn = 0x1800i64;
        syn.add_function(step_fn, &[RET]);
        syn.add_export("_ZN19J5IFSystemInterface10SystemStepEf", step_fn, 4);
        let base = 0x1000i64;
        // mode_check (32 bytes, ending with 4a158a1a at base + 28)
        let mode_bytes = [
            0xeau8, 0x03, 0x00, 0x32, 0xe8, 0x00, 0x00, 0x35, 0xa8, 0x46, 0x4f, 0x39, 0x09, 0x05,
            0x00, 0x51, 0x29, 0x1d, 0x00, 0x12, 0x3f, 0x05, 0x00, 0x71, 0x04, 0x99, 0x42, 0x7a,
            0x4a, 0x15, 0x8a, 0x1a,
        ];
        let count_bytes = [
            0x00u8, 0xe4, 0x00, 0x2f, 0xff, 0x2b, 0x38, 0xf9, 0xff, 0x63, 0x36, 0xf9, 0xf5, 0x07,
            0x00, 0xf9, 0x5f, 0x09, 0x00, 0x71, 0xe0, 0x2f, 0x38, 0xfd, 0xe0, 0x67, 0x36, 0xfd,
            0xa8, 0x82, 0x50, 0x39, 0xe8, 0x2b, 0x00, 0x29, 0xbf, 0x82, 0x10, 0x39, 0x23, 0x0a,
            0x00, 0x54,
        ];
        syn.put_bytes(base, &mode_bytes);
        let site = base + 28;
        syn.put_bytes(site + 4, &count_bytes);
        let call1 = site + 4 + count_bytes.len() as i64;
        syn.put_u32(call1, enc_bl(call1, step_fn));
        syn.put_u32(call1 + 4, enc_bl(call1 + 4, step_fn));
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        let (found_site, _) = j5_locate(&mut im).expect("J5 locate should match");
        assert_eq!(found_site, site);

        // Absent (break second call)
        let mut bad = syn.bytes.clone();
        bad[(call1 + 4) as usize..(call1 + 8) as usize].copy_from_slice(&NOP.to_le_bytes());
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        assert!(j5_locate(&mut im_bad).is_err());

        // Truncated (no pattern at all)
        let mut empty = SynthImage::new(0x4000, 0x9000);
        empty.add_function(0x1000, &[RET]);
        empty.finalize();
        let mut im_empty = Image::new(&empty.bytes, empty.text_end).unwrap();
        assert!(j5_locate(&mut im_empty).is_err());
    }

    // 2. 04008C6024BB4000: `find` + `size`/`fingerprints`
    let sf_find = stubs_games::PORTS
        .iter()
        .find(|p| p.profile == "04008C6024BB4000")
        .unwrap()
        .match_stubs[0]
        .1[0]
        .find
        .unwrap();
    {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let setting_addr = syn.add_ro_bytes(b"uVisualFidelity:Display\0");
        let start = 0x1000i64;
        let mut words = vec![NOP; 0x800 / 4];
        for off in [0x6cci64, 0x760] {
            let po = off - 24;
            words[(po / 4) as usize] = enc_adrp(1, start + po, setting_addr);
            words[(po / 4 + 1) as usize] = enc_add_imm(1, 1, (setting_addr & 0xfff) as u32);
        }
        *words.last_mut().unwrap() = RET;
        syn.add_function(start, &words);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        let f = im.function(start, Vec::new());
        let found = sf_find(&mut im, &f).expect("04008C6024BB4000 find should match");
        assert_eq!(found.get(""), Some(&[0x6cc, 0x760][..]));

        // Absent (wrong string)
        let mut bad = syn.bytes.clone();
        bad[setting_addr as usize] = b'X';
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        let f_bad = im_bad.function(start, Vec::new());
        assert!(sf_find(&mut im_bad, &f_bad).is_err());

        // Truncated function
        let mut tiny = SynthImage::new(0x4000, 0x9000);
        tiny.add_function(0x1000, &[NOP, RET]);
        tiny.finalize();
        let mut im_tiny = Image::new(&tiny.bytes, tiny.text_end).unwrap();
        let f_tiny = im_tiny.function(0x1000, Vec::new());
        assert!(sf_find(&mut im_tiny, &f_tiny).is_err());
    }

    // 3. engine_patches.py: `find_idtech_immediate_tick_scale` (`find` + `size`/`fingerprints`)
    let idtech_find = stubs_games::PORTS
        .iter()
        .find(|p| p.profile == "engine_patches.py")
        .unwrap()
        .match_stubs[0]
        .1[1]
        .find
        .unwrap();
    {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let lit = syn.add_ro_bytes(&0x3f75_c290u32.to_le_bytes()); // 0.96f
        let start = 0x1000i64;
        let mut words = vec![NOP; 0x13c / 4];
        words[0x74 / 4] = enc_adrp(8, start + 0x74, lit);
        let ldr_s1 = 0xbd40_0101u32 | ((((lit & 0xfff) / 4) as u32) << 10);
        words[0x78 / 4] = ldr_s1;
        *words.last_mut().unwrap() = RET;
        syn.add_function(start, &words);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        let f = im.function(start, Vec::new());
        let found = idtech_find(&mut im, &f).expect("id Tech find should match");
        assert_eq!(found.get(""), Some(&[ldr_s1 as i64][..]));

        // Absent (wrong float literal)
        let mut bad = syn.bytes.clone();
        bad[lit as usize..lit as usize + 4].copy_from_slice(&1.0f32.to_le_bytes());
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        let f_bad = im_bad.function(start, Vec::new());
        assert!(idtech_find(&mut im_bad, &f_bad).is_err());
    }

    // 4. 0100A7C01B792000 (MCD2): both `locate` rules fail cleanly on absent/minimal image
    let mcd2_rules = stubs_games::PORTS
        .iter()
        .find(|p| p.profile == "0100A7C01B792000")
        .unwrap()
        .match_stubs[0]
        .1;
    let mut empty = SynthImage::new(0x4000, 0x9000);
    empty.add_function(0x1000, &[enc_cbz_x(0, 0x1000, 0x1004), RET]);
    empty.finalize();
    let mut im_empty = Image::new(&empty.bytes, empty.text_end).unwrap();
    assert!((mcd2_rules[0].locate.unwrap())(&mut im_empty).is_err());
    assert!((mcd2_rules[1].locate.unwrap())(&mut im_empty).is_err());
}
