//! Unit tests on hand-built inputs: NSO loading and its refusals, dynamic symbols, facts and rules on a tiny
//! ExeFS, NACP (plain and compressed title area), RomFS image reading, the provisional profile writer.
use ibuilder_profile::derive::{DeriveConfig, derive};
use ibuilder_profile::facts::facts_of;
use ibuilder_profile::guess::guess;
use ibuilder_profile::nso;
use ibuilder_profile::syms::{HookSet, dynsyms};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

fn tmp(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("profile-unit")
        .join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

struct NsoSpec<'a> {
    syms: &'a [(&'a str, bool, u8)],
    extra_ro: &'a [u8],
    bss: u32,
    compress: bool,
    check_hash: bool,
    bid: [u8; 0x20],
}

fn nso(spec: &NsoSpec) -> Vec<u8> {
    let mut names = vec![0u8];
    let mut offs = Vec::new();
    for (n, _, _) in spec.syms {
        offs.push(names.len() as u32);
        names.extend_from_slice(n.as_bytes());
        names.push(0);
    }
    let nsym = spec.syms.len() + 1;
    let ro_base = 0x1000usize;
    let dyn_off = ro_base + 0x20;
    let hash_off = dyn_off + 4 * 16;
    let symtab_off = (hash_off + 16 + 7) & !7;
    let strtab_off = symtab_off + nsym * 24;
    let extra_off = strtab_off + names.len();
    let mut ro = vec![0u8; extra_off + spec.extra_ro.len() - ro_base];
    ro[0..4].copy_from_slice(b"MOD0");
    ro[4..8].copy_from_slice(&((dyn_off - ro_base) as i32).to_le_bytes());
    for (i, (t, v)) in [(4i64, hash_off), (5, strtab_off), (6, symtab_off), (0, 0)]
        .iter()
        .enumerate()
    {
        let o = dyn_off - ro_base + i * 16;
        ro[o..o + 8].copy_from_slice(&t.to_le_bytes());
        ro[o + 8..o + 16].copy_from_slice(&(*v as u64).to_le_bytes());
    }
    let o = hash_off - ro_base;
    ro[o..o + 4].copy_from_slice(&1u32.to_le_bytes());
    ro[o + 4..o + 8].copy_from_slice(&(nsym as u32).to_le_bytes());
    for (i, (_, defined, bind)) in spec.syms.iter().enumerate() {
        let o = symtab_off - ro_base + (i + 1) * 24;
        ro[o..o + 4].copy_from_slice(&offs[i].to_le_bytes());
        ro[o + 4] = (bind << 4) | 2;
        ro[o + 6..o + 8].copy_from_slice(&(*defined as u16).to_le_bytes());
    }
    ro[strtab_off - ro_base..strtab_off - ro_base + names.len()].copy_from_slice(&names);
    ro[extra_off - ro_base..].copy_from_slice(spec.extra_ro);
    ro.resize(ro.len().div_ceil(0x1000) * 0x1000, 0);
    let mut text = vec![0u8; 0x1000];
    text[4..8].copy_from_slice(&(ro_base as u32).to_le_bytes());
    let data_base = ro_base + ro.len();
    let segs = [text, ro, vec![0u8; 0x1000]];
    let mem = [0usize, ro_base, data_base];
    let mut hdr = vec![0u8; 0x100];
    hdr[0..4].copy_from_slice(b"NSO0");
    let mut flags = 0u32;
    let comp: Vec<Vec<u8>> = segs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if spec.compress {
                flags |= 1 << i;
            }
            if spec.check_hash {
                flags |= 1 << (3 + i);
            }
            if spec.compress {
                lz4_flex::block::compress(s)
            } else {
                s.clone()
            }
        })
        .collect();
    hdr[0xc..0x10].copy_from_slice(&flags.to_le_bytes());
    let mut off = 0x100u32;
    for (i, s) in segs.iter().enumerate() {
        hdr[0x10 + i * 0x10..0x14 + i * 0x10].copy_from_slice(&off.to_le_bytes());
        hdr[0x14 + i * 0x10..0x18 + i * 0x10].copy_from_slice(&(mem[i] as u32).to_le_bytes());
        hdr[0x18 + i * 0x10..0x1c + i * 0x10].copy_from_slice(&(s.len() as u32).to_le_bytes());
        hdr[0x60 + i * 4..0x64 + i * 4].copy_from_slice(&(comp[i].len() as u32).to_le_bytes());
        hdr[0xa0 + 0x20 * i..0xc0 + 0x20 * i].copy_from_slice(&Sha256::digest(s));
        off += comp[i].len() as u32;
    }
    hdr[0x3c..0x40].copy_from_slice(&spec.bss.to_le_bytes());
    hdr[0x40..0x60].copy_from_slice(&spec.bid);
    let mut out = hdr;
    for c in comp {
        out.extend(c);
    }
    out
}

fn npdm(sysres: u32, program: u64) -> Vec<u8> {
    let mut d = vec![0u8; 0x200];
    d[0..4].copy_from_slice(b"META");
    d[0xc] = 1;
    d[0x14..0x18].copy_from_slice(&sysres.to_le_bytes());
    d[0x80..0x84].copy_from_slice(b"ACI0");
    d[0x90..0x98].copy_from_slice(&program.to_le_bytes());
    d
}

fn spec<'a>(syms: &'a [(&'a str, bool, u8)], extra: &'a [u8]) -> NsoSpec<'a> {
    NsoSpec {
        syms,
        extra_ro: extra,
        bss: 0,
        compress: true,
        check_hash: true,
        bid: [7; 0x20],
    }
}

#[test]
fn nso_loads_compressed_and_plain_and_checks_hashes() {
    for compress in [true, false] {
        let mut s = spec(&[("nnMain", true, 1), ("memcpy", false, 1)], b"hello extra");
        s.compress = compress;
        let m = nso::load_bytes(&nso(&s), "t").unwrap();
        assert_eq!(m.segments[0], (0, 0x1000));
        assert_eq!(m.segments[1].0, 0x1000);
        assert_eq!(m.bid_hex(), "07".repeat(16));
        let syms = dynsyms(&m.image).unwrap();
        assert_eq!(syms.len(), 2);
        assert!(syms[0].defined && syms[0].name == "nnMain" && syms[0].bind == 1);
        assert!(!syms[1].defined && syms[1].name == "memcpy");
        assert!(m.image.windows(11).any(|w| w == b"hello extra"));
    }
}

#[test]
fn nso_refusals() {
    let good = nso(&spec(&[("a", true, 1)], b""));
    let err = |b: &[u8]| nso::load_bytes(b, "t").unwrap_err().to_string();
    assert!(
        err(&good[..0x80]).contains("not an NSO or NRO")
            || err(&good[..0x80]).contains("cut short")
    );
    assert!(err(&good[..0x108]).contains("past the end of the file"));
    let mut bad_hash = good.clone();
    let last = bad_hash.len() - 1;
    bad_hash[last] ^= 0xff; // damages the compressed data segment's stream or bytes
    let e = err(&bad_hash);
    assert!(
        e.contains("does not decompress") || e.contains("SHA-256") || e.contains("decompresses to"),
        "{e}"
    );
    let mut overlap = good.clone();
    overlap[0x24..0x28].copy_from_slice(&0x800u32.to_le_bytes()); // ro at 0x800 (not page aligned)
    assert!(err(&overlap).contains("not on a page"));
    let mut zbic = good.clone();
    zbic[0xc] |= 0x80;
    assert!(err(&zbic).contains("ZBIC")); // LZ4 data is no ZBIC frame: the error says so, it is not a silent wrong image
    let mut text_off = good.clone();
    text_off[0x14..0x18].copy_from_slice(&0x1000u32.to_le_bytes());
    assert!(err(&text_off).contains("text segment is at"));
    assert!(err(b"\0\0\0\0").contains("not an NSO"));
}

fn exefs(dir: &Path, files: &[(&str, Vec<u8>)]) {
    fs::create_dir_all(dir).unwrap();
    for (n, b) in files {
        fs::write(dir.join(n), b).unwrap();
    }
}

fn manifest(dir: &Path, lines: &[&str]) -> PathBuf {
    let p = dir.join("romfs_manifest.tsv");
    fs::write(&p, format!("# path\tbytes\thead\n{}\n", lines.join("\n"))).unwrap();
    p
}

#[test]
fn facts_and_rules_on_a_tiny_game() {
    let d = tmp("tiny");
    let ex = d.join("ExeFS");
    let extra = b"NintendoSDK_nnSdk-16_2_0\0NintendoSDK_movie-3_1\0spec: Ounce\0";
    exefs(
        &ex,
        &[
            (
                "main",
                nso(&spec(
                    &[
                        ("nnMain", true, 1),
                        ("_ZN2nn2os17SetMemoryHeapSizeEm", false, 1),
                        ("movie_open", false, 1),
                        ("hooked_fn", false, 1),
                    ],
                    extra,
                )),
            ),
            ("rtld", nso(&spec(&[("x", false, 1)], b""))),
            ("sdk", nso(&spec(&[("sdk_fn", true, 1)], b"spec: Ounce"))),
            (
                "subsdk0",
                nso(&spec(&[("movie_open", true, 1)], b"NintendoSDK_movie-3_1")),
            ),
            (
                "subsdk1",
                nso(&spec(&[("hooked_fn", true, 1)], b"NintendoSDK_Vulkan-1_0")),
            ),
            ("subsdk2", nso(&spec(&[("unused", true, 1)], b""))),
            ("main.npdm", npdm(0, 0x0100AAAA00000000)),
            ("notes.txt", b"not a module".to_vec()),
        ],
    );
    let rom = manifest(
        &d,
        &[
            "/Data/a.assets\t5242880\t5a5a",
            "/Data/b.assets\t10\t5a5a",
            "/Other/x.mp4\t100\t6d70",
            "/hagi.config\t1\t00",
        ],
    );
    let f = facts_of(&ex, &rom).unwrap();
    assert_eq!(
        f.mods.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        vec!["main", "rtld", "sdk", "subsdk0", "subsdk1", "subsdk2"]
    );
    assert_eq!(f.sdk, 16);
    assert!(f.ounce);
    assert_eq!(f.program, Some(0x0100AAAA00000000));
    assert_eq!(f.romfs.biggest, (5242880, "Data/a.assets".to_string()));
    assert!(f.romfs.root.contains("hagi.config"));
    assert_eq!(
        f.romfs.dirs.most_common(5),
        vec![("Data".to_string(), 2), ("Other".to_string(), 1)]
    );
    assert_eq!(f.module("subsdk0").unwrap().kind, "NintendoSDK_movie");
    let hooks = HookSet::from_names(["hooked_fn".to_string()]);
    let g = guess(&f, &hooks).unwrap();
    // subsdk0 supplies movie_open (kept); subsdk1's only export is a host hook and it is a GPU driver; subsdk2 unused
    let (mods, why) = g.get("modules").unwrap();
    assert_eq!(mods, "main subsdk0 sdk");
    assert!(why.starts_with("not loaded, main takes nothing from them the host does not supply: subsdk1 (NintendoSDK_Vulkan), subsdk2 ("), "{why}");
    // no system resource + a heap: pool - 64 MB, Switch 2 pool (Ounce)
    assert_eq!(g.get("app_pool").unwrap().0, "0x240000000");
    assert_eq!(g.get("sys_resource").unwrap().0, "0x0");
    assert!(
        g.get("sys_resource")
            .unwrap()
            .1
            .ends_with("sets a heap only then)")
    );
    assert!(
        g.get("mem_reserve")
            .unwrap()
            .1
            .starts_with("main sets a heap of at most the pool \u{2212} 64 MB: a ")
    );
    assert_eq!(g.get("op_mode").unwrap().0, "handheld"); // Hagi preset
    assert_eq!(g.get("pad_layout").unwrap().0, "full");
    // a drop of the hook table: subsdk1 is then needed, but still a GPU driver, so still not loaded
    let g2 = guess(&f, &HookSet::default()).unwrap();
    assert_eq!(g2.get("modules").unwrap().0, "main subsdk0 sdk");
}

