//! Remedy's RFX v9 effects (Alan Wake Remastered: `shaders/build/switch/*.shaderbin`): programs of an unaligned code area followed by its control section. Before 0.2.7 the split passed over
//! these files without a word: 23 shaders of 2,273, a build that ended well, and a game that drew nothing. Synthetic files, no game data.

use crate::common::nso;
use ibuilder_shadersplit::ctl::*;
use ibuilder_shadersplit::record::classify_source;
use ibuilder_shadersplit::source::MemSource;
use ibuilder_shadersplit::{NoGate, Ruzstd, SplitOptions, split};
use std::path::PathBuf;
use std::sync::Mutex;

const GAME: &str = "0100TESTTEST0000";

fn lcg(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 56) as u8 & 0x3f // never a byte of the magics
        })
        .collect()
}

/// the two lengths, the code area, the control section: a program as an RFX file holds it
fn program(seed: u64, stage: St) -> Vec<u8> {
    let (mut code, mut ctl) = (lcg(seed, 0x100), lcg(seed + 1, 0x880));
    code[..4].copy_from_slice(if stage == St::Cs {
        &CS_MAGIC
    } else {
        &GFX_MAGIC
    });
    let sph: u32 = match stage {
        St::Vs => 0x461,
        St::Ps => 0x1461,
        _ => 0x1861,
    };
    code[0x30..0x34].copy_from_slice(&sph.to_le_bytes());
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&0x880u32.to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&0x100u32.to_le_bytes());
    if stage == St::Cs {
        ctl[0x748..0x758].copy_from_slice(&[64, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    }
    let mut out = 0x100u32.to_le_bytes().to_vec();
    out.extend(0x880u32.to_le_bytes());
    out.extend(code);
    out.extend(ctl);
    out
}

/// an effect of `version`; the 7 bytes after the header leave every program unaligned
fn rfx(version: u32, programs: &[(u64, St)]) -> Vec<u8> {
    let mut f = b"RFX ".to_vec();
    f.extend(version.to_le_bytes());
    f.extend(b"padding");
    for &(seed, stage) in programs {
        f.extend(program(seed, stage));
    }
    f
}

#[test]
fn every_program_of_remedys_effects_is_found_by_their_reader() {
    let dir: PathBuf = std::env::temp_dir().join(format!("ibuilder-rfx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let fx = dir.join("RomFS/shaders/build/switch");
    std::fs::create_dir_all(&fx).unwrap();
    std::fs::create_dir_all(dir.join("RomFS/data")).unwrap();
    std::fs::create_dir_all(dir.join("profile").join(GAME)).unwrap();
    std::fs::write(
        fx.join("Blur.shaderbin"),
        rfx(9, &[(10, St::Vs), (20, St::Ps), (30, St::Ps)]),
    )
    .unwrap();
    std::fs::write(
        fx.join("AutoExposure.shaderbin"),
        rfx(9, &[(40, St::Cs), (50, St::Ps)]),
    )
    .unwrap();
    std::fs::write(fx.join("CopyVideoMemory.shaderbin"), rfx(9, &[])).unwrap(); // the game has one with no program
    // the game's data, an index and its archive: read in chunks, never whole, and nothing in it
    std::fs::write(dir.join("RomFS/data/ep999-000.bin"), lcg(7, 0x400)).unwrap();
    std::fs::write(dir.join("RomFS/data/ep999-000.rmdp"), lcg(8, 0x30000)).unwrap();
    std::fs::write(dir.join("main"), nso(&lcg(1, 0x1000))).unwrap();
    std::fs::write(
        dir.join("profile").join(GAME).join("game.tsv"),
        format!("title_id\t{GAME}\nshader_groups\t/shaders/=shaders\nshader_note\tsynthetic Remedy game\n"),
    )
    .unwrap();
    let (romfs, main, profile) = (dir.join("RomFS"), dir.join("main"), dir.join("profile"));
    let (pkg, tables, rec) = (
        dir.join("pkg"),
        dir.join("tables"),
        dir.join("split.record"),
    );
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &profile, GAME);
    o.jobs = 2;
    o.record = Some(&rec);
    let log = Mutex::new(Vec::new());
    let r = split(&o, &Ruzstd, &NoGate, &|l| {
        log.lock().unwrap().push(l.to_string())
    });
    let log = log.into_inner().unwrap();
    let n = r.unwrap_or_else(|e| panic!("{e}: {log:?}")).shaders;
    assert_eq!(n, 5, "{log:?}");
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    for (file, count) in [("Blur", 3), ("AutoExposure", 2)] {
        let label = format!("/shaders/build/switch/{file}.shaderbin#PHYRE@"); // their reader, not the search of last resort
        assert_eq!(map.matches(&label).count(), count, "{map}");
    }
    let record = std::fs::read_to_string(&rec).unwrap();
    let row = |k: &str| {
        let r = record.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("");
        r.split_whitespace().map(String::from).collect::<Vec<_>>()
    };
    assert!(row("uses\t").contains(&"phyre".to_string()), "{record}");
    assert!(
        !row("unknown\t").iter().any(|k| k.starts_with(".shaderbin")),
        "{record}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another version is another layout: it is not read as this one, and the record says that no reader knows the file.
#[test]
fn an_effect_of_another_version_stays_unknown() {
    let of = |v| {
        let f = rfx(v, &[(10, St::Vs)]);
        classify_source("shaders/x.shaderbin", &MemSource(&f))
    };
    assert_eq!(of(9), Ok(vec!["phyre"]));
    assert_eq!(of(10), Err((".shaderbin".into(), "52465820".into())));
}
