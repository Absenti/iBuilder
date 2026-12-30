//! Owlboy's effects (nxnative 98ef88f5): MonoGame XNB files behind their length and a zlib stream (`.xnz`). A game without such files is not split again, Tribute Games' `.zxnb` ones included.

use crate::common::shader;
use crate::made::{sources, split_files};
use ibuilder_shadersplit::ctl::St;
use std::io::Write;

/// an MGFX version 8 effect of one pixel shader (`test_shader_readers.py`'s `mgfx_v8_effect`), in an XNB file of these type readers
fn xnb(readers: &[&str], seed: u64) -> Vec<u8> {
    let (ctl, code) = shader(seed, St::Ps);
    let mut bc = (ctl.len() as u32).to_le_bytes().to_vec();
    bc.extend(&ctl);
    bc.extend((code.len() as u32).to_le_bytes());
    bc.extend(&code);
    let mut fx = b"MGFX\x08\x01\x78\x56\x34\x12\0\x01\0".to_vec(); // no constant buffer, one shader (a pixel one)
    fx.extend((bc.len() as u32).to_le_bytes());
    fx.extend(bc);
    fx.extend([0; 3]); // no sampler, constant buffer, attribute
    fx.extend(b"\0\x01\x04Main\0\x01\x02P0\0\xff\0\0\0\0"); // no parameter, one technique of one pass
    let mut d = vec![readers.len() as u8];
    for r in readers {
        d.push(r.len() as u8);
        d.extend(r.as_bytes());
        d.extend([0; 4]);
    }
    d.extend([0, 1]);
    d.extend((fx.len() as u32).to_le_bytes());
    d.extend(fx);
    let mut x = b"XNBS\x05\x01".to_vec();
    x.extend((d.len() as u32 + 10).to_le_bytes());
    x.extend(d);
    x
}

fn zlib(d: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(d).unwrap();
    z.finish().unwrap()
}

fn xnz(d: &[u8], says: usize) -> Vec<u8> {
    [&(says as u32).to_le_bytes()[..], &zlib(d)].concat()
}

const EFFECT: &str = "Microsoft.Xna.Framework.Content.EffectReader";
const TEXTURE: &str = "Microsoft.Xna.Framework.Content.Texture2DReader";

#[test]
fn owlboy_s_effects_are_read_and_its_library_is_split_again() {
    let (a, b) = (xnb(&[EFFECT], 11), xnb(&[TEXTURE, EFFECT], 13));
    let texture = [xnb(&[TEXTURE], 15), vec![0; 1 << 20]].concat();
    let m = split_files(
        "xnz",
        &[
            ("Content/Effects/Water.xnz", xnz(&a, a.len())),
            ("Content/Effects/Light.XNZ", xnz(&b, b.len())),
            ("Content/Textures/Sky.xnz", xnz(&texture, texture.len())),
            ("Content/other.xnz", vec![9; 64]),
        ],
    );
    let want = [
        ("pixel", "/Content/Effects/Light.XNZ#MGFX@0x76#0"),
        ("pixel", "/Content/Effects/Water.xnz#MGFX@0x42#0"),
    ];
    assert_eq!(m.found, sources(&want), "{:?}", m.log);
    assert_eq!(m.stats.unreadable, 0, "{:?}", m.log);
    // the first four bytes are each file's length: the version before kept a few kinds, or none past eight
    for kinds in [".ogg#4f676753 .xnz#a0080000", ".xnz#*"] {
        let why = m.split_again(&["xnz"], kinds, None).unwrap();
        assert!(why.contains("reader xnz"), "{why}");
    }
}

#[test]
fn a_damaged_xnz_effect_is_left_out_with_its_reason() {
    let d = xnb(&[EFFECT], 17);
    let whole = xnz(&d, d.len());
    let bomb = [xnb(&[EFFECT], 19), vec![0; 4 << 20]].concat();
    for (file, why) in [
        (
            whole[..whole.len() - 8].to_vec(),
            "truncated DEFLATE stream",
        ),
        (xnz(&d, d.len() + 1), "XNZ declares"),
        (xnz(&d, 3), "XNZ declares 3 bytes"),
        // a stream that inflates past what it says stops there
        (xnz(&bomb, d.len()), "its stream holds more"),
    ] {
        let m = split_files("xnz-bad", &[("Content/a.xnz", file)]);
        assert_eq!((m.found.len(), m.stats.unreadable), (0, 1), "{why}");
        assert!(m.log.iter().any(|l| l.contains(why)), "{why}: {:?}", m.log);
    }
    // every length of a cut file: an answer, no panic
    for n in (0..whole.len()).step_by(97) {
        split_files("xnz-cut", &[("Content/a.xnz", whole[..n].to_vec())]);
    }
}

#[test]
fn a_game_without_xnz_files_is_not_split_again() {
    let d = xnb(&[EFFECT], 21);
    let m = split_files(
        "xnb",
        &[("Content/a.xnb", d), ("Content/b.ogg", vec![1; 40])],
    );
    assert_eq!(m.found.len(), 1, "{:?}", m.log);
    assert_eq!(m.split_again(&["xnz"], ".ogg#* .bin#*", None), None);
}
