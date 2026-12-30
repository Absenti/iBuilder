//! SnowRunner for Switch 2 (nxnative a868b5c0): Saber's shader caches under their Switch 2 names, with NVN2 records. Saber's Switch games and the other ones with ZIP archives are asked once
//! and not split again.

use crate::common::shader;
use crate::made::{Member, nvn2, split_files, zip};
use ibuilder_shadersplit::ctl::St;
use std::io::Write;

type Program = (Vec<u8>, Vec<u8>);

/// a stage in a cache's block: four u64s, the control section, the code (`test_split_saber.py`'s `record`)
fn record((ctl, code): &Program) -> Vec<u8> {
    let mut d = Vec::new();
    for v in [0x20, ctl.len(), code.len(), 0x20 + ctl.len()] {
        d.extend((v as u64).to_le_bytes());
    }
    [&d[..], ctl, code].concat()
}

fn zlib(d: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(d).unwrap();
    z.finish().unwrap()
}

fn u32s(v: &[usize]) -> Vec<u8> {
    v.iter().flat_map(|v| (*v as u32).to_le_bytes()).collect()
}

fn indexed(block: &[u8]) -> Vec<u8> {
    let z = zlib(block);
    let head = u32s(&[1, 1, z.len(), 1, z.len(), 1, 0, block.len(), 0]);
    [head, z].concat()
}

fn combined(block: &[u8]) -> Vec<u8> {
    let z = zlib(block);
    [u32s(&[20230112, z.len(), block.len()]), z].concat()
}

/// a stored member, with the zeros Saber aligns the next one with
fn padded<'a>(name: &'a str, data: &'a [u8]) -> Member<'a> {
    Member {
        name,
        local: name,
        method: 0,
        packed: [data, &[0; 7]].concat(),
        data,
    }
}

/// a texture whose stream is not one: reading it leaves the archive's shaders out
fn texture() -> Vec<u8> {
    zip(&[Member {
        packed: vec![0xff; 64],
        method: 8,
        ..padded("albedo.pct", &[7; 64])
    }])
}

#[test]
fn snowrunner_for_switch_2_is_read_and_its_library_is_split_again() {
    let ui = indexed(&[record(&nvn2(1, St::Vs)), record(&nvn2(2, St::Cs))].concat());
    let all = combined(&[b"index".to_vec(), record(&nvn2(3, St::Ps))].concat());
    let shaders = zip(&[
        padded(r"[project]\prebuild\ounce64\common_ounce64_ui.sdc", &ui),
        padded(
            r"[project]\prebuild\shaders_cache_mr\shadercacheounce.sdc",
            &all,
        ),
        padded("notes.txt", b"notes"),
    ]);
    let m = split_files(
        "ounce",
        &[
            ("paks/shader.pak", shaders),
            ("paks/shared_textures.pak", texture()),
        ],
    );
    let stages: Vec<&str> = m.found.iter().map(|f| f.0.as_str()).collect();
    assert_eq!(stages, ["vertex", "compute", "pixel"], "{:?}", m.log);
    assert!(m.found.iter().all(|f| f.1.contains("ounce")
        && f.1.starts_with("/paks/shader.pak/")
        && f.1.contains(".sdc#SDC@")));
    // the textures were not read
    assert_eq!(m.stats.unreadable, 0, "{:?}", m.log);
    let why = m.split_again(&["zip-late-ounce"], "", Some(&[])).unwrap();
    assert!(why.contains("zip-late-ounce"), "{why}");
}

#[test]
fn a_switch_game_of_saber_s_and_another_zip_are_not_split_again() {
    let nx = indexed(&[record(&shader(1, St::Vs)), record(&shader(3, St::Ps))].concat());
    for (tag, files, n) in [
        (
            "nx64",
            vec![("paks/shader.pak", zip(&[padded("common_nx64_ui.sdc", &nx)]))],
            2,
        ),
        (
            "zip",
            vec![("a.zip", zip(&[padded("ounce64_ui.txt", b"x")]))],
            0,
        ),
        // a file with a ZIP's magic and no directory
        (
            "no-zip",
            vec![("a.zip", b"PK\x03\x04 ounce64_a.sdc".to_vec())],
            0,
        ),
    ] {
        let m = split_files(tag, &files);
        assert_eq!(m.found.len(), n, "{tag}: {:?}", m.log);
        assert_eq!(m.split_again(&["zip-late-ounce"], "", None), None, "{tag}");
    }
}
