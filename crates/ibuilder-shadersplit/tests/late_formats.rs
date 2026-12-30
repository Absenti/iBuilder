//! Three forms the split gave no shader for, without a word: Koei Tecmo's GDAT archives, sead's NVN1 primitive programs and the second NDSR pack of an NDVE file. Every file is made here.
//! And who is split again for them: the games that hold such a file, nobody else.

use crate::record::{Real, rows_of};
use ibuilder_pipeline::shaders::{SplitVerdict, split_verdict};
use ibuilder_shadersplit::{NoGate, Ruzstd, SplitOptions, split, split_version};
use std::collections::BTreeMap;
use std::path::Path;

const CTL_MAGIC: [u8; 4] = [0x34, 0x12, 0x76, 0x98];

fn put(d: &mut [u8], at: usize, v: u32) {
    d[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// an NVN1 control section and code area: `sph` is the SPH word that names the stage, `seed` makes the key
fn nvn1(sph: u32, seed: u8) -> (Vec<u8>, Vec<u8>) {
    let mut code = vec![0u8; 0xc0];
    code[..4].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
    put(&mut code, 0x30, sph);
    code[0x80..].fill(seed);
    let mut ctl = vec![0u8; 0x880];
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    put(&mut ctl, 0x20, 0x880);
    put(&mut ctl, 0x704, code.len() as u32);
    (ctl, code)
}

/// a whole GLSLC output of one stage
fn glslc((ctl, code): &(Vec<u8>, Vec<u8>)) -> Vec<u8> {
    let mut d = vec![0u8; 0x120];
    d[..4].copy_from_slice(&[0x91, 0x68, 0x86, 0x19]);
    put(&mut d, 0x4c, 1);
    let (at, nc, nk) = (d.len() as u32, ctl.len() as u32, code.len() as u32);
    for (o, v) in [
        (0x90, nc + nk),
        (0x94, at),
        (0xc0, 0),
        (0xc4, nc),
        (0xc8, nk),
        (0xcc, nc),
    ] {
        put(&mut d, o, v);
    }
    d.extend_from_slice(ctl);
    d.extend_from_slice(code);
    let n = d.len() as u32;
    put(&mut d, 0x44, n);
    d
}

/// a shader package of a GDAT archive: 128 bytes, then 'BILZ' and the big-endian lengths, then a zlib stream
fn package(tag: &[u8], body: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(body).unwrap();
    let z = e.finish().unwrap();
    let mut d = tag.to_vec();
    d.resize(128, 0);
    d.extend_from_slice(b"BILZ");
    for v in [body.len() as u32, z.len() as u32, 7] {
        d.extend_from_slice(&v.to_be_bytes());
    }
    d.extend(z);
    d
}

fn gdat(members: &[Vec<u8>]) -> Vec<u8> {
    let mut d = b"GDAT".to_vec();
    d.extend(words(&[members.len() as u32]));
    let mut at = 8 + 8 * members.len();
    for m in members {
        d.extend(words(&[at as u32, m.len() as u32]));
        at += m.len();
    }
    members.iter().for_each(|m| d.extend_from_slice(m));
    d
}

/// sead's four offsets (vertex control, pixel control, vertex code, pixel code) over NVN1 sections
fn sead(vs: &(Vec<u8>, Vec<u8>), ps: &(Vec<u8>, Vec<u8>)) -> Vec<u8> {
    let parts = [&vs.0, &ps.0, &vs.1, &ps.1];
    let mut d = vec![0u8; 0x10];
    for (i, p) in parts.iter().enumerate() {
        let at = d.len() as u32;
        put(&mut d, 4 * i, at);
        d.extend_from_slice(p);
    }
    d
}

/// an NVN2 compute control section, its own length at +0x30 and its code's at +0x44
fn nvn2_cs(own: usize, code: usize) -> Vec<u8> {
    let mut c = vec![0u8; own];
    c[..4].copy_from_slice(&CTL_MAGIC);
    c[4] = 0xc9;
    put(&mut c, 0x30, own as u32);
    put(&mut c, 0x44, code as u32);
    c[0x56] = 5;
    for (i, v) in [32, 1, 1].into_iter().enumerate() {
        put(&mut c, 0x58 + 4 * i, v); // the thread group
    }
    c
}

/// an NDSR pack of one compute shader
fn ndsr(name: &[u8]) -> Vec<u8> {
    let mut d = vec![0u8; 0x400];
    d[..4].copy_from_slice(b"NDSR");
    for (i, v) in [0x200, 0xe06, 0x300, 0x1007].into_iter().enumerate() {
        put(&mut d, 0x14 + 4 * i, v);
    }
    d[0x200..0x2e0].copy_from_slice(&nvn2_cs(0xe0, 0x100));
    d[0x300..0x300 + name.len()].copy_from_slice(name);
    d
}

/// an NDVE file: two packs (either may be empty), then one bare network
fn ndve(pack0: &[u8], pack1: &[u8]) -> Vec<u8> {
    let mut net = nvn2_cs(0x770, 0x100);
    net.extend_from_slice(b"net1");
    net.resize(0x770 + 0x100, 0);
    let mut d = b"NDVE".to_vec();
    d.extend(words(&[
        0x0ff0_0005,
        pack0.len() as u32,
        pack1.len() as u32,
        net.len() as u32,
        0,
    ]));
    d.extend_from_slice(pack0);
    d.extend_from_slice(pack1);
    d.extend(net);
    d
}

/// split a folder of these files: (the record's rows, the shader map's (stage, source) columns)
fn run(tag: &str, files: &[(&str, Vec<u8>)]) -> (BTreeMap<String, String>, Vec<(String, String)>) {
    let root = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder-shadersplit-late-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let (romfs, prof) = (root.join("RomFS"), root.join("profile"));
    for (rel, d) in files {
        let p = romfs.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, d).unwrap();
    }
    std::fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
    std::fs::write(
        prof.join("0100TESTTEST0000/game.tsv"),
        "title_id\t0100TESTTEST0000\nshader_groups\t/=data\nshader_note\tmade by the test\n",
    )
    .unwrap();
    let mut nso = vec![0u8; 0x100];
    nso[..4].copy_from_slice(b"NSO0");
    let main = root.join("main");
    std::fs::write(&main, nso).unwrap();
    let (pkg, tables, rec) = (root.join("pkg"), root.join("tables"), root.join("record"));
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    o.jobs = 2;
    o.record = Some(&rec);
    split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
    let rows = rows_of(&std::fs::read_to_string(&rec).unwrap());
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    let mut found: Vec<(String, String)> = map
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            Some((c.get(2)?.to_string(), c.get(4)?.to_string()))
        })
        .filter(|(stage, _)| stage != "stage") // the column names
        .collect();
    found.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));

    // what the version before this one wrote for the same game: no such family
    let mut before = rows.clone();
    let revs = rows["split-revs"]
        .split(' ')
        .filter(|w| !w.starts_with("gdat=") && !w.starts_with("generic-late="))
        .collect::<Vec<_>>()
        .join(" ");
    let uses = rows["split-uses"]
        .split(' ')
        .filter(|w| *w != "gdat" && *w != "generic-late")
        .collect::<Vec<_>>()
        .join(" ");
    before.insert("split-revs".into(), revs);
    before.insert("split-uses".into(), uses);
    let holds = files.iter().any(|(rel, _)| !rel.ends_with("plain.bin"));
    match split_verdict(
        Some(&Real),
        &before,
        &split_version(),
        &romfs,
        &[] as &[std::path::PathBuf],
        Some(Path::new(&tables.join("shader_map.tsv"))),
    ) {
        SplitVerdict::Stale(why) => assert!(holds && why.contains("generic-late"), "{tag}: {why}"),
        SplitVerdict::Kept(_) => assert!(!holds, "{tag} is not split again"),
        v => panic!("{tag}: {v:?}"),
    }
    let _ = std::fs::remove_dir_all(&root);
    (rows, found)
}

