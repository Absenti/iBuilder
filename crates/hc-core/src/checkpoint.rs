//! Checkpoint de reprise: `Documents/.diag/checkpoint-<jeu>.json`, écrit toutes les 5 s pendant un
//! run, relu et validé au démarrage.
//!
//! Le fichier est un JSON lisible par un humain, mais son contenu est vérifié:
//!
//! ```json
//! {
//!   "crc": 2543210987,
//!   "checkpoint": {
//!     "v": 1,
//!     "game": "0100ECD018EBE000",
//!     "stage": 3,
//!     "stage_name": "shaders",
//!     "fraction": 0.42,
//!     "bytes_written": 1234567,
//!     "ts": 1764268800
//!   }
//! }
//! ```
//!
//! * `crc` est le CRC32 du JSON compact de `checkpoint` seul. Il attrape une édition manuelle, un
//!   disque qui rend des zéros, une coupure: un checkpoint corrompu est **refusé**, jamais repris.
//! * L'écriture passe par [`crate::util::write_atomic`] (temporaire + `rename`): un lecteur voit
//!   l'ancien checkpoint ou le nouveau, jamais un fichier partiel.
//! * Au démarrage, [`load_for`] refuse un checkpoint de plus de [`MAX_AGE_SECS`] (24 h) ou daté
//!   dans le futur: reprendre un run d'hier écraserait un build que l'utilisateur a oublié.
//!
//! Le rythme est porté par [`CheckpointWriter`]: `tick(&progress, now)` n'écrit que si 5 s se sont
//! écoulées depuis la dernière écriture, donc l'appel peut rester dans la boucle de stage sans
//! coût. `now` est un paramètre (secondes Unix) et non `SystemTime::now()`: les tests pilotent
//! l'horloge et l'app peut passer son horodatage de run.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::crc::crc32;
use crate::error::{Error, Result};
use crate::util::write_atomic;

/// Version du schéma JSON. Un checkpoint d'une autre version est refusé (pas deviné).
pub const SCHEMA_VERSION: u32 = 1;
/// Période d'écriture pendant un run, en secondes (blueprint §4.1).
pub const INTERVAL_SECS: i64 = 5;
/// Au-delà, le checkpoint ne décrit plus le run courant.
pub const MAX_AGE_SECS: i64 = 24 * 3600;
/// Tolérance d'horloge vers le futur (un appareil qui règle son heure ne doit pas invalider un run).
pub const MAX_SKEW_SECS: i64 = 300;
/// Longueur de la chaîne du blueprint (stages 1..=5): un stage hors de là est une corruption.
pub const MAX_STAGE: u8 = 5;
/// Sous-dossier de `Documents/` qui porte les diagnostics.
pub const DIR: &str = ".diag";

/// L'état de reprise d'un run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// [`SCHEMA_VERSION`].
    pub v: u32,
    /// L'identifiant du jeu (nom du fichier).
    pub game: String,
    /// Stage courant, 1..=[`MAX_STAGE`].
    pub stage: u8,
    /// Son nom (`profile`, `rewrite`, `shaders`, `assemble`, `sign`).
    pub stage_name: String,
    /// Avancement dans le stage, `0.0..=1.0`.
    pub fraction: f64,
    /// Octets écrits depuis le début du run.
    pub bytes_written: u64,
    /// Secondes Unix de l'écriture.
    pub ts: i64,
}

/// Ce qu'un stage rapporte au checkpoint, sans les champs que le writer remplit lui-même.
#[derive(Debug, Clone, Copy)]
pub struct Progress<'a> {
    pub stage: u8,
    pub stage_name: &'a str,
    pub fraction: f64,
    pub bytes_written: u64,
}

impl<'a> Progress<'a> {
    pub fn new(stage: u8, stage_name: &'a str, fraction: f64, bytes_written: u64) -> Self {
        Self {
            stage,
            stage_name,
            fraction,
            bytes_written,
        }
    }
}

