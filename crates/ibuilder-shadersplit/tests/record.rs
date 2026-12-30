//! The split's reader record (`record.rs`) and the pipeline's verdict on it (`ibuilder_pipeline::shaders::split_verdict`) with this build's real reader table: which of the synthetic
//! games would be split again on the phone after this change, for a library split before records existed (the owner's libraries: SPLIT_REV 3, no record) and for one with a record.

use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::log::Log;
use ibuilder_pipeline::shaders::{SplitVerdict, split_verdict};
use ibuilder_shadersplit::record::{self, LEGACY, READERS};
use ibuilder_shadersplit::{NoGate, Ruzstd, SplitOptions, split, split_version};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) struct Real;
impl ShaderBackend for Real {
    fn split_version(&self) -> String {
        split_version()
    }
    fn split_revisions(&self) -> Option<SplitRevisions> {
        Some(SplitRevisions {
            readers: READERS
                .iter()
                .map(|r| SplitReader {
                    name: r.name.into(),
                    rev: r.rev,
                    claims: r.claims.iter().map(|c| c.to_string()).collect(),
                })
                .collect(),
            legacy: LEGACY.iter().map(|(n, r)| (n.to_string(), *r)).collect(),
        })
    }
    fn split_probe(&self, romfs: &Path, dlc: &[PathBuf], map: Option<&Path>) -> Option<String> {
        let d: Vec<&Path> = dlc.iter().map(|p| p.as_path()).collect();
        record::probe_text(romfs, &d, map).ok()
    }
    fn split(&self, _: &SplitRequest<'_>, _: &dyn Log) -> ibuilder_pipeline::Result<SplitResult> {
        unreachable!()
    }
    fn build(
        &self,
        _: &BuildRequest<'_>,
        _: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        unreachable!()
    }
    fn live_translate(
        &self,
        _: &LiveRequest<'_>,
        _: &dyn Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        unreachable!()
    }
}

fn games() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/games");
    let mut v: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("expected.json").is_file())
        .collect();
    v.sort();
    v
}

fn dlc_of(g: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(g.join("dlc"))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// split the game with a record, and its shader map
fn split_with_record(g: &Path) -> (String, PathBuf) {
    let out = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder-shadersplit-record-{}-{}",
        g.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&out);
    let (romfs, main, prof) = (g.join("RomFS"), g.join("main"), g.join("profile"));
    let (pkg, tables, rec) = (
        out.join("pkg"),
        out.join("tables"),
        out.join("split.record"),
    );
    let dlc = dlc_of(g);
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    o.dlc = dlc.iter().map(|p| p.as_path()).collect();
    o.jobs = 2;
    o.record = Some(&rec);
    // `DM_NRO_DIR` of the games that have one (a CRA archive's file table)
    let nro = g.join("nro");
    if nro.is_dir() {
        o.nro_dir = Some(&nro);
    }
    let r = split(&o, &Ruzstd, &NoGate, &|_| {});
    if r.is_err() {
        return (String::new(), tables.join("shader_map.tsv"));
    }
    (
        std::fs::read_to_string(&rec).unwrap(),
        tables.join("shader_map.tsv"),
    )
}

pub(crate) fn rows_of(record: &str) -> BTreeMap<String, String> {
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    m.insert("split".into(), split_version());
    for (k, v) in ibuilder_pipeline::shaders::record_rows(record) {
        m.insert(k, v);
    }
    m
}

