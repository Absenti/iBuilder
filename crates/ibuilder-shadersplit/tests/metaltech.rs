//! Super Mega Baseball 3's archives (nxnative b51de5c6): PhyreEngine clusters in raw deflate streams cut in `.mt` files, which a `.mt.index` lists (`test_split_metaltech.py`).

use crate::common::shader;
use crate::made::{Made, empty_main, nvn2, split_files, split_with};
use ibuilder_shadersplit::ctl::St;
use ibuilder_shadersplit::metaltech::{cluster_shaders, index_names};
use std::io::Write;

type Program = (Vec<u8>, Vec<u8>);

/// A cluster: an instance list for each (class, size of an object, programs). A list without programs holds a texture of this many bytes
fn cluster(lists: &[(&str, usize, Vec<Program>)]) -> Vec<u8> {
    let (mut names, mut classes, mut table, mut body) = (vec![], vec![], vec![], vec![]);
    let u32s =
        |v: &[usize]| -> Vec<u8> { v.iter().flat_map(|v| (*v as u32).to_le_bytes()).collect() };
    for (i, (name, size, programs)) in lists.iter().enumerate() {
        classes.extend(u32s(&[0, *size, names.len(), 0, 0, 0, 0, 0, 0]));
        names.extend(name.as_bytes());
        names.push(0);
        let (mut objects, mut data) = (vec![], vec![]);
        for (ctl, code) in programs {
            let mut o = vec![0u8; *size];
            o[..4].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
            o[5..9].copy_from_slice(&(code.len() as u32).to_le_bytes());
            objects.extend(o);
            for part in [ctl, code] {
                data.extend(part);
                data.resize(data.len().next_multiple_of(16), 0);
            }
        }
        let count = programs.len().max(1);
        if programs.is_empty() {
            data = vec![0x5a; *size];
        }
        let total = objects.len() + data.len();
        table.extend(u32s(&[i + 1, count, total, objects.len(), data.len()]));
        table.extend([0; 16]);
        body.extend(objects);
        body.extend(data);
    }
    let ns = [
        u32s(&[0x01020304, 0, 0, lists.len(), 0, names.len(), 0, 0]),
        classes,
        names,
    ]
    .concat();
    let mut head = b"RYHP".to_vec();
    head.extend(u32s(&[0x5c, ns.len(), 0x4e564e20, lists.len()]));
    head.resize(0x5c, 0);
    [head, ns, table, body].concat()
}

fn deflate(d: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(d).unwrap();
    z.finish().unwrap()
}

fn index(names: &[&str]) -> Vec<u8> {
    names
        .iter()
        .flat_map(|n| [&[n.len() as u8], n.as_bytes()].concat())
        .collect()
}

const VS: &str = "PShaderVertexProgram";
const PS: &str = "PShaderFragmentProgram";
const CS: &str = "PShaderComputeProgram";

/// a program whose control section has bytes after its length
fn padded(seed: u64, st: St) -> Program {
    let (mut ctl, code) = shader(seed, st);
    ctl.extend([0xaa; 0x44]);
    (ctl, code)
}

/// compute code of these clusters has no header
fn bare_cs(seed: u64) -> Program {
    let (mut ctl, _) = shader(seed, St::Cs);
    ctl[0x704..0x708].copy_from_slice(&64u32.to_le_bytes());
    (ctl, vec![3; 64])
}

fn game() -> Vec<(&'static str, Vec<u8>)> {
    let scene = [
        cluster(&[
            (VS, 0x27, vec![padded(1, St::Vs), padded(3, St::Vs)]),
            ("PTexture2D", 3 << 20, vec![]), // past what is held at once
            (PS, 0x22, vec![padded(5, St::Ps)]),
        ]),
        cluster(&[(CS, 0x2e, vec![bare_cs(7)])]),
    ]
    .concat();
    let z = deflate(&scene);
    let (a, b) = z.split_at(z.len() / 2);
    vec![
        (
            "bigfly/scene.mt.index",
            index(&["scene_0.mt", "scene_1.mt"]),
        ),
        ("bigfly/scene_0.mt", a.to_vec()),
        ("bigfly/scene_1.mt", b.to_vec()),
        (
            "bigfly/IMGUI.mt",
            cluster(&[(VS, 0x27, vec![shader(9, St::Vs)])]),
        ),
        (
            "bigfly/Root.mt",
            deflate(&cluster(&[(PS, 0x22, vec![shader(11, St::Ps)])])),
        ),
        ("bigfly/LoadingScreenGuard.mt", vec![]),
    ]
}

/// (stage, file), of each shader
fn stages(m: &Made) -> Vec<(&str, &str)> {
    m.found
        .iter()
        .map(|(st, l)| (st.as_str(), l.split_once("#PHYRE@0x").unwrap().0))
        .collect()
}

#[test]
fn super_mega_baseball_3_is_read_and_its_library_is_split_again() {
    let m = split_files("metaltech", &game());
    let scene = "/bigfly/scene.mt.index";
    let mut got = stages(&m);
    got.sort_by(|a, b| (a.1, a.0).cmp(&(b.1, b.0)));
    assert_eq!(
        got,
        [
            ("vertex", "/bigfly/IMGUI.mt"),
            ("pixel", "/bigfly/Root.mt"),
            ("compute", scene),
            ("pixel", scene),
            ("vertex", scene),
            ("vertex", scene),
        ],
        "{:?}",
        m.log
    );
    assert_eq!(m.stats.unreadable, 0, "{:?}", m.log);
    // no shader was found before: a marker, whose kinds are the streams' first bytes
    let why = m.split_again(&["metaltech"], ".index#0a736365 .mt#*", Some(&[]));
    assert!(why.unwrap().contains("reader metaltech"));
}

