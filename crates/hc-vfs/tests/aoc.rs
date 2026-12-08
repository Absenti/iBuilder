//! Add-on content (DLC) in a container: `add_on_content`, `logical_aoc_romfs`, the ticket of each rights id, and the mount through `direct`.  Synthetic containers
//! (`hc_vfs::testgen`: test keys, never Nintendo's); the real files are in `docs/DLC.md` (MK8D's SuperXCI, South Park's six DLC `.nsp`).

use hc_keys::Keys;
use hc_vfs::direct::{Config, DirectRomFs, Spec};
use hc_vfs::extract::{self, Opened, Options};
use hc_vfs::testgen as g;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const APP: u64 = 0x0100_0000_0000_2000;
const DLC1: u64 = APP + 0x1001;
const DLC2: u64 = APP + 0x1002;

fn tmp(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("hc-vfs-aoc-{}-{tag}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn dlc_files(tag: &str) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("contents.dat", g::pattern(9, 3000)),
        ("version.txt", tag.as_bytes().to_vec()),
    ]
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A SuperXCI: the programme, its meta, and two add-on contents (one PublicData like MK8D's, one Data), each with its AddOnContent meta; the first has no rights id, the second
/// has its own ticket and its own title key.
fn superxci(dir: &Path, keys: &Keys) -> PathBuf {
    let names = [
        "aa000000000000000000000000000001",
        "aa000000000000000000000000000002",
        "bb000000000000000000000000000001",
        "bb000000000000000000000000000002",
    ];
    let rid2 = [0x77u8; 16];
    let key2 = [0x5Au8; 16];
    let (files, empty) = g::sample_files();
    let program = g::program_nca(g::exefs(b"MAIN"), &g::romfs(&files, &empty));
    let d1 = g::data_nca(5, DLC1, &dlc_files("one"));
    let d2 = g::data_nca_ticketed(4, DLC2, rid2, &key2, &dlc_files("two"));
    let m1 = g::meta_nca(
        0x82,
        DLC1,
        0x10000,
        Some(APP),
        &[g::content_id_of(names[0])],
    );
    let m2 = g::meta_nca(
        0x82,
        DLC2,
        0x20000,
        Some(APP),
        &[g::content_id_of(names[1])],
    );
    let app_meta = g::meta_nca(0x80, APP, 0, None, &[]);
    let tik = format!("{}.tik", hex(&rid2));
    let secure = g::hfs0(&[
        ("prog.nca", program),
        (&format!("{}.nca", names[0]), d1),
        (&format!("{}.nca", names[1]), d2),
        (&format!("{}.cnmt.nca", names[2]), m1),
        (&format!("{}.cnmt.nca", names[3]), m2),
        ("app.cnmt.nca", app_meta),
        (&tik, g::ticket(keys, &key2)),
    ]);
    let mut img = vec![0u8; 0x1000];
    img[0x100..0x104].copy_from_slice(b"HEAD");
    g::put64(&mut img, 0x130, 0x1000);
    img.extend_from_slice(&g::hfs0(&[("secure", secure)]));
    let p = dir.join("super.xci");
    std::fs::write(&p, img).unwrap();
    p
}

fn keys() -> Keys {
    Keys::parse(&g::keys_text_with_titlekek()).unwrap()
}

#[test]
fn a_superxci_lists_its_add_on_contents_with_their_application_and_version() {
    let d = tmp("list");
    let keys = keys();
    let c = Opened::open(&superxci(&d, &keys), &keys, &Options::default()).unwrap();
    let list = extract::add_on_content(&c, &keys, &Options::default()).unwrap();
    assert_eq!(list.len(), 2, "{list:#?}");
    let (a, b) = (&list[0], &list[1]);
    assert_eq!(
        (
            a.title_id,
            a.application,
            a.application_from_meta,
            a.version
        ),
        (DLC1, APP, true, Some(0x10000))
    );
    assert_eq!(
        (
            b.title_id,
            b.application,
            b.application_from_meta,
            b.version
        ),
        (DLC2, APP, true, Some(0x20000))
    );
    assert!(!a.rights_id && a.romfs_error.is_none(), "{a:#?}");
    // the second is opened with the ticket of ITS rights id
    assert!(b.rights_id && b.ticket && b.romfs_error.is_none(), "{b:#?}");
    assert_eq!(a.romfs, Some(g::romfs(&dlc_files("one"), &[]).len() as u64));
    assert_eq!(extract::default_application(DLC1), APP);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn each_add_on_content_reads_back_its_own_files_through_the_mount() {
    let d = tmp("mount");
    let keys = Arc::new(keys());
    let x = superxci(&d, &keys);
    for (title, tag) in [(DLC1, "one"), (DLC2, "two")] {
        let want = g::romfs(&dlc_files(tag), &[]);
        let spec = Spec {
            container: x.clone(),
            update: None,
            aoc: Some(title),
            title: None,
        };
        let m = DirectRomFs::open_with(
            &spec,
            keys.clone(),
            Config {
                block: 4096,
                ..Config::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(m.len() as usize, want.len());
        assert_eq!(m.identity().source.title_id, title);
        let mut got = vec![0u8; want.len()];
        let mut done = 0;
        while done < got.len() {
            done += m.read_at(done as u64, &mut got[done..]).unwrap();
        }
        assert_eq!(got, want, "{title:016X}");
    }
    // the programme of the same container is still its own RomFS: the add-on content is chosen by title, never by order
    let spec = Spec {
        container: x,
        update: None,
        aoc: None,
        title: None,
    };
    let m = DirectRomFs::open_with(
        &spec,
        keys,
        Config {
            block: 4096,
            ..Config::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(m.identity().source.title_id, g::TITLE);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_title_the_container_does_not_hold_is_refused_by_name() {
    let d = tmp("none");
    let keys = keys();
    let c = Opened::open(&superxci(&d, &keys), &keys, &Options::default()).unwrap();
    let e = extract::logical_aoc_romfs(&c, &keys, &Options::default(), APP + 0x1009)
        .err()
        .expect("no such add-on content");
    assert!(e.to_string().contains("0100000000003009"), "{e}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_rights_id_without_its_ticket_is_reported_not_guessed() {
    let d = tmp("noticket");
    let keys = keys();
    // the same DLC .nsp without its .tik: the key area is empty, so no key can be right
    let rid = [0x66u8; 16];
    let nca = g::data_nca_ticketed(4, DLC2, rid, &[0x5A; 16], &dlc_files("two"));
    let nsp = d.join("dlc.nsp");
    std::fs::write(
        &nsp,
        g::pfs0(&[("cc000000000000000000000000000001.nca", nca)]),
    )
    .unwrap();
    let c = Opened::open(&nsp, &keys, &Options::default()).unwrap();
    let list = extract::add_on_content(&c, &keys, &Options::default()).unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].rights_id && !list[0].ticket, "{:?}", list[0]);
    assert!(list[0].romfs_error.is_some(), "{:?}", list[0]);
    assert!(
        !list[0].application_from_meta,
        "no meta: the application is guessed from the id"
    );
    assert_eq!(list[0].application, APP);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_container_with_no_add_on_content_lists_none() {
    let d = tmp("game");
    let keys = keys();
    let (files, empty) = g::sample_files();
    let nsp = d.join("game.nsp");
    std::fs::write(
        &nsp,
        g::pfs0(&[(
            "prog.nca",
            g::program_nca(g::exefs(b"MAIN"), &g::romfs(&files, &empty)),
        )]),
    )
    .unwrap();
    let c = Opened::open(&nsp, &keys, &Options::default()).unwrap();
    assert!(
        extract::add_on_content(&c, &keys, &Options::default())
            .unwrap()
            .is_empty()
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_ivfc_chain_of_each_add_on_content_verifies_and_a_flipped_byte_is_named() {
    let d = tmp("ivfc");
    let keys = keys();
    let c = Opened::open(&superxci(&d, &keys), &keys, &Options::default()).unwrap();
    for t in [DLC1, DLC2] {
        let r = extract::verify_aoc_ivfc(&c, &keys, &Options::default(), t).unwrap();
        assert!(r.master_ok && r.levels == 2, "{t:016X}: {r:?}");
    }
    // the same NCA with one ciphertext byte of its data flipped (CTR: the plain byte flips too)
    let mut nca = g::data_nca(4, DLC1, &dlc_files("one"));
    nca[0xC00 + 0x4000 + 0x300] ^= 1;
    let nsp = d.join("bad.nsp");
    std::fs::write(
        &nsp,
        g::pfs0(&[("dd000000000000000000000000000001.nca", nca)]),
    )
    .unwrap();
    let bad = Opened::open(&nsp, &keys, &Options::default()).unwrap();
    let e = extract::verify_aoc_ivfc(&bad, &keys, &Options::default(), DLC1)
        .expect_err("a flipped byte must fail");
    assert!(e.to_string().contains("IVFC"), "{e}");
    std::fs::remove_dir_all(&d).unwrap();
}
