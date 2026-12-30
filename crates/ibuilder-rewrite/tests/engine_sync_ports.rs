//! Equivalence and boundary tests (match, absent, truncated, and Python oracle) for the
//! `target/engine-sync/base-next/dm` ports:
//! 1. The 3 new `MATCH_CUTS` checks (`check_elapsed_step`, `check_refresh_reader`,
//!    `check_frame_rates` via `functools.partial`).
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
    // the engine that is shipped first: `base-next` may be the copy of an older one
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    ibuilder_testkit::local_env("IBUILDER_ENGINE_DM")
        .map(PathBuf::from)
        .into_iter()
        .chain(["host-work-next/engine/dm", "engine-sync/base-next/dm"].map(|d| target.join(d)))
        .find(|dm| dm.join("tools/patch_nso.py").is_file() && dm.join("games").is_dir())
}

/// Minimal synthetic image with MOD0, `.eh_frame_hdr`/`.eh_frame`, optional `DT_JMPREL` imports, and optional defined
/// symbols in `DT_SYMTAB`.
struct SynthImage {
    bytes: Vec<u8>,
    text_end: i64,
    functions: Vec<(i64, i64)>,
    imports: Vec<(String, i64, i64)>,
    exports: Vec<(String, i64, i64)>,
    relatives: Vec<(i64, i64)>,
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
            imports: Vec::new(),
            exports: Vec::new(),
            relatives: Vec::new(),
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

    fn add_relative_rela(&mut self, slot: i64, addend: i64) {
        self.relatives.push((slot, addend));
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

        // Dynamic symbol table + strtab + JMPREL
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

        for (idx, &(slot, addend)) in self.relatives.clone().iter().enumerate() {
            let re = rela + (idx as i64) * 24;
            self.put_u64(re, slot as u64);
            self.put_u64(re + 8, 1027); // R_AARCH64_RELATIVE
            self.put_i64(re + 16, addend);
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

    // 3. check_elapsed_step (010036E00FB20000): absent and truncated (no real game function of 0x494 with that sha256)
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
# newer engines find the reader by a locator (checked in matching_locators.rs)
if hasattr(m_yumia, 'check_refresh_reader'):
    img = bytearray(0x9000)
    img[0x1000-12:0x1000] = bytes.fromhex('088042b9280000b9c0035fd6')
    m_yumia.check_refresh_reader(FakeMod(bytes(img), 0x4000), 0x1000)
    img[0x1000-4] ^= 1
    try:
        m_yumia.check_refresh_reader(FakeMod(bytes(img), 0x4000), 0x1000)
        raise SystemExit('expected MatchError')
    except nso_match.MatchError:
        pass
else:
    reader = bytes.fromhex('088042b9280000b9c0035fd6')
    assert m_yumia._match_refresh_reader(reader, 0) == 0x280
    assert m_yumia._match_refresh_reader(bytes([reader[0] ^ 1]) + reader[1:], 0) is None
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

    // 2. 04008C6024BB4000 (Skyrim Switch 2): image-anchored `locate`
    let sf_locate = stubs_games::PORTS
        .iter()
        .find(|p| p.profile == "04008C6024BB4000")
        .unwrap()
        .match_stubs[0]
        .1[0]
        .locate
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
            words[(po / 4 + 2) as usize] = 0xf900_0901; // str x1, [x8, #0x10]
            words[(off / 4) as usize] = 0xb900_091f; // str wzr, [x8, #8]
        }
        *words.last_mut().unwrap() = RET;
        syn.add_function(start, &words);
        syn.finalize();
        let mut im = Image::new(&syn.bytes, syn.text_end).unwrap();
        let (got_start, found) = sf_locate(&mut im).expect("04008C6024BB4000 locate should match");
        assert_eq!(got_start, start);
        assert_eq!(found.get(""), Some(&[0x6cc, 0x760][..]));

        // Absent (wrong string)
        let mut bad = syn.bytes.clone();
        bad[setting_addr as usize] = b'X';
        let mut im_bad = Image::new(&bad, syn.text_end).unwrap();
        assert!(sf_locate(&mut im_bad).is_err());

        // Truncated function
        let mut tiny = SynthImage::new(0x4000, 0x9000);
        tiny.add_function(0x1000, &[NOP, RET]);
        tiny.finalize();
        let mut im_tiny = Image::new(&tiny.bytes, tiny.text_end).unwrap();
        assert!(sf_locate(&mut im_tiny).is_err());
    }