#[test]
fn a_game_without_mt_files_is_not_split_again() {
    let (ctl, code) = nvn2(1, St::Vs);
    let files = [
        ("a.phyre", [b"RYHP".to_vec(), ctl, code].concat()),
        ("b.index", index(&["a.mt"])),
        ("c.mtx", vec![1; 64]),
    ];
    let m = split_files("no-mt", &files);
    assert_eq!(m.split_again(&["metaltech"], ".mtx#* #*", None), None);
}

#[test]
fn an_index_lists_names_of_mt_files_and_nothing_else() {
    let two = index(&["chunk_0.mt", "chunk_1.mt"]);
    assert_eq!(index_names(&two).unwrap(), ["chunk_0.mt", "chunk_1.mt"]);
    for bad in [
        &b""[..],
        b"\0",
        b"\x10short.mt",
        &index(&["sub/chunk.mt"]),
        &index(&["bad\\chunk.mt"]),
        &index(&["not_mt.bin"]),
        &index(&["a.mt", "b"]),
        b"\x04\xff\xfe.m",
    ] {
        assert_eq!(index_names(bad), None, "{bad:?}");
    }
    for n in 0..two.len() {
        assert!(index_names(&two[..n]).is_none_or(|v| v == ["chunk_0.mt"]));
    }
}

#[test]
fn a_damaged_archive_is_left_out_with_its_reason() {
    let whole = cluster(&[(VS, 0x27, vec![shader(21, St::Vs), shader(23, St::Vs)])]);
    let ok = |d: &[u8]| cluster_shaders(d, "/a.mt").map(|v| v.len());
    assert_eq!(ok(&whole), Ok(2));
    let objects = whole.len() - 2 * (0x27 + 0x850 + 0x100);
    for (at, v, why) in [
        (objects + 5, 0x0100_0000u32, "exceed instance array"),
        (objects, 0x10, "exceed instance array"),
        (objects + 2 * 0x27, 7, ""), // no control magic: not a list of shaders
        (objects + 2 * 0x27 + 0x20, 0x2000, "exceeds blob"),
        (objects + 2 * 0x27 + 0x950, 7, "missing NVN control magic"),
        (0x5c + 32 + 4, 8, "stride 8 does not fit"),
        (0x5c + 32 + 4, 0x1000, "stride 4096 does not fit"),
        (
            objects - 36 + 8,
            0x0fff_ffff,
            "instances of 268435455 bytes",
        ),
    ] {
        let mut d = whole.clone();
        d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        match ok(&d) {
            Ok(n) => assert_eq!((n, why), (0, ""), "+{at:#x}"),
            Err(e) => assert!(!why.is_empty() && e.to_string().contains(why), "{e}"),
        }
    }
    // cut, or one byte of the header changed: an answer, whatever it is
    for n in (0..whole.len()).step_by(7) {
        let _ = ok(&whole[..n]);
    }
    for at in 0..objects {
        let mut d = whole.clone();
        d[at] ^= 0xff;
        let _ = ok(&d);
    }
    // the end of a stream cut off, a file that is no stream; the other archives are read
    let mut files = game();
    files[2].1.truncate(100);
    files.push(("bigfly/bad.mt", b"\xff\xff\xff\xffnot-deflate".to_vec()));
    let m = split_files("metaltech-bad", &files);
    assert_eq!((m.found.len(), m.stats.unreadable), (2, 2), "{:?}", m.log);
    for rel in ["scene.mt.index", "bad.mt"] {
        let why = format!("/bigfly/{rel}: raw deflate failed: Error -");
        assert!(m.log.iter().any(|l| l.contains(&why)), "{why} {:?}", m.log);
    }
}

#[test]
fn a_texture_that_runs_past_the_end_hides_no_cluster() {
    let with = |rest: &[u8]| {
        let mut d = cluster(&[
            (VS, 0x27, vec![shader(31, St::Vs)]),
            ("PTexture2D", 64, vec![]),
        ]);
        let total = d.len() - 64 - 0x27 - 0x950 - 36 + 8;
        d[total..total + 4].copy_from_slice(&0x7000_0000u32.to_le_bytes());
        d.extend(rest);
        cluster_shaders(&d[..], "/a.mt").map(|v| v.len())
    };
    assert_eq!(with(&[]), Ok(1));
    let why = with(&cluster(&[(PS, 0x22, vec![shader(33, St::Ps)])]));
    assert!(why.unwrap_err().to_string().contains("over other clusters"));
}

#[test]
fn a_missing_part_ends_the_split_with_its_name() {
    let mut files = game();
    files.remove(2);
    let e = split_with("metaltech-missing", &files, &empty_main(), None).err();
    let why = "bigfly/scene.mt.index: index lists missing chunk scene_1.mt";
    assert_eq!(e.as_deref(), Some(why));
}
