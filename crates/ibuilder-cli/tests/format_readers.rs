//! A format reader installed over the air (docs/OTA-READERS.md), from its signed pack to the shaders of a container this app does not know, with the real split.
#![cfg(feature = "shadersplit")]

use hc_ota::hex::hex_lower;
use hc_ota::host::{TrustList, fingerprint};
use ibuilder_cli::adapters::shaders::RustShaders;
use ibuilder_pipeline::adapters::{FormatReaders, ShaderBackend, SplitRequest, split_record_path};
use ibuilder_pipeline::shaders::SplitVerdict;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct Lines(Mutex<Vec<String>>);
impl ibuilder_pipeline::log::Log for Lines {
    fn line(&self, s: &str) {
        self.0.lock().unwrap().push(s.into());
    }
}

const READER: &str = r#"ibr 1
reader hidden 1 "Shaders behind an exclusive or"
match magic 0 "HIDE"
scan xor(file[4..], "\x5a\xc3") as "all" required
"#;

#[test]
fn a_signed_pack_teaches_the_split_an_archive_this_app_does_not_know() {
    let dir = std::env::temp_dir().join(format!("ibuilder-cli-readers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let game = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ibuilder-shadersplit/tests/data/games/sync154-archives1");
    // a compiled shader no search can find: its bytes are changed
    let romfs = dir.join("RomFS");
    std::fs::create_dir_all(&romfs).unwrap();
    let mut d = std::fs::read(game.join("RomFS/Data/p.glslcobj")).unwrap();
    for (i, b) in d.iter_mut().enumerate() {
        *b ^= [0x5a, 0xc3][i % 2];
    }
    std::fs::write(romfs.join("a.hid"), [b"HIDE", d.as_slice()].concat()).unwrap();

    let gate = Arc::new(ibuilder_pipeline::gate::ShaderMemoryGate::new(
        Arc::new(ibuilder_pipeline::memory::FakeMem::new(0)),
        Arc::new(ibuilder_pipeline::log::NullLog),
        None,
        ibuilder_pipeline::thermal::RealClock::new(),
    ));
    let log = Lines(Mutex::new(Vec::new()));
    let split = |out: &str, readers: Option<FormatReaders<'_>>| -> (usize, String) {
        let out = dir.join(out);
        let tables = out.join("tables");
        let req = SplitRequest {
            romfs: &romfs,
            main_nso: &game.join("../arh/main"), // one that holds no shader
            pkg_dir: &out.join("pkg"),
            tables_dir: &tables,
            profile_dir: &game.join("profile"),
            game_id: "0100TESTTEST0000",
            dlc: &[],
            sibling_roms: &[],
            jobs: 2,
            memo_dir: &out.join("memo"),
            gate: &gate,
            oodle: None,
            dlc_shaders_optional: false,
            glslc_capture: None,
            glslc_play: None,
            carve: false,
            format_readers: readers,
        };
        let r = RustShaders.split(&req, &log).unwrap();
        let record = std::fs::read_to_string(split_record_path(&tables)).unwrap();
        (r.shaders, record)
    };
    let row = |record: &str, k: &str| {
        (record.lines())
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('\t'))
            .map(String::from)
    };
    let (none, record) = split("blind", None);
    let unknown = row(&record, "unknown").unwrap();
    assert_eq!((none, row(&record, "ota")), (0, None));
    let lines = RustShaders.unknown_containers(&romfs, &[]);
    assert!(
        lines.len() == 1 && lines[0].contains("/a.hid (") && lines[0].contains("48 49 44 45"),
        "{lines:?}"
    );

    // the pack: made, signed, installed for a publisher the player trusts
    let docs = dir.join("Documents");
    let pack = |version, seed: u8, text: &str| {
        let b =
            hc_ota::readers::assemble("T", version, "2026-12-24", vec![text.into()], &[seed; 32]);
        hc_ota::readers::verify_bytes(&b.unwrap()).unwrap()
    };
    let key = hc_ota::public_key(&[7; 32]);
    let mut trust = TrustList::empty();
    trust.add("test", &hex_lower(&key), 1).unwrap();
    hc_ota::readers::install(&docs, &pack(1, 7, READER), &trust).unwrap();
    let trusted = fingerprint(&key);
    let with = FormatReaders {
        docs: &docs,
        trusted: &trusted,
    };
    let verdict = |r: &FormatReaders<'_>, had: &str| {
        RustShaders.format_readers_verdict(r, had, Some(&unknown), &romfs, &[] as &[PathBuf])
    };
    let stale = |r: &FormatReaders<'_>, had: &str| match verdict(r, had) {
        Some(SplitVerdict::Stale(why)) => why,
        v => panic!("{v:?}"),
    };
    let why = stale(&with, "");
    assert!(
        why.contains("format reader hidden") && why.contains("/a.hid"),
        "{why}"
    );
    let (n, record) = split("read", Some(with));
    let had = row(&record, "ota").unwrap();
    assert!(
        n > 0 && had.split(' ').any(|w| w.starts_with("hidden@")),
        "{n} {had}"
    );
    assert_eq!(verdict(&with, &had), None);

    // nobody is trusted any more: as if it was not there, and the log says so
    let nobody = FormatReaders {
        docs: &docs,
        trusted: "ed25519:00",
    };
    assert_eq!(verdict(&nobody, ""), None);
    assert_eq!(split("untrusted", Some(nobody)).0, 0);
    assert!(
        (log.0.lock().unwrap().iter()).any(|l| l.contains("[RED] format readers: « T »")),
        "{:?}",
        log.0.lock().unwrap()
    );
    // another version of the reader: the game is read again
    let two = READER.replace("hidden 1", "hidden 2");
    hc_ota::readers::install(&docs, &pack(2, 7, &two), &trust).unwrap();
    assert!(stale(&with, &had).contains("another version"));
    // one that recognises no file of the game: the library is kept with a row that says so, and nothing is asked with that row
    let none = READER
        .replace("\"HIDE\"", "\"HIDEnever\"")
        .replace("hidden 1", "hidden 3");
    hc_ota::readers::install(&docs, &pack(3, 7, &none), &trust).unwrap();
    let Some(SplitVerdict::Kept(rows)) = verdict(&with, "") else {
        panic!("kept with a row");
    };
    assert!(
        rows.len() == 1 && rows[0].0 == "split-ota" && rows[0].1.ends_with('-'),
        "{rows:?}"
    );
    assert_eq!(verdict(&with, &rows[0].1), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A collection's other programs are read by the split, so what looks at the game's files again reads them too: the installed readers' verdict, the probe of the built-in
/// ones and the log of the unknown containers. Here the only file a reader takes is the second program's.
#[test]
fn a_collection_s_programs_files_are_looked_at_with_the_game_s() {
    let dir = std::env::temp_dir().join(format!(
        "ibuilder-cli-readers-collection-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let extract = dir.join("extract");
    let program = extract.join("program/1");
    std::fs::create_dir_all(extract.join("romfs")).unwrap();
    std::fs::create_dir_all(program.join("romfs")).unwrap();
    std::fs::create_dir_all(program.join("ExeFS")).unwrap();
    std::fs::write(program.join("ExeFS/main"), "NSO0").unwrap();
    std::fs::write(extract.join("romfs/a.txt"), "nothing").unwrap();
    std::fs::write(
        program.join("romfs/a.hid"),
        b"HIDE-a container of 30 bytes..",
    )
    .unwrap();
    // an Unreal pak, told by its name
    std::fs::write(program.join("romfs/b.pak"), b"not read here").unwrap();
    let romfs = extract.join("romfs");

    let lines = RustShaders.unknown_containers(&romfs, &[]);
    assert!(lines.iter().any(|l| l.contains("a.hid (")), "{lines:?}");
    let probe = RustShaders.split_probe(&romfs, &[], None).unwrap();
    assert!(probe.contains("unreal-pak"), "{probe}");

    let docs = dir.join("Documents");
    let b = hc_ota::readers::assemble("T", 1, "2026-12-24", vec![READER.into()], &[7; 32]);
    let pack = hc_ota::readers::verify_bytes(&b.unwrap()).unwrap();
    let key = hc_ota::public_key(&[7; 32]);
    let mut trust = TrustList::empty();
    trust.add("test", &hex_lower(&key), 1).unwrap();
    hc_ota::readers::install(&docs, &pack, &trust).unwrap();
    let trusted = fingerprint(&key);
    let with = FormatReaders {
        docs: &docs,
        trusted: &trusted,
    };
    let v = RustShaders.format_readers_verdict(&with, "", None, &romfs, &[] as &[PathBuf]);
    assert!(
        matches!(&v, Some(SplitVerdict::Stale(why)) if why.contains("/a.hid")),
        "{v:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
