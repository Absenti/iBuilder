//! # hc-core — utilitaires partagés sans dépendance
//!
//! * [`decisions`]: journal borné des décisions (`Documents/gameapp.decisions.tsv`), avec une rotation.
//! * [`nacp`]: lecture de la table des titres `control.nacp` (Format0 et Format1 compressé Switch 21.0.0+).
//! * [`path`] et [`text`]: règles partagées pour un nom venu d'ailleurs (un seul composant,
//!   effacement confiné à un dossier) et découpage de texte sûr sur frontières UTF-8.
//! * [`util`]: écriture atomique (`temp_path` + `sync_all` + `rename`), horloge Unix et place libre comptée par iOS.
//! * [`crc`]: calcul CRC32 sans dépendance.

#![deny(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod crc;
pub mod decisions;
pub mod error;
pub mod nacp;
pub mod path;
pub mod text;
pub mod util;

pub use crc::crc32;
pub use error::{Error, Result};
