//! Checkpoint: écriture atomique toutes les 5 s, relecture validée, refus d'un fichier corrompu
//! ou périmé. Tous les tests touchent de vrais fichiers.

mod common;

use std::fs;

use hc_core::Error;
use hc_core::checkpoint::{
    self, Checkpoint, CheckpointWriter, MAX_AGE_SECS, Progress, SCHEMA_VERSION,
};
use hc_core::util::stray_temps;

use common::TestDir;

const GAME: &str = "0100ECD018EBE000";

fn cp(stage: u8, stage_name: &str, fraction: f64, bytes: u64, ts: i64) -> Checkpoint {
    Checkpoint {
        v: SCHEMA_VERSION,
        game: GAME.into(),
        stage,
        stage_name: stage_name.into(),
        fraction,
        bytes_written: bytes,
        ts,
    }
}

#[test]
fn writes_every_five_seconds_and_reads_back() {
    let dir = TestDir::new("cp-cadence");
    let docs = dir.join("Documents");
    let mut w = CheckpointWriter::new(&docs, GAME).unwrap();
    assert_eq!(
        w.path(),
        docs.join(".diag").join(format!("checkpoint-{GAME}.json"))
    );

    let t0 = 1_764_268_800;
    let p = Progress::new(2, "rewrite", 0.25, 1024);
    let first = w.tick(&p, t0).unwrap().expect("première écriture due");
    assert_eq!(first.ts, t0);
    assert_eq!(first.stage, 2);
    assert_eq!(first.fraction, 0.25);
    assert_eq!(first.bytes_written, 1024);

    // 4 s plus tard: pas d'écriture, le fichier garde t0
    assert!(
        w.tick(&Progress::new(3, "shaders", 0.5, 2048), t0 + 4)
            .unwrap()
            .is_none()
    );
    assert_eq!(checkpoint::load(w.path(), t0 + 4).unwrap().ts, t0);

    // 5 s: écriture, avec le nouvel état
    let second = w
        .tick(&Progress::new(3, "shaders", 0.5, 2048), t0 + 5)
        .unwrap()
        .expect("due à 5 s");
    assert_eq!(second.ts, t0 + 5);
    let read = checkpoint::load(w.path(), t0 + 6).unwrap();
    assert_eq!(read, second);
    assert_eq!(read.stage_name, "shaders");

    // une horloge qui recule ne gèle pas le checkpoint: la cadence est due
    let back = w
        .tick(&Progress::new(3, "shaders", 0.6, 3000), t0 + 1)
        .unwrap()
        .expect("horloge qui recule");
    assert_eq!(back.ts, t0 + 1);

    // aucun temporaire oublié par l'écriture atomique
    assert!(stray_temps(&docs.join(".diag"), &format!("checkpoint-{GAME}.json")).is_empty());
}

#[test]
fn json_shape_is_the_documented_one() {
    let dir = TestDir::new("cp-shape");
    let mut w = CheckpointWriter::new(&dir.path, GAME).unwrap();
    w.force(&Progress::new(4, "assemble", 0.75, 4096), 1_764_268_800)
        .unwrap();

    let text = fs::read_to_string(w.path()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v["crc"].is_u64());
    let c = &v["checkpoint"];
    assert_eq!(c["v"], SCHEMA_VERSION);
    assert_eq!(c["game"], GAME);
    assert_eq!(c["stage"], 4);
    assert_eq!(c["stage_name"], "assemble");
    assert_eq!(c["fraction"], 0.75);
    assert_eq!(c["bytes_written"], 4096);
    assert_eq!(c["ts"], 1_764_268_800u64);
}

#[test]
fn corrupted_checkpoint_is_refused() {
    let dir = TestDir::new("cp-corrupt");
    let mut w = CheckpointWriter::new(&dir.path, GAME).unwrap();
    w.force(&Progress::new(1, "profile", 0.5, 10), 1_764_268_800)
        .unwrap();
    let now = 1_764_268_900;
    assert!(checkpoint::load(w.path(), now).is_ok());

    // 1. contenu modifié sans mettre le CRC à jour
    let text = fs::read_to_string(w.path()).unwrap();
    let edited = text.replace("\"fraction\": 0.5", "\"fraction\": 0.9");
    assert_ne!(text, edited);
    fs::write(w.path(), edited).unwrap();
    match checkpoint::load(w.path(), now) {
        Err(Error::Checksum { .. }) => {}
        other => panic!("checkpoint édité accepté: {other:?}"),
    }

    // 2. JSON illisible
    fs::write(w.path(), b"{\"crc\": 1, \"checkpoint\": ").unwrap();
    assert!(matches!(
        checkpoint::load(w.path(), now),
        Err(Error::Json { .. })
    ));

    // 3. tronqué
    w.force(&Progress::new(1, "profile", 0.5, 10), now).unwrap();
    let mut bytes = fs::read(w.path()).unwrap();
    bytes.truncate(bytes.len() / 2);
    fs::write(w.path(), &bytes).unwrap();
    assert!(matches!(
        checkpoint::load(w.path(), now),
        Err(Error::Json { .. })
    ));

    // 4. champ impossible: fraction > 1, refusée à l'écriture (le disque n'est pas touché)
    let bad = cp(1, "profile", 1.5, 0, now);
    assert!(matches!(
        checkpoint::save(w.path(), &bad),
        Err(Error::BadField(_))
    ));
}

#[test]
fn stale_and_future_checkpoints_are_refused() {
    let dir = TestDir::new("cp-age");
    let path = dir.join("c.json");
    let now = 1_764_268_800;

    let old = cp(3, "shaders", 0.1, 1, now - MAX_AGE_SECS - 1);
    checkpoint::save(&path, &old).unwrap();
    match checkpoint::load(&path, now) {
        Err(Error::Stale { age_secs, .. }) => assert_eq!(age_secs, MAX_AGE_SECS + 1),
        other => panic!("checkpoint de 24 h+1 accepté: {other:?}"),
    }

    // juste sous la limite: accepté
    let fresh = cp(3, "shaders", 0.1, 1, now - MAX_AGE_SECS + 1);
    checkpoint::save(&path, &fresh).unwrap();
    assert!(checkpoint::load(&path, now).is_ok());

    // daté d'une heure dans le futur: horloge incohérente
    let future = cp(3, "shaders", 0.1, 1, now + 3600);
    checkpoint::save(&path, &future).unwrap();
    assert!(matches!(
        checkpoint::load(&path, now),
        Err(Error::ClockSkew { .. })
    ));
}

#[test]
fn load_for_startup_and_clear() {
    let dir = TestDir::new("cp-startup");
    let docs = dir.join("Documents");
    let now = 1_764_268_800;

    // aucun checkpoint: un départ propre, pas une erreur
    assert!(checkpoint::load_for(&docs, GAME, now).unwrap().is_none());

    let mut w = CheckpointWriter::new(&docs, GAME).unwrap();
    w.force(&Progress::new(5, "sign", 1.0, 99), now).unwrap();
    let resumed = checkpoint::load_for(&docs, GAME, now + 10)
        .unwrap()
        .expect("repris");
    assert_eq!(resumed.stage, 5);
    assert_eq!(resumed.fraction, 1.0);

    // un run terminé efface son point de reprise
    w.clear().unwrap();
    assert!(!w.path().exists());
    assert!(
        checkpoint::load_for(&docs, GAME, now + 10)
            .unwrap()
            .is_none()
    );
    // effacer deux fois ne casse rien
    w.clear().unwrap();

    // identifiant de jeu refusé: il finit dans un chemin
    assert!(CheckpointWriter::new(&docs, "../evil").is_err());
}
