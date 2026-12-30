//! Profile packs (`ibuilder_profiles_*`) and JKSV saves (`ibuilder_jksv_*`) through the C seam.

use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};

use hc_ota::hex::hex_lower;
use hc_ota::host::TrustList;
use ibuilder_ffi::packs::*;

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn text(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_str()
        .unwrap()
        .to_string()
}

fn root(tag: &str) -> PathBuf {
    let r = std::env::temp_dir().join(format!("ibuilder-ffi-packs-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&r);
    fs::create_dir_all(&r).unwrap();
    r
}

fn seed(tag: u8) -> [u8; 32] {
    let mut s = [0u8; 32];
    for (i, b) in s.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(tag).wrapping_add(3);
    }
    s
}

fn tsv(rev: u32) -> String {
    format!(
        "title_id\t0100AAAAAAAAAAAA\nprogram_id\t0100AAAAAAAAAAAA\nname\tJeu\nbuild\tv{rev}\t1.0.{rev}\tmain=0ee96256d3227e970838deb330e21b35\nmodules\tmain subsdk0 sdk\n"
    )
}

fn pack(dir: &Path, seed: &[u8; 32], rev: u32) -> PathBuf {
    let games = dir.join("src");
    fs::create_dir_all(games.join("0100AAAAAAAAAAAA")).unwrap();
    fs::write(games.join("0100AAAAAAAAAAAA/game.tsv"), tsv(rev)).unwrap();
    let m = hc_ota::manifest_from_dir(&games, Some("Lot"), rev).unwrap();
    let out = dir.join(format!("lot-{rev}.ibota"));
    hc_ota::write_pack(&out, &m, seed).unwrap();
    out
}

fn trusted_json(seed: &[u8; 32]) -> String {
    let mut t = TrustList::empty();
    t.add("Moi", &hex_lower(&hc_ota::public_key(seed)), 1)
        .unwrap();
    t.to_json()
}

#[test]
fn a_profile_pack_through_the_ffi() {
    let r = root("profiles");
    let docs = r.join("Documents");
    fs::create_dir_all(&docs).unwrap();
    let p = pack(&r, &seed(1), 3);
    let (d, p) = (c(docs.to_str().unwrap()), c(p.to_str().unwrap()));
    let trusted = c(&trusted_json(&seed(1)));
    let mut buf = vec![0 as c_char; 8192];

    // nobody trusted (NULL, empty, or another publisher): refused closed, with the reason, nothing written
    let (empty, other) = (c(""), c(&trusted_json(&seed(9))));
    for t in [std::ptr::null(), empty.as_ptr(), other.as_ptr()] {
        let rc = unsafe {
            ibuilder_profiles_assess(
                d.as_ptr(),
                t,
                p.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        assert_eq!(rc, E_PACK_UNTRUSTED, "{}", text(&buf));
        assert!(text(&buf).contains("éditeur"), "{}", text(&buf));
        let rc = unsafe {
            ibuilder_profiles_install(
                d.as_ptr(),
                t,
                p.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        assert_eq!(rc, E_PACK_UNTRUSTED);
    }
    assert!(
        !hc_ota::profiles_dir(&docs).exists() && !docs.join("games").exists(),
        "a refused pack writes nothing"
    );

    // assess: what it is, what it would do
    let need = unsafe {
        ibuilder_profiles_assess(
            d.as_ptr(),
            trusted.as_ptr(),
            p.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    assert!(need > 0, "{}", text(&buf));
    let j: serde_json::Value = serde_json::from_str(&text(&buf)).unwrap();
    assert_eq!(need as usize, text(&buf).len());
    assert_eq!(j["title"], "Lot");
    assert_eq!(j["publisher_name"], "Moi");
    assert_eq!(j["profiles"][0]["action"], "create");
    assert_eq!(j["installable"], true);
    assert!(
        !hc_ota::profiles_dir(&docs).exists() && !docs.join("games").exists(),
        "assess writes nothing"
    );

    // install, then the list
    let rc = unsafe {
        ibuilder_profiles_install(
            d.as_ptr(),
            trusted.as_ptr(),
            p.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    assert_eq!(rc, 0, "{}", text(&buf));
    assert!(
        hc_ota::profiles_dir(&docs)
            .join("0100AAAAAAAAAAAA/game.tsv")
            .is_file()
    );
    assert!(
        !docs.join("games").exists(),
        "profile packs must never create ghost game folders under Documents/games"
    );
    let need =
        unsafe { ibuilder_profiles_installed(d.as_ptr(), buf.as_mut_ptr(), buf.len() as i32) };
    let j: serde_json::Value = serde_json::from_str(&text(&buf)).unwrap();
    assert_eq!(need as usize, text(&buf).len());
    assert_eq!(j["packs"][0]["title"], "Lot");
    assert_eq!(j["packs"][0]["profiles"][0]["action"], "create");

    // an older pack is refused as a whole, and assess says so before
    let old = c(pack(&r, &seed(1), 2).to_str().unwrap());
    let rc = unsafe {
        ibuilder_profiles_assess(
            d.as_ptr(),
            trusted.as_ptr(),
            old.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    assert!(rc > 0);
    let j: serde_json::Value = serde_json::from_str(&text(&buf)).unwrap();
    assert_eq!(j["installable"], false);
    assert_eq!(j["profiles"][0]["action"], "refused");
    assert_eq!(
        unsafe {
            ibuilder_profiles_install(
                d.as_ptr(),
                trusted.as_ptr(),
                old.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        },
        E_PACK
    );

    // a file that is not a pack, a NULL argument
    let junk = r.join("junk.ibota");
    fs::write(&junk, vec![b'x'; 300]).unwrap();
    let rc = unsafe {
        ibuilder_profiles_assess(
            d.as_ptr(),
            trusted.as_ptr(),
            c(junk.to_str().unwrap()).as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    assert_eq!(rc, E_PACK);
    assert_eq!(
        unsafe {
            ibuilder_profiles_assess(
                std::ptr::null(),
                trusted.as_ptr(),
                p.as_ptr(),
                buf.as_mut_ptr(),
                8,
            )
        },
        -1
    );
    let _ = fs::remove_dir_all(&r);
}

#[test]
fn jksv_export_then_import_round_trips_and_refuses_a_hostile_zip() {
    let r = root("jksv");
    let save = r.join("save");
    fs::create_dir_all(save.join("sub/deeper")).unwrap();
    fs::write(save.join("GameData.bin"), vec![7u8; 5000]).unwrap();
    fs::write(save.join("sub/deeper/slot1.dat"), b"hello").unwrap();
    fs::write(save.join(".DS_Store"), b"junk").unwrap();
    let zip = r.join("JKSV/Mon Jeu/2026-11-29.zip");
    let mut buf = vec![0 as c_char; 256];

    let rc = unsafe {
        ibuilder_jksv_export(
            c(save.to_str().unwrap()).as_ptr(),
            c(zip.to_str().unwrap()).as_ptr(),
            buf.as_mut_ptr(),
            256,
        )
    };
    assert_eq!(rc, 0, "{}", text(&buf));
    assert_eq!(text(&buf), "files=2 bytes=5005");
    assert!(zip.is_file() && !Path::new(&format!("{}.part", zip.display())).exists());

    // the entries are at the root of the archive, as JKSV writes them
    let mut z = ibuilder_mods::zip::Zip::open(&zip).unwrap();
    let mut names: Vec<_> = z.members.iter().map(|m| m.name.clone()).collect();
    names.sort();
    assert_eq!(names, ["GameData.bin", "sub/deeper/slot1.dat"]);
    assert_eq!(z.read(1).unwrap().len() + z.read(0).unwrap().len(), 5005);

    let dest = r.join("incoming");
    let rc = unsafe {
        ibuilder_jksv_import(
            c(zip.to_str().unwrap()).as_ptr(),
            c(dest.to_str().unwrap()).as_ptr(),
            buf.as_mut_ptr(),
            256,
        )
    };
    assert_eq!(rc, 0, "{}", text(&buf));
    assert_eq!(text(&buf), "files=2 bytes=5005");
    assert_eq!(
        fs::read(dest.join("GameData.bin")).unwrap(),
        vec![7u8; 5000]
    );
    assert_eq!(
        fs::read(dest.join("sub/deeper/slot1.dat")).unwrap(),
        b"hello"
    );

    // a folder (JKSV without zip) imports the same way
    let dest2 = r.join("incoming2");
    let rc = unsafe {
        ibuilder_jksv_import(
            c(save.to_str().unwrap()).as_ptr(),
            c(dest2.to_str().unwrap()).as_ptr(),
            buf.as_mut_ptr(),
            256,
        )
    };
    assert_eq!(rc, 0, "{}", text(&buf));
    assert!(dest2.join("sub/deeper/slot1.dat").is_file() && !dest2.join(".DS_Store").exists());

    // an empty save is refused, a non-empty destination is refused, a zip that is not one is refused (and its folder removed)
    let empty = r.join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert_eq!(
        unsafe {
            ibuilder_jksv_export(
                c(empty.to_str().unwrap()).as_ptr(),
                c(r.join("e.zip").to_str().unwrap()).as_ptr(),
                buf.as_mut_ptr(),
                256,
            )
        },
        -4
    );
    assert!(text(&buf).contains("aucune sauvegarde"));
    assert_eq!(
        unsafe {
            ibuilder_jksv_import(
                c(zip.to_str().unwrap()).as_ptr(),
                c(dest.to_str().unwrap()).as_ptr(),
                buf.as_mut_ptr(),
                256,
            )
        },
        -4
    );
    let notzip = r.join("not.zip");
    fs::write(&notzip, vec![b'z'; 100]).unwrap();
    let d3 = r.join("incoming3");
    assert_eq!(
        unsafe {
            ibuilder_jksv_import(
                c(notzip.to_str().unwrap()).as_ptr(),
                c(d3.to_str().unwrap()).as_ptr(),
                buf.as_mut_ptr(),
                256,
            )
        },
        -4
    );
    assert!(!d3.exists());
    let _ = fs::remove_dir_all(&r);
}

#[test]
fn jksv_import_refuses_an_entry_that_leaves_the_folder() {
    let r = root("hostile");
    // a zip written by hand with the name `../escape.txt` (the writer never produces one: the test writes the raw archive through the same ZipWriter, which does not police names)
    let zip = r.join("hostile.zip");
    {
        use ibuilder_export::zip::{Content, ZipWriter};
        let mut z = ZipWriter::new(fs::File::create(&zip).unwrap());
        z.add(
            "../escape.txt",
            0o100644,
            0,
            Content::Bytes(b"pwned"),
            &mut |_| {},
        )
        .unwrap();
        z.finish().unwrap();
    }
    let dest = r.join("in/dest");
    let mut buf = vec![0 as c_char; 512];
    let rc = unsafe {
        ibuilder_jksv_import(
            c(zip.to_str().unwrap()).as_ptr(),
            c(dest.to_str().unwrap()).as_ptr(),
            buf.as_mut_ptr(),
            512,
        )
    };
    assert_eq!(rc, -4);
    assert!(
        text(&buf).contains("hors de la sauvegarde"),
        "{}",
        text(&buf)
    );
    assert!(!r.join("in/escape.txt").exists() && !dest.exists());
    let _ = fs::remove_dir_all(&r);
}

/// macOS zips UTF-8 names without the flag that says so; Windows tools write them in an old code page, which nobody can read back for sure.
#[test]
fn jksv_import_keeps_accented_names_without_the_utf8_flag() {
    use ibuilder_export::zip::{Content, ZipWriter};
    let r = root("names");
    let zip_of = |file: &str, names: [&str; 2], code_page: bool| {
        let mut z = ZipWriter::new(Vec::new());
        for n in names {
            z.add(n, 0o100644, 0, Content::Bytes(n.as_bytes()), &mut |_| {})
                .unwrap();
        }
        let mut b = z.finish().unwrap();
        for i in 0..b.len() - 4 {
            if b[i..i + 4] == *b"PK\x01\x02" {
                b[i + 8..i + 10].fill(0); // no flag
                if code_page {
                    b[i + 46] = 0x90; // « É » of code page 850
                }
            }
        }
        let p = r.join(file);
        fs::write(&p, b).unwrap();
        p
    };
    let dest = r.join("in");
    let mac = zip_of("mac.zip", ["セーブ1.dat", "セーブ2.dat"], false);
    assert_eq!(jksv_import(&mac, &dest).unwrap().0, 2);
    for n in ["セーブ1.dat", "セーブ2.dat"] {
        assert_eq!(fs::read(dest.join(n)).unwrap(), n.as_bytes());
    }
    let win = zip_of("win.zip", ["Elodie", "Eve"], true);
    let e = jksv_import(&win, &r.join("in2")).unwrap_err().to_string();
    assert!(e.contains("illisible") && !r.join("in2").exists(), "{e}");
    let _ = fs::remove_dir_all(&r);
}

/// Packs of format readers: the question is asked, the pack installed, listed, put back and removed.
#[test]
fn format_readers_through_the_c_seam() {
    use ibuilder_ffi::readers::*;
    let r = root("readers");
    let docs = c(r.join("Documents").to_str().unwrap());
    let mut buf = vec![0 as c_char; 64 << 10];
    let make = |version: u32| {
        let text =
            "ibr 1\nreader arc 1 \"Archive\"\nmatch magic 0 \"ARC!\"\nscan file[4..] as \"all\"\n";
        let b =
            hc_ota::readers::assemble("Lot", version, "2026-12-24", vec![text.into()], &seed(9));
        let p = r.join(format!("{version}.ibreaders"));
        fs::write(&p, b.unwrap()).unwrap();
        c(p.to_str().unwrap())
    };
    let (one, two) = (make(1), make(2));
    let me = c(&trusted_json(&seed(9)));
    let other = c(&trusted_json(&seed(4)));
    let json = |buf: &[c_char]| -> serde_json::Value { serde_json::from_str(&text(buf)).unwrap() };
    let cap = buf.len() as i32;
    unsafe {
        let b = buf.as_mut_ptr();
        // an unknown publisher: told, not refused; then refused if installed anyway
        assert!(ibuilder_readers_assess(docs.as_ptr(), other.as_ptr(), one.as_ptr(), b, cap) > 0);
        let v = json(&buf);
        assert_eq!(
            (v["trusted"].as_bool(), v["others_trusted"].as_u64()),
            (Some(false), Some(1))
        );
        assert_eq!(v["publisher_key"], hex_lower(&hc_ota::public_key(&seed(9))));
        assert_eq!(v["readers"][0]["name"], "arc");
        for t in [other.as_ptr(), std::ptr::null()] {
            let rc = ibuilder_readers_install(docs.as_ptr(), t, one.as_ptr(), b, cap);
            assert_eq!(rc, E_PACK_UNTRUSTED);
        }
        assert!(!r.join("Documents").exists());

        let install =
            |p: &CString| ibuilder_readers_install(docs.as_ptr(), me.as_ptr(), p.as_ptr(), b, cap);
        assert!(install(&one) > 0 && install(&two) > 0);
        assert_eq!(install(&one), E_PACK, "older than the installed one");
        assert!(
            text(&buf).starts_with("older\nla version 2"),
            "{}",
            text(&buf)
        );
        assert!(ibuilder_readers_assess(docs.as_ptr(), me.as_ptr(), two.as_ptr(), b, cap) > 0);
        assert_eq!(json(&buf)["replaces"], 2);
        let publisher = c(json(&buf)["publisher"].as_str().unwrap());
        let state = |buf: &mut [c_char]| {
            assert!(
                ibuilder_readers_installed(docs.as_ptr(), me.as_ptr(), buf.as_mut_ptr(), cap) > 0
            );
            json(buf)["packs"].clone()
        };
        let v = state(&mut buf);
        assert_eq!(
            (&v[0]["version"], &v[0]["previous"]),
            (&2.into(), &1.into())
        );
        assert_eq!(
            (&v[0]["trusted_name"], &v[0]["created"]),
            (&"Moi".into(), &"2026-12-24".into())
        );
        assert!(ibuilder_readers_remove(docs.as_ptr(), publisher.as_ptr(), 1, b, cap) >= 0);
        assert_eq!(state(&mut buf)[0]["version"], 1);
        assert!(ibuilder_readers_remove(docs.as_ptr(), publisher.as_ptr(), 0, b, cap) >= 0);
        assert_eq!(state(&mut buf).as_array().unwrap().len(), 0);
        let bad = c("../x");
        assert_eq!(
            ibuilder_readers_remove(docs.as_ptr(), bad.as_ptr(), 0, b, cap),
            E_PACK
        );
        assert!(ibuilder_readers_remove(std::ptr::null(), bad.as_ptr(), 0, b, cap) < 0);
    }
    let _ = fs::remove_dir_all(&r);
}
