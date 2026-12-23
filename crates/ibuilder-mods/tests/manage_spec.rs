//! The app's side (`ibuilder_mods::manage`): list, switch, delete and import a .zip or a folder, against synthetic mod trees written here.

use flate2::{Compression, write::DeflateEncoder};
use ibuilder_mods::manage::{self, ModInfo};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TID: &str = "0100ABCDEF012000";
const BID: &str = "0102030405060708090A0B0C0D0E0F10";

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "mods-manage-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn docs(&self) -> PathBuf {
        self.0.join("Documents")
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A zip writer: members `(name, bytes, deflate?)`; `corrupt_crc` flips the CRC-32 of the first member.
fn make_zip(path: &Path, members: &[(&str, &[u8], bool)], corrupt_crc: bool) {
    let mut out: Vec<u8> = Vec::new();
    let mut cd: Vec<u8> = Vec::new();
    for (i, (name, data, deflate)) in members.iter().enumerate() {
        let mut crc = crc32fast::hash(data);
        if corrupt_crc && i == 0 {
            crc ^= 1;
        }
        let packed = if *deflate {
            let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        } else {
            data.to_vec()
        };
        let method: u16 = if *deflate { 8 } else { 0 };
        let off = out.len() as u32;
        out.extend_from_slice(&[0x50, 0x4b, 3, 4, 20, 0, 0, 0]);
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        cd.extend_from_slice(&[0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0]);
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&[0, 0, 0, 0]);
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&[0; 12]);
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&[0x50, 0x4b, 5, 6, 0, 0, 0, 0]);
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    fs::write(path, out).unwrap();
}

fn find<'a>(l: &'a [ModInfo], name: &str) -> &'a ModInfo {
    l.iter()
        .find(|m| m.name == name)
        .unwrap_or_else(|| panic!("no mod {name} in {l:?}"))
}

const CHEATS: &str =
    "[Infinite Health]\n04000000 01234560 000003E7\n[Max Coins]\n04000000 01234564 00000063\n";
const PCH: &str =
    "@nsobid-0102030405060708090A0B0C0D0E0F10\n// 60 FPS\n@enabled\n00000200 1F2003D5\n@stop\n";

fn sample_zip(path: &Path) {
    let ips = b"PATCH\x00\x01\x00\x00\x04\xaa\xbb\xcc\xddEOF";
    make_zip(
        path,
        &[
            (
                "atmosphere/contents/0100ABCDEF012000/romfs/data/x.bin",
                b"romfs-x",
                true,
            ),
            (
                "atmosphere/contents/0100ABCDEF012000/cheats/0102030405060708.txt",
                CHEATS.as_bytes(),
                true,
            ),
            (
                "atmosphere/contents/0100ABCDEF012000/exefs/0102030405060708090A0B0C0D0E0F10.ips",
                ips,
                false,
            ),
            (
                "atmosphere/contents/0100222233334444/romfs/other.bin",
                b"other",
                false,
            ),
            (
                "atmosphere/contents/0100111122223333/romfs/other2.bin",
                b"other2",
                false,
            ),
            ("__MACOSX/atmosphere/._junk", b"j", false),
            ("../evil.txt", b"evil", false),
            ("readme.txt", b"hello", false),
        ],
        false,
    );
}

#[test]
fn a_failed_import_leaves_no_staging_folder() {
    // mods.tsv unreadable (not UTF-8): the import fails after the copy, and its .import-* folder used to stay in the game's mods/
    let t = Tmp::new();
    let gdir = t.docs().join("games").join(TID);
    fs::create_dir_all(&gdir).unwrap();
    fs::write(gdir.join("mods.tsv"), [0xffu8, 0xfe, 0x00]).unwrap();
    let zip = t.0.join("My Mods.zip");
    sample_zip(&zip);
    assert!(manage::import_path(&t.docs(), TID, &zip).is_err());
    let left: Vec<String> = fs::read_dir(gdir.join("mods"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !left.iter().any(|n| n.starts_with(".import-")),
        "staging left: {left:?}"
    );
}

#[test]
fn the_same_mod_again_replaces_it_whole() {
    let t = Tmp::new();
    let zip = t.0.join("My Mods.zip");
    sample_zip(&zip);
    let first = manage::import_path(&t.docs(), TID, &zip).unwrap();
    let mods = t.docs().join("games").join(TID).join("mods");
    let stale = mods.join(&first.mods[0]).join("stale.bin");
    fs::write(&stale, b"old").unwrap();
    let again = manage::import_path(&t.docs(), TID, &zip).unwrap();
    assert_eq!(first.mods, again.mods);
    assert!(!stale.exists(), "a file of the old version stayed");
    let left: Vec<String> = fs::read_dir(&mods)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !left.iter().any(|n| n.starts_with(".import-")),
        "left: {left:?}"
    );
}

