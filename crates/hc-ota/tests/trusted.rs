//! Packs de profils (`IBOTA001`) vérifiés contre les éditeurs de confiance de l'utilisateur, et contre rien d'autre.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use hc_ota::hex::hex_lower;
use hc_ota::host::TrustList;
use hc_ota::{
    TrustedError, install_trusted, public_key, registry, verify_trusted, verify_trusted_bytes,
};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p =
            std::env::temp_dir().join(format!("hc-ota-trusted-{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn p(&self) -> &Path {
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
    let mut s = [0u8; 32];
    for (i, b) in s.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(29).wrapping_add(tag).wrapping_add(5);
    }
    s
}

fn tsv(title: &str, rev: u32) -> String {
    format!(
        "title_id\t{title}\nprogram_id\t{title}\nname\tJeu\nbuild\tv{rev}\t1.0.{rev}\tmain=0ee96256d3227e970838deb330e21b35\nmodules\tmain subsdk0 sdk\n"
    )
}

fn make_pack(dir: &Path, seed: &[u8; 32], rev: u32) -> PathBuf {
    let games = dir.join("src");
    fs::create_dir_all(games.join("0100AAAAAAAAAAAA")).unwrap();
    fs::write(
        games.join("0100AAAAAAAAAAAA/game.tsv"),
        tsv("0100AAAAAAAAAAAA", rev),
    )
    .unwrap();
    let m = hc_ota::manifest_from_dir(&games, Some("Lot"), rev).unwrap();
    let out = dir.join(format!("lot-{rev}.ibota"));
    hc_ota::write_pack(&out, &m, seed).unwrap();
    out
}

fn trust_with(seeds: &[(&str, [u8; 32])]) -> TrustList {
    let mut t = TrustList::empty();
    for (name, s) in seeds {
        t.add(name, &hex_lower(&public_key(s)), 1).unwrap();
    }
    t
}

#[test]
fn a_pack_signed_by_a_trusted_publisher_is_accepted_and_names_it() {
    let tmp = Tmp::new("ok");
    let pack = make_pack(tmp.p(), &seed(1), 3);
    let trust = trust_with(&[("Autre", seed(9)), ("Moi", seed(1))]);
    let ok = verify_trusted(&pack, &trust).unwrap();
    assert_eq!(ok.publisher.name, "Moi");
    assert_eq!(ok.manifest.profiles.len(), 1);
    assert_eq!(ok.manifest.profiles[0].title_id, "0100AAAAAAAAAAAA");
}

#[test]
fn nobody_trusted_or_another_key_is_refused_closed() {
    let tmp = Tmp::new("closed");
    let pack = make_pack(tmp.p(), &seed(1), 3);
    for trust in [TrustList::empty(), trust_with(&[("Autre", seed(9))])] {
        match verify_trusted(&pack, &trust) {
            Err(TrustedError::NoTrustedSigner { .. }) => {}
            other => panic!("devait être refusé: {other:?}"),
        }
    }
}

#[test]
fn a_key_outside_the_trust_list_does_not_authenticate_a_pack() {
    // une graine connue de tous (celle des tests de ota.rs): un pack qu'elle signe n'est accepté que si l'utilisateur a mis sa clé dans sa liste
    let dev =
        hc_ota::hex::unhex32("68632d6f74612d6465762d736565642d76312d30303030303030303030303030")
            .unwrap();
    let tmp = Tmp::new("dev");
    let pack = make_pack(tmp.p(), &dev, 3);
    assert!(matches!(
        verify_trusted(&pack, &trust_with(&[("Moi", seed(1))])),
        Err(TrustedError::NoTrustedSigner { .. })
    ));
    assert!(
        hc_ota::verify(&pack, &public_key(&dev)).is_ok(),
        "le format, lui, reste lisible avec la clé de son signataire (les outils)"
    );
}

#[test]
fn a_publisher_added_by_fingerprint_only_cannot_be_recognised() {
    let tmp = Tmp::new("fp");
    let pack = make_pack(tmp.p(), &seed(1), 3);
    let mut trust = TrustList::empty();
    trust
        .add(
            "Empreinte seule",
            &hc_ota::host::fingerprint(&public_key(&seed(1))),
            1,
        )
        .unwrap();
    match verify_trusted(&pack, &trust) {
        Err(TrustedError::NoTrustedSigner {
            listed: 0,
            without_key: 1,
        }) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_tampered_pack_is_refused_even_from_a_trusted_publisher() {
    let tmp = Tmp::new("tamper");
    let pack = make_pack(tmp.p(), &seed(1), 3);
    let trust = trust_with(&[("Moi", seed(1))]);
    let mut bytes = fs::read(&pack).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF; // un octet du dernier profil
    assert!(matches!(
        verify_trusted_bytes(&bytes, &trust),
        Err(TrustedError::Pack(_))
    ));
    // pas un pack du tout: la forme est refusée avant de parler d'éditeurs
    let junk = vec![b'x'; 300];
    assert!(matches!(
        verify_trusted_bytes(&junk, &trust),
        Err(TrustedError::Pack(_))
    ));
}

#[test]
fn installing_writes_the_profile_and_the_registry_and_refuses_an_older_one() {
    let tmp = Tmp::new("install");
    let docs = tmp.p().join("Documents");
    fs::create_dir_all(&docs).unwrap();
    let trust = trust_with(&[("Moi", seed(1))]);

    let v3 = verify_trusted(&make_pack(tmp.p(), &seed(1), 3), &trust).unwrap();
    let done = install_trusted(&docs, &v3, 1_700_000_000).unwrap();
    assert_eq!(done.record.profiles[0].action, "create");
    assert!(
        docs.join("profile-packs/0100AAAAAAAAAAAA/game.tsv")
            .is_file()
    );
    let reg = registry(&docs);
    assert_eq!(reg.len(), 1);
    assert_eq!(
        (
            reg[0].title.as_str(),
            reg[0].version,
            reg[0].publisher_name.as_str()
        ),
        ("Lot", 3, "Moi")
    );

    // le même pack une seconde fois: « inchangé », une seule ligne au registre
    install_trusted(&docs, &v3, 1_700_000_100).unwrap();
    assert_eq!(registry(&docs).len(), 1);

    // une révision plus récente remplace; une plus ancienne est refusée sans rien écrire
    let v4 = verify_trusted(&make_pack(tmp.p(), &seed(1), 4), &trust).unwrap();
    assert_eq!(
        install_trusted(&docs, &v4, 1_700_000_200)
            .unwrap()
            .record
            .profiles[0]
            .action,
        "replace"
    );
    let before = fs::read(docs.join("profile-packs/0100AAAAAAAAAAAA/game.tsv")).unwrap();
    let older = verify_trusted(&make_pack(tmp.p(), &seed(1), 2), &trust).unwrap();
    assert!(install_trusted(&docs, &older, 1_700_000_300).is_err());
    assert_eq!(
        fs::read(docs.join("profile-packs/0100AAAAAAAAAAAA/game.tsv")).unwrap(),
        before
    );
    assert_eq!(registry(&docs)[0].version, 4);
}
