//! Darksiders Warmastered Edition (nxnative 99250a1a): the archive its `main` holds its engine's shaders in. The archives themselves, against upstream's reader: tools/gen_eight.py.

use crate::common::{bnsh, nso};
use crate::made::{Made, split_with};

/// a `KPKl` or `bKPK` archive of these entries, each in blocks of literals (`test_split_keen_pak.py`'s `make_kpk`) but the last, which is stored
fn kpk(big: bool, entries: &[&[u8]]) -> Vec<u8> {
    let u = |v: usize| {
        let v = v as u32;
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let mut d = vec![0u8; 0x20];
    let mut places = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        d.resize(d.len().next_multiple_of(16), 0);
        places.push(d.len() / 16);
        d.extend(u(e.len()));
        if i + 1 == entries.len() {
            d.extend(u(0));
            d.extend(*e);
            continue;
        }
        let blocks: Vec<Vec<u8>> = e.chunks(BLOCK).map(literals).collect();
        d.extend(u(blocks.len()));
        blocks.iter().for_each(|b| d.extend(u(b.len())));
        blocks.iter().for_each(|b| d.extend(b));
    }
    let at = d.len();
    d.extend(u(places.len()));
    for p in places {
        d.extend([0; 4]);
        d.extend(u(p));
    }
    d[..4].copy_from_slice(if big { b"bKPK" } else { b"KPKl" });
    d[8..12].copy_from_slice(&u(16));
    d[12..16].copy_from_slice(&u(BLOCK));
    let at_at = if big { 20 } else { 16 };
    d[at_at..at_at + 4].copy_from_slice(&u(at));
    d
}

const BLOCK: usize = 0x400;

/// an aPLib stream of literals (a bit 0 and the byte), and its end (1, 1, 0 and a zero)
fn literals(d: &[u8]) -> Vec<u8> {
    let (mut z, mut n, mut tag) = (vec![d[0]], 0, 0);
    let copied = d[1..].iter().map(|b| (0, Some(*b)));
    for (bit, byte) in copied.chain([(1, None), (1, None), (0, Some(0))]) {
        if n % 8 == 0 {
            tag = z.len();
            z.push(0);
        }
        z[tag] |= bit << (7 - n % 8);
        n += 1;
        z.extend(byte);
    }
    z
}

fn split(tag: &str, files: &[(&str, Vec<u8>)], in_main: &[u8]) -> Result<Made, String> {
    split_with(tag, files, &nso(in_main), None)
}

#[test]
fn darksiders_shaders_in_main_are_read_and_its_library_is_split_again() {
    let (a, b) = (bnsh(1), bnsh(11));
    // the letters alone are in the code too
    let main = [
        &b"\0PAKl\0KPKl\0bKPK\0"[..],
        &[0; 80],
        &kpk(false, &[&a, &b, b"names"]),
        &[0; 32],
    ]
    .concat();
    let cache = bnsh(21);
    let files = [
        ("darksiders.shadercache", cache),
        ("media/level.oppc", b"OBPK....".to_vec()),
    ];
    let m = split("keen", &files, &main).unwrap();
    let from = |s: &str| m.found.iter().filter(|f| f.1.contains(s)).count();
    assert_eq!(m.found.len(), 6, "{:?} {:?}", m.found, m.log);
    assert_eq!(
        (from("main#KPK@0x60#0#BNSH@"), from("main#KPK@0x60#1#BNSH@")),
        (2, 2),
        "{:?}",
        m.found
    );
    // the library before had the cache's shaders only
    let kinds = ".oppc#4f42504b .shadercache#424e5348";
    let why = m.split_again(
        &["keen-pak"],
        kinds,
        Some(&["/darksiders.shadercache#BNSH@0x0#var0"]),
    );
    assert!(why.unwrap().contains("reader keen-pak"));
}

#[test]
fn an_archive_may_be_a_file_and_other_games_are_not_split_again() {
    let files = [("media/ui.pak", kpk(true, &[&bnsh(31), b"names"]))];
    let m = split("keen-file", &files, &[0; 64]).unwrap();
    assert_eq!(m.found.len(), 2, "{:?}", m.log);
    assert!(
        m.found
            .iter()
            .all(|f| f.1.starts_with("/media/ui.pak#KPK@0x0#0#BNSH@"))
    );

    let m = split(
        "no-keen",
        &[("a.pak", vec![1; 64]), ("b.bnsh", bnsh(41))],
        b"KPKl",
    )
    .unwrap();
    assert_eq!(m.found.len(), 2, "{:?}", m.log);
    assert_eq!(m.split_again(&["keen-pak"], ".pak#* #* .bin#*", None), None);
}

#[test]
fn a_damaged_archive_is_an_error_or_no_archive() {
    let whole = kpk(false, &[&bnsh(51), b"names"]);
    let read = |d: Vec<u8>| {
        let m = split("keen-bad", &[("a.bin", d)], &[0; 64]).unwrap();
        (m.found.len(), m.stats.unreadable, m.log.join("\n"))
    };
    let blocks = u32::from_le_bytes(whole[0x24..0x28].try_into().unwrap());
    for (at, v, why) in [
        (0x20, 0x7000_0000u32, "the most one member may take"),
        (0x20, 0x0100_0000, "invalid KPK block table"),
        (0x24, blocks - 1, "invalid KPK block table"),
        (0x24, 0x1000_0000, "invalid KPK block table"),
        (0x28, 0xffff_0000, "KPK block payloads exceed directory"),
        (0x28, 5, "aPLib"),
        (0x20, 0x100, "exceeds expected size"),
        (0x24, 0, ""), // a stored entry: the length is right, its data is no BNSH file
    ] {
        let mut d = whole.clone();
        d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let (found, unreadable, log) = read(d);
        assert_eq!(
            (found, unreadable),
            (0, usize::from(!why.is_empty())),
            "+{at:#x}: {log}"
        );
        assert!(log.contains(why), "+{at:#x}: {log}");
    }
    // a header or a directory that is none, a cut file
    for at in [4, 8, 9, 12, 13, 17, 18, 23] {
        let mut d = whole.clone();
        d[at] ^= 0x81;
        read(d);
    }
    for n in (0..whole.len()).step_by(401) {
        assert_eq!(read(whole[..n].to_vec()).0, 0, "{n} bytes");
    }
}