#[test]
fn import_zip_lists_switches_and_deletes() {
    let t = Tmp::new();
    let zip = t.0.join("My Mods.zip");
    sample_zip(&zip);
    let r = manage::import_path(&t.docs(), TID, &zip).unwrap();
    // a mod with no folder of its own is named after the source
    assert_eq!(r.mods, vec!["My Mods".to_string()]);
    assert_eq!(r.kept, 3, "romfs file, cheat file, ips: {r:?}");
    assert!(
        r.notes.iter().any(|n| n.contains("0100111122223333")),
        "{:?}",
        r.notes
    );
    let root = t
        .docs()
        .join("games")
        .join(TID)
        .join("mods")
        .join("My Mods");
    assert_eq!(fs::read(root.join("romfs/data/x.bin")).unwrap(), b"romfs-x");
    assert!(root.join("cheats/0102030405060708.txt").is_file());
    assert!(!t.0.join("evil.txt").exists() && !t.docs().join("evil.txt").exists());

    let l = manage::list(&t.docs(), TID);
    let m = find(&l, "My Mods");
    assert!(m.enabled, "a new mod is on");
    assert_eq!((m.romfs_files, m.exefs_files, m.cheat_files), (1, 1, 1));
    assert_eq!(
        m.cheats,
        vec![
            ("Infinite Health".to_string(), false),
            ("Max Coins".to_string(), false)
        ]
    );
    assert!(m.bytes > 0);

    manage::set(&t.docs(), TID, "cheat", "My Mods", Some("Max Coins"), true).unwrap();
    manage::set(&t.docs(), TID, "mod", "My Mods", None, false).unwrap();
    let l = manage::list(&t.docs(), TID);
    let m = find(&l, "My Mods");
    assert!(!m.enabled);
    assert_eq!(m.cheats[1], ("Max Coins".to_string(), true));
    let tsv = manage::list_tsv(&t.docs(), TID);
    assert!(tsv.starts_with("mod\tMy Mods\t0\t1\t1\t1\t"), "{tsv}");
    assert!(tsv.contains("cheat\tMy Mods\tMax Coins\t1\n"));
    // the state file is the one the chain reads
    let st = ibuilder_mods::read_state(&ibuilder_mods::store::state_path(&t.docs(), TID)).unwrap();
    assert_eq!(st.mods.get("My Mods"), Some(&false));
    assert_eq!(
        st.cheat
            .get(&("My Mods".to_string(), "Max Coins".to_string())),
        Some(&true)
    );

    manage::delete(&t.docs(), TID, "My Mods").unwrap();
    assert!(manage::list(&t.docs(), TID).is_empty());
    let st = ibuilder_mods::read_state(&ibuilder_mods::store::state_path(&t.docs(), TID)).unwrap();
    assert!(st.mods.is_empty() && st.cheat.is_empty());
}

#[test]
fn import_again_replaces_and_keeps_the_choice() {
    let t = Tmp::new();
    let zip = t.0.join("a.zip");
    sample_zip(&zip);
    manage::import_path(&t.docs(), TID, &zip).unwrap();
    manage::set(&t.docs(), TID, "mod", "a", None, false).unwrap();
    manage::import_path(&t.docs(), TID, &zip).unwrap();
    // already known: its switch is not turned back on behind the player's back
    assert!(!find(&manage::list(&t.docs(), TID), "a").enabled);
    let mods = t.docs().join("games").join(TID).join("mods");
    let left: Vec<_> = fs::read_dir(&mods)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        left,
        vec!["a".to_string()],
        "no staging folder is left behind"
    );
}

