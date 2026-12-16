//! The compression wrappers of `src/codecs.rs`: streams other packers wrote (tests/data/vectors-codecs.txt: crunch64 for Yay0 and MIO0, nintendo-lz for LZ10 and LZ11, snap, ages-prs, the `xz` and
//! `brotli` tools, nudat for LZ2K), damaged and cut input, size bombs, files that are none of them, and the split end to end. No game data.

use ibuilder_shadersplit::codecs::*;
use ibuilder_shadersplit::ctl::*;
use ibuilder_shadersplit::source::MemSource;
use ibuilder_shadersplit::{Carve, CarveLimits, NoGate, Ruzstd, SplitOptions, split, ttdat};
use std::io::Write;
use std::path::PathBuf;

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

/// what every vector holds: text with copies near and far, a long run of one byte (the longest copies of each format), a tail
fn sample() -> Vec<u8> {
    let mut v = Vec::new();
    for i in 0..40u32 {
        v.extend(format!("layout(location = {}) in vec4 a{};\n", i % 16, i).bytes());
    }
    v.extend([0u8; 700]);
    v.extend(b"tail of the sample");
    v
}

fn vectors() -> Vec<(String, Vec<u8>)> {
    include_str!("data/vectors-codecs.txt")
        .lines()
        .map(|l| {
            let (n, h) = l.split_once(' ').unwrap();
            let d = (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
                .collect();
            (n.to_string(), d)
        })
        .collect()
}

fn vector(name: &str) -> Vec<u8> {
    vectors().into_iter().find(|v| v.0 == name).unwrap().1
}

fn decode(name: &str, d: &[u8], cap: usize) -> Result<Vec<u8>, Refused> {
    match name {
        "lz10" | "lz11" => lz10_lz11(d, cap).map(|o| o.out),
        "snappy_raw" => snappy_raw(d, cap),
        "prs_legacy" => prs(d, false, cap),
        "prs_modern" => prs(d, true, cap),
        "brotli" => brotli(d, cap),
        _ => open_signed(d, cap).map(|o| {
            assert!(o.used <= d.len(), "{name}");
            o.out
        }),
    }
}

fn file_name(name: &str) -> &'static str {
    match name {
        "brotli" => "Data/a.bin.br",
        "prs_legacy" | "prs_modern" => "Data/A.PRS",
        _ => "Data/a.bin",
    }
}

#[test]
fn what_other_packers_wrote_decodes() {
    let want = sample();
    assert_eq!(vectors().len(), 12);
    for (n, d) in vectors() {
        assert_eq!(decode(&n, &d, want.len()).as_ref(), Ok(&want), "{n}");
        // one byte less of room: refused for its size, not cut
        assert_eq!(decode(&n, &d, want.len() - 1), Err(Refused::Cap), "{n}");
        let modern = n == "prs_modern";
        let got = open_file(&d, file_name(&n), &|v| modern && v == want);
        assert_eq!(got.as_ref(), Some(&want), "{n}");
    }
}

#[test]
fn the_bytes_after_a_signed_stream_are_not_its_own() {
    for n in ["yay0", "mio0", "xz", "xz_blocks", "lz2k"] {
        let mut d = vector(n);
        let len = d.len();
        d.extend(lcg(5, 300));
        let o = open_signed(&d, 1 << 20).unwrap();
        assert_eq!((o.out, o.used), (sample(), len), "{n}");
    }
}

