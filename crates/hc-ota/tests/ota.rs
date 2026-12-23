//! Tests d'intégration sur fichiers réels: pack accepté, altérations refusées, installation
//! atomique, dry-run sans écriture, démonstration CLI de bout en bout.
//!
//! Aucun test ne dépend d'un réseau, d'une horloge ou d'un fichier du dépôt: tout est créé dans
//! un dossier temporaire unique puis supprimé.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use hc_ota::hex::{hex_lower, unhex32};
use hc_ota::{Action, Error, Manifest};

/// Une graine de test jetable (aucune app ne fait confiance à sa clé): les packs des tests en sont signés.
const TEST_SEED_HEX: &str = "68632d6f74612d6465762d736565642d76312d30303030303030303030303030";

fn test_seed() -> [u8; 32] {
    unhex32(TEST_SEED_HEX).unwrap()
}

/// La clé publique de [`test_seed`], celle contre laquelle les tests vérifient.
fn test_pubkey() -> [u8; 32] {
    hc_ota::public_key(&test_seed())
}

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("hc-ota-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn join(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tsv(title: &str, rev: u32, display: &str, name: &str) -> String {
    format!(
        "# profil de test\ntitle_id\t{title}\nprogram_id\t{title}\nname\t{name}\n\
         build\tv{rev}\t{display}\tmain=0ee96256d3227e970838deb330e21b35\n\
         modules\tmain subsdk0 sdk\nmem_reserve\t0x140000000\n"
    )
}

/// Un dossier `Documents/games` avec deux profils.
fn fixture(dir: &Path) {
    for (id, rev, display, name) in [
        ("0100AAAAAAAAAAAA", 2u32, "2.0.0", "Alpha"),
        ("0100BBBBBBBBBBBB", 1, "0.9.1", "Beta"),
    ] {
        fs::create_dir_all(dir.join(id)).unwrap();
        fs::write(dir.join(id).join("game.tsv"), tsv(id, rev, display, name)).unwrap();
    }
}

fn build(dir: &Path, out: &Path) -> Manifest {
    let manifest = hc_ota::manifest_from_dir(dir, Some("Lot de test"), 7).unwrap();
    hc_ota::write_pack(out, &manifest, &test_seed()).unwrap();
    manifest
}

fn fix_manifest_crc(b: &mut [u8]) {
    let len = u32::from_le_bytes(b[24..28].try_into().unwrap()) as usize;
    let crc = hc_ota::crc32(&b[112..112 + len]);
    b[28..32].copy_from_slice(&crc.to_le_bytes());
}

fn fix_header_crc(b: &mut [u8]) {
    let crc = hc_ota::crc32(&b[..40]);
    b[40..44].copy_from_slice(&crc.to_le_bytes());
}

// ---------------------------------------------------------------------------------------------
// Pack valide, signature, manifeste
// ---------------------------------------------------------------------------------------------

#[test]
fn valid_pack_is_accepted_and_roundtrips() {
    let t = Tmp::new("valid");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("profils.ibota");
    let built = build(&src, &pack);

    let m = hc_ota::verify(&pack, &test_pubkey()).expect("pack valide accepté");
    assert_eq!(m.title, built.title);
    assert_eq!(m.version, 7);
    assert_eq!(m.profiles.len(), 2);
    assert_eq!(m.profiles, built.profiles);
    for p in &m.profiles {
        let on_disk = fs::read(src.join(&p.path)).unwrap();
        assert_eq!(
            p.bytes, on_disk,
            "les octets vérifiés sont ceux du game.tsv"
        );
        assert_eq!(p.size, on_disk.len() as u64);
    }

    // la signature détachée est celle du pack
    let detached = fs::read(t.join("profils.ibota.sig")).unwrap();
    assert_eq!(detached.len(), 64);
    let bytes = fs::read(&pack).unwrap();
    assert_eq!(
        detached.as_slice(),
        hc_ota::embedded_signature(&bytes).unwrap()
    );

    // déterminisme: mêmes entrées, mêmes octets
    let pack2 = t.join("profils-2.ibota");
    build(&src, &pack2);
    assert_eq!(fs::read(&pack).unwrap(), fs::read(&pack2).unwrap());

    // aucune écriture ne laisse de temporaire
    assert!(hc_ota::stray_temps(t.path(), "profils.ibota").is_empty());
}