impl Checkpoint {
    /// Vérifie les champs (pas l'âge: voir [`Checkpoint::validate_at`]).
    pub fn validate_fields(&self) -> Result<()> {
        if self.v != SCHEMA_VERSION {
            return Err(Error::Version {
                what: "checkpoint".to_string(),
                version: self.v,
                supported: SCHEMA_VERSION,
            });
        }
        check_game(&self.game)?;
        if self.stage == 0 || self.stage > MAX_STAGE {
            return Err(Error::bad(format!(
                "checkpoint: stage {} hors de 1..={MAX_STAGE}",
                self.stage
            )));
        }
        if self.stage_name.is_empty() || self.stage_name.len() > 64 {
            return Err(Error::bad("checkpoint: stage_name vide ou trop long"));
        }
        if !self.fraction.is_finite() || !(0.0..=1.0).contains(&self.fraction) {
            return Err(Error::bad(format!(
                "checkpoint: fraction {} hors de 0..=1",
                self.fraction
            )));
        }
        if self.ts <= 0 {
            return Err(Error::bad("checkpoint: timestamp absent"));
        }
        Ok(())
    }

    /// Vérifie les champs puis l'âge par rapport à `now` (secondes Unix).
    pub fn validate_at(&self, now: i64) -> Result<()> {
        self.validate_fields()?;
        let age = now - self.ts;
        if age > MAX_AGE_SECS {
            return Err(Error::Stale {
                age_secs: age,
                max_secs: MAX_AGE_SECS,
            });
        }
        if -age > MAX_SKEW_SECS {
            return Err(Error::ClockSkew {
                ahead_secs: -age,
                max_secs: MAX_SKEW_SECS,
            });
        }
        Ok(())
    }

    /// Le chemin que ce checkpoint occupe dans un `Documents/`.
    pub fn path(&self, documents: &Path) -> PathBuf {
        path_for(documents, &self.game)
    }
}

/// `Documents/.diag/checkpoint-<jeu>.json`; le nom du jeu est validé (il finit dans un chemin).
pub fn path_for(documents: &Path, game: &str) -> PathBuf {
    documents.join(DIR).join(format!("checkpoint-{game}.json"))
}

fn check_game(game: &str) -> Result<()> {
    if game.is_empty() || game.len() > 64 {
        return Err(Error::bad("checkpoint: game vide ou trop long"));
    }
    if !game
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return Err(Error::bad(format!(
            "checkpoint: game {game:?} contient un caractère hors [A-Za-z0-9._-]"
        )));
    }
    if game == "." || game == ".." {
        return Err(Error::bad("checkpoint: game ne peut pas être . ou .."));
    }
    Ok(())
}

/// L'enveloppe écrite: le checkpoint plus sa somme.
#[derive(Serialize, Deserialize)]
struct Envelope {
    crc: u32,
    checkpoint: Checkpoint,
}

fn encode(cp: &Checkpoint) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(cp).map_err(|e| Error::json("checkpoint", e))?;
    let env = Envelope {
        crc: crc32(&body),
        checkpoint: cp.clone(),
    };
    let mut text = serde_json::to_vec_pretty(&env).map_err(|e| Error::json("checkpoint", e))?;
    text.push(b'\n');
    Ok(text)
}

/// Écrit `cp` de façon atomique (crée `Documents/.diag/` au besoin). Les champs sont validés
/// avant l'écriture: un checkpoint impossible n'atterrit pas sur le disque.
pub fn save(path: &Path, cp: &Checkpoint) -> Result<()> {
    cp.validate_fields()?;
    let text = encode(cp)?;
    write_atomic(path, &text)
}

/// Lit et valide le checkpoint `path` à l'instant `now`.
pub fn load(path: &Path, now: i64) -> Result<Checkpoint> {
    let text =
        fs::read(path).map_err(|e| Error::io(format!("lecture de {}", path.display()), e))?;
    parse(&text, now).map_err(|e| match e {
        // le chemin n'est pas dans le JSON: on l'ajoute au message
        Error::BadField(m) => Error::BadField(format!("{}: {m}", path.display())),
        other => other,
    })
}

fn parse(text: &[u8], now: i64) -> Result<Checkpoint> {
    let env: Envelope = serde_json::from_slice(text).map_err(|e| Error::json("checkpoint", e))?;
    let body = serde_json::to_vec(&env.checkpoint).map_err(|e| Error::json("checkpoint", e))?;
    let computed = crc32(&body);
    if computed != env.crc {
        return Err(Error::Checksum {
            what: "checkpoint".to_string(),
            expected: computed,
            stored: env.crc,
        });
    }
    env.checkpoint.validate_at(now)?;
    Ok(env.checkpoint)
}

/// Le checkpoint d'un jeu s'il existe: `Ok(None)` s'il n'y en a pas, `Err` s'il est illisible,
/// corrompu ou périmé (l'appelant le supprime alors avec [`CheckpointWriter::clear`]).
pub fn load_for(documents: &Path, game: &str, now: i64) -> Result<Option<Checkpoint>> {
    check_game(game)?;
    let path = path_for(documents, game);
    match fs::metadata(&path) {
        Ok(_) => load(&path, now).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(format!("stat de {}", path.display()), e)),
    }
}

