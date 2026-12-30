//! The most one decode may produce (review r2, 4.1): a truthful decompression bomb (zlib ~1000:1, a zstd frame of RLE blocks 32,768:1) cost about twice its size in memory before there was a cap
//! (measured: 1.25 GiB out of a 1.3 MB zlib stream or a 41 KB zstd frame -> 2.1-2.2 GB RSS). The cap is `inflate::MAX_DECODED`, 1 GiB; the tests use `*_capped` with a small one, and assert that nothing
//! under the cap changes.

mod common;

use common::{nso, with_cx};
use ibuilder_shadersplit::archive::{
    SNOWDROP_ZLIB_MAX_RAW, lz4_frame_capped, nested_zstd, nested_zstd_capped, snowdrop_shaders,
    snowdrop_zlib_capped, unsized_frame, xnb_decompress,
};
use ibuilder_shadersplit::ctl;
use ibuilder_shadersplit::inflate::{self, MAX_DECODED, Wrap, cap_error};
use ibuilder_shadersplit::source::{MemSource, Source, find_from};
use ibuilder_shadersplit::unity_bundle::Bundle;
use ibuilder_shadersplit::zstd::{Ruzstd, Zstd};
use ibuilder_shadersplit::{Failure, NoGate, SplitOptions, split};
use std::io::Write;

fn red(e: Failure) -> String {
    match e {
        Failure::Red(m) => m,
        other => panic!("not a red(): {other:?}"),
    }
}

/// `mib` MiB of zeros as one zlib stream (~1000:1)
fn zlib_zeros(mib: usize) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(9));
    let z = vec![0u8; 1 << 20];
    for _ in 0..mib {
        e.write_all(&z).unwrap();
    }
    e.finish().unwrap()
}

/// `blocks` RLE blocks of 128 KiB of zeros in one zstd frame (4 bytes of input each)
fn zstd_rle(blocks: usize) -> Vec<u8> {
    let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x38]; // magic, no flags, a 128 KiB window
    for i in 0..blocks {
        let last = (i + 1 == blocks) as u32;
        f.extend_from_slice(&((0x20000u32 << 3) | (1 << 1) | last).to_le_bytes()[..3]);
        f.push(0);
    }
    f
}

#[test]
fn the_cap_is_one_gib_and_every_error_names_it() {
    assert_eq!(MAX_DECODED, 1 << 30);
    assert_eq!(SNOWDROP_ZLIB_MAX_RAW, MAX_DECODED);
    let e = cap_error(MAX_DECODED);
    assert!(e.contains("1073741824") && e.contains("1024 MiB"), "{e}");
}

#[test]
fn a_zlib_bomb_stops_at_the_cap_and_nothing_under_it_changes() {
    let c = zlib_zeros(4); // 4 MiB out of ~4 KB
    assert!(c.len() < 8192, "{}", c.len());
    let e = inflate::run_capped(&c, Wrap::Zlib, None, 1 << 20).unwrap_err();
    assert!(e.contains("1048576"), "{e}");
    assert!(
        inflate::run_capped(&c, Wrap::Zlib, None, (4 << 20) - 1).is_err(),
        "one byte under the real size"
    );
    let exact = inflate::run_capped(&c, Wrap::Zlib, None, 4 << 20).unwrap();
    assert!(
        exact.eof && exact.out.len() == 4 << 20,
        "a cap of exactly the real size lets it through"
    );
    // the same bytes, the same flags, as with no cap at all (the default is far above 4 MiB)
    let plain = inflate::run(&c, Wrap::Zlib, None).unwrap();
    assert_eq!(
        (plain.out == exact.out, plain.eof, plain.used),
        (true, exact.eof, exact.used)
    );
    // a truncated stream is still `Ok` with `eof == false` under the cap, as in Python
    let cut = inflate::run_capped(&c[..c.len() - 3], Wrap::Zlib, None, 8 << 20).unwrap();
    assert!(!cut.eof);
    // an explicit `max_out` under the cap still stops where it was asked to
    assert_eq!(
        inflate::run_capped(&c, Wrap::Zlib, Some(100), 200)
            .unwrap()
            .out
            .len(),
        100
    );
    // an explicit `max_out` above the cap cannot bypass the cap
    assert!(
        inflate::run_capped(&c, Wrap::Zlib, Some(100), 10)
            .unwrap_err()
            .contains("10 bytes")
    );
    // zlib_decompress goes through the same cap
    assert_eq!(inflate::zlib_decompress(&c).unwrap().len(), 4 << 20);
}