#[test]
fn wrappers_without_a_magic_need_a_whole_file_or_a_name() {
    for n in ["lz10", "lz11", "snappy_raw"] {
        let mut d = vector(n);
        d.extend(lcg(5, 40));
        assert_eq!(open_file(&d, "a.bin", &|_| true), None, "{n} with a tail");
    }
    for n in ["brotli", "prs_legacy", "prs_modern"] {
        assert_eq!(open_file(&vector(n), "a.bin", &|_| true), None, "{n}");
    }
    let mut d = b"LZ77".to_vec();
    d.extend(vector("lz11"));
    assert_eq!(open_file(&d, "a.bin", &|_| false), Some(sample()));
    // nothing here is one of them
    for i in 0..20_000u64 {
        let mut d = lcg(i, 64 + (i as usize * 7) % 300);
        if i % 2 == 0 {
            d[0] = 0x10 + (i / 2 % 2) as u8;
        }
        assert_eq!(open_file(&d, "a.bin", &|_| true), None, "{i}");
    }
    assert_eq!(open_file(&sample(), "a.bin", &|_| true), None);
    assert_eq!(open_file(&bnsh(1), "a.br", &|_| true), None);
    assert_eq!(open_file(&bnsh(1), "a.prs", &|_| true), None);
    assert_eq!(open_file(&[], "a.br", &|_| true), None);
}

/// damaged and cut streams: no panic (the debug build checks every overflow), and never more than the cap
#[test]
fn damaged_streams_never_panic() {
    let vs = vectors();
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as usize
    };
    for (n, d) in &vs {
        for cut in 0..d.len() {
            let _ = decode(n, &d[..cut], 1 << 20);
        }
    }
    for i in 0..30_000 {
        let (n, d) = &vs[i % vs.len()];
        let mut d = d.clone();
        for _ in 0..1 + next() % 4 {
            let at = next() % d.len().min(if i % 3 == 0 { 24 } else { usize::MAX });
            d[at] = next() as u8;
        }
        if let Ok(v) = decode(n, &d, 1 << 16) {
            assert!(v.len() <= 1 << 16, "{n}");
        }
    }
}

#[test]
fn a_header_that_promises_gigabytes_is_refused() {
    let be = 0xc000_0000u32.to_be_bytes();
    for m in [YAY0, MIO0] {
        let mut d = m.to_vec();
        d.extend(be);
        d.extend([0, 0, 0, 20, 0, 0, 0, 24]);
        d.extend([0; 64]);
        assert_eq!(open_signed(&d, 1 << 20), Err(Refused::Cap));
    }
    let mut d = b"LZ2K".to_vec();
    d.extend(0xc000_0000u32.to_le_bytes());
    d.extend(16u32.to_le_bytes());
    d.extend([0; 64]);
    assert_eq!(open_signed(&d, 1 << 20), Err(Refused::Cap));
    let zeros = vec![0u8; 8 << 20];
    let mut z = Vec::new();
    lzma_rs::xz_compress(&mut &zeros[..], &mut z).unwrap();
    assert_eq!(open_signed(&z, 1 << 20), Err(Refused::Cap));
}

// ---- a TT Games DAT's chunks ---------------------------------------------------------------------------------------------------------

/// RC4 with the key of a ZIPX chunk (the cipher is its own inverse)
fn rc4(key: [u8; 4], d: &[u8]) -> Vec<u8> {
    let mut s: Vec<u8> = (0..=255).collect();
    let mut j = 0usize;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % 4] as usize) % 256;
        s.swap(i, j);
    }
    let (mut i, mut j) = (0usize, 0usize);
    d.iter()
        .map(|b| {
            i = (i + 1) % 256;
            j = (j + s[i] as usize) % 256;
            s.swap(i, j);
            b ^ s[(s[i] as usize + s[j] as usize) % 256]
        })
        .collect()
}

