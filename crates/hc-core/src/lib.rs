//! # hc-core — la résilience du run
//!
//! Les trois pièces du blueprint §4.1 qui manquaient au crate `ibuilder-pipeline`:
//!
//! * [`checkpoint`]: l'état de reprise `Documents/.diag/checkpoint-<jeu>.json`, écrit toutes les
//!   5 s, atomiquement (temporaire + `rename`), relu et **validé** au démarrage (CRC, stage,
//!   fraction, âge < 24 h). Un checkpoint corrompu ou périmé est refusé, pas deviné.
//! * [`seed`]: `seed.ibseed`, un conteneur binaire versionné (magie `IBSEED01`, taille, CRC32)
//!   qui empaquette un manifeste JSON et un ou plusieurs blobs — `pack` / `verify` / `unpack`.
//! * [`dead10cc`]: `close_all_fds()`, qui ferme tout descripteur > 2 avant une suspension longue
//!   sur iOS (le crash `0xdead10cc` vient d'un fichier de conteneur partagé resté ouvert).
//! * [`path`] et [`text`]: les règles partagées pour un nom venu d'ailleurs (un seul composant,
//!   effacement confiné à un dossier) et un découpage de texte qui ne coupe jamais un caractère.
//!
//! Règles du crate:
//! * lib pure: aucun `fork`, `exec`, `Command`, aucun thread, aucun état global mutable;
//! * `#![deny(unsafe_code)]` — les deux appels système que `std` ne sait pas faire sans `unsafe`
//!   (`close`, `fcntl`) sont isolés dans le module privé `sys`, justifiés un par un;
//! * les horodatages sont des paramètres (`now` en secondes Unix), jamais `SystemTime::now()` caché
//!   dans la logique: les tests pilotent l'horloge.

#![deny(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod checkpoint;
pub mod crc;
pub mod dead10cc;
pub mod decisions;
pub mod error;
pub mod nacp;
pub mod path;
pub mod seed;
pub mod text;
pub mod util;

#[allow(unsafe_code)]
mod sys;

pub use checkpoint::{Checkpoint, CheckpointWriter, Progress};
pub use crc::crc32;
pub use dead10cc::{CloseReport, close_all_fds, open_fds, release_all_fds};
pub use error::{Error, Result};
pub use seed::{Blob, Entry, Seed, pack, pack_dir, pack_with_manifest, unpack, verify};
