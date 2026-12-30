//! A container that holds several games (a collection's "SuperNSP": one base CNMT `0x80` and one update CNMT `0x81` per application, some with a second
//! programme `application + 1`), read one application at a time, each merged with **its own** update.  Synthetic containers (`hc_vfs::testgen`: test keys,
//! never Nintendo's).
//!
//! The fixture is built so the old choosers go wrong: title B's update comes first in the file and ties with A's on every format score (so "the best CTR-Ex
//! update" is B's), and A carries a complete sub-programme `A + 1` larger than any other programme (so "the largest complete programme" is a sub-programme
//! no base CNMT lists).

use hc_vfs::direct::{DirectRomFs, Spec};
use hc_vfs::extract::{self, Error, Opened, Options, ROMFS_IMG};
use hc_vfs::testgen as g;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const A: u64 = 0x0100_0000_000A_0000;
const B: u64 = 0x0100_0000_000B_0000;

fn tmp(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("hc-vfs-multi-{}-{tag}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A: the larger game (a 300 KB padding file), update 5.0.0, with a sub-programme; B: smaller, update 3.0.0.
fn sets() -> (g::TitleSet, g::TitleSet) {
    (
        g::title_set(A, "a0", "Game A", 300_000, 0x50000, true),
        g::title_set(B, "b0", "Game B", 1_000, 0x30000, false),
    )
}

/// B's update first, then the rest of B, then A: on a tie the old chooser took the first.
fn collection(dir: &Path, a: &g::TitleSet, b: &g::TitleSet) -> PathBuf {
    let mut entries = b.update_entries();
    entries.extend([b.base.clone(), b.control.clone(), b.base_meta.clone()]);
    entries.extend(a.entries());
    let p = dir.join("Collection.nsp");
    std::fs::write(&p, g::pfs0_owned(&entries)).unwrap();
    p
}

fn romfs(out: &Path) -> Vec<u8> {
    std::fs::read(out.join(ROMFS_IMG)).unwrap()
}

/// The bug, in its two-file form: `--nsp GameA.nsp --update Collection.nsp`.  The base file names one application, so the update is that title's, never
/// the "best" CTR-Ex update of the collection (B's, which the base file does not even hold).  Before the fix: title B, B's update, B's image.
#[test]
fn an_update_file_of_several_titles_is_paired_with_the_title_of_the_base() {
    let (a, b) = sets();
    let dir = tmp("two-files");
    let coll = collection(&dir, &a, &b);
    let base = dir.join("Game A.nsp");
    std::fs::write(
        &base,
        g::pfs0_owned(&[a.base.clone(), a.control.clone(), a.base_meta.clone()]),
    )
    .unwrap();
    let out = dir.join("out");
    let r = extract::extract_with_update(&base, &coll, &g::keys(), &out).unwrap();
    assert_eq!(
        r.title_id, A,
        "the base's title, not the collection's other one"
    );
    let m = r.merge.as_ref().expect("merged");
    assert_eq!(m.update, a.update.0, "A's own update");
    assert_eq!(m.base, a.base.0);
    assert_eq!(r.version, Some(0x50000));
    assert_eq!(romfs(&out), a.image);
    std::fs::remove_dir_all(&dir).ok();
}

/// The bug, in its one-file form: with no title, a collection builds its largest application (A: base + its own update), merged with A's update — never B's
/// update (first in the file), never A's sub-programme (the largest complete programme, which no base CNMT lists).  Before the fix: the full read took the
/// sub-programme, the merged read B.
#[test]
fn a_collection_builds_its_largest_application_with_its_own_update_by_default() {
    let (a, b) = sets();
    let dir = tmp("default");
    let coll = collection(&dir, &a, &b);
    let keys = g::keys();
    let c = Opened::open(&coll, &keys, &Options::default()).unwrap();
    assert_eq!(
        extract::default_application_id(&c, &keys, &Options::default()),
        Some(A)
    );
    assert!(extract::has_embedded_update_for(&coll, &keys, None));

    let out = dir.join("merged");
    let r = extract::extract_with_update(&coll, &coll, &keys, &out).unwrap();
    assert_eq!(r.title_id, A);
    assert_eq!(r.merge.as_ref().unwrap().update, a.update.0);
    assert_eq!(r.merge.as_ref().unwrap().base, a.base.0);
    assert_eq!(r.version, Some(0x50000));
    assert_eq!(romfs(&out), a.image);

    // the base alone (no update asked): A's base programme, not the sub-programme
    let plain = dir.join("plain");
    let r = extract::extract_to(&coll, &keys, &plain).unwrap();
    assert_eq!(r.title_id, A);
    assert_eq!(r.program, a.base.0);
    assert_eq!(romfs(&plain), a.base_image);

    // the positioned streams DirectArchive mounts make the same choices
    let l = extract::logical_merged_romfs(&c, &c, &keys, &Options::default()).unwrap();
    assert_eq!(l.source().title_id, A);
    assert_eq!(l.source().update.as_deref(), Some(a.update.0.as_str()));
    std::fs::remove_dir_all(&dir).ok();
}

/// `Options::title` reads each application with its own update, through every path: the extraction, the logical stream, a DirectArchive mount.
#[test]
fn each_application_of_a_collection_is_read_with_its_own_update() {
    let (a, b) = sets();
    let dir = tmp("each");
    let coll = collection(&dir, &a, &b);
    let keys = g::keys();
    let c = Opened::open(&coll, &keys, &Options::default()).unwrap();
    for set in [&a, &b] {
        let opts = Options::default().for_title(Some(set.app));
        assert!(extract::has_embedded_update_for(
            &coll,
            &keys,
            Some(set.app)
        ));
        let out = dir.join(format!("{:016X}", set.app));
        let r = extract::extract_with_update_with(&coll, &coll, &keys, &out, &opts).unwrap();
        assert_eq!(r.title_id, set.app);
        let m = r.merge.as_ref().unwrap();
        assert_eq!(
            (m.base.as_str(), m.update.as_str()),
            (set.base.0.as_str(), set.update.0.as_str())
        );
        assert_eq!(r.version, Some(set.update_version));
        assert_eq!(romfs(&out), set.image, "{:016X}", set.app);
        assert_eq!(
            std::fs::read(out.join("control.nacp")).unwrap(),
            g::nacp_named(&set.name),
            "its own control data"
        );

        let l = extract::logical_merged_romfs(&c, &c, &keys, &opts).unwrap();
        let mut got = vec![0u8; l.len() as usize];
        l.read_at(0, &mut got).unwrap();
        assert_eq!(got, set.image);

        let spec = Spec {
            container: coll.clone(),
            update: Some(coll.clone()),
            aoc: None,
            title: Some(set.app),
        };
        let m = DirectRomFs::open(&spec, Arc::new(g::keys())).unwrap();
        assert_eq!(m.identity().source.title_id, set.app);
        let mut got = vec![0u8; m.len() as usize];
        assert_eq!(m.read_at(0, &mut got).unwrap(), got.len());
        assert_eq!(got, set.image);
    }

    // a sub-programme is reachable by its own id, alone (no base of its id to merge over), with the version of the CNMT that lists it
    let sub = A + 1;
    assert!(!extract::has_embedded_update_for(&coll, &keys, Some(sub)));
    let out = dir.join("sub");
    let r = extract::extract_to_with(&coll, &keys, &out, &Options::default().for_title(Some(sub)))
        .unwrap();
    assert_eq!(r.title_id, sub);
    assert_eq!(r.program, a.sub.as_ref().unwrap().0);
    assert_eq!(r.version, Some(0x50000));
    std::fs::remove_dir_all(&dir).ok();
}

/// The listing: one entry per base CNMT, with its programmes, its update's version, its name and what building it reads.
#[test]
fn applications_lists_each_title_with_its_update_and_name() {
    let (a, b) = sets();
    let dir = tmp("list");
    let coll = collection(&dir, &a, &b);
    let keys = g::keys();
    let c = Opened::open(&coll, &keys, &Options::default()).unwrap();
    let apps = extract::applications(&c, &keys, &Options::default());
    assert_eq!(
        apps.iter().map(|x| x.title_id).collect::<Vec<_>>(),
        vec![A, B]
    );
    let (la, lb) = (&apps[0], &apps[1]);
    assert_eq!(la.name.as_deref(), Some("Game A"));
    assert_eq!(lb.name.as_deref(), Some("Game B"));
    assert_eq!(
        (la.update_version, lb.update_version),
        (Some(0x50000), Some(0x30000))
    );
    assert!(la.default && !lb.default);
    assert_eq!(la.base.as_deref(), Some(a.base.0.as_str()));
    assert_eq!(la.update.as_deref(), Some(a.update.0.as_str()));
    assert_eq!(lb.update.as_deref(), Some(b.update.0.as_str()));
    let ids: Vec<(u64, bool, bool)> = la
        .programs
        .iter()
        .map(|p| (p.title_id, p.from_update, p.ctr_ex))
        .collect();
    assert_eq!(
        ids,
        vec![(A, false, false), (A, true, true), (A + 1, true, false)],
        "base, its update, the sub-programme the update lists"
    );
    assert_eq!(lb.programs.len(), 2);
    std::fs::remove_dir_all(&dir).ok();
}

/// A title the container does not hold is refused by name, with the applications it does hold.
#[test]
fn an_unknown_title_is_refused_by_name() {
    let (a, b) = sets();
    let dir = tmp("unknown");
    let coll = collection(&dir, &a, &b);
    let opts = Options::default().for_title(Some(0x0100_0000_000C_0000));
    let err = extract::extract_with_update_with(&coll, &coll, &g::keys(), &dir.join("o"), &opts)
        .unwrap_err();
    match &err {
        Error::NoSuchTitle {
            title,
            applications,
        } => {
            assert_eq!(*title, 0x0100_0000_000C_0000);
            assert_eq!(applications, &vec![A, B]);
        }
        e => panic!("{e}"),
    }
    let text = err.to_string();
    assert!(
        text.contains("01000000000C0000") && text.contains("01000000000A0000"),
        "{text}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A container of one application reads exactly as before: naming its title changes nothing, byte for byte.
#[test]
fn a_container_of_one_application_reads_the_same_with_or_without_its_title() {
    let (a, _) = sets();
    let dir = tmp("one");
    let one = dir.join("One.nsp");
    std::fs::write(&one, g::pfs0_owned(&a.entries())).unwrap();
    let keys = g::keys();
    let c = Opened::open(&one, &keys, &Options::default()).unwrap();
    assert_eq!(
        extract::default_application_id(&c, &keys, &Options::default()),
        None
    );
    let plain = extract::extract_with_update(&one, &one, &keys, &dir.join("plain")).unwrap();
    let named = extract::extract_with_update_with(
        &one,
        &one,
        &keys,
        &dir.join("named"),
        &Options::default().for_title(Some(A)),
    )
    .unwrap();
    assert_eq!(
        (plain.title_id, &plain.program),
        (named.title_id, &named.program)
    );
    assert_eq!(romfs(&dir.join("plain")), romfs(&dir.join("named")));
    assert_eq!(romfs(&dir.join("plain")), a.image);
    std::fs::remove_dir_all(&dir).ok();
}

/// The other two-file form: `--nsp Collection.nsp --update GameB-update.nsp`.  The update file names one title, so that title is built (its base from the
/// collection), not the collection's default.
#[test]
fn an_update_file_of_one_title_names_the_title_of_a_collection() {
    let (a, b) = sets();
    let dir = tmp("update-names");
    let coll = collection(&dir, &a, &b);
    let upd = dir.join("Game B Update.nsp");
    std::fs::write(&upd, g::pfs0_owned(&b.update_entries())).unwrap();
    let out = dir.join("out");
    let r = extract::extract_with_update(&coll, &upd, &g::keys(), &out).unwrap();
    assert_eq!(r.title_id, B);
    assert_eq!(r.merge.as_ref().unwrap().base, b.base.0);
    assert_eq!(romfs(&out), b.image);
    std::fs::remove_dir_all(&dir).ok();
}

/// One game, base + update in one file, with no title named: its own programme is built, never its sub-programme `A + 1` (the largest complete
/// programme, which the old choosers took: `resolve_title` only restricted a container of several applications).
#[test]
fn a_single_game_file_never_builds_its_sub_programme() {
    let (a, _) = sets();
    let dir = tmp("one-sub");
    let one = dir.join("One.nsp");
    std::fs::write(&one, g::pfs0_owned(&a.entries())).unwrap();
    let keys = g::keys();
    let r = extract::extract_to(&one, &keys, &dir.join("plain")).unwrap();
    assert_eq!(r.title_id, A);
    assert_eq!(r.program, a.base.0);
    assert_eq!(romfs(&dir.join("plain")), a.base_image);
    let c = Opened::open(&one, &keys, &Options::default()).unwrap();
    let l = extract::logical_romfs(&c, &keys, &Options::default()).unwrap();
    assert_eq!(l.source().title_id, A);
    std::fs::remove_dir_all(&dir).ok();
}

/// Base + update in one file hold two controls of the title (same key generation, the base's first): the merge writes the update's own (the one its
/// CNMT `0x81` lists), not the base's stale `control.nacp`.
#[test]
fn a_merge_in_one_file_writes_the_updates_control() {
    let (a, _) = sets();
    let dir = tmp("one-control");
    let control2 = (
        format!("a0{:030x}.nca", 7),
        g::retitled(g::control_nca(&g::nacp_named("Game A v2")), A),
    );
    let patch_meta = (
        a.patch_meta.0.clone(),
        g::meta_nca(
            0x81,
            A | 0x800,
            a.update_version,
            Some(A),
            &[g::content_id_of(&a.update.0), g::content_id_of(&control2.0)],
        ),
    );
    let one = dir.join("One.nsp");
    std::fs::write(
        &one,
        g::pfs0_owned(&[
            a.base.clone(),
            a.control.clone(),
            a.base_meta.clone(),
            a.update.clone(),
            control2.clone(),
            patch_meta,
        ]),
    )
    .unwrap();
    let r = extract::extract_with_update(&one, &one, &g::keys(), &dir.join("out")).unwrap();
    assert_eq!(r.control.as_deref(), Some(control2.0.as_str()));
    std::fs::remove_dir_all(&dir).ok();
}

/// A programme NCA of `title` with a plain (not CTR-Ex) RomFS holding `files`, and its ExeFS saying `tag`.
fn programme(title: u64, tag: &[u8], files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    g::retitled(g::program_nca(g::exefs(tag), &g::romfs(files, &[])), title)
}

fn nca_name(n: u32) -> String {
    format!("{n:032x}.nca")
}

fn meta(n: u32, kind: u8, id: u64, app: Option<u64>, contents: &[u32]) -> (String, Vec<u8>) {
    let ids: Vec<[u8; 16]> = contents
        .iter()
        .map(|c| g::content_id_of(&nca_name(*c)))
        .collect();
    let version = if kind == 0x81 { 0x10000 } else { 0 };
    (
        format!("{n:032x}.cnmt.nca"),
        g::meta_nca(kind, id, version, app, &ids),
    )
}

fn write_nsp(path: &Path, entries: &[(String, Vec<u8>)]) {
    std::fs::write(path, g::pfs0_owned(entries)).unwrap();
}

/// A container whose update is a whole programme (no CTR-Ex delta), listed by its patch CNMT: the update is found in it, as a delta one is.
#[test]
fn a_full_update_inside_the_container_is_found() {
    let dir = tmp("full-update");
    let coll = dir.join("Game.nsp");
    let new = vec![("v.txt", b"new".to_vec())];
    write_nsp(
        &coll,
        &[
            // the base is the larger of the two: read alone, the container gives it
            (
                nca_name(1),
                programme(A, b"OLD", &[("v.txt", vec![7u8; 200_000])]),
            ),
            (nca_name(2), programme(A, b"NEW", &new)),
            meta(3, 0x80, A, None, &[1]),
            meta(4, 0x81, A | 0x800, Some(A), &[2]),
        ],
    );
    let keys = g::keys();
    assert!(extract::has_embedded_update_for(&coll, &keys, None));
    assert!(extract::has_embedded_update_for(&coll, &keys, Some(A)));
    let out = dir.join("out");
    let r = extract::extract_with_update(&coll, &coll, &keys, &out).unwrap();
    assert_eq!(r.program, nca_name(2));
    assert_eq!(r.version, Some(0x10000));

    // without the patch CNMT nothing says it is an update
    let plain = dir.join("Plain.nsp");
    write_nsp(
        &plain,
        &[
            (nca_name(1), programme(A, b"OLD", &new)),
            meta(3, 0x80, A, None, &[1]),
        ],
    );
    assert!(!extract::has_embedded_update_for(&plain, &keys, None));
    std::fs::remove_dir_all(&dir).ok();
}

/// An update given apart replaces the one the base container carries: a programme the embedded one touches and the given one does not is read from the base alone,
/// and one only the embedded update added is not there (`nx_extract --list` reads the base by its Application meta).
#[test]
fn an_update_given_apart_is_the_only_one_the_other_programmes_are_read_with() {
    let dir = tmp("apart");
    let files = vec![("v.txt", b"x".to_vec())];
    let base = dir.join("Base.nsp");
    write_nsp(
        &base,
        &[
            (nca_name(1), programme(A, b"MAIN", &files)),
            (nca_name(2), programme(A + 1, b"SUB", &files)),
            (nca_name(3), programme(A + 1, b"SUB-EMBEDDED", &files)),
            (nca_name(4), programme(A + 2, b"ADDED-EMBEDDED", &files)),
            meta(5, 0x80, A, None, &[1, 2]),
            meta(6, 0x81, A | 0x800, Some(A), &[3, 4]),
        ],
    );
    let update = dir.join("Update.nsp");
    write_nsp(
        &update,
        &[
            (nca_name(7), programme(A, b"MAIN-2", &files)),
            meta(8, 0x81, A | 0x800, Some(A), &[7]),
        ],
    );
    let keys = g::keys();
    let open = |p: &Path| Opened::open(p, &keys, &Options::default()).unwrap();
    let (base, update) = (open(&base), open(&update));
    let flags = |update: Option<&Opened>| -> Vec<(u16, bool, bool)> {
        extract::discover_sibling_programs(&base, update, A, &keys, &Options::default())
            .iter()
            .map(|s| (s.index, s.in_base, s.in_update))
            .collect()
    };
    assert_eq!(flags(Some(&update)), [(1, true, false)]);
    // its own embedded update still counts when no other is given
    assert_eq!(flags(None), [(1, true, true), (2, false, true)]);
    std::fs::remove_dir_all(&dir).ok();
}

/// The integrity layer of a compressed RomFS lies under the compression: its hashes are of the stored bytes, and checking them is no damage.
#[test]
fn a_compressed_romfs_passes_the_integrity_check_it_was_written_with() {
    let dir = tmp("ivfc-lz4");
    let (files, empty) = g::sample_files();
    let plain = g::romfs(&files, &empty);
    let nsp = dir.join("lz4.nsp");
    let nca = g::compressed_program_nca_hashed(g::exefs(b"MAIN"), &plain, 0x1000);
    write_nsp(&nsp, &[(nca_name(1), nca.clone())]);
    let keys = g::keys();
    let out = dir.join("out");
    let opts = Options::default()
        .with_ivfc_verification()
        .allowing_damaged();
    let r = extract::extract_to_with(&nsp, &keys, &out, &opts).unwrap();
    assert_eq!(r.damaged, Vec::<String>::new());
    assert!(r.ivfc.expect("checked").master_ok);
    assert_eq!(romfs(&out), plain);

    // one stored byte changed (the RomFS section ends the NCA): the check says so
    let mut bad = nca;
    let at = bad.len() - 0x200;
    bad[at] ^= 1;
    write_nsp(&nsp, &[(nca_name(1), bad)]);
    let opts = Options::default().with_ivfc_verification();
    let e = extract::extract_to_with(&nsp, &keys, &dir.join("bad"), &opts);
    assert!(e.is_err(), "{e:?}");
    std::fs::remove_dir_all(&dir).ok();
}
