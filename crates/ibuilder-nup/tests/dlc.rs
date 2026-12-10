//! `ibuilder_nup::dlc`: the containers the player attached, paired with the game by title id, written as the images the engine's `aoc` service reads.  Synthetic containers
//! (`hc_vfs::testgen`, test keys); the real files (MK8D's SuperXCI, South Park's six DLC) are run by `docs/DLC.md`'s commands.

use hc_keys::Keys;
use hc_vfs::testgen as g;
use ibuilder_nup::dlc::{self, Chosen};
use ibuilder_nup::romfs_nca::{
    self, FLAG_AOC, FLAG_MERGED, Mount, Sidecar, read_sidecar, sidecar_path,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const APP: u64 = 0x0100_0000_0000_2000;
const OTHER: u64 = 0x0100_0000_0000_9000;

fn tmp(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("nup-dlc-{}-{tag}-{n}", std::process::id()));
    std::fs::create_dir_all(d.join("games")).unwrap();
    d
}

fn files(tag: &str) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("contents.dat", g::pattern(3, 5000)),
        ("version.txt", tag.as_bytes().to_vec()),
    ]
}

fn keys() -> Arc<Keys> {
    Arc::new(Keys::parse(&g::keys_text_with_titlekek()).unwrap())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn say_nothing(_: &str) {}

/// A `.nsp` of one DLC of `app` (index `n`, version `ver`), its ticket inside when `ticketed`.
fn dlc_nsp(path: &Path, keys: &Keys, app: u64, n: u64, ver: u32, tag: &str, ticketed: bool) {
    let title = app + 0x1000 + n;
    let name = format!("{:032x}", (title as u128) << 8 | ver as u128 & 0xFF);
    let cnmt_name = format!("{:032x}", (title as u128) << 8 | 0x80 | ver as u128 & 0x7F);
    let (data, extra) = if ticketed {
        let rid = {
            let mut r = [0u8; 16];
            r[..8].copy_from_slice(&title.to_be_bytes());
            r[8] = 0x11;
            r
        };
        let key = [n as u8 + 1; 16];
        (
            g::data_nca_ticketed(4, title, rid, &key, &files(tag)),
            Some((format!("{}.tik", hex(&rid)), g::ticket(keys, &key))),
        )
    } else {
        (g::data_nca(4, title, &files(tag)), None)
    };
    let meta = g::meta_nca(
        0x82,
        title,
        ver << 16,
        Some(app),
        &[g::content_id_of(&name)],
    );
    let nca = format!("{name}.nca");
    let cnmt = format!("{cnmt_name}.cnmt.nca");
    let mut parts: Vec<(&str, Vec<u8>)> = vec![(&nca, data), (&cnmt, meta)];
    if let Some((n, t)) = &extra {
        parts.push((n, t.clone()));
    }
    std::fs::write(path, g::pfs0(&parts)).unwrap();
}

#[test]
fn the_files_attached_are_paired_by_title_id_and_indexed_from_the_aoc_base() {
    let d = tmp("plan");
    let k = keys();
    dlc_nsp(&d.join("games/dlc1.nsp"), &k, APP, 1, 1, "one", false);
    dlc_nsp(&d.join("games/dlc2.nsp"), &k, APP, 2, 2, "two", true);
    let list = vec![d.join("games/dlc2.nsp"), d.join("games/dlc1.nsp")];
    let base = dlc::aoc_base(None, APP);
    let lines = std::sync::Mutex::new(Vec::new());
    let say = |l: &str| lines.lock().unwrap().push(l.to_string());
    let chosen = dlc::plan(&list, &k, APP, base, &say).unwrap();
    assert_eq!(
        chosen.iter().map(|c| c.index).collect::<Vec<_>>(),
        vec![1, 2],
        "in index order whatever the order attached"
    );
    assert_eq!(chosen[1].add_on.version, Some(2 << 16));
    assert!(chosen[1].add_on.ticket && chosen[1].add_on.rights_id);
    let text = lines.lock().unwrap().join("\n");
    assert!(
        text.contains("index 2") && text.contains("opened with its ticket"),
        "{text}"
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_dlc_of_another_game_is_refused_by_name_and_both_ids() {
    let d = tmp("other");
    let k = keys();
    dlc_nsp(
        &d.join("games/Other Game DLC.nsp"),
        &k,
        OTHER,
        1,
        0,
        "x",
        false,
    );
    let base = dlc::aoc_base(None, APP);
    let e = dlc::plan(
        &[d.join("games/Other Game DLC.nsp")],
        &k,
        APP,
        base,
        &say_nothing,
    )
    .expect_err("another game's DLC")
    .to_string();
    assert!(
        e.contains("Other Game DLC.nsp")
            && e.contains("010000000000A001")
            && e.contains("0100000000009000")
            && e.contains("0100000000002000"),
        "{e}"
    );
    assert!(e.contains("refused"), "{e}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_dlc_without_its_ticket_or_outside_the_engines_range_is_refused() {
    let d = tmp("refuse");
    let k = keys();
    let base = dlc::aoc_base(None, APP);
    // a rights-id DLC .nsp whose .tik is missing
    dlc_nsp(&d.join("games/noticket.nsp"), &k, APP, 3, 0, "x", true);
    let mut parts = std::fs::read(d.join("games/noticket.nsp")).unwrap();
    // rebuild the same package without its ticket: the meta and the NCA only
    parts.clear();
    let title = APP + 0x1003;
    let rid = {
        let mut r = [0u8; 16];
        r[..8].copy_from_slice(&title.to_be_bytes());
        r[8] = 0x11;
        r
    };
    let nca = g::data_nca_ticketed(4, title, rid, &[4; 16], &files("x"));
    let meta = g::meta_nca(
        0x82,
        title,
        0,
        Some(APP),
        &[g::content_id_of("ee000000000000000000000000000001")],
    );
    std::fs::write(
        d.join("games/noticket.nsp"),
        g::pfs0(&[
            ("ee000000000000000000000000000001.nca", nca),
            ("ee000000000000000000000000000002.cnmt.nca", meta),
        ]),
    )
    .unwrap();
    let e = dlc::plan(&[d.join("games/noticket.nsp")], &k, APP, base, &say_nothing)
        .expect_err("no ticket")
        .to_string();
    assert!(e.contains("noticket.nsp") && e.contains("ticket"), "{e}");
    // an add-on content id the engine's 1..=2000 index cannot hold
    dlc_nsp(&d.join("games/far.nsp"), &k, APP, 2001, 0, "x", false);
    let e = dlc::plan(&[d.join("games/far.nsp")], &k, APP, base, &say_nothing)
        .expect_err("index 2001")
        .to_string();
    assert!(e.contains("far.nsp") && e.contains("2000"), "{e}");
    // a file that is not there, and a game file that holds no DLC
    assert!(dlc::plan(&[d.join("games/nope.nsp")], &k, APP, base, &say_nothing).is_err());
    let (f, empty) = g::sample_files();
    std::fs::write(
        d.join("games/base.nsp"),
        g::pfs0(&[(
            "p.nca",
            g::program_nca(g::exefs(b"M"), &g::romfs(&f, &empty)),
        )]),
    )
    .unwrap();
    let e = dlc::plan(&[d.join("games/base.nsp")], &k, APP, base, &say_nothing)
        .expect_err("not a DLC file")
        .to_string();
    assert!(
        e.contains("base.nsp") && e.contains("no add-on content"),
        "{e}"
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_same_dlc_in_two_files_keeps_the_newer_version() {
    let d = tmp("dup");
    let k = keys();
    dlc_nsp(&d.join("games/old.nsp"), &k, APP, 1, 1, "old", false);
    dlc_nsp(&d.join("games/new.nsp"), &k, APP, 1, 3, "new", false);
    let base = dlc::aoc_base(None, APP);
    let chosen = dlc::plan(
        &[d.join("games/old.nsp"), d.join("games/new.nsp")],
        &k,
        APP,
        base,
        &say_nothing,
    )
    .unwrap();
    assert_eq!(chosen.len(), 1);
    assert_eq!(chosen[0].container.file_name().unwrap(), "new.nsp");
    assert_eq!(chosen[0].add_on.version, Some(3 << 16));
    // and the other way round
    let chosen = dlc::plan(
        &[d.join("games/new.nsp"), d.join("games/old.nsp")],
        &k,
        APP,
        base,
        &say_nothing,
    )
    .unwrap();
    assert_eq!(chosen[0].container.file_name().unwrap(), "new.nsp");
    std::fs::remove_dir_all(&d).unwrap();
}

fn chosen_two(d: &Path, k: &Keys) -> Vec<Chosen> {
    dlc_nsp(&d.join("games/dlc1.nsp"), k, APP, 1, 1, "one", false);
    dlc_nsp(&d.join("games/dlc2.nsp"), k, APP, 2, 2, "two", true);
    dlc::plan(
        &[d.join("games/dlc1.nsp"), d.join("games/dlc2.nsp")],
        k,
        APP,
        dlc::aoc_base(None, APP),
        &say_nothing,
    )
    .unwrap()
}

#[test]
fn directarchive_descriptors_are_written_mounted_and_read_back_by_index() {
    let d = tmp("direct");
    let k = keys();
    let chosen = chosen_two(&d, &k);
    let aoc = d.join("games/0100000000002000/aoc");
    let written = dlc::write(&chosen, &aoc, &k, Some(&d), &say_nothing, &|| false).unwrap();
    assert_eq!(written.len(), 2);
    for (w, tag) in written.iter().zip(["one", "two"]) {
        assert!(w.direct && w.refused.is_none(), "{w:?}");
        assert!(
            w.ivfc_master.is_some(),
            "the IVFC chain of a small DLC is recomputed: {w:?}"
        );
        let image = aoc.join(format!("{}.img", w.index));
        let sc: Sidecar = read_sidecar(&sidecar_path(&image)).unwrap();
        assert_eq!(sc.flags & FLAG_AOC, FLAG_AOC);
        assert_eq!(sc.flags & FLAG_MERGED, 0);
        assert_eq!(sc.title_id, w.title_id);
        // the container is stored relative to Documents, never absolute
        assert!(sc.container.starts_with("games/"), "{}", sc.container);
        let m = Mount::open(
            &d,
            &sidecar_path(&image),
            k.clone(),
            hc_vfs::direct::Config::default(),
        )
        .unwrap();
        let index = romfs_nca::image_index(&image).unwrap();
        let v = index
            .iter()
            .find(|e| e.0.trim_start_matches('/') == "version.txt")
            .expect("version.txt");
        let mut buf = vec![0u8; v.3 as usize];
        assert_eq!(m.read_image_at(v.2, &mut buf).unwrap(), buf.len());
        assert_eq!(buf, tag.as_bytes());
    }
    // a repeat build with the same DLC keeps the descriptors as they are, with the same report
    let inode = |p: &std::path::Path| {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(p).unwrap();
        (m.ino(), m.mtime(), m.mtime_nsec())
    };
    let before = inode(&aoc.join("1.img"));
    let again = dlc::write(&chosen, &aoc, &k, Some(&d), &say_nothing, &|| false).unwrap();
    assert_eq!(inode(&aoc.join("1.img")), before, "kept, not rewritten");
    for (a, w) in again.iter().zip(&written) {
        assert_eq!(
            (a.direct, a.files, a.image_len, &a.ivfc_master),
            (w.direct, w.files, w.image_len, &w.ivfc_master)
        );
    }
    // the image of a DLC no longer attached goes, and so does its sidecar; the others stay
    let gone = dlc::prune(&aoc, &[2]);
    assert_eq!(gone, vec![1]);
    assert!(
        !aoc.join("1.img").exists()
            && !aoc.join("1.img.src").exists()
            && !aoc.join("1.img.inputs.json").exists()
    );
    assert!(aoc.join("2.img").exists() && aoc.join("2.img.src").exists());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_container_outside_documents_falls_back_to_the_full_image_with_the_same_files() {
    let d = tmp("full");
    let k = keys();
    let chosen = chosen_two(&d, &k);
    let elsewhere = tmp("elsewhere");
    let aoc = d.join("games/0100000000002000/aoc");
    // DirectArchive asked, but Documents is another folder: refused by name, the full image written
    let written = dlc::write(&chosen, &aoc, &k, Some(&elsewhere), &say_nothing, &|| false).unwrap();
    for w in &written {
        assert!(!w.direct, "{w:?}");
        assert!(w.refused.as_deref().is_some_and(|r| !r.is_empty()), "{w:?}");
        let image = aoc.join(format!("{}.img", w.index));
        assert!(
            !sidecar_path(&image).exists(),
            "a full image has no sidecar"
        );
        assert_eq!(
            &std::fs::read(&image).unwrap()[..8],
            ibuilder_nup::romfs::MAGIC
        );
        assert!(
            romfs_nca::image_index(&image)
                .unwrap()
                .iter()
                .any(|e| e.0.trim_start_matches('/') == "contents.dat")
        );
    }
    // the same DLC without DirectArchive asked: the same full image, byte for byte
    let again = tmp("again");
    let aoc2 = again.join("aoc");
    dlc::write(&chosen, &aoc2, &k, None, &say_nothing, &|| false).unwrap();
    for w in &written {
        assert_eq!(
            std::fs::read(aoc.join(format!("{}.img", w.index))).unwrap(),
            std::fs::read(aoc2.join(format!("{}.img", w.index))).unwrap()
        );
    }
    // a descriptor left by an earlier build is gone once the full image replaces it
    dlc::write(&chosen, &aoc, &k, Some(&d), &say_nothing, &|| false).unwrap();
    assert!(sidecar_path(&aoc.join("1.img")).exists());
    dlc::write(&chosen, &aoc, &k, None, &say_nothing, &|| false).unwrap();
    assert!(
        !sidecar_path(&aoc.join("1.img")).exists(),
        "the sidecar of the replaced descriptor must go"
    );
    for p in [d, elsewhere, again] {
        std::fs::remove_dir_all(&p).unwrap();
    }
}

#[test]
fn a_cancelled_write_stops_between_dlc() {
    let d = tmp("cancel");
    let k = keys();
    let chosen = chosen_two(&d, &k);
    let e = dlc::write(&chosen, &d.join("aoc"), &k, None, &say_nothing, &|| true)
        .expect_err("cancelled");
    assert!(matches!(e, ibuilder_nup::Error::Cancelled));
    std::fs::remove_dir_all(&d).unwrap();
}
