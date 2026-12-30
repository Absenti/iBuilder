//! The targeted re-split: a library made on this device is split again only when the global split version differs or a reader its game needs changed (`split_verdict`, the split's
//! record kept in `pack.txt` / the no-shader marker), not on every change of any reader. Mock backend only (no game data).

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::mock::MockShaders;
use ibuilder_pipeline::shaders::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const STID: &str = "0100AAAA00000000";
const CHAIN: &str = "cc0f2129e1de";

/// readers `(name, rev, claims)`; the legacy revisions: every reader at 1 except those named in `new`
fn revs(readers: &[(&str, u32, &[&str])], new: &[&str]) -> SplitRevisions {
    SplitRevisions {
        readers: readers
            .iter()
            .map(|(n, r, c)| SplitReader {
                name: n.to_string(),
                rev: *r,
                claims: c.iter().map(|x| x.to_string()).collect(),
            })
            .collect(),
        legacy: readers
            .iter()
            .filter(|(n, _, _)| !new.contains(n))
            .map(|(n, _, _)| (n.to_string(), 1))
            .collect(),
    }
}

const V1: &[(&str, u32, &[&str])] = &[
    ("apf", 1, &["#46505556"]),
    ("generic", 1, &[]),
    ("phyre", 1, &["#52594850"]),
];
/// a newer app: phyre moved, falcom is new
const V2: &[(&str, u32, &[&str])] = &[
    ("apf", 1, &["#46505556"]),
    ("falcom", 1, &[".pkg", "#0dcff77f"]),
    ("generic", 1, &[]),
    ("phyre", 2, &["#52594850"]),
];

fn backend(r: SplitRevisions, record: Option<&str>, probe: Option<&str>) -> Arc<MockShaders> {
    Arc::new(MockShaders {
        shaders: 3,
        revisions: Some(r),
        record: record.map(String::from),
        probe: probe.map(String::from),
        ..Default::default()
    })
}

