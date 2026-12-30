//! RichMan 10's bundles (nxnative 94a35a61): whole UnityFS files under an XOR mask of 4 bytes. The other Unity games are asked once and not split again.

use crate::common::{glslc, nso};
use crate::made::{Made, sources, split_with};
use ibuilder_shadersplit::ctl::St;

/// a serialized file (format 17, no type tree) of one TextAsset (`test_unity_text_glslc.py`'s `serialized_file`)
fn serialized(name: &str, script: &[u8]) -> Vec<u8> {
    let text = |b: &[u8]| {
        let mut d = (b.len() as u32).to_le_bytes().to_vec();
        d.extend(b);
        d.resize(d.len().next_multiple_of(4), 0);
        d
    };
    let object = [text(name.as_bytes()), text(script)].concat();
    let mut meta = b"2021.3.0\0\0\0\0\0\0\x01\0\0\0".to_vec(); // the version, the platform, no type tree, one type
    meta.extend(49u32.to_le_bytes()); // TextAsset
    meta.extend([0; 1 + 2 + 16]);
    meta.extend(1u32.to_le_bytes()); // one object
    meta.resize(meta.len().next_multiple_of(4), 0);
    meta.extend(1u64.to_le_bytes());
    for v in [0, object.len() as u32, 0] {
        meta.extend(v.to_le_bytes());
    }
    let at = 20 + meta.len();
    let mut d = Vec::new();
    for v in [meta.len(), at + object.len(), 17, at] {
        d.extend((v as u32).to_be_bytes());
    }
    d.extend([0; 4]);
    d.extend(meta);
    d.extend(object);
    d
}

/// a UnityFS bundle of one stored file, its block list at the end (`unity_bundle`)
fn bundle(file: &[u8]) -> Vec<u8> {
    let n = file.len() as u32;
    let mut info = vec![0; 16];
    for v in [1, n, n] {
        info.extend(v.to_be_bytes());
    }
    info.extend([0, 0]);
    info.extend(1u32.to_be_bytes());
    info.extend(0u64.to_be_bytes());
    info.extend(u64::from(n).to_be_bytes());
    info.extend([0; 4]);
    info.extend(b"resources.assets\0");
    let mut d = b"UnityFS\0\0\0\0\x065.x.x\x002021.2.17f1\0".to_vec();
    let size = d.len() + 20 + info.len() + file.len();
    d.extend((size as u64).to_be_bytes());
    for v in [info.len() as u32, info.len() as u32, 0x80] {
        d.extend(v.to_be_bytes());
    }
    d.extend(file);
    d.extend(info);
    d
}

/// the split of these files with the `main` of a Unity game: the table of its common names
fn split_unity(tag: &str, files: &[(&str, Vec<u8>)]) -> Made {
    let main = nso(b"\0\0\0\0AABB\0AnimationClip\0AnimationCurve\0\0");
    split_with(tag, files, &main, None).unwrap()
}

fn mask(d: &[u8], key: [u8; 4]) -> Vec<u8> {
    d.iter().enumerate().map(|(i, b)| b ^ key[i & 3]).collect()
}

#[test]
fn richman_10_s_bundles_are_read_and_its_library_is_split_again() {
    let (a, b) = (glslc(1, St::Vs), glslc(3, St::Ps));
    let plain = serialized("level", &glslc(5, St::Vs));
    let m = split_unity(
        "unity-xor",
        &[
            (
                "Data/StreamingAssets/board.bytes",
                mask(&bundle(&serialized("shadow", &a)), [1, 0, 0, 0]),
            ),
            (
                "Data/StreamingAssets/dice.bytes",
                mask(&bundle(&serialized("dice", &b)), [0x12, 0x34, 0x56, 0x78]),
            ),
            ("Data/sharedassets0.assets", plain),
        ],
    );
    let dir = "/Data/StreamingAssets";
    let want = [
        (
            "vertex",
            format!("{dir}/board.bytes:resources.assets#shadow#GLSLC@0x0"),
        ),
        (
            "pixel",
            format!("{dir}/dice.bytes:resources.assets#dice#GLSLC@0x0"),
        ),
        (
            "vertex",
            "/Data/sharedassets0.assets#level#GLSLC@0x0".to_string(),
        ),
    ];
    let want: Vec<(&str, &str)> = want.iter().map(|(a, b)| (*a, b.as_str())).collect();
    assert_eq!(m.found, sources(&want), "{:?}", m.log);
    // the bundles were files no reader knew
    let kinds = ".bytes#49 .bytes#546e6974";
    let why = m.split_again(&["unity-late-xor"], kinds, None).unwrap();
    assert!(why.contains("unity-late-xor"), "{why}");
}

#[test]
fn another_unity_game_is_asked_once_and_not_split_again() {
    let whole = bundle(&serialized("a", &glslc(7, St::Vs)));
    let cut = mask(&whole[..whole.len() - 1], [1, 0, 0, 0]);
    let m = split_unity(
        "unity-plain",
        &[
            ("Data/a.bundle", whole),
            ("Data/level0", serialized("b", &glslc(9, St::Ps))),
            ("Data/cut.bytes", cut),
        ],
    );
    assert_eq!((m.found.len(), m.stats.unreadable), (2, 0), "{:?}", m.log);
    assert_eq!(m.split_again(&["unity-late-xor"], ".bin#*", None), None);
}