#[test]
fn a_zstd_bomb_stops_at_the_cap_and_nothing_under_it_changes() {
    let f = zstd_rle(16); // 2 MiB out of 64 bytes
    assert_eq!(f.len(), 6 + 16 * 4);
    let e = Ruzstd
        .decompress_capped(&f, None, None, 1 << 20)
        .unwrap_err();
    assert!(e.contains("1048576"), "{e}");
    assert!(
        Ruzstd
            .decompress_capped(&f, None, None, (2 << 20) - 1)
            .is_err(),
        "one byte under the real size"
    );
    let exact = Ruzstd.decompress_capped(&f, None, None, 2 << 20).unwrap();
    assert_eq!(exact.len(), 2 << 20);
    assert_eq!(
        Ruzstd.decompress(&f, None, None).unwrap(),
        exact,
        "under the real cap the trait method gives the same bytes"
    );
    // an explicit `max_length` is the caller's own limit (a peek of 20 bytes is not a cap violation)
    assert_eq!(
        Ruzstd
            .decompress_capped(&f, None, Some(20), 10)
            .unwrap()
            .len(),
        20
    );
}

#[test]
fn an_lz4_block_that_declares_more_than_the_cap_is_refused_with_the_cap_named() {
    // an XNB with the LZ4 flag whose declared decoded size is 4 GiB - 16: it used to be reserved as `vec![0; n]`
    let mut x = b"XNBw".to_vec();
    x.push(5); // version
    x.push(0x40); // flags: LZ4
    x.extend_from_slice(&(14u32).to_le_bytes()); // file size field
    x.extend_from_slice(&(0xFFFF_FFF0u32).to_le_bytes()); // decoded size
    let e = red(xnb_decompress(&x, "/x.xnb", false).unwrap_err());
    assert!(
        e.contains("1073741824") && e.contains("declares 4294967280"),
        "{e}"
    );
    // a sane size with a damaged body keeps the LZ4 text it always had
    let mut y = x.clone();
    y[10..14].copy_from_slice(&(64u32).to_le_bytes());
    y.extend_from_slice(&[0xF0, 0xFF, 0xFF]);
    let e = red(xnb_decompress(&y, "/x.xnb", false).unwrap_err());
    assert!(
        e.starts_with("LZ4BlockError:") && !e.contains("passes"),
        "{e}"
    );
}

// ---- snowdrop_zlib: the cap on one bare cache file ---------------------------------------------------------------------------------------------------------------------------------