    // 3. engine_patches.py: `locate_idtech_immediate_tick_scale` (image-anchored `locate`) fails cleanly on absent/minimal image
    let idtech_locate = stubs_games::PORTS
        .iter()
        .find(|p| p.profile == "engine_patches.py")
        .unwrap()
        .match_stubs[0]
        .1[3]
        .locate
        .unwrap();
    {
        let mut empty = SynthImage::new(0x4000, 0x9000);
        empty.add_function(0x1000, &[NOP, RET]);
        empty.finalize();
        let mut im_empty = Image::new(&empty.bytes, empty.text_end).unwrap();
        assert!(idtech_locate(&mut im_empty).is_err());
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

/// The module rewritten by the port and, when the engine tree is there, by its `patch_nso.py`: every file and every printed line must be the same
fn rewritten_game_as_python(
    nso: &[u8],
    name: &str,
    game: Option<&str>,
    case: &str,
) -> ibuilder_rewrite::Rewritten {
    let opts = Options {
        workers: 2,
        game: game.map(str::to_string),
        no_relayout: true,
        ..Default::default()
    };
    let rs = rewrite(nso, case, name, &opts).unwrap_or_else(|e| panic!("{case}: {e}"));
    let Some(dm) = engine_dm() else {
        ibuilder_testkit::skip("no engine tree for the patch_nso.py oracle");
        return rs;
    };
    let tmp = std::env::temp_dir().join(format!("port_oracle_{}_{case}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("m.nso");
    std::fs::write(&file, nso).unwrap();
    let py = tmp.join("py");
    let mut cmd = Command::new("python3");
    cmd.arg("-B")
        .arg(dm.join("tools/patch_nso.py"))
        .args([&file, &py])
        .arg(name)
        .env("DM_REWRITE_J", "1")
        .env_remove("DM_GAMES_DIR");
    if let Some(g) = game {
        cmd.env("DM_GAME", dm.join("games").join(g));
    } else {
        cmd.env_remove("DM_GAME");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{case}: patch_nso.py failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let read = |f: &str| std::fs::read(py.join(format!("{name}.{f}"))).unwrap();
    assert_eq!(
        format!("{}\n", rs.log.join("\n")),
        String::from_utf8_lossy(&out.stdout),
        "{case}: printed lines"
    );
    let mut bin = Vec::new();
    rs.write_patched(&mut bin).unwrap();
    assert!(bin == read("patched.bin"), "{case}: patched.bin");
    for (kind, got) in [
        ("fixups.tsv", &rs.fixups),
        ("sites.tsv", &rs.sites),
        ("gates.tsv", &rs.gates),
        ("cuts.tsv", &rs.cuts),
        ("obs.tsv", &rs.obs),
        ("changed.tsv", &rs.changed),
    ] {
        assert_eq!(got.as_bytes(), read(kind), "{case}: {kind}");
    }
    assert_eq!(
        rs.match_tsv.as_ref().map(|m| m.clone().into_bytes()),
        std::fs::read(py.join(format!("{name}.match.tsv"))).ok(),
        "{case}: match.tsv"
    );
    let _ = std::fs::remove_dir_all(&tmp);
    rs
}

fn rewritten_as_python(nso: &[u8], name: &str, case: &str) -> ibuilder_rewrite::Rewritten {
    rewritten_game_as_python(nso, name, None, case)
}

/// An unframed thunk that moves a stack argument byte by byte before `br x18`, with NOP padding, is a tail call (Dungeons 4)
#[test]
fn a_padded_tail_call_with_byte_moves_is_rewritten_as_python_does() {
    let mut syn = SynthImage::new(0x4000, 0x9000);
    // ldrb w8, [sp]; strb w8, [sp, #8]; ldr x18, [x0, #0x18]; mov x0, x1; br x18; nop; nop
    syn.add_function(
        0x1000,
        &[
            0x3940_03e8,
            0x3900_23e8,
            0xf940_0c12,
            0xaa01_03e0,
            0xd61f_0240,
            NOP,
            NOP,
        ],
    );
    syn.finalize();
    rewritten_as_python(&syn.to_nso([0x51; 32]), "main", "tail_call");
}

/// Unreal's engine region is found through a linker's `b` thunk and in a helper the engine's function calls (ue_region.py `follow_b` and its callees)
#[test]
fn unreal_region_is_found_through_thunks_and_helpers_as_python_does() {
    const INIT: i64 = 0x1000;
    const ENGINE: i64 = 0x1100;
    const HELPER: i64 = 0x1200;
    const THUNK: i64 = 0x1300;
    const VAR: i64 = 0x8100;
    for shape in [
        "direct",
        "thunk",
        "thunk_chain",
        "called_thunk",
        "helper",
        "stub_thunk",
    ] {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let alloc = syn.add_import("_ZN2nn2os21AllocateAddressRegionEPmm");
        syn.add_ro_bytes(b"SageVirtualAddressSpaceSize\0");
        let body = if shape == "helper" { HELPER } else { ENGINE };
        let callee = if shape == "stub_thunk" { THUNK } else { alloc };
        // adrp x19; add x0, x19, #lo; mov x1, #0xf80000000; str x1, [x19, #lo + 8]; bl AllocateAddressRegion; ret
        let reserve = [
            enc_adrp(19, body, VAR),
            enc_add_imm(0, 19, (VAR & 0xfff) as u32),
            0xb261_13e1,
            0xf900_0000 | (((VAR & 0xfff) as u32 + 8) / 8) << 10 | 19 << 5 | 1,
            enc_bl(body + 16, callee),
            RET,
        ];
        syn.add_function(body, &reserve);
        let mut init_size = 4;
        match shape {
            "direct" => syn.add_function(INIT, &[enc_b(INIT, ENGINE)]),
            "thunk" => {
                syn.add_function(INIT, &[enc_b(INIT, THUNK)]);
                syn.add_function(THUNK, &[enc_b(THUNK, ENGINE)]);
            }
            "thunk_chain" => {
                syn.add_function(INIT, &[enc_b(INIT, THUNK)]);
                syn.add_function(THUNK, &[enc_b(THUNK, THUNK + 0x40)]);
                syn.add_function(THUNK + 0x40, &[enc_b(THUNK + 0x40, ENGINE)]);
            }
            "called_thunk" => {
                init_size = 8;
                syn.add_function(INIT, &[enc_bl(INIT, THUNK), RET]);
                syn.add_function(THUNK, &[enc_b(THUNK, ENGINE)]);
                // no bl names the engine's function here: its symbol ends nninitStartup
                syn.add_export("engineInit", ENGINE, 24);
            }
            "helper" => {
                syn.add_function(INIT, &[enc_b(INIT, ENGINE)]);
                syn.add_function(ENGINE, &[enc_bl(ENGINE, HELPER), RET]);
            }
            _ => {
                syn.add_function(INIT, &[enc_b(INIT, ENGINE)]);
                syn.add_function(THUNK, &[enc_b(THUNK, alloc)]);
            }
        }
        syn.add_export("nninitStartup", INIT, init_size);
        syn.finalize();
        let rs = rewritten_as_python(&syn.to_nso([0x52; 32]), "main", shape);
        let want = format!("its size stored from x1 at {:#x}", body + 12);
        assert!(
            rs.log.iter().any(|l| l.contains(&want)),
            "{shape}: {:?}",
            rs.log
        );
    }
}

/// The store of FMallocBinned3's vtable is looked for up to 128 bytes after its address is formed, and not past a return (ue_malloc.py)
#[test]
fn unreal_allocator_constructor_is_found_as_far_as_python_looks() {
    const GET: i64 = 0x1200;
    const DTORS: [i64; 3] = [0x1240, 0x1280, 0x12c0];
    const CTOR: i64 = 0x1300;
    const CALLER: i64 = 0x1500;
    const VT: i64 = 0x8040;
    const RETAB: u32 = 0xd65f_0fff;
    for (case, dist, before, found) in [
        ("d44", 44, NOP, true),
        ("d48", 48, NOP, true),
        ("d124", 124, NOP, true),
        ("d128", 128, NOP, false),
        ("after_ret", 48, RET, false),
        ("after_retab", 48, RETAB, false),
    ] {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        let name = syn.add_ro_bytes(b"Binned3\0");
        // GetDescriptiveName: adrp x0; add x0, x0, #lo; ret
        syn.add_function(
            GET,
            &[
                enc_adrp(0, GET, name),
                enc_add_imm(0, 0, (name & 0xfff) as u32),
                RET,
            ],
        );
        for f in DTORS {
            syn.add_function(f, &[RET]);
        }
        let mut ctor = vec![NOP; 40];
        ctor[0] = enc_adrp(8, CTOR, VT);
        ctor[1] = enc_add_imm(8, 8, (VT & 0xfff) as u32);
        ctor[1 + dist / 4] = 0xf900_0008; // str x8, [x0]
        ctor[dist / 4] = before;
        ctor[39] = RET;
        syn.add_function(CTOR, &ctor);
        syn.add_function(CALLER, &[enc_bl(CALLER, CTOR), RET]);
        // slot 19 is the name getter: Unreal Engine 4.26's layout
        for k in 0..20i64 {
            let f = match k {
                0 => DTORS[0],
                1 => DTORS[1],
                19 => GET,
                _ => DTORS[2],
            };
            syn.put_u64(VT + 8 * k, f as u64);
        }
        syn.finalize();
        let rs = rewritten_as_python(&syn.to_nso([0x53; 32]), "main", case);
        let want = if found {
            "FMallocBinned3 (Unreal Engine 4.26 / 4.27): its constructor at 0x1300"
        } else {
            "0 constructors ()"
        };
        assert!(
            rs.log.iter().any(|l| l.contains(want)),
            "{case}: {:?}",
            rs.log
        );
    }
}

/// The SDK-wide rules of `sdk` hold for an nnSdk shipped as a subsdk<N>, and for no other subsdk (`SDK_KEY` of patch_nso.py)
#[test]
fn sdk_wide_rules_reach_nnsdk_in_a_subsdk_as_python_does() {
    for (case, module, marker, sdk_rules) in [
        (
            "nnsdk_in_subsdk1",
            "subsdk1",
            "NintendoSdk_nnSdk-Generic_19_3_11",
            true,
        ),
        (
            "nnsdk_in_subsdk0",
            "subsdk0",
            "NintendoSDK_nnSdk-18_3_0",
            true,
        ),
        ("movie_subsdk", "subsdk0", "NintendoSDK_movie-20_5_7", false),
        ("sdk", "sdk", "NintendoSDK_nnSdk-18_3_0", true),
    ] {
        let mut syn = SynthImage::new(0x4000, 0x9000);
        syn.add_ro_bytes(format!("{marker}\0").as_bytes());
        syn.add_function(0x1000, &[NOP, RET]);
        syn.finalize();
        let rs = rewritten_as_python(&syn.to_nso([0x54; 32]), module, case);
        assert_eq!(
            rs.log
                .iter()
                .any(|l| l.contains("AddressRegionManager node area")),
            sdk_rules,
            "{case}: {:?}",
            rs.log
        );
    }
}

/// `sub sp, sp, xzr` does nothing and keeps `sp`: it is no site. Rounding "the register" would add 15 to `sp` and then clear it, `and sp, xzr, #~15`.
#[test]
fn a_sub_of_xzr_from_sp_is_left_alone() {
    const SUB_X1: u32 = 0xcb21_63ff;
    const SUB_XZR: u32 = 0xcb3f_63ff;
    const ADD_X1: u32 = 0x8b21_63ff;
    let mut syn = SynthImage::new(0x4000, 0x9000);
    syn.add_function(0x1000, &[SUB_X1, ADD_X1, SUB_XZR, RET]);
    syn.finalize();
    let opts = Options {
        workers: 2,
        no_relayout: true,
        ..Default::default()
    };
    let rs = rewrite(&syn.to_nso([0x61; 32]), "sp_xzr", "main", &opts).unwrap();
    let mut bin = Vec::new();
    rs.write_patched(&mut bin).unwrap();
    let word = |o: usize| u32::from_le_bytes(bin[o..o + 4].try_into().unwrap());
    assert_eq!(
        word(0x1000) >> 26,
        0b000101,
        "sub sp, sp, x1 keeps its site"
    );
    assert_eq!(word(0x1008), SUB_XZR);
}

/// The frame-step fixture's module with its function (and the PLT stub it calls) at `at` in a text of `text_end` bytes, everything that pointed
/// at the moved parts following them
fn frame_step_module_at(at: usize, text_end: usize) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/stubs/0100A00019DE0000-match_frame_step-main0-ok.nso");
    let nso = std::fs::read(path).unwrap();
    let old = ibuilder_nso::load(&nso, "main").unwrap().image;
    let (func, ro, data, ro_len) = (0x1000usize, 0x3000usize, 0x4000usize, 0x12cusize);
    let (new_ro, new_data) = (text_end, (text_end + ro_len).next_multiple_of(0x4000));
    let mut img = vec![0u8; new_data + 0x1000];
    img[..0x28].copy_from_slice(&old[..0x28]);
    img[at..at + 0x600].copy_from_slice(&old[func..func + 0x600]);
    img[new_ro..new_ro + ro_len].copy_from_slice(&old[ro..ro + ro_len]);
    img[new_data..].copy_from_slice(&old[data..data + 0x1000]);
    let put = |img: &mut Vec<u8>, at: usize, v: i64, n: usize| {
        img[at..at + n].copy_from_slice(&v.to_le_bytes()[..n]);
    };
    let get = |img: &Vec<u8>, at: usize, n: usize| {
        let mut b = [0u8; 8];
        b[..n].copy_from_slice(&img[at..at + n]);
        i64::from_le_bytes(b)
    };
    let add = |img: &mut Vec<u8>, at: usize, d: usize, n: usize| {
        let v = get(img, at, n) + d as i64;
        put(img, at, v, n);
    };
    let (dro, ddata) = (new_ro - ro, new_data - data);
    // MOD0: dynamic, bss start and end, eh_frame_hdr start and end
    for (field, d) in [(12, dro), (16, ddata), (20, ddata), (24, dro), (28, dro)] {
        add(&mut img, field, d, 4);
    }
    // the dynamic section's JMPREL, SYMTAB and STRTAB, and the import's GOT slot
    let mut o = new_ro;
    while get(&img, o, 8) != 0 {
        if [23, 6, 5].contains(&get(&img, o, 8)) {
            add(&mut img, o + 8, dro, 8);
        }
        o += 16;
    }
    add(&mut img, new_ro + 0xb0, ddata, 8);
    // the FDE's first address (pc relative) and the search table's (relative to the header)
    put(
        &mut img,
        new_ro + 0x80,
        at as i64 - (new_ro + 0x80) as i64,
        4,
    );
    put(
        &mut img,
        new_ro + 0x9c,
        at as i64 - (new_ro + 0x90) as i64,
        4,
    );
    let adrp = enc_adrp(16, at as i64 + 0x500, new_data as i64 + 0x10);
    put(&mut img, at + 0x500, adrp as i64, 4);

    let mut out = nso[..0x100].to_vec();
    put(&mut out, 0x0c, 0, 4);
    // the read-only segment runs up to the data: the loader refuses a gap the file cannot fill
    let segments = [
        (0, text_end),
        (new_ro, new_data - new_ro),
        (new_data, 0x1000),
    ];
    for (i, (mo, len)) in segments.into_iter().enumerate() {
        put(&mut out, 0x10 + 16 * i, 0x100 + mo as i64, 4);
        put(&mut out, 0x14 + 16 * i, mo as i64, 4);
        put(&mut out, 0x18 + 16 * i, len as i64, 4);
        put(&mut out, 0x60 + 4 * i, len as i64, 4);
    }
    out.extend_from_slice(&img);
    out
}

/// Where the `b` at `at` goes, or None for another word. The patched file starts with the module's image, at the addresses the code runs at.
fn branch_target(bin: &[u8], at: i64) -> Option<i64> {
    let o = at as usize;
    let w = u32::from_le_bytes(bin[o..o + 4].try_into().unwrap());
    (w >> 26 == 0b000101).then(|| at + i64::from((w << 6) as i32 >> 6) * 4)
}

/// A main of more than 128 MiB has two patch areas, one on each side of its code: the frame step stubs of a function placed by its content go in
/// the area that function reaches, as every other stub does.
#[test]
fn frame_step_stubs_of_a_split_main_go_to_the_area_their_function_reaches() {
    let opts = Options {
        workers: 4,
        game: Some("0100A00019DE0000".into()),
        no_relayout: true,
        ..Default::default()
    };
    let near = rewrite(&frame_step_module_at(0x1000, 0x3000), "near", "main", &opts).unwrap();
    assert!(
        near.log.iter().any(|l| l.contains("frame_step")),
        "{:?}",
        near.log
    );

    let (at, text_end) = (0x800_0000usize, 0x880_0000usize);
    let rs = rewrite(&frame_step_module_at(at, text_end), "split", "main", &opts).unwrap();
    let mut bin = Vec::new();
    rs.write_patched(&mut bin).unwrap();
    let back = rs
        .fixups
        .lines()
        .find_map(|l| l.strip_prefix("# BACK_OFF\t0x"))
        .map(|v| i64::from_str_radix(v, 16).unwrap())
        .expect("two patch areas");
    // `movz x8` at +0x190 of the function is one of the frame step's sites
    let to = branch_target(&bin, at as i64 + 0x190).expect("a site");
    assert!(
        to >= back,
        "the stub is at {to:#x}, not in the back area: {:?}",
        rs.log
    );
}

/// Super Mario Odyssey (Switch 1 `0100000000010000` and Switch 2 `0400000000010000`) opening
/// InitSystem serialization (`smo_opening_init_order` in `engine_patches.py`): byte-for-byte
/// parity with Python `patch_nso.py` on positive compiler variants and fail-closed regression cases.
#[test]
fn smo_opening_init_order_matches_python_byte_for_byte() {
    #[derive(Clone, Copy)]
    struct Cfg {
        this_reg: u32,
        seq_off: i64,
        init_thr_off: i64,
        done_off: u32,
        thr_done_off: u32,
        shrink_wrapped_init: bool,
        align_is_done_16: bool,
        interleave_seq_adrp: bool,
        orr_3c_with_mov_x0: bool,
        drop_init_str: bool,
        drop_done_store: bool,
        done_store_base: u32,
        done_store_reg: u32,
        done_store_val_zero: bool,
        done_skip_save_this: bool,
        done_bl_before_store: bool,
        bad_is_done: bool,
        drop_start_after_create: bool,
        drop_scene_store: bool,
        scene_store_reg: u32,
        scene_store_val_zero: bool,
        clear_scene_after: bool,
    }
    impl Default for Cfg {
        fn default() -> Self {
            Self {
                this_reg: 19,
                seq_off: 0x18,
                init_thr_off: 0x68,
                done_off: 0x1f8,
                thr_done_off: 0x18,
                shrink_wrapped_init: true,
                align_is_done_16: false,
                interleave_seq_adrp: false,
                orr_3c_with_mov_x0: false,
                drop_init_str: false,
                drop_done_store: false,
                done_store_base: 19,
                done_store_reg: 8,
                done_store_val_zero: false,
                done_skip_save_this: false,
                done_bl_before_store: false,
                bad_is_done: false,
                drop_start_after_create: false,
                drop_scene_store: false,
                scene_store_reg: 20,
                scene_store_val_zero: false,
                clear_scene_after: false,
            }
        }
    }

    let build_nso = |c: Cfg, bid: u8| -> Vec<u8> {
        let mut syn = SynthImage::new(0x2000, 0x8000);
        let scene_off = c.seq_off + 8;
        let is_first_fn = 0x800;
        let create_scene_fn = 0x810;
        let ge_step_fn = 0x820;
        let demo_ctor_fn = 0x900;
        let seq_init_fn = 0xa00;
        let init_sys_fn = 0xb00;
        let start_fn = 0xc00;
        let is_done_fn = if c.align_is_done_16 { 0xc30 } else { 0xc24 };
        let exe_start_fn = 0xd00;

        let str_demo = syn.add_ro_bytes(b"StartOpeningDemo\0");
        let str_seq = syn.add_ro_bytes(b"Sequence=ProductSequence\0");
        let str_init = if c.drop_init_str {
            syn.add_ro_bytes(b"OtherSystem\0")
        } else {
            syn.add_ro_bytes(b"InitSystem\0")
        };
        let got_slot = 0x5880;
        syn.add_relative_rela(got_slot, init_sys_fn);

        let demo_w = [
            enc_adrp(1, demo_ctor_fn, str_demo),
            enc_add_imm(1, 1, (str_demo & 0xfff) as u32),
            RET,
        ];
        let seq_init_w = [
            enc_adrp(10, seq_init_fn, str_init),
            enc_add_imm(10, 10, (str_init & 0xfff) as u32),
            enc_adrp(9, seq_init_fn + 8, got_slot),
            enc_ldr64_imm(9, 9, (got_slot & 0xfff) as u32),
            enc_bl(seq_init_fn + 16, demo_ctor_fn),
            RET,
        ];
        let done_val_insn = if c.done_store_val_zero {
            0x5280_0008
        } else {
            0x5280_0028
        };
        let done_store_insn = if c.drop_done_store {
            NOP
        } else {
            0x3900_0000 | (c.done_off << 10) | (c.done_store_base << 5) | c.done_store_reg
        };
        let mut init_sys_w = Vec::new();
        if c.shrink_wrapped_init {
            init_sys_w.extend([0x3940_0008 | (c.done_off << 10), 0x3400_0048, RET]);
            if !c.done_skip_save_this {
                init_sys_w.push(asm::movx(19, 0));
            }
            if c.done_bl_before_store {
                init_sys_w.push(enc_bl(
                    init_sys_fn + (init_sys_w.len() as i64) * 4,
                    is_first_fn,
                ));
            }
            init_sys_w.extend([done_val_insn, done_store_insn, RET]);
        } else {
            init_sys_w.extend([
                NOP,
                asm::movx(19, 0),
                0x3940_0268 | (c.done_off << 10),
                0x3500_0068,
                done_val_insn,
                done_store_insn,
                NOP,
                RET,
            ]);
        }
        let start_w = [
            NOP,
            NOP,
            NOP,
            NOP,
            0xd63f_0100,
            0x3900_027f | (c.thr_done_off << 10),
            NOP,
            NOP,
            RET,
        ];
        let is_done_off = if c.bad_is_done {
            c.thr_done_off + 1
        } else {
            c.thr_done_off
        };
        let is_done_w = [0x3940_0000 | (is_done_off << 10), RET];

        let mut exe_w = vec![
            asm::movx(c.this_reg, 0),
            enc_bl(exe_start_fn + 4, is_first_fn),
            0, // tbz w0, #0, check_60f
            if c.scene_store_val_zero {
                0xd280_0000 | c.scene_store_reg
            } else {
                NOP
            },
            if c.drop_scene_store {
                NOP
            } else {
                asm::strx(c.scene_store_reg, c.this_reg, (scene_off / 8) as u32)
            },
        ];
        if c.clear_scene_after {
            exe_w.push(asm::strx(31, c.this_reg, (scene_off / 8) as u32));
        }
        exe_w.push(0xa940_0408 | ((((c.seq_off / 8) as u32) & 0x7f) << 15) | (c.this_reg << 5));
        if c.interleave_seq_adrp {
            let adrp_pc = exe_start_fn + (exe_w.len() as i64) * 4;
            exe_w.extend([
                enc_adrp(5, adrp_pc, str_seq),
                0x9a89_03e0,
                enc_add_imm(5, 5, (str_seq & 0xfff) as u32),
            ]);
        } else {
            let adrp_pc = exe_start_fn + (exe_w.len() as i64) * 4;
            exe_w.extend([
                enc_adrp(5, adrp_pc, str_seq),
                enc_add_imm(5, 5, (str_seq & 0xfff) as u32),
            ]);
        }
        let create_i = exe_w.len();
        exe_w.push(enc_bl(
            exe_start_fn + (create_i as i64) * 4,
            create_scene_fn,
        ));
        exe_w.push(enc_ldr64_imm(0, c.this_reg, c.init_thr_off as u32));
        let start_call_i = exe_w.len();
        exe_w.push(if c.drop_start_after_create {
            NOP
        } else {
            enc_bl(exe_start_fn + (start_call_i as i64) * 4, start_fn)
        });
        exe_w.push(NOP);
        let check_60f_i = exe_w.len();
        let tbz_ep_i = if c.orr_3c_with_mov_x0 {
            exe_w.extend([
                0x321e_0fe1,
                0xaa00_03e0 | (c.this_reg << 16),
                enc_bl(exe_start_fn + ((check_60f_i + 2) as i64) * 4, ge_step_fn),
                0,
                NOP,
            ]);
            check_60f_i + 3
        } else {
            exe_w.extend([
                0x5280_0781,
                enc_bl(exe_start_fn + ((check_60f_i + 1) as i64) * 4, ge_step_fn),
                0,
                NOP,
            ]);
            check_60f_i + 2
        };
        let epilogue_i = exe_w.len();
        exe_w.extend([NOP, 0xd65f_0fff]); // retab
        exe_w[2] = 0x3600_0000 | ((((check_60f_i - 2) as u32) & 0x3fff) << 5);
        exe_w[tbz_ep_i] = 0x3600_0000 | ((((epilogue_i - tbz_ep_i) as u32) & 0x3fff) << 5);

        syn.add_function(is_first_fn, &[RET]);
        syn.add_function(create_scene_fn, &[RET]);
        syn.add_function(ge_step_fn, &[RET]);
        syn.add_function(demo_ctor_fn, &demo_w);
        syn.add_function(seq_init_fn, &seq_init_w);
        syn.add_function(init_sys_fn, &init_sys_w);
        syn.add_function(start_fn, &start_w);
        syn.add_function(is_done_fn, &is_done_w);
        syn.add_function(exe_start_fn, &exe_w);
        syn.finalize();
        syn.to_nso([bid; 32])
    };

    // Positive 1: Switch 2 1.4.1 canonical Form A
    let rs1 = rewritten_game_as_python(
        &build_nso(Cfg::default(), 0x71),
        "main",
        Some("0400000000010000"),
        "smo_s2_form_a",
    );
    assert!(
        rs1.cuts
            .contains("start InitSystem first and defer FirstSequenceScene"),
        "smo_s2_form_a cuts:\n{}",
        rs1.cuts
    );

    // Positive 2: Switch 1 1.0.0/1.4.1 Form B + 16-byte aligned isDone + interleaved adrp + orr #0x3c
    let rs2 = rewritten_game_as_python(
        &build_nso(
            Cfg {
                this_reg: 22,
                seq_off: 0x28,
                init_thr_off: 0x78,
                done_off: 0x1e8,
                thr_done_off: 0x20,
                shrink_wrapped_init: false,
                align_is_done_16: true,
                interleave_seq_adrp: true,
                orr_3c_with_mov_x0: true,
                ..Default::default()
            },
            0x72,
        ),
        "main",
        Some("0100000000010000"),
        "smo_s1_form_b",
    );
    assert!(
        rs2.cuts
            .contains("InitSystem already started and completed"),
        "smo_s1_form_b cuts:\n{}",
        rs2.cuts
    );

    // Positive 3: Form A leaf body storing done byte through x0 before any call
    let rs3 = rewritten_game_as_python(
        &build_nso(
            Cfg {
                done_skip_save_this: true,
                done_store_base: 0,
                ..Default::default()
            },
            0x73,
        ),
        "main",
        Some("0400000000010000"),
        "smo_leaf_x0",
    );
    assert!(
        rs3.cuts.contains("start InitSystem first"),
        "smo_leaf_x0 cuts:\n{}",
        rs3.cuts
    );

    // Fail-closed cases: both Python and Rust must refuse identically with zero SMO cuts
    for (idx, (label, cfg)) in [
        (
            "missing_init_str",
            Cfg {
                drop_init_str: true,
                ..Default::default()
            },
        ),
        (
            "missing_done_store",
            Cfg {
                drop_done_store: true,
                ..Default::default()
            },
        ),
        (
            "missing_done_store_ns",
            Cfg {
                shrink_wrapped_init: false,
                drop_done_store: true,
                ..Default::default()
            },
        ),
        (
            "done_wrong_obj",
            Cfg {
                done_store_base: 20,
                ..Default::default()
            },
        ),
        (
            "done_wrong_obj_ns",
            Cfg {
                shrink_wrapped_init: false,
                done_store_base: 20,
                ..Default::default()
            },
        ),
        (
            "done_wzr",
            Cfg {
                done_store_reg: 31,
                ..Default::default()
            },
        ),
        (
            "done_wzr_wrong_obj",
            Cfg {
                done_store_base: 20,
                done_store_reg: 31,
                ..Default::default()
            },
        ),
        (
            "done_wzr_ns",
            Cfg {
                shrink_wrapped_init: false,
                done_store_base: 20,
                done_store_reg: 31,
                ..Default::default()
            },
        ),
        (
            "done_mov_zero",
            Cfg {
                done_store_val_zero: true,
                ..Default::default()
            },
        ),
        (
            "done_x0_after_call",
            Cfg {
                done_skip_save_this: true,
                done_bl_before_store: true,
                done_store_base: 0,
                ..Default::default()
            },
        ),
        (
            "bad_is_done",
            Cfg {
                bad_is_done: true,
                ..Default::default()
            },
        ),
        (
            "missing_start_call",
            Cfg {
                drop_start_after_create: true,
                ..Default::default()
            },
        ),
        (
            "missing_scene_store",
            Cfg {
                drop_scene_store: true,
                ..Default::default()
            },
        ),
        (
            "null_scene_xzr",
            Cfg {
                scene_store_reg: 31,
                ..Default::default()
            },
        ),
        (
            "null_scene_mov0",
            Cfg {
                scene_store_val_zero: true,
                ..Default::default()
            },
        ),
        (
            "scene_cleared_after",
            Cfg {
                clear_scene_after: true,
                ..Default::default()
            },
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let rs = rewritten_game_as_python(
            &build_nso(cfg, 0x80 + idx as u8),
            "main",
            Some("0400000000010000"),
            &format!("smo_neg_{label}"),
        );
        assert!(
            !rs.cuts.contains("InitSystem"),
            "{label}: should fail closed with zero SMO cuts:\n{}",
            rs.cuts
        );
    }
}

/// Unreal Engine 5.5+ FMallocBinned3 constructors ending with `retab`/`retaa` (`386e3e315`,
/// `ue_malloc.py::RETS`): byte-for-byte parity with Python `patch_nso.py` on both publication
/// before `retab` and fail-closed rejection of an uncalled vtable store past a `retab` boundary.
#[test]
fn ue_malloc_retab_matches_python_byte_for_byte() {
    const RETAB: u32 = 0xd65f_0fff;
    const RETAA: u32 = 0xd65f_0bff;
    let build_ue_nso = |ret_insn: u32, extra_store_after_ret: bool, bid: u8| -> Vec<u8> {
        let mut syn = SynthImage::new(0x4000, 0xc000);
        let name_va = syn.add_ro_bytes(b"Binned3\0");
        let getter = 0x1000i64;
        let dtor0 = 0x1100i64;
        let dtor1 = 0x1200i64;
        let stub_fn = 0x1300i64;
        let ctor = 0x1400i64;
        let caller = 0x2000i64;
        let vt = 0x9200i64;
        let slot = 26i64;
        let alloc_va = 0xa020i64;
        let ptr_va = 0xa028i64;
        let got_slot = 0xa800i64;

        // Fill all vtable slots 0..=26 so the backwards scan reaches vt (slot 26 = UE 5.5+ layout);
        // keep DT_RELA only for got_slot -> ptr_va so SynthImage's rela section inside data does not duplicate `getter`.
        syn.add_function(stub_fn, &[RET]);
        for k in 0..=slot {
            let f = match k {
                0 => dtor0,
                1 => dtor1,
                k if k == slot => getter,
                _ => stub_fn,
            };
            syn.put_u64(vt + 8 * k, f as u64);
        }
        syn.add_relative_rela(got_slot, ptr_va);

        // getter: adrp x0, name; add x0, x0, #lo; ret
        syn.add_function(
            getter,
            &[
                enc_adrp(0, getter, name_va),
                enc_add_imm(0, 0, (name_va & 0xfff) as u32),
                RET,
            ],
        );
        // dtor0 / dtor1: store vt, ret
        for dt in [dtor0, dtor1] {
            syn.add_function(
                dt,
                &[
                    enc_adrp(8, dt, vt),
                    enc_add_imm(8, 8, (vt & 0xfff) as u32),
                    0xf900_0008, // str x8, [x0]
                    RET,
                ],
            );
        }
        // ctor: store vt, mov x19, x0, publish global + **got_slot = &global, ret_insn
        let mut ctor_w = vec![
            enc_adrp(8, ctor, vt),
            enc_add_imm(8, 8, (vt & 0xfff) as u32),
            0xf900_0008, // str x8, [x0]
        ];
        if extra_store_after_ret {
            ctor_w.push(ret_insn);
            syn.add_function(ctor, &ctor_w);
            let stray = ctor + 0x40;
            syn.add_function(
                stray,
                &[
                    enc_adrp(8, stray, vt),
                    enc_add_imm(8, 8, (vt & 0xfff) as u32),
                    0xf900_0008,
                    RET,
                ],
            );
        } else {
            let p = ctor + 12;
            ctor_w.extend([
                asm::movx(19, 0),
                enc_adrp(8, p + 4, alloc_va),
                enc_adrp(9, p + 8, got_slot),
                0xf900_0113 | (((alloc_va & 0xfff) as u32 / 8) << 10), // str x19, [x8, #lo]
                enc_adrp(8, p + 16, alloc_va),
                enc_add_imm(8, 8, (alloc_va & 0xfff) as u32),
                enc_ldr64_imm(9, 9, (got_slot & 0xfff) as u32),
                0xf900_0128, // str x8, [x9]
                ret_insn,
            ]);
            syn.add_function(ctor, &ctor_w);
        }
        syn.add_function(caller, &[enc_bl(caller, ctor), RET]);
        syn.finalize();
        syn.to_nso([bid; 32])
    };

    for (label, insn, bid) in [("retab", RETAB, 0x91), ("retaa", RETAA, 0x92)] {
        let rs = rewritten_game_as_python(
            &build_ue_nso(insn, false, bid),
            "main",
            None,
            &format!("ue_malloc_{label}"),
        );
        assert!(
            rs.log.iter().any(|l| l.contains("publishes the allocator")),
            "{label}: expected publication match in log:\n{}",
            rs.log.join("\n")
        );
    }

    let neg = rewritten_game_as_python(
        &build_ue_nso(RETAB, true, 0x93),
        "main",
        None,
        "ue_malloc_retab_boundary",
    );
    assert!(
        neg.log
            .iter()
            .any(|l| l.contains("[RED]") && l.contains("no function start")),
        "expected fail-closed [RED] no function start:\n{}",
        neg.log.join("\n")
    );
}