fn expect(found: &[(String, String)], want: &[(&str, &str)]) {
    let found: Vec<(&str, &str)> = found
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(found, want);
}

#[test]
fn a_gdat_archive_gives_its_compressed_shaders() {
    let (a, b, ps) = (nvn1(0x461, 1), nvn1(0x461, 2), nvn1(0x1462, 3));
    let bytes = |s: &(Vec<u8>, Vec<u8>)| [s.0.as_slice(), &s.1].concat();
    let d = gdat(&[
        glslc(&a),
        package(b"\0bsp", &bytes(&ps)),
        package(b"\0bsv", &[vec![0u8; 72], bytes(&b)].concat()),
        package(b"\0hsc", b"not a shader"),
    ]);
    let (rows, found) = run("gdat", &[("masterNX64/GxArchivedFile001.dat", d.clone())]);
    let at = |i: usize| u32::from_le_bytes(d[8 + 8 * i..12 + 8 * i].try_into().unwrap());
    let f = "/masterNX64/GxArchivedFile001.dat#GDAT@";
    let want = [
        ("vertex", format!("{f}{:#x}#GLSLC@0x0", at(0))),
        ("pixel", format!("{f}{:#x}#RAW@0x0", at(1))),
        ("vertex", format!("{f}{:#x}#RAW@0x48", at(2))),
    ];
    expect(&found, &want.each_ref().map(|(s, l)| (*s, l.as_str())));
    assert!(
        rows["split-uses"].split(' ').any(|u| u == "gdat"),
        "{rows:?}"
    );
}

#[test]
fn sead_nvn1_programs_are_read_small_or_big() {
    let small = sead(&nvn1(0x461, 4), &nvn1(0x1462, 5));
    // a file over 16 MiB is searched before it is read whole: this form has no magic for that search
    let mut big = sead(&nvn1(0x461, 6), &nvn1(0x1462, 7));
    big.resize(17 << 20, 0);
    let (_, found) = run(
        "sead",
        &[
            (
                "System/PrimitiveRenderer/primitive_drawer_nvn_shader.bin",
                small,
            ),
            ("System/big_nvn_shader.bin", big),
        ],
    );
    expect(
        &found,
        &[
            (
                "pixel",
                "/System/PrimitiveRenderer/primitive_drawer_nvn_shader.bin#SEADPRIM#var0",
            ),
            (
                "vertex",
                "/System/PrimitiveRenderer/primitive_drawer_nvn_shader.bin#SEADPRIM#var0",
            ),
            ("pixel", "/System/big_nvn_shader.bin#SEADPRIM#var0"),
            ("vertex", "/System/big_nvn_shader.bin#SEADPRIM#var0"),
        ],
    );
}

#[test]
fn both_ndsr_packs_of_an_ndve_file_are_read() {
    let d = ndve(&ndsr(b"cod1"), &ndsr(b"cod2"));
    let (_, found) = run("ndve", &[("UI/cmn/rouleau/vid.dat", d)]);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.iter().all(|(st, _)| st == "compute"));
}

/// Ocarina of Time's form (no first pack) was read right: that game is not split again, nor one with none of these files
#[test]
fn a_game_that_was_read_right_is_not_split_again() {
    let (rows, found) = run(
        "one-pack",
        &[("Movie/plain.bin", ndve(&[], &ndsr(b"cod2")))],
    );
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(!rows["split-uses"].contains("generic-late"), "{rows:?}");
}
