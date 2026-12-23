//! The carving fallback (`src/carve.rs`) on synthetic containers: shaders in a stream inside a wrapper no reader knows, hostile input, zip bombs, and the split end to end.
//! (The fixtures of `tests/games.rs` are the other half: `the_carving_fallback_changes_only_the_games_that_show_a_refusal`.)

use ibuilder_shadersplit::carve::{CarveLimits, carve_bytes, is_media};
use ibuilder_shadersplit::ctl::*;
use ibuilder_shadersplit::scan_types::Ctx;
use ibuilder_shadersplit::split::FileIndex;
use ibuilder_shadersplit::unity::Trees;
use ibuilder_shadersplit::{Carve, NoGate, Ruzstd, SplitOptions, split};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// ---- the synthetic bytes (the generators of tests/synthetic.rs) ---------------------------------------------------------------------

fn lcg(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 56) as u8
        })
        .collect()
}

fn shader(seed: u64, st: St) -> (Vec<u8>, Vec<u8>) {
    let (n, ncode) = (0x850usize, 0x100usize);
    let mut code = lcg(seed, ncode);
    let mut ctl = lcg(seed + 1, n);
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&(n as u32).to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&(ncode as u32).to_le_bytes());
    for buf in [&mut ctl[4..], &mut code[..]] {
        let mut i = 0;
        while let Some(p) = buf[i..].windows(4).position(|w| w == CTL_MAGIC) {
            buf[i + p] ^= 0x55;
            i += p + 1;
        }
    }
    if st == St::Cs {
        code[..4].copy_from_slice(&CS_MAGIC);
        ctl[0x748..0x758].copy_from_slice(&[64, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    } else {
        code[..4].copy_from_slice(&GFX_MAGIC);
        let w: u32 = if st == St::Vs { 0x461 } else { 1 | (5 << 10) };
        code[0x30..0x34].copy_from_slice(&w.to_le_bytes());
    }
    (ctl, code)
}

fn bnsh(seed: u64) -> Vec<u8> {
    let mut d = vec![0u8; 0x100];
    d[..8].copy_from_slice(b"BNSH\0\0\0\0");
    d[0x60..0x64].copy_from_slice(b"grsc");
    d[0x7c..0x80].copy_from_slice(&1u32.to_le_bytes());
    d[0x80..0x88].copy_from_slice(&0x100u64.to_le_bytes());
    d.extend_from_slice(&[0u8; 0x40]);
    let prog = d.len();
    d.extend_from_slice(&[0u8; 0x50]);
    d[0x110..0x118].copy_from_slice(&(prog as u64).to_le_bytes());
    for (si, st) in [(0usize, St::Vs), (4, St::Ps)] {
        let (ctl, code) = shader(seed + si as u64, st);
        let sc = d.len();
        d.extend_from_slice(&[0u8; 0x20]);
        let pctl = d.len();
        d.extend_from_slice(&ctl);
        let pcode = d.len();
        d.extend_from_slice(&code);
        d[sc + 8..sc + 16].copy_from_slice(&(pctl as u64).to_le_bytes());
        d[sc + 16..sc + 24].copy_from_slice(&(pcode as u64).to_le_bytes());
        d[sc + 24..sc + 28].copy_from_slice(&(code.len() as u32).to_le_bytes());
        d[sc + 28..sc + 32].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
        d[prog + 8 + 8 * si..prog + 16 + 8 * si].copy_from_slice(&(sc as u64).to_le_bytes());
    }
    let n = d.len() as u32;
    d[0x1c..0x20].copy_from_slice(&n.to_le_bytes());
    d
}

fn glslc(seed: u64, st: St) -> Vec<u8> {
    let (ctl, code) = shader(seed, st);
    let hdr = 0x90 + 0x90;
    let total = hdr + ctl.len() + code.len();
    let mut d = vec![0u8; total];
    d[..4].copy_from_slice(&GLSLC_MAGIC);
    d[0x44..0x48].copy_from_slice(&(total as u32).to_le_bytes());
    d[0x4c..0x50].copy_from_slice(&1u32.to_le_bytes());
    d[0x90..0x94].copy_from_slice(&((ctl.len() + code.len()) as u32).to_le_bytes());
    d[0x94..0x98].copy_from_slice(&(hdr as u32).to_le_bytes());
    d[0x90 + 0x34..0x90 + 0x38].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
    d[0x90 + 0x38..0x90 + 0x3c].copy_from_slice(&(code.len() as u32).to_le_bytes());
    d[0x90 + 0x3c..0x90 + 0x40].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
    d[hdr..hdr + ctl.len()].copy_from_slice(&ctl);
    d[hdr + ctl.len()..].copy_from_slice(&code);
    d
}

fn nso(text: &[u8]) -> Vec<u8> {
    let mut h = vec![0u8; 0x100];
    h[..4].copy_from_slice(b"NSO0");
    let end = ((text.len() + 0xfff) & !0xfff) as u32;
    for (i, (fo, mo, sz)) in [
        (0x100u32, 0u32, text.len() as u32),
        (0x100 + text.len() as u32, end, 0),
        (0x100 + text.len() as u32, end, 0),
    ]
    .into_iter()
    .enumerate()
    {
        h[0x10 + i * 0x10..0x14 + i * 0x10].copy_from_slice(&fo.to_le_bytes());
        h[0x14 + i * 0x10..0x18 + i * 0x10].copy_from_slice(&mo.to_le_bytes());
        h[0x18 + i * 0x10..0x1c + i * 0x10].copy_from_slice(&sz.to_le_bytes());
    }
    h.extend_from_slice(text);
    h
}

// ---- the encoders of the streams ----------------------------------------------------------------------------------------------------

fn zlib(d: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(d).unwrap();
    z.finish().unwrap()
}

fn gzip(d: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(d).unwrap();
    z.finish().unwrap()
}

/// a zstd frame of raw blocks (no compression: the decoder is what is tested), the content size in the header
fn zstd(d: &[u8]) -> Vec<u8> {
    assert!(d.len() >= 256 && d.len() < 256 + 65536);
    let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x60];
    f.extend_from_slice(&((d.len() - 256) as u16).to_le_bytes());
    let mut chunks = d.chunks(128 << 10).peekable();
    while let Some(c) = chunks.next() {
        let last = chunks.peek().is_none() as u32;
        let h = last | ((c.len() as u32) << 3);
        f.extend_from_slice(&h.to_le_bytes()[..3]);
        f.extend_from_slice(c);
    }
    f
}