#[test]
fn public_key_known_answer() {
    assert_eq!(
        hex_lower(&test_pubkey()),
        "004ac9b7922dd6ebd4fd1cf99eb686c7624d78bbe389eddc30045bf1cf894293"
    );
}

#[test]
fn altered_signature_is_rejected() {
    let t = Tmp::new("sig");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let mut bytes = fs::read(&pack).unwrap();
    bytes[48 + 10] ^= 0x01; // un octet de la signature
    fs::write(&pack, &bytes).unwrap();
    match hc_ota::verify(&pack, &test_pubkey()) {
        Err(Error::Signature { .. }) => {}
        other => panic!("signature altérée: {other:?}"),
    }
}

#[test]
fn altered_manifest_is_rejected_even_with_valid_crcs() {
    let t = Tmp::new("manifest");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let mut bytes = fs::read(&pack).unwrap();
    // un octet dans le titre JSON, puis les deux CRC recalculés: seul le sceau Ed25519 reste.
    let title_at = bytes
        .windows(7)
        .position(|w| w == b"\"title\"")
        .expect("champ title");
    bytes[title_at + 9] ^= 0x01;
    fix_manifest_crc(&mut bytes);
    fix_header_crc(&mut bytes);
    fs::write(&pack, &bytes).unwrap();
    match hc_ota::verify(&pack, &test_pubkey()) {
        Err(Error::Signature { .. }) => {}
        other => panic!("manifeste altéré: {other:?}"),
    }
}

#[test]
fn manifest_crc_is_checked_before_the_signature() {
    let t = Tmp::new("crc");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let mut bytes = fs::read(&pack).unwrap();
    bytes[120] ^= 0x01; // dans le JSON, CRC du manifeste non recalculé
    fs::write(&pack, &bytes).unwrap();
    assert!(matches!(
        hc_ota::verify(&pack, &test_pubkey()),
        Err(Error::Checksum { .. })
    ));
}

#[test]
fn wrong_public_key_is_rejected() {
    let t = Tmp::new("key");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let other = hc_ota::public_key(&[9u8; 32]);
    assert!(matches!(
        hc_ota::verify(&pack, &other),
        Err(Error::Signature { .. })
    ));
}

// ---------------------------------------------------------------------------------------------
// Structure: chemins, tailles, magie, troncature, blob
// ---------------------------------------------------------------------------------------------

#[test]
fn path_traversal_is_rejected_at_verification() {
    let t = Tmp::new("traversal");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    let mut manifest = build(&t.join("games"), &pack);

    // un pack signé avec la clé de confiance, mais dont le manifeste sort du dossier
    manifest.profiles[0].path = "../x".to_string();
    let blobs: Vec<Vec<u8>> = manifest.profiles.iter().map(|p| p.bytes.clone()).collect();
    let sig = hc_ota::sign_manifest(&test_seed(), &manifest.to_json().unwrap());
    let bytes = hc_ota::assemble(&manifest, &blobs, &sig).unwrap();
    fs::write(&pack, &bytes).unwrap();

    match hc_ota::verify(&pack, &test_pubkey()) {
        Err(Error::UnsafePath(p)) => assert_eq!(p, "../x"),
        other => panic!("chemin ../x: {other:?}"),
    }
}

#[test]
fn install_refuses_unsafe_path_without_writing() {
    let t = Tmp::new("install-traversal");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let mut manifest = build(&src, &pack);
    manifest.profiles[0].path = "../x".to_string();
    let games = t.join("destination");
    match hc_ota::install(&manifest, &games, false) {
        Err(Error::UnsafePath(p)) => assert_eq!(p, "../x"),
        other => panic!("installation de ../x: {other:?}"),
    }
    assert!(!games.exists(), "aucun dossier créé");
    assert!(!t.join("x").exists(), "aucune écriture hors du dossier");
}