/// A TRUTHFUL zlib bomb: `chunks` consecutive zlib streams of `chunk` zeros each, the first one starting with the 0xabcd00d4 head that announces exactly
/// `chunks * chunk` bytes. The streams after the first are one encoding, repeated: a 2 GiB bomb costs two encodings. Every stream must decode to exactly 64 KB
/// (the last one to the rest): a bigger one is refused at its first block.
fn snowdrop_bomb(chunks: usize, chunk: usize) -> Vec<u8> {
    let total = chunks * chunk;
    let n = (total - 20) as u32;
    let enc = |z: &[u8]| {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
        e.write_all(z).unwrap();
        e.finish().unwrap()
    };
    let mut head = vec![0u8; chunk];
    for (k, v) in [0xabcd00d4u32, 0x13c, 0, n, n].iter().enumerate() {
        head[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut d = b"BERG".to_vec();
    d.extend_from_slice(&22u32.to_le_bytes());
    d.extend_from_slice(&[0u8; 48]);
    d.extend_from_slice(&enc(&head));
    let rest = enc(&vec![0u8; chunk]);
    for _ in 1..chunks {
        d.extend_from_slice(&rest);
    }
    d
}

#[test]
fn a_snowdrop_bomb_is_refused_at_the_cap_not_decoded_to_the_end() {
    let d = snowdrop_bomb(128, 1 << 16); // 8 MiB announced and real, in 64 KB streams, ~12 KB of input
    assert!(d.len() < 70_000, "the input is small: {}", d.len());
    let e = red(snowdrop_zlib_capped(&d, "/bomb", 2 << 20).unwrap_err());
    assert!(
        e.contains("decodes past 2097152 bytes") && e.contains("its head announces 8388608"),
        "{e}"
    );
    // the cap is the file's whole decoded size: a cap of exactly that size lets it through (it is zeros: no shader in it)
    assert_eq!(snowdrop_zlib_capped(&d, "/bomb", 8 << 20).unwrap(), vec![]);
    assert!(snowdrop_zlib_capped(&d, "/bomb", (8 << 20) - 1).is_err());
    // a stream that decodes to more than its 64 KB block is refused at once (e74c3fa7), whatever the cap
    let big = snowdrop_bomb(8, 1 << 20);
    let e = red(snowdrop_zlib_capped(&big, "/bomb", 8 << 20).unwrap_err());
    assert!(
        e.contains("block @0x38 did not finish at 65536 raw bytes"),
        "{e}"
    );
}

#[test]
fn a_bomb_far_over_the_cap_is_refused_at_the_cap_and_holds_little_memory() {
    // 4,096 x 64 KB = 256 MiB announced and real against a 16 MiB cap: refused before the block that would pass it. Uncapped this decodes all 256 MiB (~500 MB RSS); capped, the peak is the
    // test's own plus 16 MiB
    let d = snowdrop_bomb(4096, 1 << 16); // 256 MiB in 64 KB streams
    assert!(d.len() < 600_000, "{}", d.len());
    let e = red(snowdrop_zlib_capped(&d, "/bomb", 16 << 20).unwrap_err());
    assert!(
        e.contains("decodes past 16777216 bytes")
            && e.contains(&format!("its head announces {}", 4096u64 * (1 << 16))),
        "{e}"
    );
    let peak = ibuilder_testkit::peak_rss_bytes();
    assert!(peak < 320 << 20, "peak RSS {} MiB", peak >> 20);
}

/// The real cap, through the public entry: it needs a real 1 GiB decode (~20 s and ~1 GiB RSS in a debug build), so it is `#[ignore]`d; the 2 GiB bomb is announced above the cap and the decode stops at it
#[test]
#[ignore = "decodes 1 GiB: about 20 s and 1 GiB of RAM in a debug build; run with -- --ignored"]
fn the_real_cap_bites_through_snowdrop_shaders() {
    let d = snowdrop_bomb(32768, 1 << 16); // 2 GiB announced and real, in 64 KB streams, ~4 MB of input
    assert!(d.len() < 6_000_000, "{}", d.len());
    let e = red(with_cx(|cx| snowdrop_shaders(cx, &d, "/bomb", true)).unwrap_err());
    assert!(e.contains(&format!("decodes past {SNOWDROP_ZLIB_MAX_RAW} bytes, the most one cache file may take (its head announces {})", 32768u64 * (1 << 16))), "{e}");
    // the decode stopped at the cap: the peak is ~the cap plus the turn in flight (measured ~1 GiB); the uncapped decode of this bomb peaks at ~2x its 2 GiB
    let peak = ibuilder_testkit::peak_rss_bytes();
    assert!(peak < 2 << 30, "peak RSS {} MiB", peak >> 20);
}

// ---- an LZ4 frame (`unsized_frame`): ~255:1, so 4 MB of input make 1 GiB -------------------------------------------------------------------------------------------------------

/// `mib` MiB of zeros as one LZ4 frame
fn lz4_zeros(mib: usize) -> Vec<u8> {
    let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
    let z = vec![0u8; 1 << 20];
    for _ in 0..mib {
        e.write_all(&z).unwrap();
    }
    e.finish().unwrap()
}

#[test]
fn an_lz4_frame_stops_at_the_cap_and_nothing_under_it_changes() {
    let f = lz4_zeros(8); // 8 MiB out of ~33 KB
    assert!(f.len() < 100_000, "{}", f.len());
    let e = lz4_frame_capped(&f, 2 << 20).map(|v| v.len()).unwrap_err(); // (`map`: a failure prints a length, not 8 MiB of zeros)
    assert!(e.contains("2097152"), "{e}");
    assert!(
        lz4_frame_capped(&f, (8 << 20) - 1).is_err(),
        "one byte under the real size"
    );
    let exact = lz4_frame_capped(&f, 8 << 20).unwrap();
    assert_eq!(
        exact.len(),
        8 << 20,
        "a cap of exactly the real size lets it through"
    );
    assert_eq!(
        lz4_frame_capped(&f, MAX_DECODED).unwrap(),
        exact,
        "under the real cap: the same bytes"
    );
    // a damaged frame keeps the text it always had
    let e = lz4_frame_capped(&f[..f.len() - 20], 8 << 20)
        .map(|v| v.len())
        .unwrap_err();
    assert!(!e.contains("passes"), "{e}");
}

#[test]
fn a_size_prefixed_lz4_frame_under_the_cap_is_decoded_as_before() {
    let want = b"shader bytes ".repeat(1000);
    let mut d = (want.len() as u32).to_le_bytes().to_vec();
    d.extend_from_slice(&{
        let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
        e.write_all(&want).unwrap();
        e.finish().unwrap()
    });
    assert_eq!(
        with_cx(|cx| unsized_frame(cx, &d, "/x.cmp").map(|c| c.into_owned())).unwrap(),
        want
    );
}

// ---- nested zstd members and Saber caches: a budget derived from the stored size is not a decoded size -------------------------------------------------------------------------------

/// `n` bytes no codec makes smaller
fn noise(n: usize) -> Vec<u8> {
    let mut s = 0x9e37_79b9_7f4a_7c15u64;
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        v.extend_from_slice(&s.to_le_bytes());
    }
    v.truncate(n);
    v
}

#[test]
fn a_zstd_member_over_4_mib_stored_is_decoded() {
    // what `scan` passes for a 5 MiB member: 256 times its stored bytes, 1.25 GiB, over the 1 GiB cap though the member decodes to 5 MiB
    let want = noise(5 << 20);
    let f = zstd::encode_all(&want[..], 1).unwrap();
    let limit = 256 * f.len() as i64;
    assert!(limit > MAX_DECODED as i64);
    let got = with_cx(|cx| nested_zstd(cx, &f, "/big", limit)).unwrap();
    assert!(got == want, "{} bytes", got.len());
}

#[test]
fn nested_zstd_still_stops_at_the_cap_and_at_its_budget() {
    let f = zstd_rle(16); // 2 MiB, no declared size
    let run = |d: &[u8], limit: i64, cap: usize| {
        with_cx(|cx| nested_zstd_capped(cx, d, "/m", limit, cap).map(|v| v.len()))
    };
    assert_eq!(run(&f, i64::MAX, 2 << 20).unwrap(), 2 << 20);
    assert!(red(run(&f, i64::MAX, (2 << 20) - 1).unwrap_err()).contains("2097151"));
    // the cap is over every frame of the member, not per frame
    let two = [f.clone(), f.clone()].concat();
    assert_eq!(run(&two, i64::MAX, 4 << 20).unwrap(), 4 << 20);
    assert!(red(run(&two, i64::MAX, 3 << 20).unwrap_err()).contains("3145728"));
    // a frame that declares more than the cap is refused before it is decoded
    let declared = zstd::bulk::compress(&vec![0u8; 2 << 20], 1).unwrap();
    assert!(red(run(&declared, i64::MAX, 1 << 20).unwrap_err()).contains("1048576"));
    // the archive's own budget keeps its own text
    assert!(red(run(&f, 1 << 20, MAX_DECODED).unwrap_err()).contains("times the file"));
}

// ---- a UnityFS bundle over the cap: read block by block (C2-C-2.5: Ori and the Blind Forest's data.unity3d) ------------------------------------------------------------------------

/// A whole GLSLC output of one pixel shader
fn glslc_output() -> Vec<u8> {
    let (mut ctl, mut code) = (vec![0u8; 0x850], vec![0u8; 0x100]);
    ctl[..4].copy_from_slice(&ctl::CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&0x850u32.to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&0x100u32.to_le_bytes());
    code[..4].copy_from_slice(&ctl::GFX_MAGIC);
    code[0x30..0x34].copy_from_slice(&(1u32 | (5 << 10)).to_le_bytes());
    let (hdr, body) = (0x120u32, 0x950u32);
    let mut d = vec![0u8; hdr as usize];
    d[..4].copy_from_slice(&ctl::GLSLC_MAGIC);
    for (at, v) in [
        (0x44, hdr + body),
        (0x4c, 1),
        (0x90, body),
        (0x94, hdr),
        (0x90 + 0x34, 0x850),
        (0x90 + 0x38, 0x100),
        (0x90 + 0x3c, 0x850),
    ] {
        d[at..at + 4].copy_from_slice(&u32::to_le_bytes(v));
    }
    [d, ctl, code].concat()
}

/// A stripped serialized file with one TextAsset, "effect", that holds `script`
fn serialized(script: &[u8]) -> Vec<u8> {
    let mut object = 6u32.to_le_bytes().to_vec();
    object.extend(b"effect\0\0");
    object.extend((script.len() as u32).to_le_bytes());
    object.extend(script);
    let mut meta = b"2017.4.1f1\0".to_vec();
    meta.extend(38u32.to_le_bytes());
    meta.push(0); // no type trees
    meta.extend(1u32.to_le_bytes());
    meta.extend(49u32.to_le_bytes());
    meta.extend([0, 0xff, 0xff]);
    meta.extend([9; 16]);
    meta.extend(1u32.to_le_bytes());
    meta.resize((20 + meta.len()).next_multiple_of(4) - 20, 0);
    meta.extend(1u64.to_le_bytes());
    for v in [0, object.len() as u32, 0] {
        meta.extend(v.to_le_bytes());
    }
    let mut d = Vec::new();
    for v in [
        meta.len() as u32,
        0x200 + object.len() as u32,
        17u32,
        0x200u32,
    ] {
        d.extend(v.to_be_bytes());
    }
    d.extend([0; 4]);
    d.extend(meta);
    d.resize(0x200, 0);
    [d, object].concat()
}

/// `data.unity3d`: `zeros` blocks of 128 KiB (the textures), then `file`
fn unity3d(zeros: usize, file: &[u8]) -> Vec<u8> {
    let zero = lz4_flex::block::compress(&vec![0u8; 131_072]);
    let last = lz4_flex::block::compress(file);
    let size = zeros as u64 * 131_072;
    let mut info = vec![0u8; 16];
    info.extend((zeros as u32 + 1).to_be_bytes());
    let block = |info: &mut Vec<u8>, raw: usize, stored: usize| {
        info.extend((raw as u32).to_be_bytes());
        info.extend((stored as u32).to_be_bytes());
        info.extend(3u16.to_be_bytes()); // LZ4HC, the same stream as LZ4
    };
    for _ in 0..zeros {
        block(&mut info, 131_072, zero.len());
    }
    block(&mut info, file.len(), last.len());
    info.extend(2u32.to_be_bytes());
    for (off, n, name) in [
        (0, size, "sharedassets0.assets.resS"),
        (size, file.len() as u64, "sharedassets0.assets"),
    ] {
        info.extend(off.to_be_bytes());
        info.extend(n.to_be_bytes());
        info.extend(0u32.to_be_bytes());
        info.extend(name.as_bytes());
        info.push(0);
    }
    let list = lz4_flex::block::compress(&info);
    let mut d = b"UnityFS\0\0\0\0\x065.x.x\x002017.4.1f1\0".to_vec();
    let end = d.len() + 20 + list.len() + zeros * zero.len() + last.len();
    d.extend((end as u64).to_be_bytes());
    for v in [list.len() as u32, info.len() as u32, 0x43] {
        d.extend(v.to_be_bytes());
    }
    d.extend(list);
    for _ in 0..zeros {
        d.extend(&zero);
    }
    d.extend(last);
    d
}

/// A Unity game split from its files: the shader labels, the split's log
fn split_unity(name: &str, data: &[u8]) -> (Vec<String>, String, String) {
    let dir = ibuilder_testkit::temp_dir().join(name);
    let (romfs, prof) = (dir.join("RomFS"), dir.join("profile"));
    std::fs::create_dir_all(romfs.join("Data")).unwrap();
    std::fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
    std::fs::write(prof.join("0100TESTTEST0000/game.tsv"), "name\tBig bundle\n").unwrap();
    std::fs::write(romfs.join("Data/data.unity3d"), data).unwrap();
    let main = dir.join("main");
    let mut text = vec![0x11u8; 0x2000];
    text.extend(b"\0AABB\0AnimationClip\0AnimationCurve\0\0");
    std::fs::write(&main, nso(&text)).unwrap();
    let (pkg, tables, record) = (dir.join("pkg"), dir.join("tables"), dir.join("record"));
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    o.record = Some(&record);
    let log = std::sync::Mutex::new(String::new());
    split(&o, &Ruzstd, &NoGate, &|l| {
        *log.lock().unwrap() += &format!("{l}\n");
    })
    .unwrap();
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap_or_default();
    let labels = map
        .lines()
        .filter(|l| l.contains("data.unity3d"))
        .map(|l| l.split('\t').skip(2).collect::<Vec<_>>().join(" "))
        .collect();
    let record = std::fs::read_to_string(&record).unwrap();
    let uses = record.lines().find(|l| l.starts_with("uses\t")).unwrap();
    (labels, uses.to_string(), log.into_inner().unwrap())
}

#[test]
fn a_unity_bundle_over_the_cap_gives_its_shaders_and_holds_little_memory() {
    let file = serialized(&glslc_output());
    // 64 MiB, then 1.25 GiB unpacked: the same shader at the same place of the same file
    let (small, uses, log) = split_unity("unity-small", &unity3d(512, &file));
    assert_eq!(small.len(), 1, "{log}");
    assert_eq!(uses, "uses\tgeneric unity");
    let data = unity3d(10_240, &file);
    let (big, uses, log) = split_unity("unity-big", &data);
    assert_eq!(big, small, "{log}");
    // the library of an older app has none of them: this family tells it from the other Unity games
    assert_eq!(uses, "uses\tgeneric unity unity-late");
    assert!(!log.contains("[RED]"), "{log}");
    // 1.25 GiB unpacked, all of it held before; a file is read from end to end here, nothing else of it
    let bundle_src = MemSource(&data);
    let bundle = Bundle::open(&bundle_src).unwrap();
    let (_, textures) = bundle.files().next().unwrap();
    assert_eq!(textures.len(), 10_240 * 131_072);
    let none = find_from(&textures, b"no such bytes", 0).unwrap();
    assert_eq!(none, None);
    let peak = ibuilder_testkit::peak_rss_bytes();
    assert!(peak < 320 << 20, "peak RSS {} MiB", peak >> 20);
}

/// Metroid Prime's packs and the VFS2 / Level-5 VFS3 archives are read by their tables: the files a game does not need from them are never in memory. Each file here is 600 MiB
/// (sparse on disk) with its one shader, or its tables, behind the part nobody asks for
#[test]
fn packs_and_archives_of_600_mib_are_read_by_ranges() {
    use std::io::{Seek, SeekFrom};
    const GAP: u64 = 600 << 20;
    fn le(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
    fn put(f: &mut std::fs::File, at: u64, d: &[u8]) {
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(d).unwrap();
    }
    let dir =
        ibuilder_testkit::temp_dir().join(format!("shadersplit-ranges-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (romfs, prof) = (dir.join("RomFS"), dir.join("profile"));
    std::fs::create_dir_all(&romfs).unwrap();
    std::fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
    std::fs::write(prof.join("0100TESTTEST0000/game.tsv"), "name\tPacks\n").unwrap();
    let file = |name: &str| std::fs::File::create(romfs.join(name)).unwrap();
    // three shaders that differ in one byte of their code, one in each file
    let shader = |k: u8| {
        let mut d = glslc_output();
        *d.last_mut().unwrap() = k;
        d
    };

    // Retro Studios: a 'PACK' form, its 'ADIR' of two 36-byte entries {type, GUID, u64 offset, u64 length}, a texture and a material form
    let chunk = |tag: &[u8], body: &[u8]| {
        let mut d = tag.to_vec();
        d.extend((body.len() as u64).to_le_bytes());
        d.extend(le(&[0, 1, 1]));
        d.extend_from_slice(body);
        d
    };
    let form = |kind: &[u8], size: u64| {
        let mut d = b"RFRM".to_vec();
        d.extend(size.to_le_bytes());
        d.extend(0u64.to_le_bytes());
        d.extend_from_slice(kind);
        d.extend(le(&[1, 1]));
        d
    };
    // one SNVN record: code length, control length, a byte, stream length, the zlib stream of the code areas then the control sections
    let retro = shader(1);
    let (ctl, code) = (&retro[0x120..0x970], &retro[0x970..]);
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(&[code, ctl].concat()).unwrap();
    let z = e.finish().unwrap();
    let mut record = vec![0u8; 16];
    record.extend(le(&[code.len() as u32, ctl.len() as u32]));
    record.push(0);
    record.extend(le(&[z.len() as u32]));
    record.extend(&z);
    record.extend([0u8; 16]);
    let snvn = chunk(b"SNVN", &record);
    let mtrl = [form(b"MTRL", snvn.len() as u64), snvn].concat();
    let table = 4 + 36 * 2;
    let first = 0x20 + 0x18 + table as u64;
    let mut adir = le(&[2]);
    for (kind, off, len) in [
        (b"TXTR", first, GAP),
        (b"MTRL", first + GAP, mtrl.len() as u64),
    ] {
        adir.extend_from_slice(kind);
        adir.extend([7u8; 16]);
        adir.extend(off.to_le_bytes());
        adir.extend(len.to_le_bytes());
    }
    let mut f = file("retro.pak");
    let head = [
        form(b"PACK", first + GAP + mtrl.len() as u64 - 0x20),
        chunk(b"ADIR", &adir),
    ]
    .concat();
    assert_eq!(head.len() as u64, first);
    put(&mut f, 0, &head);
    put(&mut f, first + GAP, &mtrl);

    // VFS2: no directory, two stored files (mode 0), no name table
    let (gap, cornfox) = (GAP as u32, shader(2));
    let mut head = b"VFS2".to_vec();
    head.extend(le(&[
        0,
        2,
        0,
        0,
        0,
        0,
        0,
        gap,
        1,
        1,
        0,
        0,
        gap,
        cornfox.len() as u32,
        0,
    ]));
    let mut f = file("cornfox.vfs");
    put(&mut f, 0, &head);
    put(&mut f, head.len() as u64 + GAP, &cornfox);

    // Level-5 VFS3: the file records {offset, stored, decoded, _, index, folder, method, dictionary}, the payload, then the chunk, dictionary and name tables
    let mut head = b"VFS3\x10\0\0\0\x01\0\0\0".to_vec();
    head.extend(le(&[1]));
    head.extend([0u8; 28]);
    head.extend(le(&[2]));
    let level5 = shader(3);
    let n = level5.len() as u64;
    for (i, (off, len)) in [(0u64, GAP), (GAP, n)].into_iter().enumerate() {
        for v in [off, len, len] {
            head.extend(v.to_le_bytes());
        }
        head.extend(le(&[0, i as u32, 0]));
        head.extend([3, 0, 0xff, 0xff]);
    }
    let payload = (head.len() as u64 + 24).next_multiple_of(16);
    let chunks = payload + GAP + n;
    let chunk_table = le(&[8, 0, 0]);
    let dicts = chunks + chunk_table.len() as u64;
    for v in [chunks, dicts, dicts + 8] {
        head.extend(v.to_le_bytes());
    }
    let mut tables = chunk_table;
    tables.extend(le(&[0, 0, 2]));
    for name in [&b"a.bin"[..], b"b.vfxo"] {
        tables.extend(le(&[name.len() as u32]));
        tables.extend_from_slice(name);
    }
    let mut f = file("level5.vfs");
    put(&mut f, 0, &head);
    put(&mut f, payload + GAP, &level5);
    put(&mut f, chunks, &tables);
    drop(f);

    let main = dir.join("main");
    std::fs::write(&main, nso(&[0x11; 0x100])).unwrap();
    let (pkg, tables) = (dir.join("pkg"), dir.join("tables"));
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    o.jobs = 1;
    let log = std::sync::Mutex::new(String::new());
    split(&o, &Ruzstd, &NoGate, &|l| {
        *log.lock().unwrap() += &format!("{l}\n");
    })
    .unwrap();
    let peak = ibuilder_testkit::peak_rss_bytes();
    let log = log.into_inner().unwrap();
    assert!(!log.contains("[RED]"), "{log}");
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    for source in [
        "/cornfox.vfs/#1#GLSLC@0x0",
        "/level5.vfs#1/b.vfxo#GLSLC@0x0",
        "/retro.pak/07070707070707070707070707070707#SNVN@",
    ] {
        assert!(map.contains(source), "{source}: {map}\n{log}");
    }
    assert!(log.contains("shaders: 3 (pixel 3)"), "{log}");
    assert!(peak < 320 << 20, "peak RSS {} MiB", peak >> 20);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A VFS3 whose chunk (then dictionary) lists reach the next table before every file had its own: said as a damaged table, never a subtraction below zero
#[test]
fn a_vfs3_table_that_ends_early_is_refused() {
    fn le(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
    // two files, no payload; the tables: {length, lists}, {dictionaries, length, them}, {names}
    let vfs3 = |chunks: &[u32], dicts: &[u32]| {
        let mut d = b"VFS3\x10\0\0\0\x01\0\0\0".to_vec();
        d.extend(le(&[1]));
        d.extend([0u8; 28]);
        d.extend(le(&[2]));
        for i in 0..2u32 {
            d.extend([0u8; 24]);
            d.extend(le(&[0, i, 0]));
            d.extend([3, 0, 0xff, 0xff]);
        }
        let at = (d.len() + 24).next_multiple_of(16);
        let (dicts_at, names_at) = (at + 4 * chunks.len(), at + 4 * (chunks.len() + dicts.len()));
        for v in [at, dicts_at, names_at] {
            d.extend((v as u64).to_le_bytes());
        }
        d.resize(at, 0);
        d.extend(le(chunks));
        d.extend(le(dicts));
        d.extend(le(&[2]));
        for name in [&b"a.vfxo"[..], b"b.vfxo"] {
            d.extend(le(&[name.len() as u32]));
            d.extend_from_slice(name);
        }
        d
    };
    let read = |d: Vec<u8>| {
        ibuilder_shadersplit::vfs3::shader_members(&MemSource(&d), "t.vfs", &Ruzstd).map_err(red)
    };
    // whole tables are walked to their end: the first file, of no bytes, is what is refused
    let whole = read(vfs3(&[8, 0, 0], &[1, 4, 0])).unwrap_err();
    assert!(whole.contains("shader asset"), "{whole}");
    let short_chunks = read(vfs3(&[4, 0], &[0, 0])).unwrap_err();
    assert!(short_chunks.contains("chunk list"), "{short_chunks}");
    let short_dicts = read(vfs3(&[8, 0, 0], &[2, 8, 4, 0])).unwrap_err();
    assert!(short_dicts.contains("dictionar"), "{short_dicts}");
}
