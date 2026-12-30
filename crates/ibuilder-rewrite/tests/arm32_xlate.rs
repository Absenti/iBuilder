//! Byte-for-byte parity tests comparing our in-process `ibuilder_rewrite::arm32` + pure-Rust
//! `arm32_thumb` against upstream `target/host-work-next/engine/dm/tools/arm32_xlate.c` + `arm32_thumb.py`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn engine_dir() -> Option<PathBuf> {
    let p = repo_root().join("target/host-work-next/engine");
    if p.join("dm/tools/arm32_xlate.c").is_file() {
        Some(p)
    } else {
        None
    }
}

/// Build a minimal uncompressed NSO0 with given `.text`, `.rodata`, `.data`, `bss_size`, and `build_id`.
fn make_nso(text: &[u8], ro: &[u8], data: &[u8], bss_size: u32, bid: [u8; 16]) -> Vec<u8> {
    let mut hdr = vec![0u8; 0x100];
    hdr[0..4].copy_from_slice(b"NSO0");
    // flags = 0 (uncompressed)
    let text_fo = 0x100u32;
    let text_mo = 0u32;
    let text_sz = text.len() as u32;

    let ro_fo = text_fo + text_sz;
    let ro_mo = (text_mo + text_sz + 0xFFF) & !0xFFF;
    let ro_sz = ro.len() as u32;

    let data_fo = ro_fo + ro_sz;
    let data_mo = (ro_mo + ro_sz + 0xFFF) & !0xFFF;
    let data_sz = data.len() as u32;

    let wr = |buf: &mut [u8], off: usize, v: u32| {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    };
    wr(&mut hdr, 0x10, text_fo);
    wr(&mut hdr, 0x14, text_mo);
    wr(&mut hdr, 0x18, text_sz);
    wr(&mut hdr, 0x20, ro_fo);
    wr(&mut hdr, 0x24, ro_mo);
    wr(&mut hdr, 0x28, ro_sz);
    wr(&mut hdr, 0x30, data_fo);
    wr(&mut hdr, 0x34, data_mo);
    wr(&mut hdr, 0x38, data_sz);
    wr(&mut hdr, 0x3C, bss_size);
    hdr[0x40..0x50].copy_from_slice(&bid);
    wr(&mut hdr, 0x60, text_sz);
    wr(&mut hdr, 0x64, ro_sz);
    wr(&mut hdr, 0x68, data_sz);

    let mut out = hdr;
    out.extend_from_slice(text);
    out.extend_from_slice(ro);
    out.extend_from_slice(data);
    out
}

fn compile_upstream_xlate(engine: &Path, dst_dir: &Path) -> PathBuf {
    let exe = dst_dir.join("arm32_xlate_oracle");
    let st = Command::new("clang")
        .args([
            "-O2",
            "-Wall",
            "-Wextra",
            "-Wno-unused-function",
            &format!("-I{}", engine.join("dm/host").display()),
            &engine.join("dm/tools/arm32_xlate.c").to_string_lossy(),
            "-o",
            &exe.to_string_lossy(),
        ])
        .status()
        .expect("clang must run on macOS host");
    assert!(
        st.success(),
        "clang failed to compile upstream arm32_xlate.c"
    );
    exe
}

fn temp_dir(tag: &str) -> PathBuf {
    let p = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder_arm32_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn vendored_c_sources_match_upstream_engine() {
    let Some(engine) = engine_dir() else {
        ibuilder_testkit::skip("target/host-work-next/engine not present");
        return;
    };
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        fs::read(crate_dir.join("c/tools/arm32_xlate.c")).unwrap(),
        fs::read(engine.join("dm/tools/arm32_xlate.c")).unwrap(),
        "c/tools/arm32_xlate.c drifted from upstream"
    );
    assert_eq!(
        fs::read(crate_dir.join("c/host/arm32.h")).unwrap(),
        fs::read(engine.join("dm/host/arm32.h")).unwrap(),
        "c/host/arm32.h drifted from upstream"
    );
}