#[test]
fn false_declared_size_is_rejected() {
    let t = Tmp::new("size");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let mut bytes = fs::read(&pack).unwrap();
    let manifest_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    let entry = 112 + manifest_len;
    let name_len = u16::from_le_bytes(bytes[entry..entry + 2].try_into().unwrap()) as usize;
    let size_at = entry + 2 + name_len + 8;
    let claimed = u64::from_le_bytes(bytes[size_at..size_at + 8].try_into().unwrap());
    bytes[size_at..size_at + 8].copy_from_slice(&(claimed + 8).to_le_bytes());
    fix_header_crc(&mut bytes);
    fs::write(&pack, &bytes).unwrap();
    match hc_ota::verify(&pack, &test_pubkey()) {
        Err(Error::ManifestMismatch(m)) => assert!(m.contains("octets"), "{m}"),
        other => panic!("taille affirmée fausse: {other:?}"),
    }
}

#[test]
fn manifest_size_disagreeing_with_blob_is_rejected() {
    let t = Tmp::new("size2");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    let mut manifest = build(&t.join("games"), &pack);
    manifest.profiles[0].size += 8; // signature valide, taille affirmée fausse
    let blobs: Vec<Vec<u8>> = manifest.profiles.iter().map(|p| p.bytes.clone()).collect();
    let sig = hc_ota::sign_manifest(&test_seed(), &manifest.to_json().unwrap());
    let bytes = hc_ota::assemble(&manifest, &blobs, &sig).unwrap();
    fs::write(&pack, &bytes).unwrap();
    assert!(matches!(
        hc_ota::verify(&pack, &test_pubkey()),
        Err(Error::ManifestMismatch(_))
    ));
}

#[test]
fn corrupted_blob_is_rejected_by_sha256() {
    let t = Tmp::new("blob");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let mut bytes = fs::read(&pack).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&pack, &bytes).unwrap();
    match hc_ota::verify(&pack, &test_pubkey()) {
        Err(Error::Hash {
            found, expected, ..
        }) => {
            assert_ne!(found, expected);
            assert_eq!(found.len(), 64);
        }
        other => panic!("blob altéré: {other:?}"),
    }
}

#[test]
fn magic_truncation_and_trailing_bytes_are_rejected() {
    let t = Tmp::new("struct");
    fixture(&t.join("games"));
    let pack = t.join("p.ibota");
    build(&t.join("games"), &pack);
    let good = fs::read(&pack).unwrap();

    let mut bad_magic = good.clone();
    bad_magic[0] = b'X';
    fs::write(&pack, &bad_magic).unwrap();
    assert!(matches!(
        hc_ota::verify(&pack, &test_pubkey()),
        Err(Error::Magic { .. })
    ));

    fs::write(&pack, &good[..good.len() - 10]).unwrap();
    assert!(matches!(
        hc_ota::verify(&pack, &test_pubkey()),
        Err(Error::Truncated { .. })
    ));

    let mut trailing = good.clone();
    trailing.push(0);
    fs::write(&pack, &trailing).unwrap();
    assert!(matches!(
        hc_ota::verify(&pack, &test_pubkey()),
        Err(Error::BadField(_))
    ));
}

// ---------------------------------------------------------------------------------------------
// Construction du manifeste depuis un dossier
// ---------------------------------------------------------------------------------------------

#[test]
fn packdir_refuses_a_folder_that_contradicts_the_title_id() {
    let t = Tmp::new("packdir");
    let src = t.join("games");
    fs::create_dir_all(src.join("0100DEADBEEF0000")).unwrap();
    fs::write(
        src.join("0100DEADBEEF0000/game.tsv"),
        tsv("0100AAAAAAAAAAAA", 1, "1.0", "x"),
    )
    .unwrap();
    let err = hc_ota::manifest_from_dir(&src, None, 1).unwrap_err();
    assert!(err.to_string().contains("renommer le dossier"), "{err}");
}