/// nnSdk may ship as a subsdk<N> with no sdk module (Hogwarts Legacy Switch 2): its `spec: Ounce` counts there too (profile_guess.py)
#[test]
fn a_switch2_sdk_in_a_subsdk_is_seen() {
    for (module, ounce) in [
        ("sdk", true),
        ("subsdk0", true),
        ("subsdk12", true),
        ("main", false),
        ("subsdk", false),
        ("subsdk0x", false),
    ] {
        let d = tmp(&format!("ounce-{module}"));
        let ex = d.join("ExeFS");
        let marked = nso(&spec(&[("f", true, 1)], b"spec: Ounce"));
        let plain = nso(&spec(&[("nnMain", true, 1)], b""));
        let mut files = vec![(module, marked), ("main.npdm", npdm(0, 0x0100AAAA00000000))];
        if module != "main" {
            files.push(("main", plain));
        }
        exefs(&ex, &files);
        let rom = manifest(&d, &["/a\t1\t00"]);
        let f = facts_of(&ex, &rom).unwrap();
        assert_eq!(f.ounce, ounce, "{module}");
    }
}

#[test]
fn derive_writes_the_provisional_profile_and_reuses_it() {
    let d = tmp("derive");
    let ex = d.join("extract");
    exefs(
        &ex.join("ExeFS"),
        &[
            (
                "main",
                nso(&spec(&[("nnMain", true, 1)], b"NintendoSDK_nnSdk-12_0_0")),
            ),
            ("sdk", nso(&spec(&[("f", true, 1)], b""))),
            ("main.npdm", npdm(0x1000000, 0x0100BBBB00000000)),
        ],
    );
    let rom = manifest(
        &ex,
        &[
            "/Data/a.resS\t9000000\t00",
            "/Data/b.dat\t1\t00",
            "/Data/c.dat\t1\t00",
        ],
    );
    let bundle = d.join("bundle");
    fs::create_dir_all(bundle.join("dm/games")).unwrap();
    fs::create_dir_all(bundle.join("dm/host")).unwrap();
    fs::create_dir_all(bundle.join("dm/gfx")).unwrap();
    let mut cfg = DeriveConfig::new(&ex, &bundle);
    cfg.romfs = Some(rom.clone());
    cfg.profile = Some(d.join("out").join("profile.tsv"));
    cfg.profile_out = Some(d.join("derived").join("0100BBBB00000000"));
    let mut log = Vec::new();
    let out = derive(&cfg, &mut |m| log.push(m.to_string())).unwrap();
    assert_eq!(out, d.join("out/profile.tsv"));
    assert!(
        log[0].contains("no engine table for 0100BBBB00000000"),
        "{log:?}"
    );
    let game = fs::read_to_string(d.join("derived/0100BBBB00000000/game.tsv")).unwrap();
    assert!(
        game.contains("\nname\t0100BBBB00000000\n")
            && game.contains("\nipa\t0100bbbb00000000.ipa\n"),
        "{game}"
    ); // no control.nacp: the id stands in (ipa_name capitalizes an all-caps word: 0100bbbb...)
    assert!(game.contains("# 0100BBBB00000000, SDK 12, derived from "));
    assert!(
        game.contains("\nromfs_marker\tData/a.resS\n")
            && game.contains("\nzip_store\t.resS:.metallib\n")
            || game.contains("\nzip_store\t.dat:.metallib\n")
            || game.contains(".resS"),
        "{game}"
    );
    assert!(game.contains("\nshader_groups\t/Data/=data\n"));
    assert!(
        game.contains("\nbuild\tv0\t?\tmain=")
            && game.contains(
                "\n# the NPDM declares 16 MB of system resource\nsys_resource\t0x1000000\n"
            )
    );
    let prof = fs::read_to_string(d.join("out/profile.tsv")).unwrap();
    assert!(
        prof.contains("\nprogram_id\t0x0100BBBB00000000\n")
            && prof.contains("\nmodules\tmain sdk\n")
            && prof.contains("\nmem_reserve\t0x140000000\n"),
        "{prof}"
    );
    assert!(
        fs::read_to_string(d.join("derived/0100BBBB00000000/shader_map.tsv"))
            .unwrap()
            .starts_with("# kind: evidence")
    );
    // a second run reuses the provisional table
    let mut log2 = Vec::new();
    derive(&cfg, &mut |m| log2.push(m.to_string())).unwrap();
    assert!(
        log2[0].starts_with("profile: reusing the provisional table already derived"),
        "{log2:?}"
    );
    // a registered game: the engine's table is rendered as it is, nothing is derived
    let reg = bundle.join("dm/games/0100BBBB00000000");
    fs::create_dir_all(&reg).unwrap();
    fs::write(reg.join("game.tsv"), "title_id\t0100BBBB00000000\nprogram_id\t0100BBBB00000000\nname\tReg\nromfs_marker\tx\nmodules\tmain\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nbuild\tv1\t9.9\tmain=beef\n").unwrap();
    let mut log3 = Vec::new();
    derive(&cfg, &mut |m| log3.push(m.to_string())).unwrap();
    assert!(
        log3.iter().any(|l| l.contains("(registered, not derived)")),
        "{log3:?}"
    );
    assert!(
        fs::read_to_string(d.join("out/profile.tsv"))
            .unwrap()
            .contains("\nname\tReg\n")
    );
}

#[test]
fn the_opengl_capture_evidence() {
    use ibuilder_profile::guess::GlEvidence;
    let nvn_egl = GlEvidence {
        nvn: true,
        egl: true,
        gl_names: 1,
        ..Default::default()
    };
    assert!(
        nvn_egl
            .gl_capture()
            .unwrap()
            .contains("names glShaderSource")
    );
    let calls = GlEvidence {
        nvn: true,
        gl_calls: true,
        gl_src: 3,
        ..Default::default()
    };
    assert!(
        calls
            .gl_capture()
            .unwrap()
            .contains("(3 GLSL strings in main)")
    );
    // NVN alone, EGL without a GL shader call named, a game with no NVN, a game that compiles its own GLSL with GLSLC: no capture
    for e in [
        GlEvidence {
            nvn: true,
            ..Default::default()
        },
        GlEvidence {
            nvn: true,
            egl: true,
            ..Default::default()
        },
        GlEvidence {
            egl: true,
            gl_calls: true,
            gl_names: 4,
            ..Default::default()
        },
        GlEvidence {
            glslc: true,
            glsl_src: 2,
            ..nvn_egl.clone()
        },
    ] {
        assert_eq!(e.gl_capture(), None, "{e:?}");
    }
    // GLSLC imported but no GLSL source in main: the capture stays on
    assert!(
        GlEvidence {
            glslc: true,
            ..nvn_egl
        }
        .gl_capture()
        .is_some()
    );
}

#[test]
fn a_guessed_profile_turns_the_opengl_capture_on_but_never_over_an_explicit_choice() {
    let d = tmp("glcapture");
    let ex = d.join("extract");
    let main = |syms: &[(&str, bool, u8)], extra: &[u8]| nso(&spec(syms, extra));
    let gl_main = main(
        &[
            ("nnMain", true, 1),
            ("nvnBootstrapLoader", false, 1),
            ("eglCreateWindowSurface", false, 1),
        ],
        b"NintendoSDK_nnSdk-12_0_0\0glShaderSource\0",
    );
    let write_exefs = |m: Vec<u8>| {
        exefs(
            &ex.join("ExeFS"),
            &[
                ("main", m),
                ("sdk", nso(&spec(&[("f", true, 1)], b""))),
                ("main.npdm", npdm(0, 0x0100CCCC00000000)),
            ],
        )
    };
    write_exefs(gl_main.clone());
    let rom = manifest(&ex, &["/Data/a.dat\t9000000\t00"]);
    let bundle = d.join("bundle");
    for s in ["dm/games", "dm/host", "dm/gfx"] {
        fs::create_dir_all(bundle.join(s)).unwrap();
    }
    let pdir = d.join("derived").join("0100CCCC00000000");
    let mut cfg = DeriveConfig::new(&ex, &bundle);
    cfg.romfs = Some(rom);
    cfg.profile = Some(d.join("out").join("profile.tsv"));
    cfg.profile_out = Some(pdir.clone());
    let run = |cfg: &DeriveConfig| {
        let mut log = Vec::new();
        derive(cfg, &mut |m| log.push(m.to_string())).unwrap();
        log
    };
    let table = pdir.join("gl_capture.tsv");
    let decided = pdir.join(".gl_capture_guess");

    // an NVN game whose main also links EGL and names glShaderSource: the guessed profile turns the capture on
    let log = run(&cfg);
    assert!(
        log.iter()
            .any(|l| l.contains("OpenGL capture on (guessed)")),
        "{log:?}"
    );
    let text = fs::read_to_string(&table).unwrap();
    assert!(text.lines().all(|l| l.starts_with('#')), "{text}");
    assert!(fs::read_to_string(&decided).unwrap().starts_with("on: "));
    // the profile itself carries no new key (the capture is the table's presence, as for a registered game)
    assert!(
        !fs::read_to_string(d.join("out/profile.tsv"))
            .unwrap()
            .contains("gl_capture")
    );

    // deleted by hand: the next boot (the table reused) leaves it off
    fs::remove_file(&table).unwrap();
    let log = run(&cfg);
    assert!(
        log[0].starts_with("profile: reusing the provisional table"),
        "{log:?}"
    );
    assert!(!table.exists());

    // a provisional table derived before this rule (no decision beside it): main alone is read, once
    fs::remove_file(&decided).unwrap();
    run(&cfg);
    assert!(table.is_file() && decided.is_file());

    // a gl_capture.tsv already there (written by hand) is kept as it is
    fs::write(&table, "# mine\nkey\tdeadbeef\n").unwrap();
    fs::remove_file(&decided).unwrap();
    run(&cfg);
    assert_eq!(
        fs::read_to_string(&table).unwrap(),
        "# mine\nkey\tdeadbeef\n"
    );
    assert!(fs::read_to_string(&decided).unwrap().starts_with("kept"));

    // an NVN game with no OpenGL: off, and so said
    fs::remove_dir_all(&pdir).unwrap();
    write_exefs(main(
        &[("nnMain", true, 1), ("nvnBootstrapLoader", false, 1)],
        b"NintendoSDK_nnSdk-12_0_0\0",
    ));
    let log = run(&cfg);
    assert!(!log.iter().any(|l| l.contains("OpenGL capture")), "{log:?}");
    assert!(!table.exists());
    assert!(fs::read_to_string(&decided).unwrap().starts_with("off: "));

    // a registered table: nothing is guessed, in its folder or in a derived one
    fs::remove_dir_all(&pdir).unwrap();
    write_exefs(gl_main);
    let reg = bundle.join("dm/games/0100CCCC00000000");
    fs::create_dir_all(&reg).unwrap();
    fs::write(reg.join("game.tsv"), "title_id\t0100CCCC00000000\nprogram_id\t0100CCCC00000000\nname\tReg\nromfs_marker\tx\nmodules\tmain\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nbuild\tv1\t9.9\tmain=beef\n").unwrap();
    let log = run(&cfg);
    assert!(
        log.iter().any(|l| l.contains("(registered, not derived)")),
        "{log:?}"
    );
    assert!(!reg.join("gl_capture.tsv").exists() && !table.exists());
}