#[test]
fn build_ids_leave_out_another_version() {
    let t = Tmp::new();
    let gdir = t.docs().join("games").join(TID);
    fs::create_dir_all(&gdir).unwrap();
    fs::write(gdir.join("build_ids.txt"), format!("main\t{BID}\n")).unwrap();
    let zip = t.0.join("v.zip");
    let other_ips = "atmosphere/contents/0100ABCDEF012000/exefs/FFFFFFFFFFFFFFFF.ips";
    make_zip(
        &zip,
        &[
            (
                "m/exefs/0102030405060708090A0B0C0D0E0F10.ips",
                b"PATCH\x00\x01\x00\x00\x01\xaaEOF",
                false,
            ),
            (other_ips, b"PATCH\x00\x01\x00\x00\x01\xaaEOF", false),
            ("m/exefs/60fps.pchtxt", PCH.as_bytes(), true),
            (
                "n/exefs/old.pchtxt",
                "@nsobid-AAAAAAAAAAAAAAAA\n@enabled\n00000200 1F2003D5\n".as_bytes(),
                false,
            ),
            ("m/cheats/0102030405060708.txt", CHEATS.as_bytes(), false),
            ("m/cheats/FFFFFFFFFFFFFFFF.txt", CHEATS.as_bytes(), false),
        ],
        false,
    );
    let r = manage::import_path(&t.docs(), TID, &zip).unwrap();
    assert_eq!(r.kept, 3, "{r:?}");
    assert!(
        r.notes
            .iter()
            .any(|n| n.contains("3 fichier(s) d'une autre version")),
        "{:?}",
        r.notes
    );
    let l = manage::list(&t.docs(), TID);
    let m = find(&l, "m");
    assert_eq!(m.patches, vec![("60 FPS".to_string(), true)]);
    manage::set(&t.docs(), TID, "patch", "m", Some("60 FPS"), false).unwrap();
    assert_eq!(
        find(&manage::list(&t.docs(), TID), "m").patches,
        vec![("60 FPS".to_string(), false)]
    );
}

#[test]
fn rebuild_is_needed_until_the_chain_records_the_signature() {
    let t = Tmp::new();
    let zip = t.0.join("p.zip");
    make_zip(
        &zip,
        &[("p/exefs/60fps.pchtxt", PCH.as_bytes(), false)],
        false,
    );
    assert!(
        !manage::rebuild_needed(&t.docs(), TID),
        "no mod: nothing to apply"
    );
    manage::import_path(&t.docs(), TID, &zip).unwrap();
    assert!(
        manage::rebuild_needed(&t.docs(), TID),
        "an enabled code patch the last build did not see"
    );
    let sig = ibuilder_mods::exefs_signature(&t.docs(), TID).unwrap();
    fs::write(t.docs().join("games").join(TID).join("mods.applied"), &sig).unwrap();
    assert!(!manage::rebuild_needed(&t.docs(), TID));
    manage::set(&t.docs(), TID, "patch", "p", Some("60 FPS"), false).unwrap();
    assert!(
        manage::rebuild_needed(&t.docs(), TID),
        "a block switched off changes what stage 2 would do"
    );
}

#[test]
fn folder_import_and_refusals() {
    let t = Tmp::new();
    let src = t.0.join("Cool Pack");
    let dir = src.join("mods/contents/0100ABCDEF012000/Big Textures/romfs/tex");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.dds"), b"dds").unwrap();
    fs::write(src.join(".DS_Store"), b"x").unwrap();
    std::os::unix::fs::symlink("/etc", src.join("link")).unwrap();
    let r = manage::import_path(&t.docs(), TID, &src).unwrap();
    assert_eq!(r.mods, vec!["Big Textures".to_string()]);
    assert_eq!(r.kept, 1);

    // not a mod for this game, not a zip, a damaged zip
    let other = t.0.join("o.zip");
    make_zip(
        &other,
        &[("atmosphere/contents/0100999999999999/romfs/a", b"a", false)],
        false,
    );
    let e = manage::import_path(&t.docs(), TID, &other).unwrap_err();
    assert!(
        e.contains("Rien là-dedans n'est un mod pour ce jeu") && e.contains("0100999999999999"),
        "{e}"
    );
    let txt = t.0.join("x.txt");
    fs::write(&txt, b"x").unwrap();
    assert!(
        manage::import_path(&t.docs(), TID, &txt)
            .unwrap_err()
            .contains("ni un .zip ni un dossier")
    );
    let bad = t.0.join("bad.zip");
    make_zip(&bad, &[("m/romfs/a.bin", b"abcdef", true)], true);
    let e = manage::import_path(&t.docs(), TID, &bad).unwrap_err();
    assert!(e.contains("CRC"), "{e}");
    // nothing from the failed import is left
    assert_eq!(manage::list(&t.docs(), TID).len(), 1);
    let mods = t.docs().join("games").join(TID).join("mods");
    assert_eq!(fs::read_dir(&mods).unwrap().count(), 1);
    // a name that would leave the store is refused
    assert!(manage::delete(&t.docs(), TID, "../x").is_err());
    assert!(manage::set(&t.docs(), TID, "mod", "a/b", None, true).is_err());
}