/// a zstd frame of `blocks` RLE blocks of 128 KiB, no content size: a decompression bomb of 32,768:1
fn zstd_rle_bomb(blocks: usize) -> Vec<u8> {
    // FHD 0: no checksum, no dictionary, content size absent, not single segment; window descriptor 0x58 (a 1 MiB window)
    let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58];
    for i in 0..blocks {
        let last = (i + 1 == blocks) as u32;
        let h = last | (1 << 1) | ((128u32 << 10) << 3);
        f.extend_from_slice(&h.to_le_bytes()[..3]);
        f.push(0);
    }
    f
}

/// Yaz0 with every byte a literal
fn yaz0(d: &[u8]) -> Vec<u8> {
    let mut o = b"Yaz0".to_vec();
    o.extend_from_slice(&(d.len() as u32).to_be_bytes());
    o.extend_from_slice(&[0u8; 8]);
    for c in d.chunks(8) {
        o.push(0xff);
        o.extend_from_slice(c);
    }
    o
}

fn lz4(d: &[u8]) -> Vec<u8> {
    let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
    e.write_all(d).unwrap();
    e.finish().unwrap()
}

/// the bytes of a wrapper no reader knows: a header of its own, the stream, a tail
fn wrap(stream: &[u8]) -> Vec<u8> {
    let mut w = b"QWRP\x01\x00\x07\x00".to_vec();
    w.extend_from_slice(&lcg(77, 123));
    w.extend_from_slice(stream);
    w.extend_from_slice(&lcg(78, 61));
    w
}

// ---- carving directly ---------------------------------------------------------------------------------------------------------------------