/// Le writer d'un run: garde la cadence de 5 s et le chemin, rien d'autre.
#[derive(Debug, Clone)]
pub struct CheckpointWriter {
    path: PathBuf,
    /// L'identifiant du jeu, tel que `new` l'a reçu (le nom du fichier ne le porte plus).
    game: String,
    /// Le `ts` de la dernière écriture réussie.
    last: Option<i64>,
    interval: i64,
}

impl CheckpointWriter {
    /// Pour le jeu `game`, sous `documents/.diag/`.
    pub fn new(documents: &Path, game: &str) -> Result<Self> {
        check_game(game)?;
        Ok(Self {
            path: path_for(documents, game),
            game: game.to_string(),
            last: None,
            interval: INTERVAL_SECS,
        })
    }

    /// Une autre cadence (tests, ou un run qui veut plus de 5 s).
    pub fn with_interval(mut self, secs: i64) -> Self {
        self.interval = secs.max(0);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn interval(&self) -> i64 {
        self.interval
    }

    /// L'instant de la dernière écriture, si ce writer en a fait une.
    pub fn last_write(&self) -> Option<i64> {
        self.last
    }

    /// Écrit si la cadence est due: `Some(checkpoint)` si le disque a été touché, `None` sinon.
    /// C'est l'appel à mettre dans la boucle du run.
    pub fn tick(&mut self, p: &Progress<'_>, now: i64) -> Result<Option<Checkpoint>> {
        // Une horloge qui recule (changement d'heure manuel) rend la cadence due plutôt que de
        // geler le checkpoint jusqu'à ce que le temps rattrape `last`.
        if self
            .last
            .is_some_and(|last| now >= last && now - last < self.interval)
        {
            return Ok(None);
        }
        self.force(p, now).map(Some)
    }

    /// Écrit sans attendre la cadence (fin de stage, arrêt propre).
    pub fn force(&mut self, p: &Progress<'_>, now: i64) -> Result<Checkpoint> {
        let cp = Checkpoint {
            v: SCHEMA_VERSION,
            game: self.game.clone(),
            stage: p.stage,
            stage_name: p.stage_name.to_string(),
            fraction: p.fraction,
            bytes_written: p.bytes_written,
            ts: now,
        };
        save(&self.path, &cp)?;
        self.last = Some(now);
        Ok(cp)
    }

    /// Retire le checkpoint: un run terminé ou refusé ne doit pas être repris au prochain départ.
    pub fn clear(&mut self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(Error::io(
                    format!("suppression de {}", self.path.display()),
                    e,
                ));
            }
        }
        self.last = None;
        Ok(())
    }
}

/// Le jeu est dans le nom du fichier (seulement pour le test de nommage).
#[cfg(test)]
fn game_of(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .trim_start_matches("checkpoint-")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_name_is_validated() {
        assert!(check_game("0100ECD018EBE000").is_ok());
        assert!(check_game("..").is_err());
        assert!(check_game("a/b").is_err());
        assert!(check_game("").is_err());
        assert!(check_game("a b").is_err());
    }

    #[test]
    fn field_validation_rejects_impossible_states() {
        let base = Checkpoint {
            v: SCHEMA_VERSION,
            game: "g".into(),
            stage: 1,
            stage_name: "profile".into(),
            fraction: 0.0,
            bytes_written: 0,
            ts: 1_000,
        };
        assert!(base.validate_fields().is_ok());
        let mut c = base.clone();
        c.stage = 6;
        assert!(c.validate_fields().is_err());
        let mut c = base.clone();
        c.fraction = 1.5;
        assert!(c.validate_fields().is_err());
        let mut c = base.clone();
        c.fraction = f64::NAN;
        assert!(c.validate_fields().is_err());
        let mut c = base.clone();
        c.v = 2;
        assert!(c.validate_fields().is_err());
    }

    #[test]
    fn game_round_trips_through_the_file_name() {
        let p = path_for(Path::new("/tmp/Documents"), "0100ECD018EBE000");
        assert_eq!(
            p,
            PathBuf::from("/tmp/Documents/.diag/checkpoint-0100ECD018EBE000.json")
        );
        assert_eq!(game_of(&p), "0100ECD018EBE000");
    }
}
