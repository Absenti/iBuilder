//! # hc-ota — packs de profils signés, installés hors-ligne
//!
//! Un pack `.ibota` transporte un ou plusieurs `game.tsv` (les profils de jeu de `crates/ibuilder-profile`) plus un manifeste JSON signé **Ed25519**. Le format
//! ne porte pas la clé qui le vérifie et le crate n'en embarque aucune: l'appelant la fournit ([`verify`], [`install_pack`]), et l'app essaie celles des
//! éditeurs auxquels l'utilisateur fait confiance ([`verify_trusted`]). Le conteneur `IBOTA001` et l'ordre des vérifications sont dans [`format`].
//!
//! Le module [`host`] applique la même discipline au **moteur hôte** (`IBHOST02`, `docs/HOST-OTA.md`).
//!
//! ```no_run
//! # use std::path::Path;
//! # fn demo() -> hc_ota::Result<()> {
//! # let publisher_key = [0u8; 32];
//! let manifest = hc_ota::verify(Path::new("profils.ibota"), &publisher_key)?;
//! for p in &manifest.profiles {
//!     println!("{} v{} ({} octets)", p.path, p.version, p.size);
//! }
//! // dry-run: liste ce qui serait écrit, ne touche à rien
//! let plan = hc_ota::install(&manifest, Path::new("Documents/profile-packs"), true)?;
//! for line in plan.lines() {
//!     println!("{line}");
//! }
//! # Ok(()) }
//! ```
//!
//! ## Règles
//!
//! * `#![forbid(unsafe_code)]`, aucun C dans ce crate;
//! * la vérification est complète avant toute écriture, et l'installation réutilise les octets vérifiés en mémoire: pas de fenêtre entre vérifier et installer;
//! * aucune horloge, aucun réseau, aucun état global: les mêmes entrées produisent les mêmes octets.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod ed25519;
pub mod error;
pub mod format;
pub mod hex;
pub mod host;
pub mod install;
pub mod manifest;
pub mod packdir;
pub mod readers;
pub mod sign;
pub mod text;
pub mod trusted;

use std::path::Path;

pub use ed25519::public_key;
pub use error::{Error, Result};
pub use format::{
    HEADER, MAGIC, MAX_BYTES, MAX_MANIFEST, VERSION, assemble, embedded_signature, manifest_slice,
    read_header, signed_payload, verify, verify_bytes,
};
pub use install::{Action, PlanEntry, Refusal, Report, install, stray_temps};
pub use manifest::{
    FORMAT, MAX_PROFILE_BYTES, MAX_PROFILES, Manifest, PROFILE_FILE, ProfileEntry, ProfileMeta,
    is_title_id, read_profile_meta, sha256,
};
pub use packdir::manifest_from_dir;
pub use sign::{SIG_DOMAIN, sign_manifest};
pub use trusted::{
    Installed, InstalledPack, InstalledProfile, REGISTRY_FILE, TrustedError, TrustedPack,
    install_trusted, profiles_dir, registry, verify_trusted, verify_trusted_bytes,
};

/// CRC-32 IEEE (le même calcul que `zlib.crc32`), exposé pour les
/// outils et les tests qui inspectent un pack octet par octet.
pub use hc_core::crc32;

/// Vérifie **puis** installe en un seul appel: les octets installés sont ceux qui viennent
/// d'être vérifiés (pas de relecture, donc pas de fenêtre entre les deux).
pub fn install_pack(
    pack: &Path,
    pubkey: &[u8; 32],
    games_dir: &Path,
    dry_run: bool,
) -> Result<Report> {
    let manifest = verify(pack, pubkey)?;
    install(&manifest, games_dir, dry_run)
}

/// Ce qu'un pack écrit a produit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub path: std::path::PathBuf,
    pub sig_path: std::path::PathBuf,
    pub signature: [u8; 64],
    pub bytes: u64,
}

/// Construit, signe et écrit un pack (`.ibota`) et sa signature détachée (`.ibota.sig`), tous
/// deux atomiquement. Le manifeste est validé avant: un dossier de profils douteux ne produit
/// pas de pack.
pub fn write_pack(path: &Path, manifest: &Manifest, seed: &[u8; 32]) -> Result<Written> {
    manifest.validate()?;
    manifest.check_loaded_bytes()?;
    let blobs: Vec<Vec<u8>> = manifest.profiles.iter().map(|p| p.bytes.clone()).collect();
    let manifest_bytes = manifest.to_json()?;
    let signature = sign::sign_manifest(seed, &manifest_bytes);
    let bytes = assemble(manifest, &blobs, &signature)?;
    let sig_path = {
        let mut name = path.as_os_str().to_owned();
        name.push(".sig");
        std::path::PathBuf::from(name)
    };
    install::write_atomic(path, &bytes)?;
    install::write_atomic(&sig_path, &signature)?;
    Ok(Written {
        path: path.to_path_buf(),
        sig_path,
        signature,
        bytes: bytes.len() as u64,
    })
}
