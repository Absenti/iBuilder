//! Kingdom Come: Deliverance's paks (nxnative 734849b4): ZIP archives whose members are Oodle streams (method 15), with a member named in another case in its own header.

use crate::common::{glslc, nso};
use crate::made::{Made, Member, sources, split_with, zip};
use ibuilder_shadersplit::BuiltinOodle;
use ibuilder_shadersplit::OodleDecoder;
use ibuilder_shadersplit::ctl::St;

/// an Oodle stream of one stored block
fn oodle(d: &[u8]) -> Vec<u8> {
    [&[0xcc, 0x06], d].concat()
}

fn member<'a>(name: &'a str, local: &'a str, data: &'a [u8]) -> Member<'a> {
    Member {
        name,
        local,
        method: 15,
        packed: oodle(data),
        data,
    }
}

fn split(pak: Vec<u8>, decoder: Option<&dyn OodleDecoder>) -> Result<Made, String> {
    let files = [("Engine/shadercache.pak", pak)];
    split_with("oodle-zip", &files, &nso(&[0; 64]), decoder)
}

#[test]
fn kingdom_come_s_paks_are_read() {
    let (vs, ps) = (glslc(1, St::Vs), glslc(3, St::Ps));
    let mut texture = member("textures/sky.dds.1", "textures\\sky.dds.1", b"texture");
    texture.packed = b"no stream".to_vec();
    let pak = zip(&[
        member("Shaders/a.bin", "Shaders\\a.bin", &vs),
        member("Objects/A/b.cgf", "objects\\a\\B.cgf", &ps),
        Member {
            packed: vec![],
            ..member("config/empty.cfg", "config\\empty.cfg", b"")
        },
        texture, // never decoded
    ]);
    let builtin = BuiltinOodle::new();
    let m = split(pak.clone(), Some(&builtin)).unwrap();
    let f = "/Engine/shadercache.pak";
    let want = [
        ("pixel", format!("{f}/Objects/A/b.cgf#GLSLC@0x0")),
        ("vertex", format!("{f}/Shaders/a.bin#GLSLC@0x0")),
    ];
    let want: Vec<(&str, &str)> = want.iter().map(|(a, b)| (*a, b.as_str())).collect();
    assert_eq!(m.found, sources(&want), "{:?}", m.log);
    assert_eq!(
        (m.stats.unreadable, builtin.misses()),
        (0, 0),
        "{:?}",
        m.log
    );
    // the game's record knows of them, for the next revision
    assert!(m.rows["split-uses"].split(' ').any(|u| u == "zip-oodle"));
    // without a decoder the split ends, and says what it needs (`is_oodle_error`)
    let why = split(pak, None).err().unwrap();
    assert!(
        why.starts_with("unsupported container: Oodle (zip member Shaders/a.bin"),
        "{why}"
    );
}

#[test]
fn a_member_that_cannot_be_decoded_leaves_its_archive_s_shaders_out() {
    let vs = glslc(5, St::Vs);
    let bad = |change: &dyn Fn(&mut Member<'_>)| {
        let mut m = member("Shaders/a.bin", "Shaders\\a.bin", &vs);
        change(&mut m);
        let builtin = BuiltinOodle::new();
        let made = split(zip(&[m]), Some(&builtin)).unwrap();
        assert_eq!((made.found.len(), made.stats.unreadable), (0, 1));
        made.log.join("\n")
    };
    // no Oodle stream, a stream cut short, another member's name, a stream that is not what the directory's sum says
    let why = bad(&|m| m.packed = vec![0x55; 200]);
    assert!(why.contains("Shaders/a.bin Oodle: "), "{why}");
    let why = bad(&|m| m.packed.truncate(100));
    assert!(why.contains("Shaders/a.bin Oodle: "), "{why}");
    let why = bad(&|m| m.local = "Shaders\\c.bin");
    assert!(why.contains("differ"), "{why}");
    let why = bad(&|m| m.packed[40] ^= 1);
    assert!(why.contains("Bad CRC-32"), "{why}");
}