#[test]
fn arm32_pure_and_level5_match_upstream_c_oracle_byte_for_byte() {
    let Some(engine) = engine_dir() else {
        ibuilder_testkit::skip("target/host-work-next/engine not present");
        return;
    };
    let work = temp_dir("oracle_pure");
    let oracle_bin = compile_upstream_xlate(&engine, &work);

    // Build an ARM32 .text containing ordinary instructions + the exact 23-word Level-5 interval pattern.
    let src_reg = 4u32;
    let cache_reg = 5u32;
    let mut words: Vec<u32> = vec![
        0xE3A0_0001, // mov r0, #1
        0xE080_0001, // add r0, r0, r1
        0xE12F_FF1E, // bx lr
        // Level-5 interval pattern (23 words, src=r4, cache=r5)
        0xE3A0_0F52,                     // mov r0, #0x148
        0xE590_0004 | (cache_reg << 12), // ldr r5, [r0, #4]
        0xE190_10B0 | (src_reg << 16),   // ldrh r1, [r4, r0]
        0xE5D0_614A | (src_reg << 16),   // ldrb r6, [r4, #0x14a]
        0xE590_0010 | (cache_reg << 16), // ldr r0, [r5, #0x10]
        0xE150_0001,                     // cmp r0, r1
        0x0A00_000F,                     // beq +...
        0xEE00_1A10,                     // vmov s0, r1
        0xE580_1010 | (cache_reg << 16), // str r1, [r5, #0x10]
        0xED9F_1A0B,                     // vldr s2, [pc, #0x2c]
        0xE351_0000,                     // cmp r1, #0
        0xEEB8_0A40,                     // vcvt.f32.u32 s0, s0
        0xEE20_0A01,                     // vmul.f32 s0, s0, s2
        0xFE01_0A00,                     // vseleq.f32 s0, s2, s0
        0xED80_0A08 | (cache_reg << 16), // vstr s0, [r5, #0x20]
        0xE59F_0010,                     // ldr r0, [pc, #0x10]
        0xE79F_0000,                     // ldr r0, [pc, r0]
        0xE590_0020,                     // ldr r0, [r0, #0x20]
        0xE590_2000,                     // ldr r2, [r0]
        0xE592_2014,                     // ldr r2, [r2, #0x14]
        0xE12F_FF32,                     // blx r2
        0xEA00_0000,                     // b +0
        0x3C88_8889,                     // 1/60.0f literal
    ];
    // Pad with a few trailing NOPs so branch target stays inside .text
    words.extend([0xE1A0_0000; 24]);

    let text: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let nso = make_nso(&text, b"RODATA\0\0", b"DATA\0\0\0\0", 0x2000, [0x42; 16]);
    let nso_path = work.join("main");
    fs::write(&nso_path, &nso).unwrap();

    let rust_out = work.join("rust");
    let oracle_out = work.join("oracle");
    fs::create_dir_all(&rust_out).unwrap();
    fs::create_dir_all(&oracle_out).unwrap();

    let report = ibuilder_rewrite::arm32::translate_nso(&nso, &rust_out, "main").unwrap();
    assert_eq!(report.level5_site, Some(3 * 4 + 8));
    assert_eq!(report.thumb_records, 0);

    let st = Command::new(&oracle_bin)
        .arg(&nso_path)
        .arg(oracle_out.join("main"))
        .status()
        .unwrap();
    assert!(st.success(), "upstream arm32_xlate failed");

    for ext in ["bin", "tr.bin", "tr.idx", "fixups.tsv"] {
        let r = fs::read(rust_out.join(format!("main.{ext}"))).unwrap();
        let mut o = fs::read(oracle_out.join(format!("main.{ext}"))).unwrap();
        if ext == "fixups.tsv" {
            o.extend(ibuilder_rewrite::arm32::NOTHING_WIDENED.bytes());
        }
        assert_eq!(r, o, "mismatch on main.{ext}");
    }
    let fix = fs::read_to_string(rust_out.join("main.fixups.tsv")).unwrap();
    assert!(fix.contains("# ARCH\t32\n"));
    assert!(fix.contains("# FPS_CUT_MODE\t"));

    // Also test absent Level-5 pattern: no FPS_CUT_MODE line, still byte-identical to oracle.
    let plain_words: [u32; 4] = [0xE3A0_0007, 0xE280_0001, 0xE12F_FF1E, 0xE1A0_0000];
    let plain_text: Vec<u8> = plain_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let plain_nso = make_nso(&plain_text, b"", b"", 0, [0x11; 16]);
    let plain_path = work.join("sdk");
    fs::write(&plain_path, &plain_nso).unwrap();
    let rep2 = ibuilder_rewrite::arm32::translate_nso(&plain_nso, &rust_out, "sdk").unwrap();
    assert_eq!(rep2.level5_site, None);
    let st2 = Command::new(&oracle_bin)
        .arg(&plain_path)
        .arg(oracle_out.join("sdk"))
        .status()
        .unwrap();
    assert!(st2.success());
    for ext in ["bin", "tr.bin", "tr.idx", "fixups.tsv"] {
        assert_eq!(
            fs::read(rust_out.join(format!("sdk.{ext}"))).unwrap(),
            fs::read(oracle_out.join(format!("sdk.{ext}"))).unwrap(),
            "mismatch on plain sdk.{ext}"
        );
    }
    assert!(
        !fs::read_to_string(rust_out.join("sdk.fixups.tsv"))
            .unwrap()
            .contains("FPS_CUT_MODE")
    );

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn arm32_thumb_interworking_matches_python_oracle_byte_for_byte() {
    let Some(engine) = engine_dir() else {
        ibuilder_testkit::skip("target/host-work-next/engine not present");
        return;
    };
    let work = temp_dir("oracle_thumb");
    let oracle_bin = compile_upstream_xlate(&engine, &work);

    // Construct .text:
    //   0x00: ARM `blx #0x10` (target = 0x00 + 8 + (2 << 2) = 0x10 -> 0xFA00_0002)
    //   0x04: ARM `bx lr`     (0xE12F_FF1E)
    //   0x08: ARM `blx #0x40` (target = non-prologue 0x0000_0000 -> must be ignored by find_roots!)
    //   0x0C: ARM `nop`       (0xE1A0_0000)
    //   0x10: Thumb function:
    //         0x10: push {r4, lr}   (0xB510)
    //         0x12: movs r4, #5     (0x2405)
    //         0x14: cbz r0, #0x1E   (imm5 = (0x1E - 0x18)/2 = 3 -> 0xB118)
    //         0x16: adds r0, r0, r4 (0x1900)
    //         0x18: it eq           (0xBF08)
    //         0x1A: addeq r0, r0, #1 (Thumb16 adds/add imm8: 0x3001)
    //         0x1C: b #0x20         (imm11 = (0x20 - 0x20)/2 = 0 -> 0xE000)
    //         0x1E: movs r0, #0     (0x2000)
    //         0x20: orn r0, r0, r4  (0xEA60 0x0004)
    //         0x24: pop {r4, pc}    (0xBD10)
    let mut text = Vec::new();
    for w in [0xFA00_0002u32, 0xE12F_FF1E, 0xFA00_000C, 0xE1A0_0000] {
        text.extend_from_slice(&w.to_le_bytes());
    }
    let thumb_hw: &[u16] = &[
        0xB510, // 0x10: push {r4, lr}
        0x2405, // 0x12: movs r4, #5
        0xB118, // 0x14: cbz r0, 0x1e
        0x1900, // 0x16: adds r0, r0, r4
        0xBF08, // 0x18: it eq
        0x3001, // 0x1a: addeq r0, #1
        0xE000, // 0x1c: b 0x20
        0x2000, // 0x1e: movs r0, #0
        0xEA60, 0x0004, // 0x20: orn r0, r0, r4
        0xBD10, // 0x24: pop {r4, pc}
        0x0000, // 0x26: padding to 4-byte boundary
    ];
    for hw in thumb_hw {
        text.extend_from_slice(&hw.to_le_bytes());
    }
    // Pad out past 0x44 with zeros so the second BLX lands on non-prologue bytes (0x0000).
    text.resize(0x60, 0);

    let nso = make_nso(&text, b"", b"", 0, [0x77; 16]);
    let nso_path = work.join("thumbmod");
    fs::write(&nso_path, &nso).unwrap();

    let rust_out = work.join("rust");
    let oracle_out = work.join("oracle");
    fs::create_dir_all(&rust_out).unwrap();
    fs::create_dir_all(&oracle_out).unwrap();

    let report = ibuilder_rewrite::arm32::translate_nso(&nso, &rust_out, "thumbmod").unwrap();
    assert_eq!(report.thumb_records, 10);

    let py_st = Command::new("python3")
        .env("PYTHONPATH", engine.join("dm/tools"))
        .arg(engine.join("dm/tools/arm32_thumb.py"))
        .arg(&oracle_bin)
        .arg(&nso_path)
        .arg(oracle_out.join("thumbmod"))
        .status()
        .unwrap();
    assert!(py_st.success(), "arm32_thumb.py oracle failed");

    for ext in ["bin", "tr.bin", "tr.idx", "fixups.tsv"] {
        let r = fs::read(rust_out.join(format!("thumbmod.{ext}"))).unwrap();
        let o = fs::read(oracle_out.join(format!("thumbmod.{ext}"))).unwrap();
        assert_eq!(r, o, "Thumb interworking mismatch on thumbmod.{ext}");
    }

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn arm32_refuses_truncated_and_invalid_inputs_cleanly() {
    let work = temp_dir("invalid");
    // Too short
    assert!(ibuilder_rewrite::arm32::translate_nso(b"NSO0", &work, "short").is_err());
    // Wrong magic
    let bad = vec![0u8; 0x200];
    assert!(ibuilder_rewrite::arm32::translate_nso(&bad, &work, "bad").is_err());
    // Truncated segment payload
    let mut trunc = make_nso(&[0u8; 64], b"", b"", 0, [0; 16]);
    trunc.truncate(0x110);
    assert!(ibuilder_rewrite::arm32::translate_nso(&trunc, &work, "trunc").is_err());
    // Incomplete Thumb block (push {r4, lr} followed by NOP falling off the end with no return)
    let mut bad_thumb = Vec::new();
    bad_thumb.extend_from_slice(&0xFA00_0000u32.to_le_bytes()); // blx #0x08
    bad_thumb.extend_from_slice(&0xE12F_FF1Eu32.to_le_bytes()); // bx lr
    bad_thumb.extend_from_slice(&0xB510u16.to_le_bytes()); // push {r4, lr}
    bad_thumb.extend_from_slice(&0xBF00u16.to_le_bytes()); // nop (no terminator -> incomplete)
    let err = ibuilder_rewrite::arm32_thumb::lower_thumb_records(&bad_thumb).unwrap_err();
    assert!(err.contains("incomplete Thumb block"), "{err}");

    let _ = fs::remove_dir_all(&work);
}

/// The app reads in main's header what « Format large » did (`ScreenShapeLogic.wideBuild`): nothing in a 32-bit game, whose 16:9 picture must not be stretched. No row in another module.
#[test]
fn a_32_bit_main_says_that_nothing_was_widened() {
    let work = temp_dir("wide");
    let text: Vec<u8> = [0xE3A0_0007u32, 0xE12F_FF1E] // mov r0, #7; bx lr
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let nso = make_nso(&text, b"", b"", 0, [0x11; 16]);
    let header = |module: &str| {
        ibuilder_rewrite::arm32::translate_nso(&nso, &work, module).unwrap();
        fs::read_to_string(work.join(format!("{module}.fixups.tsv"))).unwrap()
    };
    let (main, sdk) = (header("main"), header("sdk"));
    // built again in the same folder, the row is there once
    assert_eq!(header("main"), main);
    let _ = fs::remove_dir_all(&work);
    assert_eq!(main, format!("{sdk}# ASPECT_SITES\t0x0\n"));
}

/// `vseleq.f32 s0, s1, s2` selects on the APSR's flags, as every conditional instruction (ARM ARM, VSEL), never on FPSCR's: `cmp r0, r1; vseleq`
/// is how a compiler writes `x == y ? a : b`. The guest's APSR flags live in NZCV, which FCSEL reads, so nothing may load others before it (0657
/// did: Ni no Kuni selected on its last floating-point compare).
#[test]
fn vsel_selects_on_apsr_flags() {
    let work = temp_dir("vsel");
    let text: Vec<u8> = [0xFE00_0A81u32, 0xE12F_FF1E] // vseleq.f32 s0, s1, s2; bx lr
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let (tr, idx) = (work.join("t.tr"), work.join("t.idx"));
    ibuilder_rewrite::arm32::translate_raw(&text, &tr, &idx).unwrap();
    let code: Vec<u32> = fs::read(&tr)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    let _ = fs::remove_dir_all(&work);
    const FCSEL_S18_EQ: u32 = 0x1E31_0E12; // fcsel s18, s16, s17, eq
    let at = code
        .iter()
        .position(|&w| w == FCSEL_S18_EQ)
        .expect("the FCSEL");
    const MSR_NZCV: u32 = 0xD51B_4200; // msr nzcv, x<t>
    assert!(
        code[..=at + 1].iter().all(|w| w & !0x1F != MSR_NZCV),
        "the guest's flags are replaced around the FCSEL"
    );
}