#[test]
fn the_chunks_of_older_tt_games_archives_are_read() {
    let want = sample();
    let chunk = |tag: &[u8; 4], raw: usize, d: &[u8]| {
        let mut c = tag.to_vec();
        c.extend((d.len() as u32).to_le_bytes());
        c.extend((raw as u32).to_le_bytes());
        c.extend(d);
        c
    };
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(&want).unwrap();
    let z = z.finish().unwrap();
    let mut f = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    f.write_all(&want).unwrap();
    let f = f.finish().unwrap();
    let mut lzma1 = Vec::new();
    lzma_rs::lzma_compress(&mut &want[..], &mut lzma1).unwrap();
    // 5-byte props + raw LZMA1 stream (without the 8-byte unpacked size)
    let lzma1_raw = [&lzma1[..5], &lzma1[13..]].concat();
    let key = (f.len() as u32).to_le_bytes();
    let cases = [
        ("LZ2K", vector("lz2k")),
        ("ZLIB", chunk(b"ZLIB", want.len(), &z)),
        ("ZIPX", chunk(b"ZIPX", want.len(), &rc4(key, &f))),
        ("LZMA(xz)", chunk(b"LZMA", want.len(), &vector("xz"))),
        ("LZMA(alone)", chunk(b"LZMA", want.len(), &lzma1)),
        ("LZMA(raw)", chunk(b"LZMA", want.len(), &lzma1_raw)),
    ];
    for (n, one) in cases {
        let two = [one.clone(), one].concat(); // a member is a run of chunks
        let mut file = lcg(1, 64);
        file.extend(&two);
        let size = 2 * want.len() as u64;
        let e = ("a.nnx_shaders".to_string(), 64, two.len() as u64, size);
        let got = ttdat::read(&MemSource(&file), &e, None);
        assert!(got.is_ok_and(|g| g == want.repeat(2)), "{n}");
        // damaged: an error (the archive's red line), not a panic nor short data
        let at = 64 + 12 + 9;
        file[at] ^= 0xff;
        file[at + 1] ^= 0xff;
        let _ = ttdat::read(&MemSource(&file), &e, None);
        file.truncate(64 + two.len() - 5);
        assert!(ttdat::read(&MemSource(&file), &e, None).is_err(), "{n}");
        // where the index says the member is stored as it is, the same four letters are only data
        let e = ("a.nnx_shaders".to_string(), 64, 100, 100);
        let got = ttdat::read(&MemSource(&file), &e, None);
        assert!(got.is_ok_and(|g| g == file[64..164]), "{n} stored");
    }
}

// ---- the split end to end ----------------------------------------------------------------------------------------------------------

/// Yay0 or MIO0, every byte as it is
fn literal_yay(magic: &[u8], d: &[u8]) -> Vec<u8> {
    let flags = vec![0xffu8; d.len().div_ceil(32) * 4];
    let at = 16 + flags.len() as u32;
    let mut o = magic.to_vec();
    for v in [d.len() as u32, at, at] {
        o.extend(v.to_be_bytes());
    }
    o.extend(flags);
    o.extend(d);
    o
}

fn literal_lz(kind: u8, d: &[u8]) -> Vec<u8> {
    let mut o = ((d.len() as u32) << 8 | kind as u32).to_le_bytes().to_vec();
    for c in d.chunks(8) {
        o.push(0);
        o.extend(c);
    }
    o
}

/// copies of what came 256 bytes before where they can be (a raw Snappy file must save something), else literals
fn snappy(d: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    let mut n = d.len();
    while n >= 128 {
        o.push(n as u8 | 0x80);
        n >>= 7;
    }
    o.push(n as u8);
    let mut i = 0;
    while i < d.len() {
        if i >= 256 && i + 64 <= d.len() && d[i..i + 64] == d[i - 256..i - 192] {
            o.extend([63 << 2 | 2, 0, 1]);
            i += 64;
        } else {
            let n = (d.len() - i).min(32);
            o.push(((n - 1) << 2) as u8);
            o.extend(&d[i..i + n]);
            i += n;
        }
    }
    o
}

/// one meta-block that is not compressed, then the empty last one
fn literal_brotli(d: &[u8]) -> Vec<u8> {
    assert!((2..=1 << 16).contains(&d.len()));
    // WBITS 16 (a 0 bit), ISLAST 0, MNIBBLES 4 (00), MLEN - 1 in 16 bits, ISUNCOMPRESSED 1
    let bits = ((d.len() - 1) as u32) << 4 | 1 << 20;
    let mut o = bits.to_le_bytes()[..3].to_vec();
    o.extend(d);
    o.push(3);
    o
}

fn literal_prs(d: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    for c in d.chunks(8) {
        o.push(if c.len() == 8 {
            0xff
        } else {
            (1 << c.len()) - 1
        });
        o.extend(c);
    }
    // the end: bits 0 1, then a word of 0
    if d.len().is_multiple_of(8) {
        o.push(2);
    } else {
        let at = o.len() - d.len() % 8 - 1;
        assert!(d.len() % 8 <= 6);
        o[at] |= 2 << (d.len() % 8);
    }
    o.extend([0, 0]);
    o
}