fn with_cx<R>(f: impl FnOnce(&Ctx<'_>) -> R) -> R {
    let rules = KeyRules::default();
    let trees = Trees::new();
    let zd = HashMap::new();
    let files = FileIndex::empty();
    let log = |_: &str| {};
    let cx = Ctx {
        rules: &rules,
        zstd: &Ruzstd,
        common: None,
        borrowed: &trees,
        zdicts: &zd,
        log: &log,
        files: &files,
        oodle: None,
        bahs_var: RefCell::new(HashMap::new()),
        target_nvn2: None,
    };
    f(&cx)
}

fn carve(d: &[u8], lim: &CarveLimits) -> ibuilder_shadersplit::carve::FileCarve {
    with_cx(|cx| carve_bytes(cx, d, "Data/w.q7z", lim))
}

fn keys(c: &ibuilder_shadersplit::carve::FileCarve) -> Vec<String> {
    let rules = KeyRules::default();
    let mut v: Vec<String> = c
        .shaders
        .iter()
        .map(|s| skey(&rules, &s.ctl, &s.code).unwrap())
        .collect();
    v.sort();
    v
}

#[test]
fn a_bnsh_in_an_unknown_wrapper_is_carved() {
    let c = carve(&wrap(&bnsh(100)), &CarveLimits::default());
    assert_eq!(c.shaders.len(), 2, "{:?}", c.stats);
    assert!(
        c.shaders
            .iter()
            .all(|s| s.label.starts_with("carve:/Data/w.q7z@")),
        "{:?}",
        c.shaders.iter().map(|s| &s.label).collect::<Vec<_>>()
    );
    assert_eq!(c.stats.files, 1);
    assert!(c.stats.scanned > 0);
}

#[test]
fn a_glslc_output_in_an_unknown_wrapper_is_carved() {
    let c = carve(&wrap(&glslc(300, St::Ps)), &CarveLimits::default());
    assert_eq!(c.shaders.len(), 1, "{:?}", c.stats);
    assert!(
        c.shaders[0].label.contains("#GLSLC@0x"),
        "{}",
        c.shaders[0].label
    );
}

#[test]
fn every_kind_of_stream_in_an_unknown_wrapper_gives_the_shaders_of_the_bnsh_inside() {
    let b = bnsh(100);
    let want = keys(&carve(&wrap(&b), &CarveLimits::default()));
    assert_eq!(want.len(), 2);
    let streams: [(&str, Vec<u8>); 5] = [
        ("zlib", zlib(&b)),
        ("gzip", gzip(&b)),
        ("zstd", zstd(&b)),
        ("yaz0", yaz0(&b)),
        ("lz4", lz4(&b)),
    ];
    for (name, s) in streams {
        let c = carve(&wrap(&s), &CarveLimits::default());
        assert_eq!(keys(&c), want, "{name}: {:?}", c.stats);
        assert_eq!(c.stats.streams, 1, "{name}");
        assert!(c.stats.expanded as usize >= b.len(), "{name}");
        // the label tells the stream's offset, then the BNSH's
        assert!(
            c.shaders[0].label.starts_with("carve:/Data/w.q7z@0x"),
            "{name}: {}",
            c.shaders[0].label
        );
        assert!(
            c.shaders[0].label.matches('@').count() >= 2,
            "{name}: {}",
            c.shaders[0].label
        );
    }
}

#[test]
fn streams_in_streams_are_followed_down_to_the_depth_limit() {
    let inner = zlib(&bnsh(100));
    let twice = zstd(&inner); // zstd frames of raw blocks need >= 256 bytes: the zlib stream is
    assert!(inner.len() >= 256);
    let thrice = gzip(&twice);
    let w = wrap(&thrice);
    let lim = CarveLimits::default();
    assert_eq!(carve(&w, &lim).shaders.len(), 2, "depth 3 of 3");
    let two = CarveLimits {
        depth: 2,
        ..lim.clone()
    };
    assert_eq!(
        carve(&w, &two).shaders.len(),
        0,
        "the BNSH is behind three streams"
    );
    assert_eq!(carve(&wrap(&twice), &two).shaders.len(), 2);
}

#[test]
fn a_truncated_or_hostile_bnsh_is_rejected() {
    let b = bnsh(100);
    // cut in the middle of the second program's control section
    let cut = &b[..b.len() - 0x300];
    for d in [
        wrap(cut),
        wrap(&zlib(cut)),
        wrap(&gzip(cut)),
        wrap(&lz4(cut)),
    ] {
        let c = carve(&d, &CarveLimits::default());
        assert!(
            c.shaders.is_empty(),
            "{:?}",
            c.shaders.iter().map(|s| &s.label).collect::<Vec<_>>()
        );
    }
    // a size field that is not the file's, a program pointer into nowhere, a variation count of 4 billion, a control section that is not one
    let mut cases: Vec<Vec<u8>> = Vec::new();
    let mut x = b.clone();
    x[0x1c..0x20].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
    cases.push(x);
    let mut x = b.clone();
    x[0x110..0x118].copy_from_slice(&u64::MAX.to_le_bytes());
    cases.push(x);
    let mut x = b.clone();
    x[0x7c..0x80].copy_from_slice(&u32::MAX.to_le_bytes());
    cases.push(x);
    let mut x = b.clone();
    let ctl_at = x.windows(4).position(|w| w == CTL_MAGIC).unwrap();
    x[ctl_at] ^= 0xff;
    cases.push(x);
    let mut x = b.clone();
    let ctl_at = x.windows(4).position(|w| w == CTL_MAGIC).unwrap();
    x[ctl_at + 0x20..ctl_at + 0x24].copy_from_slice(&0x10u32.to_le_bytes());
    cases.push(x);
    for (i, d) in cases.iter().enumerate() {
        for w in [wrap(d), wrap(&zlib(d)), wrap(&zstd(d))] {
            let c = carve(&w, &CarveLimits::default());
            assert!(
                c.shaders.is_empty(),
                "case {i}: {:?}",
                c.shaders.iter().map(|s| &s.label).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn a_zip_bomb_is_capped_and_gives_nothing() {
    let lim = CarveLimits {
        per_stream_out: 1 << 20,
        per_file_out: 4 << 20,
        ..CarveLimits::default()
    };
    // 24 MiB of zeros: a zlib stream of ~24 KiB (1000:1), a gzip of the same, a zstd frame of RLE blocks without a size (32768:1)
    let zeros = vec![0u8; 24 << 20];
    let mut bombs: Vec<(&str, Vec<u8>)> = vec![
        ("zlib", zlib(&zeros)),
        ("gzip", gzip(&zeros)),
        ("zstd rle", zstd_rle_bomb(192)),
    ];
    // a Yaz0 header that says 3 GiB over a few bytes, an LZ4 frame of zero blocks
    let mut y = b"Yaz0".to_vec();
    y.extend_from_slice(&0xc000_0000u32.to_be_bytes());
    y.extend_from_slice(&[0u8; 8]);
    y.extend_from_slice(&lcg(1, 600));
    bombs.push(("yaz0 header", y));
    bombs.push(("lz4", lz4(&zeros)));
    for (name, b) in bombs {
        let t = std::time::Instant::now();
        let c = carve(&wrap(&b), &lim);
        assert!(c.shaders.is_empty(), "{name}");
        assert!(c.stats.capped >= 1, "{name}: {:?}", c.stats);
        // nothing was expanded and searched past the stream cap
        assert!(
            c.stats.expanded <= lim.per_stream_out as u64,
            "{name}: {:?}",
            c.stats
        );
        assert!(
            c.stats.scanned < (lim.per_stream_out + b.len() + 1024) as u64 + 64,
            "{name}: {:?}",
            c.stats
        );
        assert!(t.elapsed().as_secs() < 20, "{name}: took {:?}", t.elapsed());
    }
}

#[test]
fn many_bombs_in_one_file_spend_the_files_budget() {
    let lim = CarveLimits {
        per_stream_out: 1 << 20,
        per_file_out: 2 << 20,
        ..CarveLimits::default()
    };
    let bomb = zlib(&vec![0u8; 8 << 20]);
    let mut f = Vec::new();
    for _ in 0..40 {
        f.extend_from_slice(&bomb);
        f.extend_from_slice(&lcg(3, 40));
    }
    let c = carve(&f, &lim);
    assert!(c.shaders.is_empty());
    assert_eq!(c.stats.expanded, 0);
    assert!(c.stats.capped >= 1);
}

#[test]
fn a_bnsh_after_the_files_scan_limit_is_not_looked_for() {
    let mut f = lcg(5, 100_000);
    f.extend_from_slice(&bnsh(100));
    let lim = CarveLimits {
        per_file_scan: 50_000,
        ..CarveLimits::default()
    };
    let c = carve(&f, &lim);
    assert!(c.shaders.is_empty());
    assert!(c.stats.scanned <= 50_000 + 8, "{:?}", c.stats);
    assert!(c.stats.capped >= 1);
    assert_eq!(carve(&f, &CarveLimits::default()).shaders.len(), 2);
}

#[test]
fn random_bytes_and_decoys_cost_a_search_and_give_nothing() {
    // the magics of every stream and format, with nothing behind them
    let mut f = Vec::new();
    for m in [
        &b"BNSH\0\0\0\0"[..],
        b"BAHS",
        &GLSLC_MAGIC,
        &[0x28, 0xb5, 0x2f, 0xfd],
        &[0x78, 0x9c],
        &[0x78, 0xda],
        &[0x78, 0x01],
        &[0x1f, 0x8b, 0x08],
        b"Yaz0",
        &[0x04, 0x22, 0x4d, 0x18],
        &CTL_MAGIC,
    ] {
        for i in 0..50u64 {
            f.extend_from_slice(&lcg(i, 37));
            f.extend_from_slice(m);
            f.extend_from_slice(&lcg(i + 900, (i as usize * 13) % 300));
        }
    }
    f.extend_from_slice(&lcg(9, 300_000));
    let c = carve(&f, &CarveLimits::default());
    assert!(
        c.shaders.is_empty(),
        "{:?}",
        c.shaders.iter().map(|s| &s.label).collect::<Vec<_>>()
    );
    assert_eq!(c.stats.streams, 0, "{:?}", c.stats);
}

/// 1,500 damaged variants of the streams and of the formats: whatever they are, nothing panics (this crate's debug build checks every overflow), and what is accepted is a real shader
#[test]
fn damaged_input_never_panics() {
    let sources: Vec<Vec<u8>> = vec![
        bnsh(100),
        glslc(300, St::Ps),
        zlib(&bnsh(100)),
        gzip(&bnsh(100)),
        zstd(&bnsh(100)),
        yaz0(&bnsh(100)),
        lz4(&bnsh(100)),
        zlib(&zstd(&glslc(301, St::Vs))),
    ];
    let lim = CarveLimits {
        per_stream_out: 4 << 20,
        per_file_out: 16 << 20,
        ..CarveLimits::default()
    };
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut accepted = 0usize;
    for round in 0..1500usize {
        let mut d = wrap(&sources[round % sources.len()]);
        for _ in 0..1 + next() % 8 {
            let at = (next() as usize) % d.len();
            match next() % 4 {
                0 => d[at] ^= 1 << (next() % 8),
                1 => d[at] = next() as u8,
                2 => {
                    // a word of 0, 0xff.. or a small number
                    let v = [0u32, u32::MAX, 0x7fff_ffff, 1, 0x100][(next() % 5) as usize];
                    for (k, b) in v.to_le_bytes().iter().enumerate() {
                        if at + k < d.len() {
                            d[at + k] = *b;
                        }
                    }
                }
                _ => d.truncate(at.max(8)),
            }
        }
        let c = carve(&d, &lim);
        accepted += c.shaders.len();
        for s in &c.shaders {
            assert!(
                check(s.st, &s.ctl, &s.code).unwrap().is_none(),
                "round {round}: {}",
                s.label
            );
        }
    }
    // (the damage often misses what matters: some variants still give their shaders)
    assert!(accepted > 0);
}

/// BAHS headers that fit their bytes, over random contents with control-section magics and plausible lengths planted in them: the BAHS reader is reached and must refuse, not panic
#[test]
fn bahs_headers_over_random_bytes_never_panic() {
    let lim = CarveLimits::default();
    for i in 0..1200u64 {
        let n = 0x100 + (i as usize * 37) % 0x3000;
        let mut d = lcg(i, n);
        d[..4].copy_from_slice(b"BAHS");
        let region = (0x40 + (i as u32 * 8) % 0x200).min(n as u32 / 2);
        d[0x18..0x1c].copy_from_slice(&((n as u32) - region).to_le_bytes());
        d[0x1c..0x20].copy_from_slice(&region.to_le_bytes());
        // entries: offset, 0, a control length, a relative pointer to a control section planted after the region
        let mut a = 0x20;
        while a + 16 < region as usize {
            let csz = [0x880u32, 0x88c, 0x7f0, 0xd8][(i as usize + a) % 4];
            d[a..a + 4].copy_from_slice(&(((a as u32) % 4) * 0x100).to_le_bytes());
            d[a + 4..a + 8].copy_from_slice(&0u32.to_le_bytes());
            d[a + 8..a + 12].copy_from_slice(&csz.to_le_bytes());
            d[a + 12..a + 16].copy_from_slice(&(0x30i32 + (i as i32 % 3) * 4).to_le_bytes());
            a += 4 + (i as usize % 3) * 4;
        }
        let c = region as usize / 2;
        if c + 4 < n {
            d[c..c + 4].copy_from_slice(&CTL_MAGIC);
        }
        let r = carve(&wrap(&d), &lim);
        for s in &r.shaders {
            assert!(check(s.st, &s.ctl, &s.code).unwrap().is_none(), "{i}");
        }
    }
}

#[test]
fn media_heads_are_skipped() {
    assert!(is_media(b"\x89PNG\r\n\x1a\n"));
    assert!(is_media(b"DDS \x7c\0\0\0"));
    assert!(is_media(b"OggS\0\x02"));
    assert!(!is_media(b"BNSH\0\0\0\0"));
    assert!(!is_media(b"QWRP"));
    assert!(!is_media(b""));
}

// ---- the split end to end -------------------------------------------------------------------------------------------------------------------

fn temp(name: &str) -> PathBuf {
    let d = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder-shadersplit-carve-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Game {
    dir: PathBuf,
    romfs: PathBuf,
    main: PathBuf,
    prof: PathBuf,
}

/// a game: two files the readers handle (`Data/a.bnsh`, `Pack/c.bnsh`), junk, and the wrappers no reader knows
fn game(name: &str) -> Game {
    let dir = temp(name);
    let romfs = dir.join("RomFS");
    std::fs::create_dir_all(romfs.join("Data")).unwrap();
    std::fs::create_dir_all(romfs.join("Pack")).unwrap();
    let w = |p: &str, d: &[u8]| std::fs::write(romfs.join(p), d).unwrap();
    w("Data/a.bnsh", &bnsh(100));
    w("Pack/c.bnsh", &bnsh(300));
    w("Pack/junk.bin", &lcg(9, 5000));
    // the wrappers: a zlib stream of a new BNSH, a Yaz0 stream of a new BNSH (a zstd frame at an offset is found by the readers themselves), a BNSH already in a.bnsh (nothing new), a raw GLSLC output in a wrapper, a truncated BNSH
    w("Data/w1.q7z", &wrap(&zlib(&bnsh(500))));
    w("Data/w2.dat", &wrap(&yaz0(&bnsh(600))));
    w("Pack/w3.xyz", &wrap(&gzip(&bnsh(100))));
    w("Pack/w4.pkg", &wrap(&lz4(&bnsh(700))));
    w("Pack/w5.bad", &wrap(&zlib(&bnsh(800)[..0x200])));
    w("Pack/png.dat", &{
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&zlib(&bnsh(900)));
        v
    });
    let main = dir.join("main");
    let mut text = lcg(1, 0x2000);
    text.extend_from_slice(&glslc(400, St::Ps));
    std::fs::write(&main, nso(&text)).unwrap();
    let prof = dir.join("profile");
    std::fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
    std::fs::write(
        prof.join("0100TESTTEST0000/game.tsv"),
        "title_id\t0100TESTTEST0000\nshader_groups\t/Data/=data /Pack/=pack\nshader_note\tsynthetic game\n",
    )
    .unwrap();
    Game {
        dir,
        romfs,
        main,
        prof,
    }
}

fn run(
    g: &Game,
    out: &str,
    jobs: usize,
    carve: Carve,
) -> (
    Result<ibuilder_shadersplit::SplitStats, ibuilder_shadersplit::SplitError>,
    Vec<String>,
    PathBuf,
) {
    let o = g.dir.join(out);
    let (pkg, tables) = (o.join("pkg"), o.join("tables"));
    let mut opts = SplitOptions::single(
        &g.romfs,
        &g.main,
        &pkg,
        &tables,
        &g.prof,
        "0100TESTTEST0000",
    );
    opts.jobs = jobs;
    opts.carve = carve;
    let log = Mutex::new(Vec::new());
    let r = split(&opts, &Ruzstd, &NoGate, &|l| {
        log.lock().unwrap().push(l.to_string())
    });
    (r, log.into_inner().unwrap(), o)
}

fn dir_bytes(d: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read(&p).unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

fn map_rows(o: &Path) -> Vec<String> {
    std::fs::read_to_string(o.join("tables/shader_map.tsv"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with("package\t"))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_split_without_the_fallback_does_not_see_the_wrappers_and_says_nothing_of_carving() {
    let g = game("off");
    let (r, log, o) = run(&g, "off", 3, Carve::Off);
    let st = r.unwrap();
    // a.bnsh, c.bnsh (2 each), a.bnsh's keys again are not new; the PNG-headed file's BNSH is found by the readers' own search for BNSH, and main's GLSLC: see below
    assert!(!log.iter().any(|l| l.starts_with("carve:")), "{log:?}");
    assert!(st.shaders >= 5, "{st:?} {log:?}");
    assert!(!map_rows(&o).iter().any(|r| r.contains("carve:")));
}

#[test]
fn the_split_with_the_fallback_adds_the_streams_shaders_and_keeps_every_other_row() {
    let g = game("on");
    let (r0, _, o0) = run(&g, "off", 3, Carve::Off);
    let off = r0.unwrap();
    let (r1, log, o1) = run(&g, "on", 3, Carve::On(CarveLimits::default()));
    let on = r1.unwrap();
    let (rows0, rows1) = (map_rows(&o0), map_rows(&o1));
    // every row of the split without the fallback is still there, unchanged
    let kept: Vec<&String> = rows1.iter().filter(|r| !r.contains("carve:/")).collect();
    assert_eq!(kept.len(), rows0.len());
    for r in &rows0 {
        assert!(rows1.contains(r), "{r} is gone");
    }
    // zlib (w1), Yaz0 (w2), lz4 (w4): a vertex and a pixel shader each; w3's BNSH is the one of a.bnsh (not new); w5 is cut; the PNG is skipped by its head
    let carved: Vec<&String> = rows1.iter().filter(|r| r.contains("carve:/")).collect();
    assert_eq!(carved.len(), 6, "{carved:#?}");
    assert_eq!(on.shaders, off.shaders + 6);
    for f in ["Data/w1.q7z", "Data/w2.dat", "Pack/w4.pkg"] {
        assert_eq!(
            carved
                .iter()
                .filter(|r| r.contains(&format!("carve:/{f}@0x")))
                .count(),
            2,
            "{f}: {carved:#?}"
        );
    }
    for f in ["Pack/w3.xyz", "Pack/w5.bad"] {
        assert!(!carved.iter().any(|r| r.contains(f)), "{f}");
    }
    // the log line: files carved, shaders added, bytes scanned, time
    let line = log.iter().find(|l| l.starts_with("carve: ")).unwrap();
    assert!(
        line.contains(" 6 shader(s) added (8 found, 2 already known)"),
        "{line}"
    );
    assert!(line.contains("bytes scanned"), "{line}");
    assert!(line.contains(" s"), "{line}");
    // a carved row belongs to its file's group (the profile's groups see the path in the label)
    assert!(
        carved
            .iter()
            .all(|r| r.starts_with("vs_") || r.starts_with("ps_"))
    );
    assert!(carved.iter().any(|r| r.starts_with("vs_data.bin")));
    assert!(carved.iter().any(|r| r.starts_with("ps_pack.bin")));
    // the records are real: every row names a package that holds its key
    for r in &carved {
        let c: Vec<&str> = r.split('\t').collect();
        assert!(o1.join("pkg").join(c[0]).is_file(), "{r}");
    }
}

#[test]
fn carving_on_reaches_the_visual_concepts_stores_their_reader_got_nothing_from() {
    // a « 0A » index beside a numbered store « 0B »: the store is taken from the loose-file scan for the Visual Concepts reader; it holds no shader
    // that reader knows, only a zlib stream of a BNSH. Carving « on » used to skip it (it carved the files left after that reader took its stores),
    // while the fallback mode carved it
    let g = game("vc");
    let vc = g.romfs.join("Data/vc");
    std::fs::create_dir_all(&vc).unwrap();
    let mut idx = ibuilder_shadersplit::vc::INDEX.to_vec();
    idx.extend_from_slice(&[0u8; 60]);
    std::fs::write(vc.join("0A"), &idx).unwrap();
    std::fs::write(vc.join("0B"), wrap(&zlib(&bnsh(1500)))).unwrap();
    let (r, _, o) = run(&g, "vc", 3, Carve::On(CarveLimits::default()));
    r.unwrap();
    let rows = map_rows(&o);
    assert_eq!(
        rows.iter()
            .filter(|r| r.contains("carve:/Data/vc/0B@0x"))
            .count(),
        2,
        "{rows:#?}"
    );
}

#[test]
fn the_fallback_is_the_same_for_one_thread_and_eight() {
    let g = game("threads");
    let (r1, _, o1) = run(&g, "t1", 1, Carve::On(CarveLimits::default()));
    let (r8, _, o8) = run(&g, "t8", 8, Carve::On(CarveLimits::default()));
    assert_eq!(r1.unwrap().shaders, r8.unwrap().shaders);
    for sub in ["pkg", "tables"] {
        assert_eq!(dir_bytes(&o1.join(sub)), dir_bytes(&o8.join(sub)), "{sub}");
    }
}

#[test]
fn the_games_budget_leaves_the_files_it_has_no_room_for() {
    let g = game("budget");
    // room for about two of the wrappers
    let lim = CarveLimits {
        per_game_scan: 2000,
        ..CarveLimits::default()
    };
    let (r, log, _) = run(&g, "b", 2, Carve::On(lim));
    r.unwrap();
    let line = log.iter().find(|l| l.starts_with("carve: ")).unwrap();
    assert!(!line.contains(" 0 file(s) left over the budget"), "{line}");
}

#[test]
fn a_shader_the_split_has_is_not_added_again_and_a_file_of_the_readers_is_left_alone() {
    let g = game("dup");
    let (_, log, o) = run(&g, "dup", 2, Carve::On(CarveLimits::default()));
    // w3.xyz holds a.bnsh's BNSH: found by the fallback, already known by key
    let line = log.iter().find(|l| l.starts_with("carve: ")).unwrap();
    assert!(
        line.contains(" 6 shader(s) added (8 found, 2 already known)"),
        "{line}"
    );
    let rows = map_rows(&o);
    assert!(!rows.iter().any(|r| r.contains("w3.xyz")));
}

#[test]
fn fallback_carves_automatically_when_no_known_romfs_format_matches() {
    let g = game("fb_unknown");
    std::fs::remove_file(g.romfs.join("Data/a.bnsh")).unwrap();
    std::fs::remove_file(g.romfs.join("Pack/c.bnsh")).unwrap();

    let (r0, log0, o0) = run(&g, "off", 2, Carve::Off);
    let off = r0.unwrap();
    assert!(!log0.iter().any(|l| l.starts_with("carve:")), "{log0:?}");

    let (r1, log1, o1) = run(&g, "fb", 2, Carve::Fallback(CarveLimits::default()));
    let fb = r1.unwrap();
    assert!(
        log1.iter()
            .any(|l| l.contains("no known RomFS shader format matched")),
        "{log1:?}"
    );
    // w1.q7z, w2.dat, w3.xyz, w4.pkg -> 2 shaders each = 8 shaders added on top of main's glslc
    assert_eq!(fb.shaders, off.shaders + 8, "{log1:?}");
    let carved: Vec<String> = map_rows(&o1)
        .into_iter()
        .filter(|r| r.contains("carve:/"))
        .collect();
    assert_eq!(carved.len(), 8, "{carved:#?}");
    assert_eq!(
        map_rows(&o0).len() + 8,
        map_rows(&o1).len(),
        "only carved rows added"
    );
}

#[test]
fn fallback_does_nothing_when_known_romfs_format_succeeds_cleanly() {
    let g = game("fb_known");
    let (r0, _, _) = run(&g, "off", 2, Carve::Off);
    let off = r0.unwrap();

    let (r1, log1, o1) = run(&g, "fb", 2, Carve::Fallback(CarveLimits::default()));
    let fb = r1.unwrap();
    assert_eq!(fb.shaders, off.shaders);
    assert!(!log1.iter().any(|l| l.starts_with("carve:")), "{log1:?}");
    assert!(!map_rows(&o1).iter().any(|r| r.contains("carve:/")));
}

#[test]
fn fallback_carves_only_unreadable_files_when_known_romfs_has_errors() {
    let g = game("fb_mixed");
    // A corrupt BNSH (unreadable) with a valid compressed BNSH embedded inside it.
    let mut bad = bnsh(800);
    let n = bad.len();
    bad[0x1c..0x20].copy_from_slice(&(n as u32).to_le_bytes());
    bad[0x80..0x88].copy_from_slice(&(1u64 << 40).to_le_bytes());
    bad.extend_from_slice(&zlib(&bnsh(950)));
    std::fs::write(g.romfs.join("Data/bad.bnsh"), &bad).unwrap();

    let (r0, _, _) = run(&g, "off", 2, Carve::Off);
    let off = r0.unwrap();
    assert_eq!(off.unreadable, 1);

    let (r1, log1, o1) = run(&g, "fb", 2, Carve::Fallback(CarveLimits::default()));
    let fb = r1.unwrap();
    assert!(
        log1.iter()
            .any(|l| l.contains("1 unreadable file(s) — falling back to byte-level detection")),
        "{log1:?}"
    );
    // Only Data/bad.bnsh is carved (+2 shaders); Data/w1.q7z, w2.dat, w4.pkg are NOT carved.
    assert_eq!(fb.shaders, off.shaders + 2, "{log1:?}");
    let carved: Vec<String> = map_rows(&o1)
        .into_iter()
        .filter(|r| r.contains("carve:/"))
        .collect();
    assert_eq!(carved.len(), 2, "{carved:#?}");
    assert!(carved.iter().all(|r| r.contains("carve:/Data/bad.bnsh@")));
}