#[test]
fn nacp_name_and_version() {
    use ibuilder_profile::nacp;
    let d = tmp("nacp");
    let mut b = vec![0u8; 0x4000];
    let name = "Grizzy \u{2122}";
    b[0x300..0x300 + name.len()].copy_from_slice(name.as_bytes());
    b[0x3060..0x3060 + 7].copy_from_slice(b"1.2.3.4");
    let p = d.join("control.nacp");
    fs::write(&p, &b).unwrap();
    assert_eq!(nacp::name(&p).unwrap(), "Grizzy \u{2122}");
    assert_eq!(nacp::version(&p).unwrap(), "1.2.3"); // at most three components
    assert_eq!(nacp::name(&d.join("missing")).unwrap(), "");
    // an unprintable first title makes the name empty (the Python: the first non-empty entry is not printable)
    b[0x300] = 0x01;
    fs::write(&p, &b).unwrap();
    assert_eq!(nacp::name(&p).unwrap(), "");
}

#[test]
fn nacp_format1_compressed_and_fail_closed() {
    use flate2::{Compression, write::DeflateEncoder};
    use ibuilder_profile::nacp;
    use std::io::Write;
    let d = tmp("nacp-format1");
    let p = d.join("control.nacp");
    let mut table = vec![0u8; 0x6000];
    let en = "Sample Adventure";
    let zh = "范例冒险";
    table[0..en.len()].copy_from_slice(en.as_bytes());
    table[14 * 0x300..14 * 0x300 + zh.len()].copy_from_slice(zh.as_bytes());
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&table).unwrap();
    let z = enc.finish().unwrap();
    let mut b = vec![0u8; 0x4000];
    b[0..2].copy_from_slice(&(z.len() as u16).to_le_bytes());
    b[2..2 + z.len()].copy_from_slice(&z);
    b[0x3215] = 1;
    fs::write(&p, &b).unwrap();
    assert_eq!(nacp::name(&p).unwrap(), en);
    assert_eq!(nacp::titles(&p).unwrap()[14].as_deref(), Some(zh));

    // Corrupt payload with TitlesDataFormat = 1 must return empty, never raw deflate bytes.
    let mut bad = vec![0u8; 0x4000];
    bad[0..2].copy_from_slice(&20u16.to_le_bytes());
    bad[2..22].copy_from_slice(b"NotCompressedAscii!!");
    bad[0x3215] = 1;
    fs::write(&p, &bad).unwrap();
    assert_eq!(nacp::name(&p).unwrap(), "");
}

#[test]
fn romfs_listing_from_a_dmromfs1_image() {
    use ibuilder_profile::romfs::romfs_for_each;
    let d = tmp("romfs");
    // index: root(dir, children 1..4), "Data"(dir children 4..5), "a.bin"(file), "z.txt"(file), "x.dat"(file in Data)
    let data = b"HEADER0123456789012345678901234567890123".to_vec(); // 40 bytes: file a.bin
    let mut ents: Vec<(u64, u64, u32, u16, u8)> = Vec::new();
    let names = ["", "Data", "a.bin", "z.txt", "x.dat"];
    let mut pool = Vec::new();
    let mut offs = Vec::new();
    for n in names {
        offs.push((pool.len() as u32, n.len() as u16));
        pool.extend_from_slice(n.as_bytes());
    }
    let f0 = 32u64; // file data region starts after the header
    ents.push((1, 3, offs[0].0, offs[0].1, 0)); // root: Data, a.bin, z.txt
    ents.push((4, 1, offs[1].0, offs[1].1, 0)); // Data: x.dat
    ents.push((f0, 40, offs[2].0, offs[2].1, 1));
    ents.push((f0 + 40, 4, offs[3].0, offs[3].1, 1));
    ents.push((f0 + 44, 3, offs[4].0, offs[4].1, 1));
    let mut index = Vec::new();
    for (a, b, no, nl, t) in &ents {
        index.extend_from_slice(&a.to_le_bytes());
        index.extend_from_slice(&b.to_le_bytes());
        index.extend_from_slice(&no.to_le_bytes());
        index.extend_from_slice(&nl.to_le_bytes());
        index.push(*t);
        index.push(0);
    }
    index.extend_from_slice(&pool);
    let body: Vec<u8> = [data.clone(), b"ABCD".to_vec(), b"xyz".to_vec()].concat();
    let off = 32 + body.len() as u64;
    let mut img = Vec::new();
    img.extend_from_slice(b"DMROMFS1");
    img.extend_from_slice(&off.to_le_bytes());
    img.extend_from_slice(&(index.len() as u64).to_le_bytes());
    img.extend_from_slice(&(ents.len() as u64).to_le_bytes());
    img.extend(&body);
    img.extend(&index);
    let p = d.join("RomFS.img");
    fs::write(&p, &img).unwrap();
    let mut seen = Vec::new();
    romfs_for_each(&p, &mut |path, size, head| {
        seen.push((path.to_string(), size, head.len()))
    })
    .unwrap();
    // os.walk order: the root's files (a.bin, z.txt) first, then Data's
    assert_eq!(
        seen,
        vec![
            ("/a.bin".to_string(), 40, 32),
            ("/z.txt".to_string(), 4, 4),
            ("/Data/x.dat".to_string(), 3, 3)
        ]
    );
    // damaged: unsorted names
    let mut bad = img.clone();
    let swap = bad.len() - pool.len();
    bad[swap + 4..swap + 9].copy_from_slice(b"~~~~~"); // renames "a.bin" so it sorts after "z.txt"
    fs::write(d.join("bad.img"), &bad).unwrap();
    let e = romfs_for_each(&d.join("bad.img"), &mut |_, _, _| {})
        .unwrap_err()
        .to_string();
    assert!(e.contains("unsorted or duplicate RomFS image names"), "{e}");
    let mut trunc = img.clone();
    trunc.truncate(img.len() - 5);
    fs::write(d.join("trunc.img"), &trunc).unwrap();
    assert!(romfs_for_each(&d.join("trunc.img"), &mut |_, _, _| {}).is_err());
}

