//! `seed.ibseed`: pack → verify → unpack avec CRC correct, puis refus sur CRC cassé, magie
//! fausse, en-tête modifié, fichier tronqué, nom qui sortirait du dossier.

mod common;

use std::fs;

use hc_core::Error;
use hc_core::crc::crc32;
use hc_core::seed::{
    Blob, HEADER, MAGIC, MANIFEST_FILE, VERSION, pack, pack_dir, pack_with_manifest, unpack, verify,
};

use common::TestDir;

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(v)
}

fn fixture(dir: &TestDir) -> Vec<std::path::PathBuf> {
    vec![
        dir.write("prep/shaders-prep.json", b"{\"variants\":3,\"warm\":true}"),
        dir.write("prep/pso_manifest.json", b"[{\"pso\":1},{\"pso\":2}]"),
        dir.write(
            "prep/blob.bin",
            &(0u8..=255).cycle().take(70_000).collect::<Vec<u8>>(),
        ),
    ]
}

#[test]
fn pack_verify_unpack_round_trip() {
    let dir = TestDir::new("seed-roundtrip");
    let files = fixture(&dir);
    let out = dir.join("seed.ibseed");

    let packed = pack(&files, &out).expect("pack");
    assert_eq!(packed.entries.len(), 3);

    // l'en-tête sur le disque est bien celui du format documenté
    let raw = fs::read(&out).unwrap();
    assert_eq!(&raw[..8], &MAGIC);
    assert_eq!(&raw[..8], b"IBSEED01");
    assert_eq!(u32_at(&raw, 8), VERSION);
    assert_eq!(u64_at(&raw, 16) as usize, raw.len());
    assert_eq!(u32_at(&raw, 32), 3);
    assert_eq!(packed.manifest["format"], "ibseed");
    assert_eq!(packed.manifest["entries"].as_array().unwrap().len(), 3);

    // chaque entrée annonce la taille et le CRC des octets d'origine
    for (path, entry) in files.iter().zip(&packed.entries) {
        let data = fs::read(path).unwrap();
        assert_eq!(entry.size as usize, data.len());
        assert_eq!(entry.crc, crc32(&data));
        assert_eq!(entry.name, path.file_name().unwrap().to_str().unwrap());
    }

    // verify est idempotent et ne dépend pas des sources
    assert_eq!(verify(&out).unwrap(), packed);

    // unpack restaure les octets exacts + le manifeste
    let dest = dir.join("unpacked");
    let un = unpack(&out, &dest).expect("unpack");
    assert_eq!(un, packed);
    for path in &files {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            fs::read(dest.join(name)).unwrap(),
            fs::read(path).unwrap(),
            "blob {name} différent après unpack"
        );
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(dest.join(MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(manifest, packed.manifest);
    // aucun temporaire laissé par les écritures atomiques
    let leftovers: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "temporaires: {leftovers:?}");
}

#[test]
fn pack_dir_takes_the_folder_sorted() {
    let dir = TestDir::new("seed-dir");
    let src = dir.join("faux-dossier");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("b.json"), b"{\"b\":2}").unwrap();
    fs::write(src.join("a.json"), b"{\"a\":1}").unwrap();

    let out = dir.join("d.ibseed");
    let s = pack_dir(&src, &out).unwrap();
    let names: Vec<_> = s.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a.json", "b.json"]);

    // écrire le seed dans le dossier qu'on empaquette: l'ancien fichier de sortie n'est pas un blob
    fs::write(src.join("auto.ibseed"), b"vieux seed").unwrap();
    let in_place = src.join("auto.ibseed");
    let s2 = pack_dir(&src, &in_place).unwrap();
    assert!(s2.entry("auto.ibseed").is_none());
    assert_eq!(s2.entries.len(), 2);
    assert_eq!(verify(&in_place).unwrap(), s2);
}