fn xz_of(d: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    lzma_rs::xz_compress(&mut &d[..], &mut o).unwrap();
    o
}

/// `LZ2K` with its bytes stored
fn stored_lz2k(d: &[u8]) -> Vec<u8> {
    let mut o = b"LZ2K".to_vec();
    for _ in 0..2 {
        o.extend((d.len() as u32).to_le_bytes());
    }
    o.extend(d);
    o
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "ibuilder-shadersplit-codecs-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// the rows of the shader map of a game that has these files (`carve`: the fallback too)
fn rows(name: &str, files: &[(&str, Vec<u8>)], carve: bool) -> Vec<String> {
    let dir = temp(name);
    let (romfs, main, prof) = (dir.join("RomFS"), dir.join("main"), dir.join("profile"));
    std::fs::create_dir_all(romfs.join("Data")).unwrap();
    for (p, d) in files {
        std::fs::write(romfs.join("Data").join(p), d).unwrap();
    }
    let mut nso = b"NSO0".to_vec(); // no code
    nso.resize(0x100, 0);
    std::fs::write(&main, nso).unwrap();
    std::fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
    std::fs::write(
        prof.join("0100TESTTEST0000/game.tsv"),
        "title_id\t0100TESTTEST0000\nshader_groups\t/Data/=data\nshader_note\tsynthetic game\n",
    )
    .unwrap();
    let (pkg, tables) = (dir.join("pkg"), dir.join("tables"));
    let mut opts = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    opts.jobs = 2;
    opts.carve = if carve {
        Carve::On(CarveLimits::default())
    } else {
        Carve::Off
    };
    split(&opts, &Ruzstd, &NoGate, &|_| {}).unwrap();
    let t = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    t.lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with("package\t"))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_split_finds_the_shaders_behind_every_wrapper() {
    let padded = |seed| {
        let mut d = bnsh(seed);
        d.extend([0u8; 2048]);
        d
    };
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("a.yay", literal_yay(YAY0, &bnsh(1000))),
        ("b.mio", literal_yay(MIO0, &bnsh(1100))),
        ("c.lz", literal_lz(0x10, &bnsh(1200))),
        ("d.lz", literal_lz(0x11, &bnsh(1300))),
        ("e.xz", xz_of(&bnsh(1400))),
        ("f.bin", snappy(&padded(1500))),
        ("g.bin.br", literal_brotli(&bnsh(1600))),
        ("h.prs", literal_prs(&bnsh(1700))),
        ("i.lz2k", stored_lz2k(&bnsh(1800))),
        ("j.bin", literal_yay(YAY0, &xz_of(&bnsh(1900)))), // one in another
    ];
    let found = rows("files", &files, false);
    for (f, _) in &files {
        let n = found.iter().filter(|r| r.contains(f)).count();
        assert_eq!(n, 2, "{f}: {found:#?}");
    }
    assert_eq!(found.len(), 2 * files.len());
}

/// the five that have a magic are also found in the middle of a container no reader knows
#[test]
fn the_fallback_finds_signed_wrappers_in_an_unknown_container() {
    let wrap = |s: Vec<u8>| [b"QWRP\x01\0\x07\0".to_vec(), lcg(77, 123), s, lcg(78, 61)].concat();
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("a.q7z", wrap(literal_yay(YAY0, &bnsh(1000)))),
        ("b.q7z", wrap(literal_yay(MIO0, &bnsh(1100)))),
        ("c.q7z", wrap(xz_of(&bnsh(1200)))),
        ("d.q7z", wrap(stored_lz2k(&bnsh(1300)))),
    ];
    let found = rows("carve", &files, true);
    for (f, _) in &files {
        let n = found.iter().filter(|r| r.contains(f)).count();
        assert_eq!(n, 2, "{f}: {found:#?}");
    }
}