// ---- ZBIC: an NSO whose three segments are the same ZBIC frame (the `zbic` package's compressor, level 3, of `zbic_plain()`) ----
const ZBIC_FRAME_HEX: &str = "5a424943601011dd0900d41254686520717569636b2062726f776e20666f78206a756d7073206f76657220746865206c617a7920646f672e20000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff020000fd0656350b5ee8ab32";
fn zbic_plain() -> Vec<u8> {
    let mut v = b"The quick brown fox jumps over the lazy dog. ".repeat(80);
    for _ in 0..4 {
        v.extend(0u8..=255);
    }
    v
}
fn zbic_frame() -> Vec<u8> {
    (0..ZBIC_FRAME_HEX.len() / 2)
        .map(|i| u8::from_str_radix(&ZBIC_FRAME_HEX[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}
fn zbic_nso_bytes() -> Vec<u8> {
    let (plain, frame) = (zbic_plain(), zbic_frame());
    let mut h = vec![0u8; 0x100];
    h[0..4].copy_from_slice(b"NSO0");
    h[0xC..0x10].copy_from_slice(&(0x07u32 | 0x38 | 0x80).to_le_bytes());
    let mut at = 0x100u32;
    for i in 0..3usize {
        h[0x10 + 0x10 * i..0x14 + 0x10 * i].copy_from_slice(&at.to_le_bytes());
        h[0x14 + 0x10 * i..0x18 + 0x10 * i].copy_from_slice(&(0x2000 * i as u32).to_le_bytes());
        h[0x18 + 0x10 * i..0x1C + 0x10 * i].copy_from_slice(&(plain.len() as u32).to_le_bytes());
        h[0x60 + 4 * i..0x64 + 4 * i].copy_from_slice(&(frame.len() as u32).to_le_bytes());
        h[0xA0 + 0x20 * i..0xC0 + 0x20 * i].copy_from_slice(&Sha256::digest(&plain));
        at += frame.len() as u32;
    }
    for _ in 0..3 {
        h.extend_from_slice(&frame);
    }
    h
}

#[test]
fn nso_loads_zbic_segments_and_checks_them() {
    let f = zbic_nso_bytes();
    let m = nso::load_bytes(&f, "t").unwrap();
    for i in 0..3 {
        let (mo, sz) = m.segments[i];
        assert_eq!(
            (mo as usize, &m.image[mo as usize..(mo + sz) as usize]),
            (0x2000 * i, &zbic_plain()[..])
        );
    }
    let mut bad = f.clone();
    let n = bad.len();
    bad[n - 5] ^= 0x10;
    let e = nso::load_bytes(&bad, "t").unwrap_err().to_string();
    assert!(e.contains("ZBIC") || e.contains("SHA-256"), "{e}");
}

#[test]
fn nso_refuses_a_small_file_that_asks_for_a_huge_image() {
    // ZBIC may expand 32768:1, so 0x9000 stored bytes pass the ratio check for a text segment of 600 MiB: refused before the image is allocated
    let mut h = vec![0u8; 0x100 + 0x9000];
    h[0..4].copy_from_slice(b"NSO0");
    h[0xC..0x10].copy_from_slice(&(0x01u32 | 0x80).to_le_bytes());
    let text = 600u32 << 20;
    h[0x10..0x14].copy_from_slice(&0x100u32.to_le_bytes());
    h[0x18..0x1C].copy_from_slice(&text.to_le_bytes());
    h[0x60..0x64].copy_from_slice(&0x9000u32.to_le_bytes());
    for i in 1..3usize {
        h[0x14 + 0x10 * i..0x18 + 0x10 * i].copy_from_slice(&text.to_le_bytes());
    }
    let e = nso::load_bytes(&h, "t").unwrap_err().to_string();
    assert!(e.contains("an NSO image may take"), "{e}");
}

// ---- upstream game profiles (src/upstream.rs, docs/UPSTREAM-PROFILES.md): no network, a fake GitHub behind the Fetcher trait ----------------

mod upstream_profiles {
    use super::*;
    use ibuilder_profile::upstream::{
        Fetcher, Found, Miss, Upstream, git_blob_sha1, known_keys, lookup,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    const ID: &str = "0100BBBB00000000";
    const COMMIT: &str = "2caac44f409feff3d70c1db50dec7bb6921a5903";
    const API: &str = "https://api.test";
    const RAW: &str = "https://raw.test";
    const GAME: &str = "# an upstream table\ntitle_id\t0100BBBB00000000\nprogram_id\t0100BBBB00000000\nname\tUpstream Game\nromfs_marker\tData/a.resS\nmodules\tmain sdk\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nfps_target\t30\nbuild\tv0\t1.0.0\tmain=beef\n";

    /// GitHub as the lookup sees it: `main` resolves to COMMIT; the contents API lists a folder; raw serves its files. Every URL asked is kept.
    #[derive(Default)]
    struct FakeGitHub {
        folders: BTreeMap<String, Vec<(String, Vec<u8>)>>,
        urls: Mutex<Vec<String>>,
        rate_limited: bool,
        /// a URL containing this gets no answer (a timeout)
        no_answer: Option<String>,
        /// this file arrives with one byte changed
        corrupt: Option<String>,
    }

    impl FakeGitHub {
        fn with(files: &[(&str, &[u8])]) -> FakeGitHub {
            let mut f = FakeGitHub::default();
            f.folders.insert(
                ID.into(),
                files
                    .iter()
                    .map(|(n, b)| (n.to_string(), b.to_vec()))
                    .collect(),
            );
            f
        }
        fn asked(&self) -> Vec<String> {
            self.urls.lock().unwrap().clone()
        }
    }

    impl Fetcher for FakeGitHub {
        fn get(&self, url: &str, _accept: &str, max: u64, out: &Path) -> Result<u16, String> {
            self.urls.lock().unwrap().push(url.to_string());
            if self.no_answer.as_deref().is_some_and(|s| url.contains(s)) {
                return Err("timed out".into());
            }
            let reply = |status: u16, body: &[u8]| -> Result<u16, String> {
                if body.len() as u64 > max {
                    return Err("too big".into());
                }
                fs::write(out, body).unwrap();
                Ok(status)
            };
            if let Some(rest) = url.strip_prefix(&format!("{API}/repos/seedds/nxnative/")) {
                if self.rate_limited {
                    return reply(
                        403,
                        b"{\"message\":\"API rate limit exceeded for 192.0.2.1.\"}",
                    );
                }
                if rest == "commits/main" {
                    return reply(200, COMMIT.as_bytes());
                }
                let want = format!("?ref={COMMIT}");
                if let Some(id) = rest
                    .strip_prefix("contents/dm/games/")
                    .and_then(|r| r.strip_suffix(want.as_str()))
                {
                    return match self.folders.get(id) {
                        None => reply(404, b"{\"message\":\"Not Found\"}"),
                        Some(files) => {
                            let v: Vec<serde_json::Value> = files
                                .iter()
                                .map(|(n, b)| {
                                    serde_json::json!({"name": n, "path": format!("dm/games/{id}/{n}"), "type": "file", "size": b.len(), "sha": git_blob_sha1(b)})
                                })
                                .collect();
                            reply(200, serde_json::to_string(&v).unwrap().as_bytes())
                        }
                    };
                }
            }
            if let Some(rest) =
                url.strip_prefix(&format!("{RAW}/seedds/nxnative/{COMMIT}/dm/games/"))
            {
                let (id, name) = rest.split_once('/').unwrap();
                if let Some((_, b)) = self
                    .folders
                    .get(id)
                    .and_then(|f| f.iter().find(|(n, _)| n == name))
                {
                    let mut b = b.clone();
                    if self.corrupt.as_deref() == Some(name) {
                        b[0] ^= 1;
                    }
                    return reply(200, &b);
                }
            }
            reply(404, b"404: Not Found")
        }
    }

    /// No network at all: any request is a failure of the test.
    struct Offline;
    impl Fetcher for Offline {
        fn get(&self, url: &str, _: &str, _: u64, _: &Path) -> Result<u16, String> {
            panic!("a request was made offline: {url}")
        }
    }

    fn upstream(root: &Path, f: Option<Arc<dyn Fetcher>>) -> Upstream {
        let mut u = Upstream::new(root.join("profiles-cache"), f);
        u.api_base = API.into();
        u.raw_base = RAW.into();
        u
    }

    /// A tiny game the provisional derivation can read (the test above's), its title ID ID.
    fn game(d: &Path) -> DeriveConfig {
        let ex = d.join("extract");
        exefs(
            &ex.join("ExeFS"),
            &[
                (
                    "main",
                    nso(&spec(&[("nnMain", true, 1)], b"NintendoSDK_nnSdk-12_0_0")),
                ),
                ("sdk", nso(&spec(&[("f", true, 1)], b""))),
                ("main.npdm", npdm(0x1000000, 0x0100BBBB00000000)),
            ],
        );
        let rom = manifest(&ex, &["/Data/a.resS\t9000000\t00", "/Data/b.dat\t1\t00"]);
        let bundle = d.join("bundle");
        for s in ["dm/games", "dm/host", "dm/gfx"] {
            fs::create_dir_all(bundle.join(s)).unwrap();
        }
        let mut cfg = DeriveConfig::new(&ex, &bundle);
        cfg.romfs = Some(rom);
        cfg.profile = Some(d.join("profile.tsv"));
        cfg.profile_out = Some(d.join("profile-derived").join(ID));
        cfg
    }

    fn run(cfg: &DeriveConfig) -> (PathBuf, Vec<String>) {
        let mut log = Vec::new();
        let out = derive(cfg, &mut |m| log.push(m.to_string())).unwrap();
        (out, log)
    }

    fn leftovers(root: &Path) -> Vec<String> {
        fs::read_dir(root.join("profiles-cache"))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains(".part-") || n.contains(".old-") || n == ID)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn pso_row(hex_len: usize) -> String {
        format!("R\t{}\n", "0".repeat(hex_len))
    }

    #[test]
    fn an_upstream_profile_is_fetched_checked_cached_and_rendered_like_a_registered_one() {
        let d = tmp("upstream-fetch");
        let pso = format!("# seed\nS\tk_b\t0\n{}{}", pso_row(1024), pso_row(10));
        let big = vec![b'x'; 100_000];
        let gh = Arc::new(FakeGitHub::with(&[
            ("README.md", b"# notes"),
            ("game.tsv", GAME.as_bytes()),
            ("patches.py", b"CUTS = {}"),
            ("pso_manifest.tsv", pso.as_bytes()),
            ("shader_map.tsv", &big),
        ]));
        let mut cfg = game(&d);
        cfg.upstream = Some(upstream(&d, Some(gh.clone())));
        let (out, log) = run(&cfg);
        let bytes = GAME.len() + pso.len();
        assert!(
            log.iter().any(|l| *l
                == format!(
                    "profile: upstream seedds/nxnative@{COMMIT} dm/games/{ID} (2 files, {bytes} bytes) -- game.py profile renders it"
                )),
            "{log:#?}"
        );
        assert_eq!(
            log.last().unwrap(),
            &format!(
                "profile source: upstream fetched (seedds/nxnative@{COMMIT} dm/games/{ID} (2 files, {bytes} bytes))"
            )
        );
        assert!(
            log.iter()
                .any(|l| l
                    .contains("1 of 2 pipeline rows have a key layout this host does not read")),
            "{log:#?}"
        );
        assert!(
            log.iter().any(|l| l.contains("code patches (patches.py)")),
            "{log:#?}"
        );
        // only the files the app consumes, from one commit, and nothing but the title ID's path asked
        let cache = d.join("profiles-cache").join(ID);
        let mut names: Vec<String> = fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["game.tsv", "provenance.txt", "pso_manifest.tsv"]);
        assert_eq!(
            gh.asked(),
            [
                format!("{API}/repos/seedds/nxnative/commits/main"),
                format!("{API}/repos/seedds/nxnative/contents/dm/games/{ID}?ref={COMMIT}"),
                format!("{RAW}/seedds/nxnative/{COMMIT}/dm/games/{ID}/game.tsv"),
                format!("{RAW}/seedds/nxnative/{COMMIT}/dm/games/{ID}/pso_manifest.tsv"),
            ]
        );
        let prov = fs::read_to_string(cache.join("provenance.txt")).unwrap();
        assert!(
            prov.contains(&format!("\ncommit\t{COMMIT}\n"))
                && prov.contains("\nskipped\tpatches.py\n"),
            "{prov}"
        );
        assert!(
            !d.join("profile-derived").join(ID).exists(),
            "nothing provisional was derived"
        );
        assert!(leftovers(&d) == [ID.to_string()], "{:?}", leftovers(&d));
        // the same table, registered in a bundle, renders the same profile (but for the header line naming the folder)
        let reg = tmp("upstream-fetch-registered");
        let mut rcfg = game(&reg);
        fs::create_dir_all(rcfg.bundle.join("dm/games").join(ID)).unwrap();
        fs::write(rcfg.bundle.join("dm/games").join(ID).join("game.tsv"), GAME).unwrap();
        rcfg.upstream = None;
        let (rout, rlog) = run(&rcfg);
        assert_eq!(
            rlog.last().unwrap(),
            &format!("profile source: registered (dm/games/{ID}/game.tsv in the bundle)")
        );
        let body = |p: &Path| {
            fs::read_to_string(p)
                .unwrap()
                .lines()
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(body(&out), body(&rout));
        assert!(body(&out).contains("\nfps_target\t30\n"));
        // the second build is served from the cache, with no request at all
        cfg.upstream = Some(upstream(&d, Some(Arc::new(Offline))));
        let (_, log2) = run(&cfg);
        assert!(
            log2.last()
                .unwrap()
                .starts_with("profile source: upstream cache (seedds/nxnative@"),
            "{log2:#?}"
        );
        // ... and so with upstream profiles off (no fetcher): the cache is local data
        cfg.upstream = Some(upstream(&d, None));
        let (_, log3) = run(&cfg);
        assert!(
            log3.last()
                .unwrap()
                .starts_with("profile source: upstream cache"),
            "{log3:#?}"
        );
    }

    #[test]
    fn a_title_id_upstream_does_not_know_gets_the_provisional_profile_and_is_not_asked_again_for_a_day()
     {
        let d = tmp("upstream-404");
        let gh = Arc::new(FakeGitHub::default());
        let mut cfg = game(&d);
        cfg.upstream = Some(upstream(&d, Some(gh.clone())));
        let (_, log) = run(&cfg);
        assert!(
            log.iter().any(|l| l.starts_with(&format!(
                "profile: upstream: not upstream: seedds/nxnative@{} has no dm/games/{ID}",
                &COMMIT[..12]
            ))),
            "{log:#?}"
        );
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: provisional ("),
            "{log:#?}"
        );
        assert!(
            d.join("profile-derived")
                .join(ID)
                .join("game.tsv")
                .is_file()
        );
        assert_eq!(gh.asked().len(), 2);
        assert!(d.join("profiles-cache/.unknown").join(ID).is_file());
        // the next build within a day asks nothing
        let (_, log2) = run(&cfg);
        assert_eq!(gh.asked().len(), 2, "{:?}", gh.asked());
        assert!(
            log2.iter().any(|l| l.contains("asked again after 24 h")),
            "{log2:#?}"
        );
        assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    }

    #[test]
    fn upstream_profiles_off_ask_nothing_and_say_so() {
        let d = tmp("upstream-off");
        let mut cfg = game(&d);
        cfg.upstream = Some(upstream(&d, None));
        let (_, log) = run(&cfg);
        let last = log.last().unwrap();
        assert!(
            last.starts_with("profile source: provisional (")
                && last.contains(
                    "upstream profiles are off (profile_upstream=0), so seedds/nxnative was not asked"
                ),
            "{last}"
        );
    }

    #[test]
    fn a_rate_limit_a_timeout_or_a_damaged_answer_leaves_nothing_behind() {
        let known = known_keys(Path::new("/nonexistent"));
        let files: &[(&str, &[u8])] = &[
            ("game.tsv", GAME.as_bytes()),
            ("pso_manifest.tsv", b"S\tk\t0\n"),
        ];
        let cases: Vec<(FakeGitHub, &str)> = vec![
            (
                FakeGitHub {
                    rate_limited: true,
                    ..FakeGitHub::with(files)
                },
                "rate limit",
            ),
            (
                FakeGitHub {
                    no_answer: Some("pso_manifest".into()),
                    ..FakeGitHub::with(files)
                },
                "timed out",
            ),
            (
                FakeGitHub {
                    corrupt: Some("game.tsv".into()),
                    ..FakeGitHub::with(files)
                },
                "that are not the listed file",
            ),
        ];
        for (i, (gh, why)) in cases.into_iter().enumerate() {
            let d = tmp(&format!("upstream-fail-{i}"));
            let up = upstream(&d, Some(Arc::new(gh)));
            let r = lookup(&up, ID, &known, &mut |_| {});
            match r {
                Err(Miss::Failed(m)) => assert!(m.contains(why), "{m}"),
                other => panic!("{why}: {other:?}"),
            }
            assert!(leftovers(&d).is_empty(), "{why}: {:?}", leftovers(&d));
            assert!(
                !d.join("profiles-cache/.unknown").join(ID).exists(),
                "a failure is not a 'not upstream'"
            );
        }
    }

    #[test]
    fn a_table_this_host_cannot_read_is_refused_by_name() {
        let known = known_keys(Path::new("/nonexistent"));
        let refuse = |text: String| -> String {
            let d = tmp("upstream-refuse");
            let up = upstream(
                &d,
                Some(Arc::new(FakeGitHub::with(&[("game.tsv", text.as_bytes())]))),
            );
            let r = lookup(&up, ID, &known, &mut |_| {});
            assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
            match r {
                Err(Miss::Refused(m)) => m,
                other => panic!("{other:?}"),
            }
        };
        let m = refuse(format!("{GAME}future_unknown_key\t1\n"));
        assert!(
            m.contains("keys this app's engine does not know: future_unknown_key"),
            "{m}"
        );
        assert!(
            refuse(GAME.replace("fps_target\t30", "fps_target\t45"))
                .contains("does not render: 0100BBBB00000000: fps_target must be 0, 30 or 60: 45")
        );
        assert!(
            refuse(GAME.replace("title_id\t0100BBBB00000000", "title_id\t0100CCCC00000000"))
                .contains("says title_id 0100CCCC00000000")
        );
        // keys newer than the engine that its host never reads are taken, and named
        let d = tmp("upstream-inert");
        let text = format!(
            "{GAME}ios_seen_shaders\t1\nnro_optional\ta b\njit_boot_route\tx\ngl_capture_route\ty\n"
        );
        let up = upstream(
            &d,
            Some(Arc::new(FakeGitHub::with(&[("game.tsv", text.as_bytes())]))),
        );
        let mut log = Vec::new();
        assert!(matches!(
            lookup(&up, ID, &known, &mut |l| log.push(l.to_string())),
            Ok(Found::Fetched(..))
        ));
        assert!(
            log.iter()
                .any(|l| l
                    .contains("which its host does not read: jit_boot_route, gl_capture_route")),
            "{log:#?}"
        );
        // the keys the v1.5.3 game.py reads are schema keys now: taken without a note, and checked like the rest
        let d = tmp("upstream-v153-keys");
        let text = format!(
            "{GAME}mem_alias_align\t0x200000\ntex_copy_staging\t0123456789abcdef0123456789abcdef:0x100\nrender_cap\t1920x1080 1600x900\n"
        );
        let up = upstream(
            &d,
            Some(Arc::new(FakeGitHub::with(&[("game.tsv", text.as_bytes())]))),
        );
        let mut log = Vec::new();
        assert!(matches!(
            lookup(&up, ID, &known, &mut |l| log.push(l.to_string())),
            Ok(Found::Fetched(..))
        ));
        assert!(
            !log.iter()
                .any(|l| l.contains("which its host does not read")),
            "{log:#?}"
        );
        assert!(refuse(format!("{GAME}tex_copy_staging\tx\n")).contains(
            "tex_copy_staging takes a main build ID and an aligned return address offset: x"
        ));
        // a bundled profile that uses a key teaches it: an app built from a newer engine takes the newer tables
        let b = tmp("upstream-bundle-keys");
        fs::create_dir_all(b.join("X")).unwrap();
        fs::write(b.join("X/game.tsv"), "future_bundle_key\tx\n").unwrap();
        assert!(known_keys(&b).contains("future_bundle_key"));
    }

    #[test]
    fn a_damaged_cache_is_removed_and_fetched_again() {
        let known = known_keys(Path::new("/nonexistent"));
        let d = tmp("upstream-damaged");
        let gh = Arc::new(FakeGitHub::with(&[("game.tsv", GAME.as_bytes())]));
        let up = upstream(&d, Some(gh.clone()));
        assert!(matches!(
            lookup(&up, ID, &known, &mut |_| {}),
            Ok(Found::Fetched(..))
        ));
        let cached = d.join("profiles-cache").join(ID).join("game.tsv");
        fs::write(&cached, GAME.replace("Upstream Game", "Edited Game")).unwrap();
        let mut log = Vec::new();
        assert!(matches!(
            lookup(&up, ID, &known, &mut |l| log.push(l.to_string())),
            Ok(Found::Fetched(..))
        ));
        assert!(
            log.iter()
                .any(|l| l.contains("is damaged (game.tsv does not match its record): removed")),
            "{log:#?}"
        );
        assert_eq!(fs::read_to_string(&cached).unwrap(), GAME);
        // without a fetcher a damaged cache is not used either
        fs::write(&cached, "x").unwrap();
        assert_eq!(
            lookup(&upstream(&d, None), ID, &known, &mut |_| {}).unwrap_err(),
            Miss::Off
        );
    }

    #[test]
    fn an_upstream_table_replaces_a_provisional_one_and_a_registered_table_wins_over_both() {
        let d = tmp("upstream-replace");
        let mut cfg = game(&d);
        let (_, log) = run(&cfg); // no upstream at all: the provisional table, as before
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: provisional")
        );
        let pdir = d.join("profile-derived").join(ID);
        assert!(pdir.join("game.tsv").is_file());
        cfg.upstream = Some(upstream(
            &d,
            Some(Arc::new(FakeGitHub::with(&[("game.tsv", GAME.as_bytes())]))),
        ));
        let (out, log2) = run(&cfg);
        assert!(
            log2.iter()
                .any(|l| l.contains("the provisional table derived before")
                    && l.contains(".replaced")),
            "{log2:#?}"
        );
        assert!(
            !pdir.exists()
                && d.join("profiles-cache/.replaced")
                    .join(ID)
                    .join("game.tsv")
                    .is_file()
        );
        assert!(
            fs::read_to_string(&out)
                .unwrap()
                .contains("\nname\tUpstream Game\n")
        );
        let reg = cfg.bundle.join("dm/games").join(ID);
        fs::create_dir_all(&reg).unwrap();
        fs::write(
            reg.join("game.tsv"),
            GAME.replace("Upstream Game", "Registered Game"),
        )
        .unwrap();
        let (out, log3) = run(&cfg);
        assert!(
            log3.last()
                .unwrap()
                .starts_with("profile source: registered")
        );
        assert!(
            fs::read_to_string(&out)
                .unwrap()
                .contains("\nname\tRegistered Game\n")
        );
    }

    /// This device's heap check copies a registered (or upstream) table into `profile-derived/<id>` with the memory keys the game asked for. A later
    /// correction of the table (a new app version, a refreshed upstream cache) still reaches profile.tsv and the copy the stages after this one read
    /// (`game_table_dir`: the derived folder first), and the device's keys stay.
    #[test]
    fn a_table_corrected_after_a_heap_check_reaches_the_profile_with_the_device_keys() {
        let d = tmp("device-keys");
        let mut cfg = game(&d);
        let reg = cfg.bundle.join("dm/games").join(ID);
        fs::create_dir_all(&reg).unwrap();
        fs::write(
            reg.join("game.tsv"),
            GAME.replace("Upstream Game", "Registered Game"),
        )
        .unwrap();
        run(&cfg);
        // what apply_heap_check leaves: the table copied, a key changed in place, a key the table has not added, each under its note
        let pdir = d.join("profile-derived").join(ID);
        fs::create_dir_all(&pdir).unwrap();
        let adjusted = GAME
            .replace("Upstream Game", "Registered Game")
            .replace("mem_alias\t0x10000000", "mem_alias\t0x40000000")
            + "# heap check (this device): mem_alias 0x40000000: the game asked for a 3.00 GB heap\n# heap check (this device): stdalloc_cap 0x40000000: no heap set\nstdalloc_cap\t0x40000000\n";
        fs::write(pdir.join("game.tsv"), &adjusted).unwrap();
        // the app's next version corrects another row of the table
        fs::write(
            reg.join("game.tsv"),
            GAME.replace("Upstream Game", "Registered Game v2")
                .replace("fps_target\t30", "fps_target\t60"),
        )
        .unwrap();
        let (out, log) = run(&cfg);
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: registered+device"),
            "{log:#?}"
        );
        let prof = fs::read_to_string(&out).unwrap();
        assert!(prof.contains("\nname\tRegistered Game v2\n"), "{prof}");
        assert!(prof.contains("\nmem_alias\t0x40000000\n"), "{prof}");
        let copy = fs::read_to_string(pdir.join("game.tsv")).unwrap();
        for want in [
            "\nname\tRegistered Game v2\n",
            "\nfps_target\t60\n",
            "\nmem_alias\t0x40000000\n",
            "\nstdalloc_cap\t0x40000000\n",
            "\n# heap check (this device): mem_alias 0x40000000: the game asked for a 3.00 GB heap\n",
            "\n# heap check (this device): stdalloc_cap 0x40000000: no heap set\n",
        ] {
            assert!(copy.contains(want), "{want:?} not in\n{copy}");
        }
        assert!(
            !copy.contains("\nmem_alias\t0x10000000\n") && !copy.contains("fps_target\t30"),
            "{copy}"
        );
        assert!(
            log.iter()
                .any(|l| l.contains("made again from") && l.contains("mem_alias, stdalloc_cap")),
            "{log:#?}"
        );
        // a second build with the same table changes nothing
        let (_, log2) = run(&cfg);
        assert!(
            !log2.iter().any(|l| l.contains("made again from")),
            "{log2:#?}"
        );
        assert_eq!(fs::read_to_string(pdir.join("game.tsv")).unwrap(), copy);

        // the same over an upstream table: its cache corrected, the device's key kept
        fs::remove_dir_all(&reg).unwrap();
        fs::write(
            pdir.join("game.tsv"),
            GAME.replace("mem_alias\t0x10000000", "mem_alias\t0x40000000")
                + "# first boot heap (this device): mem_alias 0x40000000: main sets a heap\n",
        )
        .unwrap();
        cfg.upstream = Some(upstream(
            &d,
            Some(Arc::new(FakeGitHub::with(&[(
                "game.tsv",
                GAME.replace("Upstream Game", "Upstream Game v2").as_bytes(),
            )]))),
        ));
        let (out, log3) = run(&cfg);
        let prof = fs::read_to_string(&out).unwrap();
        assert!(
            prof.contains("\nname\tUpstream Game v2\n")
                && prof.contains("\nmem_alias\t0x40000000\n"),
            "{prof}\n{log3:#?}"
        );
        let copy = fs::read_to_string(pdir.join("game.tsv")).unwrap();
        assert!(
            copy.contains("\nname\tUpstream Game v2\n")
                && copy.contains("\nmem_alias\t0x40000000\n"),
            "{copy}"
        );
        assert!(
            copy.contains(
                "\n# first boot heap (this device): mem_alias 0x40000000: main sets a heap\n"
            ),
            "{copy}"
        );
    }

    /// The order a profile is taken in (src/bundled.rs): an upstream profile bundled with the app (`app/game-tables`, carrying `upstream.txt`;
    /// bundled as `dm/games/<id>/`) is a registered table: it is used before upstream is asked and before a guessed (provisional) table,
    /// which it sets aside; this device's own heap check corrections are laid over it.
    #[test]
    fn a_bundled_upstream_profile_comes_after_this_devices_corrections_and_before_a_guess() {
        let d = tmp("bundled-order");
        let mut cfg = game(&d);
        let (_, log) = run(&cfg);
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: provisional"),
            "{log:#?}"
        );
        let pdir = d.join("profile-derived").join(ID);
        assert!(pdir.join("game.tsv").is_file());
        // the next app version bundles upstream's table; upstream would answer too, and is not asked
        let reg = cfg.bundle.join("dm/games").join(ID);
        fs::create_dir_all(&reg).unwrap();
        fs::write(
            reg.join("game.tsv"),
            GAME.replace("Upstream Game", "Bundled Game"),
        )
        .unwrap();
        fs::write(
            reg.join(ibuilder_profile::bundled::MARKER),
            "source\tseedds/nxnative@x\n",
        )
        .unwrap();
        let gh = Arc::new(FakeGitHub::with(&[("game.tsv", GAME.as_bytes())]));
        cfg.upstream = Some(upstream(&d, Some(gh.clone())));
        let (out, log) = run(&cfg);
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: registered"),
            "{log:#?}"
        );
        assert!(
            fs::read_to_string(&out)
                .unwrap()
                .contains("\nname\tBundled Game\n")
        );
        assert!(gh.asked().is_empty(), "{:?}", gh.asked());
        assert!(!pdir.exists(), "the guessed table is set aside");
        // this device's heap check: its copy of the bundled table wins over the bundled one
        fs::create_dir_all(&pdir).unwrap();
        fs::write(
            pdir.join("game.tsv"),
            GAME.replace("Upstream Game", "Bundled Game")
                .replace("mem_alias\t0x10000000", "mem_alias\t0x40000000")
                + "# heap check (this device): mem_alias 0x40000000: the game asked for a 3.00 GB heap\n",
        )
        .unwrap();
        let (out, log) = run(&cfg);
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: registered+device"),
            "{log:#?}"
        );
        let prof = fs::read_to_string(&out).unwrap();
        assert!(
            prof.contains("\nname\tBundled Game\n") && prof.contains("\nmem_alias\t0x40000000\n"),
            "{prof}"
        );
        assert!(gh.asked().is_empty());
    }

    /// A provisional table is derived from one build of the game: a build of another version (its `main` has another build ID, here a `main` that
    /// now takes `movie_open` from a new `subsdk0`) derives it again, so its modules are the new version's, and this device's heap check is carried
    /// over; the same build reuses it.
    #[test]
    fn a_provisional_table_is_derived_again_for_another_build_of_the_game() {
        let d = tmp("provisional-rebuild");
        let cfg = game(&d);
        run(&cfg);
        let pdir = d.join("profile-derived").join(ID);
        let gtsv = pdir.join("game.tsv");
        let v1 = fs::read_to_string(&gtsv).unwrap();
        let bid1 = "07".repeat(16);
        assert!(v1.contains(&format!("\tmain={bid1}")), "{v1}");
        assert!(v1.contains("\nmodules\tmain sdk\n"), "{v1}");
        // what apply_heap_check leaves in a provisional table: the key changed in place, its note after the table; a shader table filled since
        let alias = v1
            .lines()
            .find(|l| l.starts_with("mem_alias\t"))
            .unwrap()
            .to_string();
        let adjusted = v1.replace(&alias, "mem_alias\t0x50000000")
            + "# heap check (this device): mem_alias 0x50000000: the game asked for a 3.00 GB heap\n";
        fs::write(&gtsv, &adjusted).unwrap();
        fs::write(pdir.join("shader_map.tsv"), "# kind: evidence\nrows\n").unwrap();
        // the same build: reused as it is
        let (_, log) = run(&cfg);
        assert!(
            log[0].starts_with("profile: reusing the provisional table"),
            "{log:#?}"
        );
        assert_eq!(fs::read_to_string(&gtsv).unwrap(), adjusted);
        // the game's update: another main, which takes a symbol from a new module
        let mut main = spec(
            &[("nnMain", true, 1), ("movie_open", false, 1)],
            b"NintendoSDK_nnSdk-12_0_0",
        );
        main.bid = [8; 0x20];
        exefs(
            &cfg.extract_out.join("ExeFS"),
            &[
                ("main", nso(&main)),
                (
                    "subsdk0",
                    nso(&spec(&[("movie_open", true, 1)], b"NintendoSDK_movie-3_1")),
                ),
            ],
        );
        let (out, log) = run(&cfg);
        assert!(
            log[0].contains("was derived from another build of the game")
                && log[0].contains(&"08".repeat(16)),
            "{log:#?}"
        );
        assert!(
            log.iter()
                .any(|l| l.contains("heap check carried over: mem_alias")),
            "{log:#?}"
        );
        let v2 = fs::read_to_string(&gtsv).unwrap();
        assert!(
            v2.contains(&format!("\tmain={}", "08".repeat(16)))
                && !v2.contains(&format!("main={bid1}")),
            "{v2}"
        );
        assert!(v2.contains("\nmodules\tmain subsdk0 sdk\n"), "{v2}");
        assert!(
            v2.contains("\nmem_alias\t0x50000000\n")
                && v2.contains("\n# heap check (this device): mem_alias 0x50000000: the game asked for a 3.00 GB heap\n")
                && !v2.contains(&alias),
            "{v2}"
        );
        let prof = fs::read_to_string(&out).unwrap();
        assert!(
            prof.contains("\nmodules\tmain subsdk0 sdk\n")
                && prof.contains("\nmem_alias\t0x50000000\n"),
            "{prof}"
        );
        assert_eq!(
            fs::read_to_string(pdir.join("shader_map.tsv")).unwrap(),
            "# kind: evidence\nrows\n"
        );
        // and that build reuses the new table
        let (_, log) = run(&cfg);
        assert!(
            log[0].starts_with("profile: reusing the provisional table"),
            "{log:#?}"
        );
    }

    /// A game built while the app did not know it keeps a provisional table in `profile-derived/<id>`; once an app update bundles
    /// `dm/games/<id>/game.tsv`, the provisional one is set aside, so the stages after the profile (`game_table_dir`: the derived folder
    /// first) read the registered table, not the guess.
    #[test]
    fn a_registered_table_sets_a_provisional_one_aside() {
        let d = tmp("registered-replace");
        let cfg = game(&d); // no upstream lookup: the cache is still Documents/profiles-cache
        run(&cfg);
        let pdir = d.join("profile-derived").join(ID);
        assert!(pdir.join("game.tsv").is_file());
        let reg = cfg.bundle.join("dm/games").join(ID);
        fs::create_dir_all(&reg).unwrap();
        fs::write(
            reg.join("game.tsv"),
            GAME.replace("Upstream Game", "Registered Game"),
        )
        .unwrap();
        let (out, log) = run(&cfg);
        assert!(
            log.last()
                .unwrap()
                .starts_with("profile source: registered ("),
            "{log:#?}"
        );
        assert!(
            fs::read_to_string(&out)
                .unwrap()
                .contains("\nname\tRegistered Game\n")
        );
        assert!(
            log.iter()
                .any(|l| l.contains("the provisional table derived before")
                    && l.contains(".replaced")),
            "{log:#?}"
        );
        // game_table_dir's first place has no table any more: the bundle's is the one read after this stage
        assert!(!pdir.join("game.tsv").exists());
        assert!(
            d.join("profiles-cache/.replaced")
                .join(ID)
                .join("game.tsv")
                .is_file()
        );
        // and the next build renders the registered table again, nothing to set aside
        let (_, log2) = run(&cfg);
        assert!(
            !log2
                .iter()
                .any(|l| l.contains("the provisional table derived before")),
            "{log2:#?}"
        );
    }

    fn gz(text: &str) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(text.as_bytes()).unwrap();
        e.finish().unwrap()
    }

    /// 784 of upstream's 1,429 folders hold only `pso_manifest.tsv.gz` (a game recorded on upstream's Mac, never profiled): the guessed profile
    /// is derived as before, and the pipeline list is checked and cached where the shader pack's top-up looks (`profiles-cache/<id>/`).
    #[test]
    fn a_folder_with_only_a_pipeline_list_keeps_the_guessed_profile_and_caches_the_list() {
        let d = tmp("upstream-seed-only");
        let seed = format!("S\tk_b\t0\n{}{}", pso_row(1024), pso_row(10));
        let seed_gz = gz(&seed);
        let gh = Arc::new(FakeGitHub::with(&[
            ("README.md", b"# recorded on the Mac"),
            ("pso_manifest.tsv.gz", &seed_gz),
        ]));
        let mut cfg = game(&d);
        cfg.upstream = Some(upstream(&d, Some(gh.clone())));
        let (_, log) = run(&cfg);
        let last = log.last().unwrap();
        assert!(
            last.starts_with("profile source: provisional (")
                && last.contains("pipeline list only: ")
                && last.contains("has no game.tsv"),
            "{log:#?}"
        );
        // the row whose key layout this host does not read is counted, not a refusal
        assert!(
            log.iter()
                .any(|l| l
                    .contains("1 of 2 pipeline rows have a key layout this host does not read")),
            "{log:#?}"
        );
        // the guessed profile is the one rendered
        let pdir = d.join("profile-derived").join(ID);
        assert!(
            fs::read_to_string(pdir.join("game.tsv"))
                .unwrap()
                .starts_with("# Provisional game profile")
        );
        // the list is cached as it arrived, with its record; README.md is not taken
        let cache = d.join("profiles-cache").join(ID);
        let mut names: Vec<String> = fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["provenance.txt", "pso_manifest.tsv.gz"]);
        assert_eq!(
            fs::read(cache.join("pso_manifest.tsv.gz")).unwrap(),
            seed_gz
        );
        // the prewarm finds it: the cache is game_table_sources' third folder, after the derived one (which has no .gz)
        assert_eq!(
            ibuilder_pipeline::seedlist::read_list_text(&ibuilder_pipeline::seedlist::seed_in(
                &cache
            )),
            seed
        );
        assert!(
            ibuilder_pipeline::tsv::game_table_sources(&d.join("profile-derived"), &cfg.bundle, ID)
                .contains(&cache)
        );
        assert_eq!(gh.asked().len(), 3, "{:?}", gh.asked());
        // the next build is served from the cache with no request, the guessed profile again
        cfg.upstream = Some(upstream(&d, Some(Arc::new(Offline))));
        let (_, log2) = run(&cfg);
        assert!(
            log2.last()
                .unwrap()
                .contains("pipeline list only: the cached seedds/nxnative@"),
            "{log2:#?}"
        );
        assert!(cache.join("pso_manifest.tsv.gz").is_file());
    }

    #[test]
    fn a_pipeline_list_only_folder_is_checked_and_refused_whole_when_damaged() {
        let known = known_keys(Path::new("/nonexistent"));
        let d = tmp("upstream-seed-only-bad");
        let mut bad = gz("S\tk_b\t0\n");
        bad.truncate(8);
        let up = upstream(
            &d,
            Some(Arc::new(FakeGitHub::with(&[("pso_manifest.tsv.gz", &bad)]))),
        );
        match lookup(&up, ID, &known, &mut |_| {}) {
            Err(Miss::Refused(m)) => assert!(m.contains("pso_manifest.tsv.gz"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
        // a folder with neither game.tsv nor a list is still not upstream
        let d = tmp("upstream-seed-none");
        let up = upstream(&d, Some(Arc::new(FakeGitHub::with(&[("README.md", b"x")]))));
        match lookup(&up, ID, &known, &mut |_| {}) {
            Err(Miss::NotUpstream(m)) => assert!(m.contains("has no game.tsv"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    }

    /// A cached list-only folder older than a day is asked again (upstream may have profiled the game since); a request that fails leaves the list in use.
    #[test]
    fn a_stale_pipeline_list_only_folder_is_asked_again_and_kept_when_asking_fails() {
        let known = known_keys(Path::new("/nonexistent"));
        let d = tmp("upstream-seed-only-stale");
        let seed_gz = gz("S\tk_b\t0\n");
        let up = upstream(
            &d,
            Some(Arc::new(FakeGitHub::with(&[(
                "pso_manifest.tsv.gz",
                &seed_gz,
            )]))),
        );
        assert!(matches!(
            lookup(&up, ID, &known, &mut |_| {}),
            Err(Miss::PipelinesOnly(_))
        ));
        let cache = d.join("profiles-cache").join(ID);
        let age_out = || {
            let p = cache.join("provenance.txt");
            let t = fs::read_to_string(&p).unwrap();
            let t: String = t
                .lines()
                .map(|l| {
                    if l.starts_with("fetched_unix\t") {
                        "fetched_unix\t1".to_string()
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            fs::write(&p, t).unwrap();
        };
        // fresh: no request even with a fetcher that would answer
        let up_off = upstream(&d, Some(Arc::new(Offline)));
        assert!(matches!(
            lookup(&up_off, ID, &known, &mut |_| {}),
            Err(Miss::PipelinesOnly(_))
        ));
        // stale, and the request times out: the cached list stays in use
        age_out();
        let failing = upstream(
            &d,
            Some(Arc::new(FakeGitHub {
                no_answer: Some("commits".into()),
                ..FakeGitHub::default()
            })),
        );
        match lookup(&failing, ID, &known, &mut |_| {}) {
            Err(Miss::PipelinesOnly(m)) => assert!(m.contains("asking again: failed"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(cache.join("pso_manifest.tsv.gz").is_file());
        // stale, and upstream has the game's profile now: it replaces the list-only folder whole
        let gh = Arc::new(FakeGitHub::with(&[
            ("game.tsv", GAME.as_bytes()),
            ("pso_manifest.tsv.gz", &seed_gz),
        ]));
        let up2 = upstream(&d, Some(gh));
        assert!(matches!(
            lookup(&up2, ID, &known, &mut |_| {}),
            Ok(Found::Fetched(..))
        ));
        assert!(cache.join("game.tsv").is_file());
        assert!(leftovers(&d) == [ID.to_string()], "{:?}", leftovers(&d));
    }
}

#[test]
fn a_32_bit_program_without_a_profile_gets_an_experimental_arch_32_one() {
    // Ni no Kuni (0100E5600D446000): main.npdm's Is64BitInstruction is clear, the modules' dynamic tables have 8-byte entries
    let d = tmp("arm32");
    let ex = d.join("extract");
    fs::create_dir_all(ex.join("ExeFS")).unwrap();
    let mut npdm = vec![0u8; 0x80];
    npdm[..4].copy_from_slice(b"META");
    npdm[0x0C] = 0x04;
    fs::write(ex.join("ExeFS/main.npdm"), npdm).unwrap();
    fs::write(
        ex.join("ExeFS/main"),
        nso(&NsoSpec {
            syms: &[],
            extra_ro: b"",
            bss: 0,
            compress: true,
            check_hash: true,
            bid: [1; 0x20],
        }),
    )
    .unwrap();
    fs::write(ex.join("RomFS.img.id"), r#"{"title": "0100E5600D446000"}"#).unwrap();
    fs::create_dir_all(d.join("bundle/dm/games")).unwrap();
    fs::create_dir_all(d.join("bundle/dm/host")).unwrap();
    fs::create_dir_all(d.join("bundle/dm/gfx")).unwrap();
    let mut cfg = DeriveConfig::new(&ex, d.join("bundle"));
    cfg.romfs = Some(manifest(&ex, &["/Data/a.dat\t1\t00"]));
    cfg.profile = Some(d.join("profile.tsv"));
    cfg.hooks = Some(HookSet::default());
    let gtsv = d.join("profile-derived/0100E5600D446000/game.tsv");
    let mut said = String::new();
    derive(&cfg, &mut |l| said += &format!("{l}\n")).expect("a guessed profile");
    assert!(said.contains("EXPERIMENTAL"), "{said}");
    assert!(said.contains("profile source: provisional"), "{said}");
    let rows = |text: &str, k: &str| -> Vec<String> {
        let head = format!("{k}\t");
        text.lines()
            .filter_map(|l| l.strip_prefix(&head).map(str::to_string))
            .collect()
    };
    let text = fs::read_to_string(&gtsv).unwrap();
    for (k, v) in [
        ("arch", "32"),
        ("modules", "main"),
        ("pad_layout", "full"),
        ("mem_reserve", "0x100000000"),
        ("mem_alias", "0x10000000"),
        ("mem_stack", "0x10000000"),
        ("app_pool", "0xCD500000"),
        ("sys_resource", "0x0"),
    ] {
        assert_eq!(rows(&text, k), [v], "{k}\n{text}");
    }
    assert!(d.join("profile.tsv").is_file());

    // an update makes the game 64-bit: the guessed table is derived again, without `arch 32`
    let mut npdm = fs::read(ex.join("ExeFS/main.npdm")).unwrap();
    npdm[0x0C] |= 1;
    fs::write(ex.join("ExeFS/main.npdm"), npdm).unwrap();
    derive(&cfg, &mut |_| {}).unwrap();
    let text = fs::read_to_string(&gtsv).unwrap();
    assert!(rows(&text, "arch").is_empty(), "{text}");
}

/// The dynamic table and symbols of a 32-bit ARM module are ELF32's: 8-byte rows, 16-byte symbols with the value before st_info.
#[test]
fn dynsyms_reads_a_32_bit_module() {
    let mut img = vec![0u8; 0x300];
    let put =
        |img: &mut Vec<u8>, at: usize, v: u32| img[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut img, 4, 0x10);
    img[0x10..0x14].copy_from_slice(b"MOD0");
    put(&mut img, 0x14, 0x30); // the dynamic table, from MOD0: 0x40
    for (i, (t, v)) in [(4, 0x2C0), (5, 0x200), (6, 0x100), (11, 16), (0, 0)]
        .into_iter()
        .enumerate()
    {
        put(&mut img, 0x40 + i * 8, t);
        put(&mut img, 0x44 + i * 8, v);
    }
    put(&mut img, 0x2C4, 3); // DT_HASH nchain
    img[0x201..0x206].copy_from_slice(b"taken");
    img[0x207..0x20C].copy_from_slice(b"given");
    put(&mut img, 0x110, 1);
    img[0x11C] = 0x12;
    put(&mut img, 0x120, 7);
    put(&mut img, 0x124, 0x1234);
    img[0x12C] = 0x12;
    img[0x12E] = 1;
    let got = dynsyms(&img).unwrap();
    let got: Vec<_> = got
        .iter()
        .map(|s| (s.name.as_str(), s.defined, s.bind))
        .collect();
    assert_eq!(got, [("taken", false, 1), ("given", true, 1)]);
}

#[test]
fn a_32_bit_program_with_arch_32_profile_passes_derive() {
    let d = tmp("arm32_allowed");
    let ex = d.join("extract");
    fs::create_dir_all(ex.join("ExeFS")).unwrap();
    let mut npdm = vec![0u8; 0x80];
    npdm[..4].copy_from_slice(b"META");
    npdm[0x0C] = 0x04;
    fs::write(ex.join("ExeFS/main.npdm"), npdm).unwrap();
    fs::write(
        ex.join("ExeFS/main"),
        nso(&NsoSpec {
            syms: &[],
            extra_ro: b"",
            bss: 0,
            compress: true,
            check_hash: true,
            bid: [1; 0x20],
        }),
    )
    .unwrap();
    fs::write(ex.join("RomFS.img.id"), r#"{"title": "0100E5600D446000"}"#).unwrap();
    let gdir = d.join("bundle/dm/games/0100E5600D446000");
    fs::create_dir_all(&gdir).unwrap();
    fs::create_dir_all(d.join("bundle/dm/host")).unwrap();
    fs::create_dir_all(d.join("bundle/dm/gfx")).unwrap();
    fs::write(
        gdir.join("game.tsv"),
        "title_id\t0100E5600D446000\nprogram_id\t0100E5600D446000\narch\t32\nname\tNi no Kuni\nmodules\tmain\nromfs_marker\tdata.vfs\nmem_reserve\t0x100000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nsys_resource\t0x0\n",
    )
    .unwrap();
    let mut cfg = DeriveConfig::new(&ex, d.join("bundle"));
    cfg.romfs = Some(manifest(&ex, &["/Data/a.dat\t1\t00"]));
    cfg.profile = Some(d.join("profile.tsv"));
    cfg.hooks = Some(HookSet::default());
    let out = derive(&cfg, &mut |_| {}).expect("arch 32 profile must be accepted");
    assert_eq!(out, d.join("profile.tsv"));
    assert!(out.is_file());

    // A profile for the same title WITHOUT `arch 32` is another build's: a guessed one is used instead, not its rows.
    fs::write(
        gdir.join("game.tsv"),
        "title_id\t0100E5600D446000\nprogram_id\t0100E5600D446000\nname\tNi no Kuni\nmodules\tmain\nromfs_marker\tdata.vfs\nmem_reserve\t0x140000000\nmem_alias\t0x118000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nsys_resource\t0x0\n",
    )
    .unwrap();
    derive(&cfg, &mut |_| {}).unwrap();
    let text = fs::read_to_string(d.join("profile-derived/0100E5600D446000/game.tsv")).unwrap();
    assert!(text.contains("\narch\t32\n"), "{text}");
    assert!(text.contains("\nmem_reserve\t0x100000000\n"), "{text}");

    // And the symmetric case: a 64-bit program must NOT pick up an `arch 32` bundled table.
    let mut npdm64 = vec![0u8; 0x80];
    npdm64[..4].copy_from_slice(b"META");
    npdm64[0x0C] = 0x05; // Is64BitInstruction = 1
    fs::write(ex.join("ExeFS/main.npdm"), npdm64).unwrap();
    fs::write(
        gdir.join("game.tsv"),
        "title_id\t0100E5600D446000\nprogram_id\t0100E5600D446000\narch\t32\nname\tNi no Kuni\nmodules\tmain\nromfs_marker\tdata.vfs\nmem_reserve\t0x100000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nsys_resource\t0x0\n",
    )
    .unwrap();
    derive(&cfg, &mut |_| {}).unwrap();
    let text64 = fs::read_to_string(d.join("profile-derived/0100E5600D446000/game.tsv")).unwrap();
    assert!(!text64.contains("\narch\t32\n"), "{text64}");
}

/// A registered game's version that its table was not brought up on: the list of modules drops what this version does not ship and takes what `main`
/// imports from that the list leaves out, never a GPU driver.  A version the table registers keeps the table's list.
#[test]
fn a_version_with_other_modules_gets_its_own_list() {
    let d = tmp("fitted");
    let ex = d.join("extract");
    let module = |syms: &[(&str, bool, u8)], extra: &[u8]| nso(&spec(syms, extra));
    exefs(
        &ex.join("ExeFS"),
        &[
            (
                "main",
                module(
                    &[
                        ("movie", false, 1),
                        ("draw", false, 1),
                        ("hooked", false, 1),
                        ("own", false, 1),
                    ],
                    b"",
                ),
            ),
            // the movie module moved from subsdk2 to subsdk0
            (
                "subsdk0",
                module(&[("movie", true, 1)], b"NintendoSDK_movie-1_0_0"),
            ),
            (
                "subsdk1",
                module(&[("draw", true, 1)], b"NintendoSDK_Vulkan-1_0_0"),
            ),
            (
                "subsdk3",
                module(&[("hooked", true, 1), ("own", true, 1)], b""),
            ),
            ("sdk", module(&[("own", true, 1)], b"")),
            ("main.npdm", npdm(0, 0x0100CCCC00000000)),
        ],
    );
    let rom = manifest(&ex, &["/Data/b.dat\t1\t00"]);
    let bundle = d.join("bundle");
    let reg = bundle.join("dm/games/0100CCCC00000000");
    fs::create_dir_all(&reg).unwrap();
    let table = |build: &str| {
        format!(
            "title_id\t0100CCCC00000000\nprogram_id\t0100CCCC00000000\nname\tReg\nromfs_marker\tx\nmodules\tmain subsdk2 sdk\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nbuild\tv1\t1.1.2\tmain={build}\n"
        )
    };
    fs::write(reg.join("game.tsv"), table("beef")).unwrap();
    let mut cfg = DeriveConfig::new(&ex, &bundle);
    cfg.romfs = Some(rom);
    cfg.profile = Some(d.join("out/profile.tsv"));
    cfg.hooks = Some(HookSet::from_names(["hooked".to_string()]));
    let mut log = Vec::new();
    derive(&cfg, &mut |m| log.push(m.to_string())).unwrap();
    let out = fs::read_to_string(d.join("out/profile.tsv")).unwrap();
    assert!(
        out.contains("\nmodules\tmain subsdk0 sdk\n"),
        "{out}\n{log:?}"
    );
    assert!(
        out.contains("\n# the modules of this version, not the table's list:\nmodules\t"),
        "{out}"
    );

    // the chain and the boot read the list there, in the ExeFS as in flat/, where the table's row alone would name subsdk2
    let docs = d.join("docs");
    fs::create_dir_all(&docs).unwrap();
    let mut ctx = ibuilder_pipeline::ctx::Ctx::builder(&docs)
        .bundle(&bundle)
        .build();
    ctx.cfg
        .set("profile", d.join("out/profile.tsv").to_string_lossy());
    let in_exefs = ibuilder_pipeline::profile::profile_modules_in(&ctx, &ex.join("ExeFS"));
    assert_eq!(in_exefs.as_deref(), Some("main subsdk0 sdk"));

    // the version the table registers: its list, as before
    fs::write(reg.join("game.tsv"), table(&"07".repeat(16))).unwrap();
    derive(&cfg, &mut |_| {}).unwrap();
    let out = fs::read_to_string(d.join("out/profile.tsv")).unwrap();
    assert!(
        out.contains("\nmodules\tmain subsdk2 sdk\n") && !out.contains("not the table's list"),
        "{out}"
    );
}

fn game_tables() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/game-tables")
}

/// G2-12-1: RenderDragon looks its Vulkan functions up by name, so only the profile can say the game draws through the Vulkan layer.
#[test]
fn minecraft_switch_2_names_the_vulkan_layer() {
    let g =
        ibuilder_profile::game::Game::load_dir(&game_tables().join("04008A90274EC000")).unwrap();
    assert_eq!(g.get_or("graphics", ""), "vulkan");
}

/// G2-24-3, G2-23-5: the upstream profiles added after the last import, and the one that must stay out.
#[test]
fn the_ten_late_upstream_profiles_are_bundled() {
    for id in [
        "010002401AE94000",
        "01005A901EE3E000",
        "01004240237F6000",
        "010053B0117F8000",
        "010052002641E000",
        "0100BAB01113A000",
        "01006A300BA2C000",
        "040010002804A000",
        "0400DBB02626E000",
        "0100E2D015DEA000",
    ] {
        assert!(game_tables().join(id).join("game.tsv").is_file(), "{id}");
    }
    for id in ["010002401AE94000", "0100E2D015DEA000"] {
        assert!(
            game_tables().join(id).join("gl_capture.tsv").is_file(),
            "{id}"
        );
    }
    assert!(!game_tables().join("0400C11023B5A000").exists());
}

/// C2-27-1: `apple9.txt`, the titles whose geometry needs an Apple9 GPU, one title ID per line; the app's bundle takes it.
#[test]
fn every_apple9_line_is_a_known_title_and_the_bundle_takes_the_file() {
    // registered by the engine's dm/games, with no folder here
    const ENGINE_ONLY: [&str; 1] = ["0400C76024710000"];
    let text = fs::read_to_string(game_tables().join("apple9.txt")).unwrap();
    let ids: Vec<&str> = text
        .lines()
        .map(|l| l.split('#').next().unwrap().trim())
        .filter(|l| !l.is_empty())
        .collect();
    for id in &ids {
        let table = game_tables().join(id).join("game.tsv");
        let known = ENGINE_ONLY.contains(id)
            || ibuilder_profile::game::Game::load_dir(table.parent().unwrap())
                .is_ok_and(|g| g.get_or("title_id", "") == *id);
        assert!(known, "apple9.txt: {id} is no known title ID");
    }
    assert_eq!(
        ids,
        ["0400A58024718000", "0400BB80271AE000", "0400C76024710000"]
    );
    let bundle = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/bundle-data.sh");
    assert!(
        fs::read_to_string(bundle)
            .unwrap()
            .contains("app/game-tables/apple9.txt")
    );
}

/// G2-14-1: a regional release of a registered build takes that profile under its own title ID, and says whose it is for the rewriter.
#[test]
fn a_registered_build_under_another_title_id_takes_that_profile() {
    let d = tmp("same-build");
    let ex = d.join("extract");
    exefs(
        &ex.join("ExeFS"),
        &[
            (
                "main",
                nso(&spec(&[("nnMain", true, 1)], b"NintendoSDK_nnSdk-12_0_0")),
            ),
            ("sdk", nso(&spec(&[("f", true, 1)], b""))),
            ("main.npdm", npdm(0x1000000, 0x0100CCCC00000000)),
        ],
    );
    let rom = manifest(&ex, &["/Data/a.resS\t9000000\t00"]);
    let bundle = d.join("bundle");
    fs::create_dir_all(bundle.join("dm/host")).unwrap();
    fs::create_dir_all(bundle.join("dm/gfx")).unwrap();
    let parent = bundle.join("dm/games/0100BBBB00000000");
    fs::create_dir_all(&parent).unwrap();
    let build = "07".repeat(16);
    fs::write(parent.join("game.tsv"), format!("title_id\t0100BBBB00000000\nprogram_id\t0100BBBB00000000\nname\tReg\nromfs_marker\tx\nmodules\tmain sdk\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nstdalloc_cap\t0x80000000\npad_layout\tfull\nbuild\tv0\t1.0.0\tmain={build}\n")).unwrap();
    fs::write(parent.join("shader_seen.tsv"), "seen\n").unwrap();
    let mut cfg = DeriveConfig::new(&ex, &bundle);
    cfg.romfs = Some(rom);
    cfg.profile = Some(d.join("out/profile.tsv"));
    let pdir = d.join("derived/0100CCCC00000000");
    cfg.profile_out = Some(pdir.clone());
    // a provisional table an earlier build of the app derived goes
    fs::create_dir_all(&pdir).unwrap();
    fs::write(
        pdir.join("game.tsv"),
        format!("# Provisional game profile\nbuild\tv0\t?\tmain={build}\n"),
    )
    .unwrap();
    for _ in 0..2 {
        let mut log = Vec::new();
        let out = derive(&cfg, &mut |m| log.push(m.to_string())).unwrap();
        let prof = fs::read_to_string(&out).unwrap();
        for row in [
            "\n# same_build\t0100BBBB00000000\n",
            "\nprogram_id\t0x0100CCCC00000000\n",
            "\nname\tReg\n",
            "\nstdalloc_cap\t0x80000000\n",
        ] {
            assert!(prof.contains(row), "{row:?}: {prof}\n{log:?}");
        }
        // the stages after this one read the derived table of the local title ID
        let table = fs::read_to_string(pdir.join("game.tsv")).unwrap();
        assert!(
            table.contains("\ntitle_id\t0100CCCC00000000\n") && table.contains("pad_layout\tfull"),
            "{table}"
        );
        assert_eq!(
            fs::read_to_string(pdir.join("shader_seen.tsv")).unwrap(),
            "seen\n"
        );
    }
    // this device's heap check stays over the parent's table
    let table = fs::read_to_string(pdir.join("game.tsv")).unwrap();
    fs::write(
        pdir.join("game.tsv"),
        table.replace(
            "app_pool\t0xCD500000",
            "# heap check (this device): app_pool 0x40000000: test\napp_pool\t0x40000000",
        ),
    )
    .unwrap();
    derive(&cfg, &mut |_| {}).unwrap();
    let prof = fs::read_to_string(d.join("out/profile.tsv")).unwrap();
    assert!(
        prof.contains("\napp_pool\t0x40000000\n")
            && prof.contains("\n# same_build\t0100BBBB00000000\n"),
        "{prof}"
    );
    // another build of the game: no parent, a provisional profile
    let mut other = spec(&[("nnMain", true, 1)], b"NintendoSDK_nnSdk-12_0_0");
    other.bid = [9; 0x20];
    fs::write(ex.join("ExeFS/main"), nso(&other)).unwrap();
    derive(&cfg, &mut |_| {}).unwrap();
    let prof = fs::read_to_string(d.join("out/profile.tsv")).unwrap();
    assert!(!prof.contains("same_build"), "{prof}");
}

#[test]
fn a_frostbite_game_without_a_table_leaves_the_control_compile_bytes_out_of_its_keys() {
    let d = tmp("frostbite");
    let ex = d.join("extract");
    let main = nso(&spec(&[("nnMain", true, 1)], b"NintendoSDK_nnSdk-15_3_2"));
    exefs(
        &ex.join("ExeFS"),
        &[
            ("main", main),
            ("sdk", nso(&spec(&[("f", true, 1)], b""))),
            ("main.npdm", npdm(0, 0x0100BBBB00000000)),
        ],
    );
    let bundle = d.join("bundle");
    for f in ["dm/games", "dm/host", "dm/gfx"] {
        fs::create_dir_all(bundle.join(f)).unwrap();
    }
    let mut cfg = DeriveConfig::new(&ex, &bundle);
    cfg.romfs = Some(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ibuilder-shadersplit/tests/data/games/sync-frostbite/RomFS"),
    );
    cfg.profile = Some(d.join("out/profile.tsv"));
    cfg.profile_out = Some(d.join("profile-derived/0100BBBB00000000"));
    let gtsv = d.join("profile-derived/0100BBBB00000000/game.tsv");
    let run = |cfg: &DeriveConfig| {
        derive(cfg, &mut |_| {}).unwrap();
        fs::read_to_string(d.join("out/profile.tsv")).unwrap()
    };
    let row = "\nshader_key_skip\t0x7d0+0x18\n";
    let profile = run(&cfg);
    assert!(profile.contains(row), "{profile}");
    let fresh = fs::read_to_string(&gtsv).unwrap();
    assert!(fresh.contains(row), "{fresh}");

    // a table derived before the rule gets the row once
    let old: String = fresh
        .lines()
        .filter(|l| !l.contains("shader_key_skip") && !l.starts_with("# Frostbite"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&gtsv, &old).unwrap();
    assert!(run(&cfg).contains(row));
    let upgraded = fs::read_to_string(&gtsv).unwrap();
    assert!(upgraded.starts_with(&old), "{upgraded}");
    run(&cfg);
    assert_eq!(fs::read_to_string(&gtsv).unwrap(), upgraded);

    // ... but not beside a library made on a computer, whose keys are not made again here
    fs::create_dir_all(d.join("shaders/0100BBBB00000000")).unwrap();
    let pack = d.join("shaders/0100BBBB00000000/pack.txt");
    fs::write(&pack, "made\ton the Mac\n").unwrap();
    fs::write(&gtsv, &old).unwrap();
    run(&cfg);
    assert_eq!(fs::read_to_string(&gtsv).unwrap(), old);
    fs::write(&pack, "made\ton this device by the app\n").unwrap();
    assert!(run(&cfg).contains(row));

    // a game that is not Frostbite: no row
    let other = manifest(
        &ex,
        &[
            "/Data/layout.toc\t8\t0000000000000000",
            "/Data/a.dat\t1\t00",
        ],
    );
    cfg.romfs = Some(other);
    fs::remove_file(&gtsv).unwrap();
    assert!(!run(&cfg).contains("shader_key_skip\t0x7d0"));
    assert!(
        !fs::read_to_string(&gtsv)
            .unwrap()
            .contains("shader_key_skip")
    );

    // the game's own table wins
    let reg = bundle.join("dm/games/0100BBBB00000000");
    fs::create_dir_all(&reg).unwrap();
    fs::write(reg.join("game.tsv"), "title_id\t0100BBBB00000000\nprogram_id\t0100BBBB00000000\nname\tReg\nromfs_marker\tx\nmodules\tmain\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nbuild\tv1\t9.9\tmain=beef\n").unwrap();
    cfg.romfs = Some(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ibuilder-shadersplit/tests/data/games/sync-frostbite/RomFS"),
    );
    assert!(!run(&cfg).contains("shader_key_skip\t0x7d0"));
}