#[test]
fn broken_crc_is_refused() {
    let dir = TestDir::new("seed-crc");
    let out = dir.join("seed.ibseed");
    pack(&fixture(&dir), &out).unwrap();
    let good = fs::read(&out).unwrap();

    // 1. un octet du dernier blob (donc le CRC d'un blob) est modifié
    let mut broken = good.clone();
    let last = broken.len() - 1;
    broken[last] ^= 0xFF;
    fs::write(&out, &broken).unwrap();
    match verify(&out) {
        Err(Error::Checksum { what, .. }) => assert!(what.contains("blob"), "{what}"),
        other => panic!("CRC de blob cassé accepté: {other:?}"),
    }
    assert!(unpack(&out, &dir.join("refus")).is_err());
    assert!(!dir.join("refus").join("blob.bin").exists());

    // 2. le manifeste modifié
    let mut broken = good.clone();
    broken[HEADER] ^= 0x20;
    fs::write(&out, &broken).unwrap();
    match verify(&out) {
        Err(Error::Checksum { what, .. }) => assert!(what.contains("manifeste"), "{what}"),
        other => panic!("manifeste modifié accepté: {other:?}"),
    }

    // 3. l'en-tête modifié (taille annoncée) — le CRC d'en-tête le voit
    let mut broken = good.clone();
    let total = u64_at(&good, 16) - 1;
    broken[16..24].copy_from_slice(&total.to_le_bytes());
    fs::write(&out, &broken).unwrap();
    assert!(matches!(verify(&out), Err(Error::Checksum { .. })));

    // 4. tronqué
    fs::write(&out, &good[..20]).unwrap();
    assert!(matches!(verify(&out), Err(Error::Truncated { .. })));
    fs::write(&out, &good[..good.len() - 100]).unwrap();
    assert!(verify(&out).is_err());

    // 5. magie fausse
    let mut broken = good.clone();
    broken[..8].copy_from_slice(b"IBSEED02");
    fs::write(&out, &broken).unwrap();
    assert!(matches!(verify(&out), Err(Error::Magic { .. })));

    // 6. version inconnue
    let mut broken = good.clone();
    broken[8..12].copy_from_slice(&99u32.to_le_bytes());
    fs::write(&out, &broken).unwrap();
    match verify(&out) {
        // le CRC d'en-tête tombe avant la version? la lecture vérifie la version d'abord
        Err(Error::Version { version: 99, .. }) | Err(Error::Checksum { .. }) => {}
        other => panic!("version 99 acceptée: {other:?}"),
    }
}

#[test]
fn names_that_escape_the_destination_are_refused() {
    let dir = TestDir::new("seed-names");
    let out = dir.join("seed.ibseed");

    // au pack: nom avec chemin, nom réservé, doublon (même à la casse près)
    let manifest = serde_json::json!({"format": "ibseed"});
    assert!(matches!(
        pack_with_manifest(&manifest, &[Blob::new("../evil", b"x".to_vec())], &out),
        Err(Error::UnsafeName(_))
    ));
    assert!(matches!(
        pack_with_manifest(&manifest, &[Blob::new(MANIFEST_FILE, b"x".to_vec())], &out),
        Err(Error::UnsafeName(_))
    ));
    assert!(matches!(
        pack_with_manifest(
            &manifest,
            &[
                Blob::new("A.bin", b"1".to_vec()),
                Blob::new("a.bin", b"2".to_vec())
            ],
            &out
        ),
        Err(Error::DuplicateName(_))
    ));

    // à la lecture: un index trafiqué (même longueur de nom) est refusé avant toute écriture
    let mut seed_bytes = {
        let s =
            pack_with_manifest(&manifest, &[Blob::new("aaaa", b"payload".to_vec())], &out).unwrap();
        assert_eq!(s.entries[0].name, "aaaa");
        fs::read(&out).unwrap()
    };
    let needle = b"aaaa";
    let at = seed_bytes
        .windows(4)
        .position(|w| w == needle)
        .expect("nom dans l'index");
    seed_bytes[at..at + 4].copy_from_slice(b"../x");
    let evil = dir.join("evil.ibseed");
    fs::write(&evil, &seed_bytes).unwrap();
    match verify(&evil) {
        Err(Error::UnsafeName(_)) => {}
        other => panic!("nom ../x accepté: {other:?}"),
    }
    assert!(unpack(&evil, &dir.join("evil-out")).is_err());
}

#[test]
fn empty_blob_and_manifest_only_seed() {
    let dir = TestDir::new("seed-empty");
    let out = dir.join("e.ibseed");
    let manifest = serde_json::json!({"format": "ibseed", "pso_manifest": {"count": 0}});
    pack_with_manifest(&manifest, &[Blob::new("empty.pso", Vec::new())], &out).unwrap();
    let s = verify(&out).unwrap();
    assert_eq!(s.entries[0].size, 0);
    assert_eq!(s.entries[0].crc, 0);
    let dest = dir.join("out");
    unpack(&out, &dest).unwrap();
    assert_eq!(fs::read(dest.join("empty.pso")).unwrap(), Vec::<u8>::new());
    assert_eq!(fs::metadata(dest.join("empty.pso")).unwrap().len(), 0);

    // manifeste seul: zéro blob est licite (le seed annonce juste la préparation)
    let only = dir.join("m.ibseed");
    pack_with_manifest(&manifest, &[], &only).unwrap();
    let s = verify(&only).unwrap();
    assert!(s.entries.is_empty());
    assert_eq!(s.manifest, manifest);
    // et un manifeste qui n'est pas un objet est refusé
    assert!(pack_with_manifest(&serde_json::json!([1, 2]), &[], &only).is_err());
    // un fichier source absent est une erreur claire
    assert!(pack(&[dir.join("absent.bin")], &only).is_err());
}
