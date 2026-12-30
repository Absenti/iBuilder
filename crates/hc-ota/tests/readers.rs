//! Packs de lecteurs de formats (`IBRDRS01`): signature d'abord, tout vérifié avant d'écrire, éditeurs de confiance, version d'avant gardée.

use std::fs;
use std::path::{Path, PathBuf};

use hc_ota::hex::hex_lower;
use hc_ota::host::{TrustList, fingerprint};
use hc_ota::readers::{
    self, DIR, HEADER, Plan, ReadersPack, SIG_DOMAIN, assemble, install, installed, load, plan,
    remove, revert, verify, verify_bytes,
};
use hc_ota::{ed25519, public_key};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("hc-ota-readers-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn files(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.0.join(DIR))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }
}
impl std::ops::Deref for Tmp {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Une graine jetable (le dépôt ne contient aucune clé d'éditeur).
fn seed(tag: u8) -> [u8; 32] {
    std::array::from_fn(|i| (i as u8).wrapping_mul(31).wrapping_add(tag))
}

fn trust(tags: &[u8]) -> TrustList {
    let mut l = TrustList::empty();
    for t in tags {
        l.add(
            &format!("éditeur {t}"),
            &hex_lower(&public_key(&seed(*t))),
            1,
        )
        .unwrap();
    }
    l
}

fn text(name: &str, magic: &str) -> String {
    format!(
        "ibr 1\nreader {name} 1 \"Archive {name}\"\nmatch magic 0 \"{magic}\"\nscan file[4..] as \"all\"\n"
    )
}

fn pack(tag: u8, version: u32, names: &[&str]) -> Vec<u8> {
    let texts = names.iter().map(|n| text(n, "ABCD")).collect();
    assemble("Lecteurs", version, "2026-12-24", texts, &seed(tag)).unwrap()
}

fn read(bytes: &[u8]) -> ReadersPack {
    verify_bytes(bytes).unwrap()
}

fn why<T: std::fmt::Debug>(r: hc_ota::Result<T>) -> String {
    r.unwrap_err().to_string()
}

/// un pack dont le manifeste est ce qu'on veut, bien signé dans le domaine `domain`
fn signed(json: &[u8], domain: &[u8]) -> Vec<u8> {
    let key = public_key(&seed(1));
    let sig = ed25519::sign(&seed(1), &[domain, &key, json].concat());
    [
        b"IBRDRS01\x01\0\0\0",
        (json.len() as u32).to_le_bytes().as_slice(),
        &key,
        &sig,
        json,
    ]
    .concat()
}

#[test]
fn a_pack_says_who_signed_it_and_what_it_reads() {
    let p = read(&pack(1, 3, &["abc", "xyz"]));
    assert_eq!(p.publisher, fingerprint(&public_key(&seed(1))));
    assert_eq!((p.version, p.created.as_str()), (3, "2026-12-24"));
    let names: Vec<&str> = p.readers.iter().map(|r| r.name()).collect();
    assert_eq!(names, ["abc", "xyz"]);
}

#[test]
fn one_changed_byte_one_missing_or_one_more_refuses_the_pack() {
    let good = pack(1, 1, &["abc"]);
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 1;
        assert!(verify_bytes(&bad).is_err(), "byte {i}");
        assert!(verify_bytes(&good[..i]).is_err(), "cut at {i}");
    }
    assert!(verify_bytes(&[good.as_slice(), b"\n"].concat()).is_err());
}

#[test]
fn the_manifest_is_read_after_the_signature_and_held_to_its_rules() {
    let of = |readers: serde_json::Value, version: u32, format: &str| {
        serde_json::json!({ "format": format, "title": "T", "version": version, "created": "2026-12-24", "readers": readers }).to_string()
    };
    let abc = text("abc", "ABCD");
    let good = of(serde_json::json!([abc]), 1, readers::FORMAT);
    assert!(verify_bytes(&signed(good.as_bytes(), SIG_DOMAIN)).is_ok());
    // a signature made for an engine or for profiles is worth nothing here
    for domain in [b"IBHOST02 manifest v1\n", b"IBOTA001 manifest v1\n"] {
        assert!(why(verify_bytes(&signed(good.as_bytes(), domain))).contains("signature"));
    }
    // JSON nobody could read, badly signed: the signature is what is refused
    let mut bad = signed(b"{oups", SIG_DOMAIN);
    assert!(why(verify_bytes(&bad)).contains("JSON"));
    bad[60] ^= 1;
    assert!(why(verify_bytes(&bad)).contains("signature"));
    for (json, said) in [
        (
            of(serde_json::json!([abc]), 1, "ibreaders/2"),
            "Mets l'app à jour",
        ),
        (of(serde_json::json!([abc]), 0, readers::FORMAT), "version"),
        (of(serde_json::json!([]), 1, readers::FORMAT), "0 lecteurs"),
        (
            of(serde_json::json!([abc, abc]), 1, readers::FORMAT),
            "s'appellent",
        ),
        (
            of(
                serde_json::json!([abc, "ibr 1\nreader x 1 \"X\"\n"]),
                1,
                readers::FORMAT,
            ),
            "lecteur n° 2",
        ),
        (
            of(
                serde_json::json!([abc.replace("ibr 1", "ibr 9")]),
                1,
                readers::FORMAT,
            ),
            "lecteur n° 1",
        ),
        (good.replace("\"title\"", "\"more\":1,\"title\""), "JSON"),
    ] {
        let e = why(verify_bytes(&signed(json.as_bytes(), SIG_DOMAIN)));
        assert!(e.contains(said), "{said}: {e}");
    }
    // the tool is held to them too
    assert!(assemble("T", 0, "2026-12-24", vec![abc.clone()], &seed(1)).is_err());
    assert!(assemble("T\n", 1, "2026-12-24", vec![abc], &seed(1)).is_err());
}

#[test]
fn a_pack_of_somebody_unknown_writes_nothing() {
    let docs = Tmp::new("unknown");
    let p = read(&pack(1, 1, &["abc"]));
    for t in [trust(&[]), trust(&[2])] {
        assert!(why(install(&docs, &p, &t)).contains("confiance"));
    }
    assert!(!docs.join(DIR).exists());
}

#[test]
fn installed_replaced_put_back_and_removed() {
    let docs = Tmp::new("life");
    let t = trust(&[1]);
    let (one, two) = (
        read(&pack(1, 1, &["abc"])),
        read(&pack(1, 2, &["abc", "xyz"])),
    );
    let fp = one.publisher.clone();
    let names = |trusted: &[&str]| -> Vec<String> {
        let (r, _) = load(&docs, trusted);
        r.iter().map(|r| r.name().to_string()).collect()
    };
    assert_eq!(install(&docs, &one, &t).unwrap(), Plan::Create);
    assert_eq!(names(&[&fp]), ["abc"]);
    assert!(revert(&docs, &fp).is_err(), "nothing before the first one");
    assert_eq!(install(&docs, &one, &t).unwrap(), Plan::Unchanged);
    assert_eq!(install(&docs, &two, &t).unwrap(), Plan::Replace(1));
    assert_eq!(names(&[&fp]), ["abc", "xyz"]);
    // neither an older one, nor another one of the same number
    assert!(why(install(&docs, &one, &t)).contains("version 2"));
    assert!(install(&docs, &read(&pack(1, 2, &["other"])), &t).is_err());
    assert_eq!(names(&[&fp]), ["abc", "xyz"]);

    assert_eq!(revert(&docs, &fp).unwrap(), 1);
    let (list, refused) = installed(&docs);
    assert_eq!(
        (list[0].pack.version, list[0].previous, refused.len()),
        (1, Some(2), 0)
    );
    assert_eq!(revert(&docs, &fp).unwrap(), 2);
    assert_eq!(docs.files().len(), 2, "no temporary file left");

    // the publisher is not trusted any more: the pack stays, and is not used
    assert!(names(&[]).is_empty());
    let (_, notes) = load(&docs, &["ed25519:00"]);
    assert!(notes[0].contains("confiance"), "{notes:?}");
    remove(&docs, &fp).unwrap();
    assert!(docs.files().is_empty() && installed(&docs).0.is_empty());
    remove(&docs, &fp).unwrap();
    assert!(remove(&docs, "../x").is_err());
}

#[test]
fn two_publishers_may_not_give_the_same_reader() {
    let docs = Tmp::new("two");
    let t = trust(&[1, 2]);
    install(&docs, &read(&pack(1, 1, &["abc"])), &t).unwrap();
    let p = read(&pack(2, 1, &["abc"]));
    assert!(why(plan(&docs, &p)).contains("abc") && install(&docs, &p, &t).is_err());
    install(&docs, &read(&pack(2, 1, &["xyz"])), &t).unwrap();
    assert_eq!(installed(&docs).0.len(), 2);

    // nor by going back to a version that gave a reader the other publisher gives since
    let docs = Tmp::new("two-back");
    let (one, two) = (
        read(&pack(1, 1, &["abc", "xyz"])),
        read(&pack(1, 2, &["abc"])),
    );
    for p in [&one, &two, &read(&pack(2, 1, &["xyz"]))] {
        install(&docs, p, &t).unwrap();
    }
    let e = revert(&docs, &one.publisher).unwrap_err();
    assert!(e.kind() == "name" && e.to_string().contains("xyz"), "{e}");
    assert_eq!(
        installed(&docs).0.iter().map(|i| i.pack.version).max(),
        Some(2)
    );
    remove(&docs, &read(&pack(2, 1, &["xyz"])).publisher).unwrap();
    assert_eq!(revert(&docs, &one.publisher).unwrap(), 1);
}

/// What is in the folder is checked again at every build: only a whole, signed pack under its publisher's name counts.
#[test]
fn a_file_touched_after_the_installation_is_not_used() {
    let docs = Tmp::new("touched");
    let p = read(&pack(1, 1, &["abc"]));
    let fp = p.publisher.clone();
    install(&docs, &p, &trust(&[1])).unwrap();
    let file = docs.join(DIR).join(&docs.files()[0]);
    let bytes = fs::read(&file).unwrap();
    assert_eq!(verify(&file).unwrap().version, 1);

    let mut bad = bytes.clone();
    bad[HEADER + 20] ^= 1;
    fs::write(&file, &bad).unwrap();
    let (readers, notes) = load(&docs, &[&fp]);
    assert!(readers.is_empty() && notes.len() == 1, "{notes:?}");
    // the pack imported again mends it
    assert_eq!(
        install(&docs, &p, &trust(&[1])).unwrap(),
        Plan::Create,
        "a damaged file is no pack"
    );
    assert_eq!(load(&docs, &[&fp]).0.len(), 1);

    fs::write(docs.join(DIR).join("copy.ibreaders"), &bytes).unwrap();
    let (readers, notes) = load(&docs, &[&fp]);
    assert_eq!((readers.len(), notes.len()), (1, 1), "{notes:?}");
}
