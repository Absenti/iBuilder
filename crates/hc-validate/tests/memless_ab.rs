//! Ce que le moteur écrit (`engine-patches/0544`, `DM_NVN_MEMLESS_AB`), lu de bout en bout.
//!
//! * le lecteur PNG : CRC-32 / Adler-32 sur leurs valeurs de référence, inflate sur des flux zlib
//!   produits par le zlib de Python (blocs stockés, Huffman fixe, Huffman dynamique), les cinq
//!   filtres PNG et les quatre types de couleur lus, ce qui est refusé (palette, CRC faux) ;
//! * le journal : la dernière passe complète, une capture manquée, une passe sans ligne `done` ;
//! * `tests/fixtures/memless-ab/` : la sortie **réelle** du test moteur `t_memless_ab` (M1 Pro,
//!   `MTL_DEBUG_LAYER=1` + assert, `DM_NVN_MEMLESS=1 DM_NVN_MEMLESS_AB=6`) — quatre PNG ImageIO
//!   (Huffman dynamique, blocs `sRGB` et `eXIf`) et `log.txt` — : `ab-check --memless-ab` doit dire
//!   `VALIDATED` ; la même avec un bloc 16x16 de B abîmé doit dire `FAILED_TILE_CLUSTER`.

use hc_validate::gates::{Coverage, Failure, Verdict, evaluate};
use hc_validate::image::Image;
use hc_validate::{memless_log, png};
use std::path::{Path, PathBuf};
use std::process::Command;

// generated with Python's zlib (target/sh/zvec.py of the worktree that wrote this test: zlib.compress at levels 6, 0 and 9)
const FIXED_IN: &str =
    "6162636162636162636162636162636162636162632068656c6c6f2068656c6c6f2068656c6c6f";
const FIXED_Z: &str = "789c4b4c4a4ec4400a19a93939f9c8240025a70ea7";
const STORED_Z: &str = "7801012700d8ff6162636162636162636162636162636162636162632068656c6c6f2068656c6c6f2068656c6c6f25a70ea7";
const DYN_Z: &str = "78da8d98eb92db3008855f25af96e9ba5dcf38974932dbe9db772d24713ec069ff38b12c0182c301e97e7e3e4fcfd772fdb16edfbfb7c772faf9385f96d365b9dc1e7fb6e5fbf3c7727f7d9e96ebaff5ba9cee8ff5ebfc5afae07d5ffefabd5e75fe98f2589eb7edab10657aec6923636a97da05d80c59de6d680ab9d08cb667b4a7bdb7471258983894775dc337af755ba6e136445798967d569060468d453a797fd8d76147f3279d70595e672c8b3b1b6bb7dbf9a38ba303cff7fbd645b7396d55fb67e1db6d1e426cee30d674db18439477eb026d95a9da6748b8aaf80e6562e6186a3252d06c8f26aa2fea029b261b1a70ddc589550e5877852d68ef807adfe93a3e9a04d52e46d9477bb6258245fbdba5ba5f6cb2265d37740a759f4e18ba2fbb4d09cbb69d8e578de398a0e9a7468de44cbe9fee5599333f440c26eaf6da1e4622ec036e8ba6851391fd32bb8b646d462a2b205dbb197336796e18eb90680fb8dbf61077e7311d5c69b12fcd021c6d3e41abe1c8cc28597dc85ea4c21e38f56b49d309c270e07ff03c926568179e1da27a26ac9bfadae9489941e1181e6d3d61327630135bd24f433090c89d158e042488816255e01e4f7af0072004c68496f642a69df3fa2ff5494ac1f7364b9f2142548234aef83e5a13791e1c187ce3914091e961220c6c8504536ae11ba0a372e28ba7f48401135438d7942bb52361b56d513be929249e4e16455ab5942051e9bce013b9f1b7a0362f6daa1a5f952ea31f628e3847258d29d8b93cb285a1670228fb6b1855725200218d42dd9ba8c224282d773371273e517f9592a27f8ede0bf650aa63d715795673f9080a8e78854fa15668231a870c57a587c22247c4825b2d37fe386253297a522bb4f0e6d30539bf664d7ce25210789ca25122809513dc5e1b252d57071da989baf1aafdd64e83bda0b6632043c500f8450b72c8352a658b244d1cdbb748d4a8c5c41ce22ffd34486caa41c811196d17aa938974ed351ce13e0e553d2d9cf5e614088b657fe29dda9e8a1debf9f9e0234d91725538abad5be849e2d1012e370bfce456b025899ddae0dea242812bb43544be6216923754b4d9550e67b262d4052b137f0862d9f4a0ce6ba28783be9fe76038c0559c9452c3a51d0d3a59e58570a60999775cf0d47ea15062fb60febba39f4414b713a223f661b196e9899bd174ba4117fcaf7621b4f3847d3a6c018d64f2088b84b9a384639462814f073b672fea974c0fa8228f6958a52d4ad741725313d27636e844598616801973d4db59b5e5a8492aee72a824b91b8927a71f4d10fd4f3fd684401f0a7be70b93a28b4997a76cb568865e053125b427a8194af39163ea70d7a012b598313feba39fbad0cb3758205d5688d278c5a00d4d816c9c882509d20d9bdeeb267846fe704ff0024f995776286900aa0e97124583fb17012dccbb";
const DYN_LEN: usize = 5970;
const DYN_CRC: u32 = 0x5c5895fe;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/memless-ab")
}