#[test]
fn packdir_refuses_an_empty_folder_and_a_file_without_title() {
    let t = Tmp::new("packdir2");
    let empty = t.join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert!(hc_ota::manifest_from_dir(&empty, None, 1).is_err());
    assert!(hc_ota::manifest_from_dir(&empty, None, 0).is_err());

    let src = t.join("games");
    fs::create_dir_all(src.join("0100AAAAAAAAAAAA")).unwrap();
    fs::write(src.join("0100AAAAAAAAAAAA/game.tsv"), b"name\tsans titre\n").unwrap();
    let err = hc_ota::manifest_from_dir(&src, None, 1).unwrap_err();
    assert!(err.to_string().contains("title_id"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------------------------

#[test]
fn install_is_atomic_and_idempotent() {
    let t = Tmp::new("install");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let manifest = build(&src, &pack);
    let dest = t.join("Documents/games");

    let report = hc_ota::install(&manifest, &dest, false).unwrap();
    assert!(!report.dry_run);
    assert_eq!(report.count(Action::Create), 2);
    assert_eq!(report.written(), 2);
    for p in &manifest.profiles {
        let written = fs::read(dest.join(&p.path)).unwrap();
        assert_eq!(written, p.bytes);
        assert!(hc_ota::stray_temps(&dest.join(&p.title_id), "game.tsv").is_empty());
    }
    assert!(!dest.join("manifest.json").exists());

    // deuxième installation: rien à faire, aucun octet réécrit
    let before = fs::metadata(dest.join(&manifest.profiles[0].path))
        .unwrap()
        .modified()
        .unwrap();
    let again = hc_ota::install(&manifest, &dest, false).unwrap();
    assert_eq!(again.count(Action::Unchanged), 2);
    assert_eq!(again.written(), 0);
    assert_eq!(
        fs::metadata(dest.join(&manifest.profiles[0].path))
            .unwrap()
            .modified()
            .unwrap(),
        before
    );
}

#[test]
fn install_replaces_an_older_profile() {
    let t = Tmp::new("replace");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let manifest = build(&src, &pack);
    let dest = t.join("games-installed");
    let target = dest.join(&manifest.profiles[0].path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    // C-5.2: un profil d'un jeu plus récent (`build v99`) que celui du pack ne le refuse pas: ce n'est pas une révision de profil
    fs::write(&target, tsv("0100AAAAAAAAAAAA", 99, "9.9.9", "vieux")).unwrap();

    let report = hc_ota::install(&manifest, &dest, false).unwrap();
    assert_eq!(report.count(Action::Replace), 1);
    assert_eq!(report.count(Action::Create), 1);
    assert_eq!(fs::read(&target).unwrap(), manifest.profiles[0].bytes);

    // une correction du profil, pour la même version du jeu, dans la révision suivante du pack
    fs::write(
        src.join("0100AAAAAAAAAAAA/game.tsv"),
        tsv("0100AAAAAAAAAAAA", 2, "2.0.0", "corrigé"),
    )
    .unwrap();
    let fixed = revision(&src, "Lot de test", 8);
    let report = hc_ota::install(&fixed, &dest, false).unwrap();
    assert_eq!(report.count(Action::Replace), 1);
    assert_eq!(report.count(Action::Unchanged), 1);
    assert_eq!(fs::read(&target).unwrap(), fixed.profiles[0].bytes);
    // l'ancienne révision ne revient plus, même par un profil inchangé entre les deux
    assert!(hc_ota::install(&manifest, &dest, false).is_err());
    // un autre pack n'a pas de révision à comparer
    fs::write(
        src.join("0100AAAAAAAAAAAA/game.tsv"),
        tsv("0100AAAAAAAAAAAA", 2, "2.0.0", "autre"),
    )
    .unwrap();
    let other = revision(&src, "Un autre lot", 1);
    hc_ota::install(&other, &dest, false).unwrap();
    // et son passage ne rouvre pas la porte à la vieille révision du premier; la dernière, si
    match hc_ota::install(&manifest, &dest, false) {
        Err(Error::VersionConflict { existing: 8, .. }) => {}
        r => panic!("{r:?}"),
    }
    hc_ota::install(&fixed, &dest, false).unwrap();
    assert_eq!(fs::read(&target).unwrap(), fixed.profiles[0].bytes);
}

/// Des octets identiques: le pack qui a posé le profil en reste le propriétaire, et une vieille révision reste refusée.
#[test]
fn identical_bytes_neither_move_the_owner_nor_let_an_old_revision_back() {
    let t = Tmp::new("identical");
    let src = t.join("games");
    fixture(&src);
    let dest = t.join("installed");
    hc_ota::install(&revision(&src, "A", 5), &dest, false).unwrap();
    let b = hc_ota::install(&revision(&src, "B", 1), &dest, false).unwrap();
    assert_eq!(b.count(Action::Unchanged), 2);
    match hc_ota::install(&revision(&src, "A", 1), &dest, false) {
        Err(Error::VersionConflict {
            existing: 5,
            incoming: 1,
            ..
        }) => {}
        r => panic!("{r:?}"),
    }
    // la même révision de A au contenu différent est toujours refusée: A est encore le propriétaire
    fs::write(
        src.join("0100AAAAAAAAAAAA/game.tsv"),
        tsv("0100AAAAAAAAAAAA", 2, "2.0.0", "autre contenu"),
    )
    .unwrap();
    match hc_ota::install(&revision(&src, "A", 5), &dest, false) {
        Err(Error::SameVersionConflict { version: 5, .. }) => {}
        r => panic!("{r:?}"),
    }
}

/// Le contenu de `dir` dans la révision `version` du pack `title`.
fn revision(dir: &Path, title: &str, version: u32) -> Manifest {
    hc_ota::manifest_from_dir(dir, Some(title), version).unwrap()
}

#[test]
fn install_refuses_a_higher_installed_version_and_writes_nothing() {
    let t = Tmp::new("higher");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let manifest = build(&src, &pack); // révision 7 du pack
    let dest = t.join("games-installed");
    // la révision 99 du même pack n'avait que le premier jeu
    let future = t.join("future");
    fs::create_dir_all(future.join("0100AAAAAAAAAAAA")).unwrap();
    let old_bytes = tsv("0100AAAAAAAAAAAA", 1, "1.0.0", "futur").into_bytes();
    fs::write(future.join("0100AAAAAAAAAAAA/game.tsv"), &old_bytes).unwrap();
    hc_ota::install(&revision(&future, "Lot de test", 99), &dest, false).unwrap();
    let newer = dest.join(&manifest.profiles[0].path);

    match hc_ota::install(&manifest, &dest, false) {
        Err(Error::VersionConflict {
            existing, incoming, ..
        }) => {
            assert_eq!(existing, 99);
            assert_eq!(incoming, manifest.version);
        }
        other => panic!("version supérieure: {other:?}"),
    }
    assert_eq!(fs::read(&newer).unwrap(), old_bytes, "profil intact");
    assert!(
        !dest.join(&manifest.profiles[1].path).exists(),
        "tout-ou-rien: l'autre profil n'est pas écrit"
    );
    assert!(hc_ota::stray_temps(newer.parent().unwrap(), "game.tsv").is_empty());
}

#[test]
fn install_refuses_same_revision_with_different_content() {
    let t = Tmp::new("same");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let manifest = build(&src, &pack);
    let dest = t.join("games-installed");
    let target = dest.join(&manifest.profiles[0].path);
    // même révision (7) du même pack, mais un contenu déjà installé, différent de celui-ci
    let other = t.join("other");
    fs::create_dir_all(other.join("0100AAAAAAAAAAAA")).unwrap();
    let installed = tsv("0100AAAAAAAAAAAA", 2, "2.0.0", "autre contenu").into_bytes();
    fs::write(other.join("0100AAAAAAAAAAAA/game.tsv"), &installed).unwrap();
    hc_ota::install(&revision(&other, "Lot de test", 7), &dest, false).unwrap();

    match hc_ota::install(&manifest, &dest, false) {
        Err(Error::SameVersionConflict { version, .. }) => assert_eq!(version, 7),
        other => panic!("même révision: {other:?}"),
    }
    assert_eq!(fs::read(&target).unwrap(), installed);
}

#[test]
fn a_failed_write_keeps_the_old_profile_and_leaves_no_temp() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tmp::new("atomic-fail");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let manifest = build(&src, &pack);
    let dest = t.join("installed");
    let target = dest.join(&manifest.profiles[0].path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let old = tsv("0100AAAAAAAAAAAA", 1, "1.0.0", "ancien").into_bytes();
    fs::write(&target, &old).unwrap();
    let dir = target.parent().unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
    let res = hc_ota::install(&manifest, &dest, false);
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        res.is_err(),
        "un dossier non inscriptible doit faire échouer l'écriture"
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        old,
        "l'ancien profil reste intact"
    );
    assert!(
        hc_ota::stray_temps(dir, "game.tsv").is_empty(),
        "aucun temporaire abandonné"
    );
    assert!(
        !dest.join(&manifest.profiles[1].path).exists(),
        "l'échec arrête le reste du pack"
    );
}

#[test]
fn install_pack_verifies_then_writes_and_dry_run_lists_only() {
    let t = Tmp::new("one-shot");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    build(&src, &pack);
    let dest = t.join("Documents/games");

    let plan = hc_ota::install_pack(&pack, &test_pubkey(), &dest, true).unwrap();
    assert_eq!(plan.count(Action::Create), 2);
    assert!(!dest.exists());

    let report = hc_ota::install_pack(&pack, &test_pubkey(), &dest, false).unwrap();
    assert_eq!(report.written(), 2);
    assert!(dest.join("0100AAAAAAAAAAAA/game.tsv").is_file());

    // un pack altéré est refusé avant la moindre écriture
    let mut bytes = fs::read(&pack).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&pack, &bytes).unwrap();
    let other = t.join("other/games");
    assert!(hc_ota::install_pack(&pack, &test_pubkey(), &other, false).is_err());
    assert!(!other.exists());
}

#[test]
fn dry_run_writes_nothing_and_lists_the_plan() {
    let t = Tmp::new("dry");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    let manifest = build(&src, &pack);
    let dest = t.join("Documents/games");

    let mut before: Vec<_> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    before.sort();
    let report = hc_ota::install(&manifest, &dest, true).unwrap();
    assert!(report.dry_run);
    assert_eq!(report.entries.len(), 2);
    assert_eq!(report.count(Action::Create), 2);
    assert_eq!(report.written(), 0);
    assert!(report.lines()[0].starts_with("créer"));
    assert!(!dest.exists(), "dry-run ne crée même pas le dossier");
    let mut after: Vec<_> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    after.sort();
    assert_eq!(before, after, "dry-run n'a rien créé ni supprimé");

    // et un refus est *listé* sans lever d'erreur en dry-run
    let blocked = t.join("blocked");
    let future = t.join("future");
    fs::create_dir_all(future.join("0100AAAAAAAAAAAA")).unwrap();
    fs::write(
        future.join("0100AAAAAAAAAAAA/game.tsv"),
        tsv("0100AAAAAAAAAAAA", 1, "1.0.0", "futur"),
    )
    .unwrap();
    hc_ota::install(&revision(&future, "Lot de test", 99), &blocked, false).unwrap();
    let report = hc_ota::install(&manifest, &blocked, true).unwrap();
    assert_eq!(report.count(Action::Refused), 1);
    assert!(report.lines()[0].contains("refusé"));
    assert!(report.lines()[0].contains("installé v99"));
    assert!(
        !blocked.join(&manifest.profiles[1].path).exists(),
        "dry-run n'écrit pas les autres profils non plus"
    );
}

// ---------------------------------------------------------------------------------------------
// Démonstration CLI: pack -> verify OK -> 1 octet modifié -> échec
// ---------------------------------------------------------------------------------------------

fn pack_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hc-ota-pack")
}

fn verify_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hc-ota-verify")
}

