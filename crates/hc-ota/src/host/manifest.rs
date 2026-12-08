//! Le manifeste d'un pack moteur: ce que le producteur **affirme**, signé tel quel.
//!
//! ```json
//! {
//!   "format": "ibhost/1",
//!   "title": "Moteur nxnative a3663659 + série NX2Apple, révision 7",
//!   "version": 7,
//!   "created": "2026-11-29",
//!   "platform": "ios",
//!   "engine": { "base": "nxnative a3663659", "series": "NX2Apple 54 patchs + engine-patches 0401..0550", "label": "0550" },
//!   "host": { "file": "host.dylib", "size": 7025576, "sha256": "…64 hex…" },
//!   "chain": "6c53446391cc",
//!   "abi": { "app_abi": 1, "hyper_abi": 1, "symbols": ["dm_host_probe_boot", "…"] },
//!   "app": { "min_build": 0, "max_build": 0 }
//! }
//! ```
//!
//! * `chain`: l'identifiant de chaîne de shaders de l'hôte (12 chiffres hexadécimaux). Il doit être **celui que produit l'étape 3
//!   Rust de l'app**: sinon toutes les bibliothèques de shaders seraient refusées par l'hôte, et c'est une mise à jour de l'app.
//! * `abi.app_abi`: `IBUILDER_ABI_VERSION` de l'app pour laquelle l'hôte a été fait; `abi.hyper_abi`: `HYPER_ABI_VERSION` de
//!   `contracts/hyper_abi.h`; `abi.symbols`: les symboles que l'hôte déclare fournir (la passerelle exige qu'ils soient tous
//!   exportés par la dylib, et que l'app n'en demande aucun de plus).
//! * `app.min_build` / `app.max_build`: bornes (incluses) du `CFBundleVersion` de l'app (`yyyymmddhhmm`); `max_build` 0 = sans borne.
//! * `created`: une date en clair posée par le producteur (la bibliothèque n'a pas d'horloge).

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::hex::unhex32;

pub const FORMAT: &str = "ibhost/1";
/// Le seul nom de fichier du binaire dans un emplacement.
pub const HOST_FILE: &str = "host.dylib";
/// Limite volontaire de l'hôte (celui d'aujourd'hui fait ~7 Mo).
pub const MAX_HOST_BYTES: u64 = 256 << 20;
pub const MAX_SYMBOLS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineInfo {
    /// D'où vient le moteur: `nxnative a3663659`.
    pub base: String,
    /// La série de patchs: `NX2Apple 54 + engine-patches 0401..0550`.
    pub series: String,
    /// Un libellé court pour l'écran.
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostFile {
    pub file: String,
    pub size: u64,
    /// SHA-256 de la dylib telle que produite (non signée), 64 hexadécimaux minuscules.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbiInfo {
    pub app_abi: u32,
    pub hyper_abi: u32,
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRange {
    pub min_build: u64,
    pub max_build: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostManifest {
    pub format: String,
    pub title: String,
    pub version: u32,
    pub created: String,
    /// `ios` ou `sim`.
    pub platform: String,
    pub engine: EngineInfo,
    pub host: HostFile,
    pub chain: String,
    pub abi: AbiInfo,
    pub app: AppRange,
}

fn plain(what: &str, s: &str, max: usize) -> Result<()> {
    if s.trim().is_empty() || s.chars().count() > max {
        return Err(Error::bad(format!(
            "manifeste moteur: {what} vide ou trop long ({s:?})"
        )));
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(Error::bad(format!(
            "manifeste moteur: caractère de contrôle dans {what}"
        )));
    }
    Ok(())
}

pub fn is_chain_id(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && unhex32(s).is_some()
}

impl HostManifest {
    pub fn to_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(|e| Error::json("sérialisation du manifeste moteur", e))
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|e| Error::json("manifeste moteur", e))
    }

    /// Toutes les règles de forme. Appelée après la signature (le JSON hostile n'est jamais interprété avant).
    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(Error::bad(format!(
                "manifeste moteur: format {:?}, attendu {FORMAT:?}",
                self.format
            )));
        }
        plain("titre", &self.title, 200)?;
        plain("date", &self.created, 40)?;
        plain("base du moteur", &self.engine.base, 200)?;
        plain("série du moteur", &self.engine.series, 200)?;
        plain("libellé du moteur", &self.engine.label, 60)?;
        if self.version == 0 {
            return Err(Error::bad(
                "manifeste moteur: révision 0 (elle commence à 1)",
            ));
        }
        if self.platform != "ios" && self.platform != "sim" {
            return Err(Error::bad(format!(
                "manifeste moteur: plateforme {:?} (ios ou sim)",
                self.platform
            )));
        }
        if self.host.file != HOST_FILE {
            return Err(Error::bad(format!(
                "manifeste moteur: fichier {:?}, attendu {HOST_FILE:?}",
                self.host.file
            )));
        }
        if self.host.size == 0 || self.host.size > MAX_HOST_BYTES {
            return Err(Error::bad(format!(
                "manifeste moteur: taille {} hors de 1..={MAX_HOST_BYTES}",
                self.host.size
            )));
        }
        if !is_sha256_hex(&self.host.sha256) {
            return Err(Error::bad(
                "manifeste moteur: sha256 de l'hôte invalide (64 hexadécimaux minuscules)",
            ));
        }
        if !is_chain_id(&self.chain) {
            return Err(Error::bad(format!(
                "manifeste moteur: chaîne {:?} (12 hexadécimaux minuscules attendus)",
                self.chain
            )));
        }
        if self.abi.symbols.is_empty() || self.abi.symbols.len() > MAX_SYMBOLS {
            return Err(Error::bad(format!(
                "manifeste moteur: {} symboles (1..={MAX_SYMBOLS})",
                self.abi.symbols.len()
            )));
        }
        let mut seen = std::collections::BTreeSet::new();
        for s in &self.abi.symbols {
            let ok = !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.'));
            if !ok {
                return Err(Error::bad(format!(
                    "manifeste moteur: nom de symbole {s:?} refusé"
                )));
            }
            if !seen.insert(s.as_str()) {
                return Err(Error::DuplicatePath(format!("symbole {s} en double")));
            }
        }
        if self.app.max_build != 0 && self.app.min_build > self.app.max_build {
            return Err(Error::bad(format!(
                "manifeste moteur: min_build {} > max_build {}",
                self.app.min_build, self.app.max_build
            )));
        }
        Ok(())
    }
}