// ── Un PNG fait ici : zlib en blocs stockés, chaque ligne filtrée par un des cinq filtres ──────

fn paeth(a: i32, b: i32, c: i32) -> i32 {
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// `pixels` : `w*h*ch` octets ; la ligne y prend le filtre `y % 5`.
fn make_png(w: u32, h: u32, color: u8, pixels: &[u8]) -> Vec<u8> {
    let ch = match color {
        0 => 1,
        2 => 3,
        4 => 2,
        _ => 4,
    } as usize;
    let stride = w as usize * ch;
    let mut raw = Vec::new();
    for y in 0..h as usize {
        let f = (y % 5) as u8;
        raw.push(f);
        for x in 0..stride {
            let cur = pixels[y * stride + x] as i32;
            let a = if x >= ch {
                pixels[y * stride + x - ch] as i32
            } else {
                0
            };
            let b = if y > 0 {
                pixels[(y - 1) * stride + x] as i32
            } else {
                0
            };
            let c = if y > 0 && x >= ch {
                pixels[(y - 1) * stride + x - ch] as i32
            } else {
                0
            };
            let pred = match f {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                _ => paeth(a, b, c),
            };
            raw.push((cur - pred) as u8);
        }
    }
    let mut z = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push(if i + 1 == chunks.len() { 1 } else { 0 });
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    z.extend_from_slice(&png::adler32(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&png::crc32(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, color, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"tEXt", b"Comment\0an ancillary chunk the reader skips");
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 24) as u8
        })
        .collect()
}