/// `hc-ota-verify --pubkey <la clé de test>`: l'outil n'a pas de clé par défaut.
fn verify_cmd() -> Command {
    let mut c = Command::new(verify_bin());
    c.args(["--pubkey", &hex_lower(&test_pubkey())]);
    c
}

#[test]
fn cli_pack_then_verify_accepts_then_refuses_one_altered_byte() {
    let t = Tmp::new("cli");
    let src = t.join("games");
    fs::create_dir_all(src.join("0100DFA027504000")).unwrap();
    // un faux game.tsv, de la forme de ceux du moteur
    fs::write(
        src.join("0100DFA027504000/game.tsv"),
        tsv("0100DFA027504000", 4, "1.2.3", "Faux Jeu"),
    )
    .unwrap();
    let pack = t.join("faux.ibota");

    let out = Command::new(pack_bin())
        .args(["--profiles"])
        .arg(&src)
        .args([
            "--key",
            TEST_SEED_HEX,
            "--version",
            "4",
            "--title",
            "Faux Jeu OTA",
        ])
        .arg("--out")
        .arg(&pack)
        .output()
        .expect("exécution de hc-ota-pack");
    assert!(
        out.status.success(),
        "pack: {}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(pack.is_file());
    assert!(t.join("faux.ibota.sig").is_file());

    // 1) vérification nominale, avec la clé de l'éditeur
    let ok = verify_cmd().arg("--pack").arg(&pack).output().unwrap();
    let stdout = String::from_utf8_lossy(&ok.stdout);
    assert!(
        ok.status.success(),
        "verify: {}\n{}",
        stdout,
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(stdout.starts_with("OK"), "{stdout}");
    assert!(stdout.contains("Faux Jeu OTA"));
    assert!(stdout.contains("0100DFA027504000/game.tsv"));

    // 2) un seul octet modifié dans le pack -> refus, sortie 1
    let mut bytes = fs::read(&pack).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&pack, &bytes).unwrap();
    let bad = verify_cmd().arg("--pack").arg(&pack).output().unwrap();
    assert!(!bad.status.success(), "un octet modifié doit être refusé");
    assert_eq!(bad.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("SHA-256") && stderr.contains("manifeste"),
        "message: {stderr}"
    );

    // 3) la signature détachée altérée est refusée elle aussi
    fs::write(&pack, {
        let mut restored = bytes.clone();
        restored[last] ^= 0x01; // remet le blob d'origine
        restored
    })
    .unwrap();
    let mut sig = fs::read(t.join("faux.ibota.sig")).unwrap();
    sig[0] ^= 0x01;
    fs::write(t.join("faux.ibota.sig"), &sig).unwrap();
    let bad = verify_cmd()
        .args(["--pack"])
        .arg(&pack)
        .args(["--sig"])
        .arg(t.join("faux.ibota.sig"))
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("signature détachée différente"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // 4) --games-dir --dry-run ne crée rien, --install écrit
    let dest = t.join("Documents/games");
    let dry = verify_cmd()
        .args(["--pack"])
        .arg(&pack)
        .args(["--games-dir"])
        .arg(&dest)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(dry.status.success());
    assert!(String::from_utf8_lossy(&dry.stdout).contains("dry-run"));
    assert!(!dest.exists());

    let real = verify_cmd()
        .args(["--pack"])
        .arg(&pack)
        .args(["--games-dir"])
        .arg(&dest)
        .arg("--install")
        .output()
        .unwrap();
    assert!(
        real.status.success(),
        "{}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert_eq!(
        fs::read(dest.join("0100DFA027504000/game.tsv")).unwrap(),
        fs::read(src.join("0100DFA027504000/game.tsv")).unwrap()
    );
}

#[test]
fn cli_refuses_a_pack_signed_with_another_key() {
    let t = Tmp::new("cli-key");
    let src = t.join("games");
    fixture(&src);
    let pack = t.join("p.ibota");
    build(&src, &pack);
    let out = Command::new(verify_bin())
        .arg("--pack")
        .arg(&pack)
        .args(["--pubkey", &hex_lower(&[7u8; 32])])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("signature Ed25519 refusée"));
}
