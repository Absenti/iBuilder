//! Street Fighter 6's shader definitions (nxnative 76392a5e): RE Engine SDF files whose layout no version before could read, in a PAK made here. The other RE Engine games are not split again.

use crate::made::{nvn2, sources, split_files};
use ibuilder_shadersplit::ctl::St;

type Program = (Vec<u8>, Vec<u8>);

/// An SDF file: `entries` of `size` bytes from +0x10, each with stages (slot, program), stage records with a header of 0x58 bytes (`test_kpka.py`'s `sdf`)
fn sdf(size: usize, entries: &[Vec<(usize, Program)>]) -> Vec<u8> {
    let mut d = b"SDF\0\x01\0".to_vec();
    d.extend((entries.len() as u16).to_le_bytes());
    d.resize(0x10 + size * entries.len(), 0);
    for (i, stages) in entries.iter().enumerate() {
        for (slot, (ctl, code)) in stages {
            let (at, off) = (0x10 + size * i + 0x10 + 8 * slot, d.len() as u64);
            d[at..at + 8].copy_from_slice(&off.to_le_bytes());
            d.extend([0u8; 8]);
            d.extend((ctl.len() as u32).to_le_bytes());
            d.extend((code.len() as u32).to_le_bytes());
            d.extend([0u8; 0x48]);
            d.extend(ctl);
            d.extend(code);
        }
    }
    d
}

/// a PAK (version 4) of these files, by path hash, each stored
fn pak(files: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let mut d = b"KPKA\x04\0\0\0".to_vec();
    d.extend((files.len() as u32).to_le_bytes());
    d.extend([0u8; 4]);
    let mut at = 16 + 0x30 * files.len() as u64;
    for (hash, f) in files {
        let n = f.len() as u64;
        for v in [*hash, at, n, n, 0, 0] {
            d.extend(v.to_le_bytes());
        }
        at += n;
    }
    files.iter().for_each(|(_, f)| d.extend(f));
    d
}

fn programs(first: u8) -> Vec<(usize, Program)> {
    vec![(0, nvn2(first, St::Vs)), (4, nvn2(first + 1, St::Ps))]
}

#[test]
fn street_fighter_6_is_read_and_its_library_alone_is_split_again() {
    let entries = [programs(1), vec![(5, nvn2(3, St::Cs))], programs(4)];
    let film = vec![7u8; 0x400];
    let m = split_files(
        "sf6",
        &[(
            "re_chunk_000.pak",
            pak(&[(0x11, sdf(0x108, &entries)), (0x22, film)]),
        )],
    );
    let f = "/re_chunk_000.pak#0000000000000011#SDF#var";
    let want = [
        ("pixel", format!("{f}0")),
        ("vertex", format!("{f}0")),
        ("compute", format!("{f}1")),
        ("pixel", format!("{f}2")),
        ("vertex", format!("{f}2")),
    ];
    let want: Vec<(&str, &str)> = want.iter().map(|(a, b)| (*a, b.as_str())).collect();
    assert_eq!(m.found, sources(&want), "{:?}", m.log);
    assert_eq!(m.stats.unreadable, 0, "{:?}", m.log);

    // the library an earlier version made: nothing from the PAK, or at most the files of one entry
    for map in [&[][..], &["main#RAW@0x0", &format!("{f}0")][..]] {
        let why = m.split_again(&["kpka-late"], "", Some(map)).unwrap();
        assert!(why.contains("kpka-late"), "{why}");
    }
}

#[test]
fn an_re_engine_game_that_was_read_is_not_split_again() {
    // Kunitsu-Gami's layout: entries of 0x110 bytes
    let entries = [programs(1), programs(3)];
    let m = split_files(
        "kunitsu",
        &[("re_chunk_000.pak", pak(&[(0x11, sdf(0x110, &entries))]))],
    );
    assert_eq!(m.found.len(), 4, "{:?}", m.log);
    assert_eq!(m.split_again(&["kpka-late"], "", None), None);
    // nor a game without a PAK
    let m = split_files("no-pak", &[("a.bin", vec![1u8; 64])]);
    assert_eq!(m.split_again(&["kpka-late"], "", None), None);
}