#[test]
fn which_synthetic_games_a_new_app_splits_again() {
    let b = Real;
    let mut legacy_stale = Vec::new();
    for g in games() {
        let name = g.file_name().unwrap().to_string_lossy().into_owned();
        let (rec, map) = split_with_record(&g);
        if rec.is_empty() {
            continue; // a game whose split refuses (an unsupported container) has no library
        }
        // a library recorded by this build: current
        let v = split_verdict(
            Some(&b),
            &rows_of(&rec),
            &split_version(),
            &g.join("RomFS"),
            &dlc_of(&g),
            Some(&map),
        );
        assert_eq!(v, SplitVerdict::Current, "{name}: {rec}");
        // the same library without a record (split by the app before this change, SPLIT_REV 3): its files are classified again
        let mut legacy = BTreeMap::new();
        legacy.insert("split".to_string(), split_version());
        let v = split_verdict(
            Some(&b),
            &legacy,
            &split_version(),
            &g.join("RomFS"),
            &dlc_of(&g),
            Some(&map),
        );
        match v {
            SplitVerdict::Kept(rows) => {
                // what the probe says the game uses is what the split recorded
                let r = rows_of(&rec);
                let kept: BTreeMap<String, String> = rows.into_iter().collect();
                assert_eq!(kept["split-uses"], r["split-uses"], "{name}");
            }
            SplitVerdict::Stale(why) => legacy_stale.push((name, why)),
            SplitVerdict::Current => panic!("{name}: the legacy revisions are not this build's"),
            SplitVerdict::Unavailable(why) => {
                panic!("{name}: the probe could not run on the fixture: {why}")
            }
        }
    }
    let names: Vec<&str> = legacy_stale.iter().map(|(n, _)| n.as_str()).collect();
    eprintln!("split again from a library without a record: {legacy_stale:#?}");
    // the readers that changed (casc, cpk, cra, d3cpk, falcom, frostbite, lspk, mvgl, nxsd, pdat, rpf6, smash-arc, trinity, ttdat are new; unreal-pak reads IoStore and
    // encrypted paks; phyre finds more; snowdrop checks its block sizes) concern only the games that hold their files
    for n in &names {
        assert!(
            n.starts_with("sync-falcom")
                || n.starts_with("sync-mvgl")
                || n.starts_with("sync-nxsd")
                || n.starts_with("ue-")
                || n.starts_with("sync-casc")
                || n.starts_with("sync-cpk")
                || n.starts_with("sync-cra")
                || n.starts_with("sync-d3cpk")
                || n.starts_with("sync-frostbite")
                || n.starts_with("sync-lspk")
                || n.starts_with("sync-pdat")
                || n.starts_with("sync-rpf6")
                || n.starts_with("sync-smash")
                || n.starts_with("sync-trinity")
                || n.starts_with("sync-ttdat")
                || n.starts_with("rebase")
                || n.starts_with("snowdrop")
                || n.contains("berg")
                // nxnative 033793f0: the new families (bahs, mtarc, nxcx, rage-wad, redengine, sharc, telltale, vbf) and ipk / ue3 / zip 2. bahs claims the containers agl BAHS
                // files ship in (SARC, Yaz0, zstd: misc, rest-zstd) and is used by plain's BAHS shaders
                || n.starts_with("rest-")
                // nxnative 34a7b06: dbx, forge, nsgz, shadercache-nx, vfs2, zxnb (new), cpk 2, cra 2, ue3 3, unity 2, unreal-pak 3 (tools/gen_sync34.py, gen_sync34_unity.py)
                || n.starts_with("sync34-")
                // nxnative 2b67b381: bethesda, bl, datnx, pak2, ppkg, renderdragon, spelunky, vc (new), apf 2, bahs 2, redengine 2, ue3 4, unity 3, unreal-pak 4
                // (tools/gen_sync153.py, docs/SHADER-SPLIT-PORT-v153.md)
                || n.starts_with("sync153-")
                // nxnative 100a5f2: bpak, drp, glslcobj, halley, hbh1, hvp, idcl, iga, ktgl-databin, liquid, parc, saber, tiger, vfs3 (new), mvgl 2, phyre 3, redengine 3, rpf6 2, snowdrop 3, ttdat 3, ue3 6, unreal-pak 6, zip 4
                // (tools/gen_sync154.py, docs/SHADER-SPLIT-PORT-v154.md)
                || n.starts_with("sync154-")
                // nxnative 12809b7d: diesel, fromsoft (new), bethesda 2, kpka 2, pak2 2, ttdat 4, unity 4, unreal-pak 7
                // eight games that had a profile and no reader (tools/gen_eight.py)
                || n.starts_with("eight-")
                || *n == "kpka"
                || *n == "misc"
                || *n == "plain"
                || *n == "zip",
            "{n} is split again: {legacy_stale:?}"
        );
    }
    for must in [
        "rest-bahs",
        "rest-ipk",
        "rest-mtarc",
        "rest-nxcx",
        "rest-redengine",
        "rest-sharc",
        "rest-telltale",
        "rest-ue3pad",
        "rest-wad",
        "plain",
        "zip",
        "sync-casc",
        "sync-cpk",
        "sync-cra",
        "sync-cra2021",
        "sync-d3cpk",
        "sync-falcom",
        "sync-frostbite",
        "sync-lspk",
        "sync-mvgl",
        "sync-nxsd",
        "sync-pdat",
        "sync-rpf6",
        "sync-rpf6-setup",
        "sync-smash",
        "sync-trinity",
        "sync-ttdat",
        "ue-aes-code",
        "ue-aes-window",
        "ue-io-bundles",
        "ue-io-lib",
        "ue-v8-kakarot",
        "sync153-bl",
        "sync153-datnx",
        "sync153-packs",
        "sync153-spelunky",
        "sync153-vc",
        "sync154-archives1",
        "sync154-archives2",
        "sync154-engines",
        "kpka",
    ] {
        assert!(names.contains(&must), "{must}: {legacy_stale:?}");
    }
    // plain holds agl BAHS shaders, whose reader changed (5df3dbe8): it is split again now
    for keep in ["sync-registered", "linkdata"] {
        assert!(!names.contains(&keep), "{keep}: {legacy_stale:?}");
    }
}