#[test]
fn safe_names() {
    assert_eq!(manage::safe_name("  ..Hidden/One:Two "), "Hidden_One_Two");
    assert_eq!(manage::safe_name("..."), "Mod");
    assert_eq!(manage::safe_name(". .."), "Mod");
    assert_eq!(manage::safe_name(". ."), "Mod");
    assert_eq!(manage::safe_name(" .. "), "Mod");
    assert_eq!(manage::safe_name(" . "), "Mod");
    assert_eq!(manage::safe_name(&"x".repeat(100)).chars().count(), 64);
}

#[test]
fn dot_space_traversal_cannot_wipe_game_or_mods_dir() {
    let t = Tmp::new();
    let game_dir = t.docs().join("games").join(TID);
    let mods_root = game_dir.join("mods");
    let existing = mods_root.join("ExistingMod/romfs");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep.bin"), b"keep").unwrap();
    let sentinel = game_dir.join("settings.tsv");
    fs::write(&sentinel, b"fps\t60\n").unwrap();

    // 1. Zip member with ". .." segment must be refused by zip_entries and never touch game_dir.
    let evil_zip = t.0.join("evil.zip");
    make_zip(&evil_zip, &[(". ../romfs/x", b"boom", false)], false);
    assert!(manage::import_path(&t.docs(), TID, &evil_zip).is_err());
    assert!(sentinel.is_file(), "game settings.tsv must survive");
    assert!(
        existing.join("keep.bin").is_file(),
        "existing mod must survive"
    );

    // 2. Folder named ". ." (or ". ..") imported directly must sanitize to "Mod" and never wipe mods_root.
    for tricky in [". .", ". .."] {
        let dir = t.0.join(tricky);
        let romfs = dir.join("romfs");
        fs::create_dir_all(&romfs).unwrap();
        fs::write(romfs.join("a.bin"), b"ok").unwrap();
        let rep = manage::import_path(&t.docs(), TID, &dir).unwrap();
        assert_eq!(rep.mods, vec!["Mod".to_string()]);
        assert!(
            sentinel.is_file(),
            "game settings.tsv must survive ({tricky})"
        );
        assert!(
            existing.join("keep.bin").is_file(),
            "existing mod must survive ({tricky})"
        );
    }
}

/// A mod folder that is a link to somewhere else (put there by hand in Documents): « Supprimer » removes the link, never
/// what it points to (the deletion goes through `hc_core::path::remove_dir_all_under`, confined to the game's mods folder).
#[cfg(unix)]
#[test]
fn deleting_a_mod_that_is_a_link_keeps_what_it_points_to() {
    let t = Tmp::new();
    let mods_root = t.docs().join("games").join(TID).join("mods");
    fs::create_dir_all(&mods_root).unwrap();
    let outside = t.0.join("outside");
    fs::create_dir_all(outside.join("romfs")).unwrap();
    fs::write(outside.join("romfs/keep.bin"), b"keep").unwrap();
    std::os::unix::fs::symlink(&outside, mods_root.join("Linked")).unwrap();

    manage::delete(&t.docs(), TID, "Linked").unwrap();
    assert!(fs::symlink_metadata(mods_root.join("Linked")).is_err());
    assert!(outside.join("romfs/keep.bin").is_file());
}