#[test]
fn crc32_and_adler32_match_their_reference_values() {
    assert_eq!(png::crc32(b"IEND"), 0xAE42_6082);
    assert_eq!(png::crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(png::adler32(b"Wikipedia"), 0x11E6_0398);
}

#[test]
fn inflate_reads_stored_fixed_and_dynamic_blocks_from_python_zlib() {
    let want = hex(FIXED_IN);
    assert_eq!(
        png::zlib_decompress(&hex(STORED_Z), 1 << 20).unwrap(),
        want,
        "stored block (level 0)"
    );
    assert_eq!(
        png::zlib_decompress(&hex(FIXED_Z), 1 << 20).unwrap(),
        want,
        "fixed Huffman (level 6, a short input)"
    );
    let dynamic = png::zlib_decompress(&hex(DYN_Z), 1 << 20).unwrap();
    assert_eq!(dynamic.len(), DYN_LEN, "dynamic Huffman (level 9)");
    // the stream's own Adler-32 already matched; the CRC-32 is Python's of the input
    assert_eq!(png::crc32(&dynamic), DYN_CRC);
}

#[test]
fn a_damaged_zlib_stream_is_an_error_not_an_image() {
    let mut z = hex(DYN_Z);
    let n = z.len();
    z[n - 1] ^= 1; // its Adler-32
    assert_eq!(
        png::zlib_decompress(&z, 1 << 20),
        Err(png::PngError::BadAdler)
    );
    let z = hex(DYN_Z);
    assert!(
        png::zlib_decompress(&z, 100).is_err(),
        "more output than the PNG header announces is refused"
    );
    assert!(
        png::zlib_decompress(&z[..z.len() / 2], 1 << 20).is_err(),
        "a truncated stream"
    );
}

#[test]
fn the_five_filters_and_four_colour_types_decode_exactly() {
    let (w, h) = (23u32, 17u32);
    for color in [0u8, 2, 4, 6] {
        let ch = match color {
            0 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        };
        let px = noise((w * h) as usize * ch, color as u32 + 1);
        let img = png::decode(&make_png(w, h, color, &px))
            .unwrap_or_else(|e| panic!("colour type {color}: {e}"));
        let rgb: Vec<u8> = match color {
            0 => px.iter().flat_map(|&g| [g, g, g]).collect(),
            2 => px.clone(),
            4 => px.chunks(2).flat_map(|c| [c[0], c[0], c[0]]).collect(),
            _ => px.chunks(4).flat_map(|c| [c[0], c[1], c[2]]).collect(),
        };
        assert_eq!(img, Image::new(w, h, rgb).unwrap(), "colour type {color}");
    }
}

#[test]
fn what_the_reader_refuses() {
    let px = noise(8 * 8 * 3, 9);
    let good = make_png(8, 8, 2, &px);
    let mut bad = good.clone();
    let at = good.len() - 20; // inside the IDAT data
    bad[at] ^= 0x40;
    assert!(
        matches!(png::decode(&bad), Err(png::PngError::BadCrc { .. })),
        "a flipped bit: the chunk's CRC"
    );
    assert_eq!(png::decode(b"not a png"), Err(png::PngError::NotPng));
    let mut pal = good.clone();
    pal[8 + 8 + 9] = 3; // IHDR colour type -> palette (the CRC is now wrong too: either refusal is a refusal)
    assert!(png::decode(&pal).is_err());
    assert!(png::decode(&good[..good.len() - 12]).is_err(), "no IEND");
}

// ── Le journal ───────────────────────────────────────────────────────────────────────────────

fn line(run: &str, frame: u64, role: &str, shot: &str, passes: u64, saved: u64) -> String {
    format!(
        "[dm] [nvn-mtl] [memless-ab] run={run} frame={frame} role={role} shot={shot} memless_passes={passes} saved_bytes={saved} demotions=0 rt_sig=00000000000000aa crop=0,0,8,8 size=8x8 format=80 gpu_ms=1.000 gpu_t0_ns=1 gpu_t1_ns=2 gpu_ts=submission"
    )
}

#[test]
fn the_last_complete_run_decides() {
    let mut t = String::new();
    for (k, r) in ["B", "A1", "A2", "A3"].iter().enumerate() {
        t += &line(
            "1-600",
            600 + k as u64,
            r,
            &format!("ab_shot_{}.png", 600 + k),
            if k == 0 { 3 } else { 0 },
            if k == 0 { 99 } else { 0 },
        );
        t += "\nsome other engine line\n";
    }
    t += "[memless-ab] run=1-600 done frames=600..603 B=600 A1=601 A2=602 A3=603 shots=4 rt_sig_same=yes dir=.\n";
    let r = memless_log::last_complete_run(&t).unwrap();
    assert_eq!(
        (
            r.id.as_str(),
            r.b.frame,
            r.b.memless_passes,
            r.b.saved_bytes,
            r.a1.memless_passes,
            r.rt_sig_same
        ),
        ("1-600", 600, 3, 99, 0, true)
    );
    // a later run whose A2 was not captured: refused, not mixed with the earlier one
    let mut t2 = t.clone();
    t2 += &line("2-600", 600, "B", "ab_shot_600.png", 3, 99);
    t2 += "\n";
    t2 += &line("2-600", 601, "A1", "ab_shot_601.png", 0, 0);
    t2 += "\n[memless-ab] run=2-600 frame=602 role=A2 shot=none memless_passes=0 saved_bytes=0 demotions=0 rt_sig=0 crop=0,0,0,0 size=0x0 format=0 gpu_ms=na gpu_t0_ns=0 gpu_t1_ns=0 gpu_ts=segment missing=no present of that frame within 5 s\n";
    t2 += &line("2-600", 603, "A3", "ab_shot_603.png", 0, 0);
    t2 += "\n[memless-ab] run=2-600 done frames=600..603 B=600 A1=601 A2=602 A3=603 shots=3 rt_sig_same=no dir=.\n";
    match memless_log::last_complete_run(&t2) {
        Err(memless_log::LogError::Incomplete { run, why }) => {
            assert_eq!(run, "2-600");
            assert!(why.contains("A2"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    // a run that has not reached frame N+4 yet
    let t3 = line("3-9", 9, "B", "ab_shot_9.png", 1, 1);
    assert!(matches!(
        memless_log::last_complete_run(&t3),
        Err(memless_log::LogError::Incomplete { .. })
    ));
    assert_eq!(
        memless_log::last_complete_run("nothing here"),
        Err(memless_log::LogError::NoLines)
    );
}

// ── La sortie réelle du moteur ───────────────────────────────────────────────────────────────

fn engine_run() -> (memless_log::Run, Image, Image, Image) {
    let dir = fixtures();
    let run =
        memless_log::last_complete_run(&std::fs::read_to_string(dir.join("log.txt")).unwrap())
            .unwrap();
    let img =
        |s: &memless_log::Shot| png::decode(&std::fs::read(dir.join(&s.shot)).unwrap()).unwrap();
    let (b, a1, a2) = (img(&run.b), img(&run.a1), img(&run.a2));
    (run, b, a1, a2)
}

#[test]
fn the_engine_capture_validates() {
    let (run, b, a1, a2) = engine_run();
    assert_eq!((b.w, b.h), run.b.size);
    assert!(
        run.b.memless_passes >= 1 && run.b.saved_bytes > 0 && run.a1.memless_passes == 0,
        "{run:?}"
    );
    assert!(run.rt_sig_same && run.b.rt_sig == run.a1.rt_sig);
    assert_eq!(b, a1, "B and A1 are the same bytes");
    let report = evaluate(
        &b,
        &a1,
        &a2,
        Coverage::new(
            run.b.memless_passes as u32,
            run.b.saved_bytes,
            run.a1.memless_passes as u32,
        ),
    )
    .unwrap();
    assert_eq!(report.verdict, Verdict::Validated, "{}", report.render());
}

#[test]
fn a_damaged_tile_of_the_engine_capture_is_named() {
    let (run, b, a1, a2) = engine_run();
    let mut bad = b.clone();
    for y in 24..40 {
        for x in 40..56 {
            let p = bad.pixel(x, y);
            bad.set_pixel(x, y, [p[0].wrapping_add(60), p[1], p[2]]);
        }
    }
    let report = evaluate(
        &bad,
        &a1,
        &a2,
        Coverage::new(run.b.memless_passes as u32, run.b.saved_bytes, 0),
    )
    .unwrap();
    match &report.verdict {
        Verdict::Failed(Failure::TileCluster(t)) => assert!(
            t.tile.x >= 32 && t.tile.x <= 48 && t.tile.y >= 16 && t.tile.y <= 32,
            "{t:?}"
        ),
        v => panic!("{}", v.label()),
    }
}

#[test]
fn ab_check_reads_the_engine_directory() {
    let exe = env!("CARGO_BIN_EXE_ab-check");
    let out = Command::new(exe)
        .arg("--memless-ab")
        .arg(fixtures())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("VERDICT       VALIDATED"), "{text}");
    assert!(text.contains("rt_sig : identique"), "{text}");
    // the same directory with B damaged (written here: the reader's own stored-block PNG, the engine's A shots and log as they are)
    let tmp = std::env::temp_dir().join(format!("hc-validate-memless-ab-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let (run, b, _, _) = engine_run();
    for s in [&run.a1, &run.a2, &run.a3] {
        std::fs::copy(fixtures().join(&s.shot), tmp.join(&s.shot)).unwrap();
    }
    std::fs::copy(fixtures().join("log.txt"), tmp.join("log.txt")).unwrap();
    let mut rgba = Vec::new();
    for y in 0..b.h {
        for x in 0..b.w {
            let p = b.pixel(x, y);
            let r = if (40..56).contains(&x) && (24..40).contains(&y) {
                p[0].wrapping_add(60)
            } else {
                p[0]
            };
            rgba.extend_from_slice(&[r, p[1], p[2], 255]);
        }
    }
    std::fs::write(tmp.join(&run.b.shot), make_png(b.w, b.h, 6, &rgba)).unwrap();
    let out = Command::new(exe)
        .arg("--memless-ab")
        .arg(&tmp)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("FAILED_TILE_CLUSTER"), "{text}");
}

// ── 0547 : les compteurs par plan (memless_depth_passes, memless_stencil_passes, depth_scope_passes) ──────────

fn fixtures_0547() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/memless-ab-0547")
}

/// Une ligne d'avant 0547 (les champs de plan absents) ou avec les champs.
fn plane_line(role: &str, frame: u64, passes: u64, planes: Option<(u64, u64, u64)>) -> String {
    let p = planes
        .map(|(d, s, sc)| {
            format!(" memless_depth_passes={d} memless_stencil_passes={s} depth_scope_passes={sc}")
        })
        .unwrap_or_default();
    format!(
        "[memless-ab] run=7-600 frame={frame} role={role} shot=ab_shot_{frame}.png memless_passes={passes}{p} saved_bytes={} demotions=0 rt_sig=00000000000000aa crop=0,0,8,8 size=8x8 format=80 gpu_ms=1.000 gpu_t0_ns=1 gpu_t1_ns=2 gpu_ts=submission\n",
        if passes > 0 { 4096 } else { 0 }
    )
}

fn run_text(b: Option<(u64, u64, u64)>, a: Option<(u64, u64, u64)>, done_extra: &str) -> String {
    let mut t = String::new();
    t += &plane_line("B", 600, 3, b);
    for (k, r) in ["A1", "A2", "A3"].iter().enumerate() {
        t += &plane_line(r, 601 + k as u64, 0, a);
    }
    t += &format!(
        "[memless-ab] run=7-600 done frames=600..603 B=600 A1=601 A2=602 A3=603 shots=4 rt_sig_same=yes{done_extra} dir=.\n"
    );
    t
}

#[test]
fn the_plane_counters_are_read_and_old_logs_still_read() {
    // avant 0547 : aucun champ, tout `None`
    let old = memless_log::last_complete_run(&run_text(None, None, "")).unwrap();
    assert_eq!(
        (
            old.b.memless_depth_passes,
            old.b.memless_stencil_passes,
            old.b.depth_scope_passes,
            old.twins_premade,
            old.twins_late
        ),
        (None, None, None, None, None)
    );
    // depuis 0547
    let new = memless_log::last_complete_run(&run_text(
        Some((3, 1, 3)),
        Some((0, 0, 3)),
        " twins_premade=1 twins_late=0",
    ))
    .unwrap();
    assert_eq!(
        (
            new.b.memless_depth_passes,
            new.b.memless_stencil_passes,
            new.b.depth_scope_passes,
            new.a1.memless_depth_passes,
            new.twins_premade,
            new.twins_late
        ),
        (Some(3), Some(1), Some(3), Some(0), Some(1), Some(0))
    );
    // un champ présent mais illisible n'est pas un champ absent
    let bad = run_text(Some((3, 1, 3)), None, "")
        .replace("memless_depth_passes=3", "memless_depth_passes=x");
    assert!(matches!(
        memless_log::last_complete_run(&bad),
        Err(memless_log::LogError::BadLine {
            field: "memless_depth_passes",
            ..
        })
    ));
}

fn coverage_of(r: &memless_log::Run) -> Coverage {
    Coverage::new(
        r.b.memless_passes as u32,
        r.b.saved_bytes,
        r.a1.memless_passes as u32,
    )
    .with_planes(
        r.b.memless_depth_passes.map(|n| n as u32),
        r.b.memless_stencil_passes.map(|n| n as u32),
        r.b.depth_scope_passes.map(|n| n as u32),
    )
}

#[test]
fn gate_1_requires_a_depth_plane_when_the_target_has_depth() {
    let s = Image::from_rgb8(8, 8, &[7u8; 8 * 8 * 3]).unwrap();
    // la cible a de la profondeur (3 passes l'attachent) et B n'a fait tourner en memoryless que de la couleur : refusé
    let colour_only =
        memless_log::last_complete_run(&run_text(Some((0, 0, 3)), Some((0, 0, 3)), "")).unwrap();
    let c = coverage_of(&colour_only);
    assert!(c.target_has_depth());
    let r = evaluate(&s, &s, &s, c).unwrap();
    let Verdict::NotExercised(n) = &r.verdict else {
        panic!("{:?}", r.verdict)
    };
    assert_eq!(
        n.gaps,
        vec!["memoryless_depth_passes_in_B >= 1 (la cible a de la profondeur)"]
    );
    assert!(
        r.render().contains("memoryless_depth_passes_in_B=0"),
        "{}",
        r.render()
    );
    // la profondeur a tourné memoryless : validé
    let depth =
        memless_log::last_complete_run(&run_text(Some((3, 0, 3)), Some((0, 0, 3)), "")).unwrap();
    let r = evaluate(&s, &s, &s, coverage_of(&depth)).unwrap();
    assert_eq!(r.verdict, Verdict::Validated, "{}", r.render());
    assert!(
        r.render().contains(
            "memoryless_depth_passes_in_B=3  memoryless_stencil_passes_in_B=0  depth_scope_passes_in_B=3"
        ),
        "{}",
        r.render()
    );
    // pas de profondeur dans le périmètre : non exigée (une cible couleur MSAA seule)
    let no_depth =
        memless_log::last_complete_run(&run_text(Some((0, 0, 0)), Some((0, 0, 0)), "")).unwrap();
    let c = coverage_of(&no_depth);
    assert!(!c.target_has_depth());
    assert_eq!(evaluate(&s, &s, &s, c).unwrap().verdict, Verdict::Validated);
    // journal d'avant 0547 : non exigée, et le rapport le dit
    let old = memless_log::last_complete_run(&run_text(None, None, "")).unwrap();
    let r = evaluate(&s, &s, &s, coverage_of(&old)).unwrap();
    assert_eq!(r.verdict, Verdict::Validated);
    assert!(r.render().contains("n/a"), "{}", r.render());
    // un stencil à 0 n'est jamais exigé
    assert!(
        Coverage::new(3, 1, 0)
            .with_planes(Some(2), Some(0), Some(2))
            .exercised()
    );
}

#[test]
fn the_0547_engine_capture_carries_the_counters_and_validates() {
    let dir = fixtures_0547();
    let run =
        memless_log::last_complete_run(&std::fs::read_to_string(dir.join("log.txt")).unwrap())
            .unwrap();
    assert_eq!(
        (
            run.b.memless_passes,
            run.b.memless_depth_passes,
            run.b.memless_stencil_passes,
            run.b.depth_scope_passes
        ),
        (1, Some(1), Some(0), Some(1))
    );
    for s in [&run.a1, &run.a2, &run.a3] {
        assert_eq!(
            (
                s.memless_depth_passes,
                s.memless_stencil_passes,
                s.depth_scope_passes
            ),
            (Some(0), Some(0), Some(1)),
            "{s:?}"
        );
    }
    assert_eq!((run.twins_premade, run.twins_late), (Some(1), Some(0)));
    let exe = env!("CARGO_BIN_EXE_ab-check");
    let out = Command::new(exe)
        .arg("--memless-ab")
        .arg(&dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("VERDICT       VALIDATED"), "{text}");
    assert!(
        text.contains("depth=1   stencil=0   depth_scope=1"),
        "{text}"
    );
    assert!(text.contains("memoryless_depth_passes_in_B=1"), "{text}");
    assert!(text.contains("1 faits avant B"), "{text}");
    // la même capture lue comme si la profondeur n'avait jamais tourné memoryless (compteur à 0, la cible toujours dans le périmètre) : non exercé
    let tmp = std::env::temp_dir().join(format!("hc-validate-0547-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    for n in [
        "ab_shot_6.png",
        "ab_shot_7.png",
        "ab_shot_8.png",
        "ab_shot_9.png",
    ] {
        std::fs::copy(dir.join(n), tmp.join(n)).unwrap();
    }
    let log = std::fs::read_to_string(dir.join("log.txt"))
        .unwrap()
        .replace("memless_depth_passes=1", "memless_depth_passes=0");
    std::fs::write(tmp.join("log.txt"), log).unwrap();
    let out = Command::new(exe)
        .arg("--memless-ab")
        .arg(&tmp)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("NOT_EXERCISED")
            && text.contains("memoryless_depth_passes_in_B >= 1 (la cible a de la profondeur)"),
        "{text}"
    );
}

#[test]
fn the_manual_form_takes_the_plane_counters_too() {
    let exe = env!("CARGO_BIN_EXE_ab-check");
    let dir = fixtures_0547();
    let run = |depth: &str| {
        Command::new(exe)
            .arg(dir.join("ab_shot_6.png"))
            .arg(dir.join("ab_shot_7.png"))
            .arg(dir.join("ab_shot_8.png"))
            .args([
                "--passes-b",
                "1",
                "--saved-bytes",
                "33024",
                "--passes-a1",
                "0",
            ])
            .args([
                "--depth-passes-b",
                depth,
                "--stencil-passes-b",
                "0",
                "--depth-scope-passes-b",
                "1",
            ])
            .output()
            .unwrap()
    };
    assert_eq!(run("1").status.code(), Some(0));
    let out = run("0");
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}