/// An add-on's own Unreal shader archives were not read before: the libraries made then are split again, once, those of Unreal games with such an add-on only
#[test]
fn an_unreal_game_with_an_add_on_container_is_split_again_once() {
    let b = Real;
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/games");
    let empty = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder-shadersplit-record-no-dlc-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&empty).unwrap();
    // the game, its add-on, does the add-on hold an Unreal container of an Unreal game
    for (tag, base, dlc, late) in [
        ("pak", "ue-v8-kakarot", games.join("ue-v11/RomFS"), true),
        (
            "iostore",
            "ue-v8-kakarot",
            games.join("ue-io-lib/RomFS"),
            true,
        ),
        ("no-container", "ue-v8-kakarot", empty.clone(), false),
        ("no-unreal", "linkdata", empty.clone(), false),
    ] {
        let g = games.join(base);
        let out = ibuilder_testkit::temp_dir().join(format!(
            "ibuilder-shadersplit-record-late-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&out);
        let (romfs, main, prof) = (g.join("RomFS"), g.join("main"), g.join("profile"));
        let (pkg, tables, rec) = (out.join("pkg"), out.join("tables"), out.join("record"));
        let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
        o.dlc = vec![dlc.as_path()];
        o.record = Some(&rec);
        split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
        let rows = rows_of(&std::fs::read_to_string(&rec).unwrap());
        let dlcs = [dlc.clone()];
        let verdict = |rows: &BTreeMap<String, String>| {
            split_verdict(
                Some(&b),
                rows,
                &split_version(),
                &romfs,
                &dlcs,
                Some(&tables.join("shader_map.tsv")),
            )
        };
        let uses = |rows: &BTreeMap<String, String>| {
            rows["split-uses"]
                .split(' ')
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            uses(&rows).contains(&"unreal-pak-late".to_string()),
            late,
            "{tag}: {rows:?}"
        );
        // made by this version: current
        assert_eq!(verdict(&rows), SplitVerdict::Current, "{tag}");
        // the same library as the version before wrote it: no such family
        let mut before = rows.clone();
        before.insert(
            "split-revs".into(),
            rows["split-revs"].replace(" unreal-pak-late=1", ""),
        );
        assert_ne!(before["split-revs"], rows["split-revs"]);
        let mut had = uses(&rows);
        had.retain(|u| u != "unreal-pak-late");
        before.insert("split-uses".into(), had.join(" "));
        match verdict(&before) {
            SplitVerdict::Stale(why) => assert!(late && why.contains("unreal-pak-late"), "{why}"),
            SplitVerdict::Kept(kept) => {
                assert!(!late, "{tag}");
                // written down: the game is not asked again
                let mut after = before.clone();
                after.extend(kept);
                assert_eq!(verdict(&after), SplitVerdict::Current, "{tag}");
            }
            v => panic!("{tag}: {v:?}"),
        }
        let _ = std::fs::remove_dir_all(&out);
    }
    let _ = std::fs::remove_dir_all(&empty);
}

/// A real game on this machine, read only: `RECORD_ROMFS=<RomFS image or folder> [RECORD_MAP=<its library's shader_map.tsv>] cargo test --release --test all record:: -- --ignored`.
/// Prints what the probe finds and the verdict for a library split before records existed.
#[test]
#[ignore]
fn the_verdict_for_a_real_game_split_before_records() {
    let Ok(romfs) = std::env::var("RECORD_ROMFS") else {
        return;
    };
    let map = std::env::var("RECORD_MAP").ok().map(PathBuf::from);
    let t0 = std::time::Instant::now();
    let n = ibuilder_shadersplit::image::walk_root(Path::new(&romfs))
        .unwrap()
        .len();
    eprintln!("walk: {n} files in {:.1} s", t0.elapsed().as_secs_f64());
    let t0 = std::time::Instant::now();
    let probe = record::probe_text(Path::new(&romfs), &[], map.as_deref()).unwrap();
    let probe_s = t0.elapsed().as_secs_f64();
    let mut legacy = BTreeMap::new();
    legacy.insert("split".to_string(), split_version());
    let v = split_verdict(
        Some(&Real),
        &legacy,
        &split_version(),
        Path::new(&romfs),
        &[],
        map.as_deref(),
    );
    eprintln!("probe ({probe_s:.1} s):\n{probe}verdict: {v:?}");
}