fn rows(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn verdict(b: &MockShaders, pack: &str) -> SplitVerdict {
    split_verdict(
        Some(b),
        &rows(pack),
        "mocksplit001",
        Path::new("/nonexistent"),
        &[] as &[PathBuf],
        None,
    )
}

#[test]
fn the_verdict_follows_the_readers_the_game_needs() {
    let now = backend(revs(V2, &["falcom"]), None, None);
    // the global version moves every library
    assert!(
        matches!(verdict(&now, "split\tmockOLD\n"), SplitVerdict::Stale(w) if w.contains("another version"))
    );
    // no per-reader revisions: the split version alone
    let plain = MockShaders::default();
    assert_eq!(
        verdict(&plain, "split\tmocksplit001\n"),
        SplitVerdict::Current
    );
    // a record of this app's revisions
    let cur = "split\tmocksplit001\nsplit-revs\tapf=1 falcom=1 generic=1 phyre=2\nsplit-uses\tgeneric phyre\nsplit-unknown\t.bin#00000000\n";
    assert_eq!(verdict(&now, cur), SplitVerdict::Current);
    // phyre moved and the game used it: split again
    let used = "split\tmocksplit001\nsplit-revs\tapf=1 generic=1 phyre=1\nsplit-uses\tgeneric phyre\nsplit-unknown\t.bin#00000000\n";
    assert!(matches!(verdict(&now, used), SplitVerdict::Stale(w) if w.contains("reader phyre")));
    // only readers it does not use moved, and no new reader claims its unknown files: kept, with this app's revisions
    let apf_game = "split\tmocksplit001\nsplit-revs\tapf=1 generic=1 phyre=1\nsplit-uses\tapf generic\nsplit-unknown\t.bin#00000000 .zs#28b52ffd\n";
    match verdict(&now, apf_game) {
        SplitVerdict::Kept(r) => assert_eq!(
            r,
            vec![
                (
                    "split-revs".to_string(),
                    "apf=1 falcom=1 generic=1 phyre=2".to_string()
                ),
                ("split-uses".to_string(), "apf generic".to_string()),
                (
                    "split-unknown".to_string(),
                    ".bin#00000000 .zs#28b52ffd".to_string()
                ),
            ]
        ),
        v => panic!("{v:?}"),
    }
    // a new reader that claims a kind of file no reader read: by extension, by magic, and an extension with more kinds than the record keeps
    for kinds in [".pkg#00000000", ".dat#0dcff77f", ".dat#*"] {
        let t = format!(
            "split\tmocksplit001\nsplit-revs\tapf=1 generic=1 phyre=2\nsplit-uses\tgeneric\nsplit-unknown\t{kinds}\n"
        );
        assert!(
            matches!(verdict(&now, &t), SplitVerdict::Stale(w) if w.contains("reader falcom") && w.contains(kinds)),
            "{kinds}"
        );
    }
}

#[test]
fn files_a_reader_left_out_without_a_word_are_asked_of_the_game() {
    // `phyre-late`: a family for what `phyre` skipped before; no record names it, and it claims no kind of file
    const V: &[(&str, u32, &[&str])] = &[
        ("generic", 1, &[]),
        ("phyre", 1, &["#52594850"]),
        ("phyre-late", 1, &[]),
    ];
    let pack = "split\tmocksplit001\nsplit-revs\tgeneric=1 phyre=1\nsplit-uses\tgeneric phyre\nsplit-unknown\t.bin#00000000\n";
    let now = |probe| backend(revs(V, &["phyre-late"]), None, probe);
    let left_out = now(Some("uses\tgeneric phyre phyre-late\nunknown\t\n"));
    assert!(
        matches!(verdict(&left_out, pack), SplitVerdict::Stale(w) if w.contains("reader phyre-late"))
    );
    // the same game without such a file: looked at once, then written down
    let whole = now(Some("uses\tgeneric phyre\nunknown\t\n"));
    let SplitVerdict::Kept(rows) = verdict(&whole, pack) else {
        panic!("kept");
    };
    assert_eq!(rows[0].1, "generic=1 phyre=1 phyre-late=1");
    assert_eq!(rows[1].1, "generic phyre");
    assert_eq!(rows[2].1, ".bin#00000000");
    assert_eq!(whole.probes.load(Ordering::SeqCst), 1);
    // a game that never used that reader is not asked
    let other = pack.replace("generic phyre\n", "generic\n");
    assert!(matches!(verdict(&whole, &other), SplitVerdict::Kept(_)));
    assert_eq!(whole.probes.load(Ordering::SeqCst), 1);
    // no game files to look at (an exported game): it plays on, and nothing says they were looked at
    assert_eq!(verdict(&now(None), pack), SplitVerdict::Current);
}

#[test]
fn a_reader_may_have_a_second_family_of_files_left_out() {
    // the library already knows `phyre-late`, which found nothing: `phyre-late-xor` is asked all the same
    const V: &[(&str, u32, &[&str])] = &[
        ("generic", 1, &[]),
        ("phyre", 1, &["#52594850"]),
        ("phyre-late", 1, &[]),
        ("phyre-late-xor", 1, &[]),
    ];
    let pack = "split\tmocksplit001\nsplit-revs\tgeneric=1 phyre=1 phyre-late=1\nsplit-uses\tgeneric phyre\nsplit-unknown\t\n";
    let now = |probe| backend(revs(V, &["phyre-late", "phyre-late-xor"]), None, probe);
    let masked = now(Some("uses\tgeneric phyre phyre-late-xor\nunknown\t\n"));
    assert!(
        matches!(verdict(&masked, pack), SplitVerdict::Stale(w) if w.contains("reader phyre-late-xor"))
    );
    let plain = now(Some("uses\tgeneric phyre\nunknown\t\n"));
    assert!(matches!(verdict(&plain, pack), SplitVerdict::Kept(_)));
    let other = pack.replace("generic phyre\n", "generic\n");
    assert!(matches!(verdict(&plain, &other), SplitVerdict::Kept(_)));
    assert_eq!(plain.probes.load(Ordering::SeqCst), 1);
}

#[test]
fn a_library_from_before_records_is_probed_once() {
    // legacy: no split-revs row; the backend classifies the game's files again
    let pack = "made\ton this device, x\nsplit\tmocksplit001\n";
    let ocarina_like = backend(
        revs(V2, &["falcom"]),
        None,
        Some("revs\tx\nuses\tgeneric\nunknown\t.zs#28b52ffd\n"),
    );
    assert!(matches!(
        verdict(&ocarina_like, pack),
        SplitVerdict::Kept(_)
    ));
    assert_eq!(ocarina_like.probes.load(Ordering::SeqCst), 1);
    let phyre_game = backend(
        revs(V2, &["falcom"]),
        None,
        Some("uses\tgeneric phyre\nunknown\t\n"),
    );
    assert!(matches!(verdict(&phyre_game, pack), SplitVerdict::Stale(w) if w.contains("phyre")));
    let blind = backend(revs(V2, &["falcom"]), None, None);
    assert!(
        matches!(verdict(&blind, pack), SplitVerdict::Stale(w) if w.contains("before the split recorded")),
        "a backend that cannot tell splits again"
    );
    // legacy revisions that are this app's: nothing to ask
    let same = backend(revs(V1, &[]), None, None);
    assert_eq!(verdict(&same, pack), SplitVerdict::Current);
    assert_eq!(same.probes.load(Ordering::SeqCst), 0);
}

#[test]
fn stage_3_keeps_a_library_whose_readers_did_not_change_and_rebuilds_one_whose_did() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let pack_txt = fx.p(&format!("shaders/{STID}/pack.txt"));
    // the first build records what the split used
    let v1 = backend(
        revs(V1, &[]),
        Some("revs\tapf=1 generic=1 phyre=1\nuses\tapf generic\nunknown\t.bin#00000000\n"),
        None,
    );
    fx.ctx.adapters.shaders = Some(v1.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    let t = std::fs::read_to_string(&pack_txt).unwrap();
    assert!(
        t.contains("split-revs\tapf=1 generic=1 phyre=1\nsplit-uses\tapf generic\nsplit-unknown\t.bin#00000000\n"),
        "{t}"
    );
    // an app update moved phyre and added falcom: neither is the game's, the library stays and its record takes the new revisions
    let v2 = backend(revs(V2, &["falcom"]), None, None);
    fx.ctx.adapters.shaders = Some(v2.clone());
    fx.log.clear();
    assert!(!shaders_will_build(&fx.ctx));
    build_shaders_on_device(&mut fx.ctx).expect("the library");
    assert_eq!(v2.splits.load(Ordering::SeqCst), 0, "{:?}", fx.log.lines());
    assert!(fx.log.contains("none its game needs -- kept"));
    let t = std::fs::read_to_string(&pack_txt).unwrap();
    assert!(
        t.contains("split-revs\tapf=1 falcom=1 generic=1 phyre=2\n")
            && t.contains("made\ton this device"),
        "{t}"
    );
    // a later app moves apf, which the game uses: built again
    let v3 = backend(
        revs(
            &[
                ("apf", 2, &["#46505556"]),
                ("falcom", 1, &[".pkg"]),
                ("generic", 1, &[]),
                ("phyre", 2, &[]),
            ],
            &["falcom"],
        ),
        None,
        None,
    );
    fx.ctx.adapters.shaders = Some(v3.clone());
    fx.log.clear();
    assert!(shaders_will_build(&fx.ctx));
    build_shaders_on_device(&mut fx.ctx).expect("a new library");
    assert_eq!(v3.splits.load(Ordering::SeqCst), 1);
    assert!(fx.log.contains("needs reader apf, which is at revision 2"));
}

#[test]
fn a_legacy_library_is_classified_once_and_its_record_kept() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let old = Arc::new(MockShaders {
        shaders: 3,
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(old);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    let pack_txt = fx.p(&format!("shaders/{STID}/pack.txt"));
    assert!(
        !std::fs::read_to_string(&pack_txt)
            .unwrap()
            .contains("split-revs")
    );
    let now = backend(
        revs(V2, &["falcom"]),
        None,
        Some("revs\tignored\nuses\tgeneric\nunknown\t.zs#28b52ffd\n"),
    );
    fx.ctx.adapters.shaders = Some(now.clone());
    build_shaders_on_device(&mut fx.ctx).expect("the library");
    assert_eq!(now.splits.load(Ordering::SeqCst), 0);
    assert_eq!(now.probes.load(Ordering::SeqCst), 1);
    let t = std::fs::read_to_string(&pack_txt).unwrap();
    assert!(
        t.contains("split-revs\tapf=1 falcom=1 generic=1 phyre=2\nsplit-uses\tgeneric\nsplit-unknown\t.zs#28b52ffd\n"),
        "{t}"
    );
    build_shaders_on_device(&mut fx.ctx).expect("the library");
    assert_eq!(now.probes.load(Ordering::SeqCst), 1, "not asked again");
}

#[test]
fn a_no_shader_marker_carries_the_record_and_is_kept_or_dropped_by_it() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let marker = fx.p(&format!("shaders/{STID}.none"));
    let v1 = Arc::new(MockShaders {
        shaders: 0,
        revisions: Some(revs(V1, &[])),
        record: Some(
            "revs\tapf=1 generic=1 phyre=1\nuses\tgeneric\nunknown\t.pkg#00000000 .bin#*\n".into(),
        ),
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(v1);
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    let t = std::fs::read_to_string(&marker).unwrap();
    assert!(t.contains("split mocksplit001\nsplit-revs apf=1 generic=1 phyre=1\nsplit-uses generic\nsplit-unknown .pkg#00000000 .bin#*\n"), "{t}");
    // phyre moved: it claims no kind the game has, the marker stays
    let v2 = Arc::new(MockShaders {
        shaders: 0,
        revisions: Some(revs(
            &[
                ("apf", 1, &[]),
                ("generic", 1, &[]),
                ("phyre", 2, &[".phyre"]),
            ],
            &[],
        )),
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(v2.clone());
    fx.log.clear();
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert_eq!(v2.splits.load(Ordering::SeqCst), 0, "{:?}", fx.log.lines());
    assert!(fx.log.contains("the marker is kept") && fx.log.contains("not tried again"));
    // a new reader claims the .pkg files no reader read: split again
    let v3 = Arc::new(MockShaders {
        shaders: 0,
        revisions: Some(revs(V2, &["falcom"])),
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(v3.clone());
    fx.log.clear();
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert_eq!(v3.splits.load(Ordering::SeqCst), 1);
    assert!(fx.log.contains("reader falcom"));
}

/// Format readers installed over the air (docs/OTA-READERS.md): a game is split again for the one it needs, once; without the config's `format_readers` nobody is asked.
#[test]
fn a_format_reader_installed_over_the_air_splits_the_game_that_needs_it_again() {
    const RECORD: &str = "revs\tapf=1\nuses\tgeneric\nunknown\t.arc#58585858\n";
    let with = |shaders: usize, reader: Option<&str>, record: String| {
        Arc::new(MockShaders {
            shaders,
            revisions: Some(revs(&[("apf", 1, &[])], &[])),
            record: Some(record),
            format_reader: reader.map(String::from),
            unknown: vec!["/a.arc (9 bytes) starts with 58 58".into()],
            ..Default::default()
        })
    };
    let mut fx = Fx::stage3(STID, CHAIN);
    let blind = with(0, None, RECORD.into());
    fx.ctx.adapters.shaders = Some(blind);
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert!(
        fx.log
            .contains("no reader for /a.arc (9 bytes) starts with 58 58"),
        "{:?}",
        fx.log.lines()
    );
    let split = |fx: &mut Fx, b: &Arc<MockShaders>| {
        fx.ctx.adapters.shaders = Some(b.clone());
        fx.log.clear();
        let will = shaders_will_build(&fx.ctx);
        let made = build_shaders_on_device(&mut fx.ctx).is_some();
        (will, b.splits.swap(0, Ordering::SeqCst), made)
    };
    // the reader is there, no pack of readers in the config: the marker stands
    let one = with(3, Some("arc@1"), format!("{RECORD}ota\tarc@1\n"));
    assert_eq!(split(&mut fx, &one), (false, 0, false));
    fx.set_cfg("format_readers", "ed25519:aa");
    assert_eq!(split(&mut fx, &one), (true, 1, true));
    assert!(fx.log.contains("split without format reader arc@1"));
    let t = std::fs::read_to_string(fx.p(&format!("shaders/{STID}/pack.txt"))).unwrap();
    assert!(
        t.contains("split-unknown\t.arc#58585858\nsplit-ota\tarc@1\n"),
        "{t}"
    );
    assert_eq!(split(&mut fx, &one), (false, 0, true));
    // the reader changes: once more; then it is taken away: the library stays
    let two = with(3, Some("arc@2"), format!("{RECORD}ota\tarc@2\n"));
    assert_eq!(split(&mut fx, &two), (true, 1, true));
    assert_eq!(split(&mut fx, &two), (false, 0, true));
    let gone = with(3, None, RECORD.into());
    assert_eq!(split(&mut fx, &gone), (false, 0, true));
    // one that recognises none of its files: the library stays and remembers the answer, so the files are not opened at every check
    let none = with(3, Some("arc@3-"), RECORD.into());
    assert_eq!(split(&mut fx, &none), (false, 0, true));
    let text =
        |fx: &Fx| std::fs::read_to_string(fx.p(&format!("shaders/{STID}/pack.txt"))).unwrap();
    let t = text(&fx);
    assert_eq!(t.matches("split-ota\t").count(), 1, "{t}");
    assert!(t.contains("split-ota\tarc@3-\n"), "{t}");
    assert!(t.contains("split-unknown\t.arc#58585858\n"), "{t}");
    assert_eq!(split(&mut fx, &none), (false, 0, true));
    assert!(!fx.log.contains("-- kept"), "asked again");
    assert_eq!(text(&fx), t);
}

/// A build killed after its split is not continued from that split when a format reader the game needs came since.
#[test]
fn a_split_left_by_an_earlier_run_is_not_reused_for_a_game_a_new_reader_reads() {
    let mut fx = Fx::stage3(STID, CHAIN);
    fx.set_cfg("format_readers", "ed25519:aa");
    let killed = ibuilder_pipeline::adapters::ShaderTools {
        xlate: Arc::new(|_: &[String]| panic!("the process was killed")),
        ..ibuilder_pipeline::mock::mock_tools()
    };
    let mut run = |tools: ShaderTools, reader: Option<&str>| {
        let ota = reader.map_or(String::new(), |r| format!("ota\t{r}\n"));
        let b = Arc::new(MockShaders {
            shaders: 3,
            record: Some(format!("revs\tapf=1\nunknown\t.arc#58585858\n{ota}")),
            format_reader: reader.map(String::from),
            ..Default::default()
        });
        fx.ctx.adapters.shaders = Some(b.clone());
        fx.ctx.adapters.tools = Some(tools);
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_shaders_on_device(&mut fx.ctx).is_some()
        }));
        (b.splits.load(Ordering::SeqCst), made.is_ok_and(|m| m))
    };
    assert_eq!(run(killed.clone(), None), (1, false));
    assert_eq!(run(killed.clone(), None), (0, false), "the split is reused");
    assert_eq!(run(killed, Some("arc@1")), (1, false));
    let tools = ibuilder_pipeline::mock::mock_tools();
    assert_eq!(run(tools, Some("arc@1")), (0, true));
}
