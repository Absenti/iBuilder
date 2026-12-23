//! Packs de profils (`IBOTA001`) vérifiés contre les **éditeurs de confiance** de l'utilisateur, et le registre des packs installés.
//!
//! # Le modèle de confiance
//!
//! Le moteur hôte (`IBHOST02`) porte la clé de son éditeur et l'app ne l'installe que si l'utilisateur fait confiance à cette clé
//! (liste gardée dans le Trousseau, `host::trust`). Un pack de profils (`IBOTA001`) n'a pas de champ « clé de l'éditeur » (le format est figé
//! et aucune clé n'est épinglée dans le binaire).
//!
//! Dans l'app, un pack de profils est donc vérifié contre les clés de **la même liste d'éditeurs de confiance** que
//! le moteur, et contre rien d'autre. Concrètement ([`verify_trusted`]) :
//!
//! * la signature est essayée avec la clé de chaque éditeur de confiance qui en a une (un éditeur ajouté par son empreinte seule n'a pas de clé:
//!   il ne peut pas être reconnu sur un pack qui ne porte pas la sienne, il est ignoré, pas deviné);
//! * liste vide ou illisible, ou aucune clé ne correspond: refus, **fermé** (`NoTrustedSigner`), sans rien écrire;
//! * le JSON du manifeste n'est lu qu'après une signature valable (comme `verify_bytes`), puis tout est vérifié (CRC, SHA-256, chemins).
//!
//! La même clé peut donc signer un moteur et des profils (les domaines de signature restent distincts: une signature de pack de profils
//! n'authentifie pas un moteur), et la confiance donnée à un éditeur de moteur, qui est la plus forte (du code natif), couvre aussi ses
//! profils (des données lues par la chaîne). Retirer l'éditeur de la liste retire les deux.
//!
//! # Le registre
//!
//! `Documents/profile-packs.json` garde, pour la liste « packs installés », ce que chaque installation a fait: titre, révision, éditeur
//! (nom et empreinte au moment de l'installation), date, profils. Ce n'est pas un état de confiance: rien ne le relit pour décider.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::format::{
    MAX_BYTES, embedded_signature, manifest_slice, read_header, signed_payload, verify_bytes,
};
use crate::hex::unhex32;
use crate::host::{Publisher, TrustList};
use crate::install::{Report, install, write_atomic};
use crate::manifest::Manifest;

/// Pourquoi un pack n'a pas été accepté.
#[derive(Debug)]
pub enum TrustedError {
    /// Aucun éditeur de confiance (avec une clé) n'a signé ce pack: `listed` éditeurs en ont une, `without_key` n'en ont pas.
    NoTrustedSigner { listed: usize, without_key: usize },
    /// Le pack lui-même est refusé (structure, CRC, hachage, chemin...), ou la signature de l'éditeur reconnu n'est pas valable.
    Pack(Error),
}

impl std::fmt::Display for TrustedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustedError::NoTrustedSigner {
                listed: 0,
                without_key,
            } => {
                if *without_key == 0 {
                    write!(
                        f,
                        "aucun éditeur de confiance : ajoute la clé publique de l'éditeur de ce pack (Réglages › Avancé › Moteur › Ajouter une clé) puis réessaie"
                    )
                } else {
                    write!(
                        f,
                        "aucun éditeur de confiance n'a de clé enregistrée ({without_key} n'ont que leur empreinte) : ajoute la clé publique entière de l'éditeur de ce pack, puis réessaie"
                    )
                }
            }
            TrustedError::NoTrustedSigner { listed, .. } => {
                write!(
                    f,
                    "ce pack n'est signé par aucun de tes {listed} éditeurs de confiance : il vient d'une autre clé, ou il a été altéré. Il n'a pas été lu plus loin et rien n'a été écrit"
                )
            }
            TrustedError::Pack(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TrustedError {}

/// Un pack authentifié par un éditeur de confiance.
#[derive(Debug)]
pub struct TrustedPack {
    pub manifest: Manifest,
    pub publisher: Publisher,
}

/// Les octets d'un pack, vérifiés contre les éditeurs de confiance (voir le module).
pub fn verify_trusted_bytes(
    bytes: &[u8],
    trust: &TrustList,
) -> std::result::Result<TrustedPack, TrustedError> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TrustedError::Pack(Error::TooLarge {
            bytes: bytes.len() as u64,
        }));
    }
    // la forme d'abord (magie, version, CRC de l'en-tête et du manifeste): un fichier qui n'est pas un pack ne dit pas « aucun éditeur »
    read_header(bytes).map_err(TrustedError::Pack)?;
    let sig = embedded_signature(bytes).map_err(TrustedError::Pack)?;
    let manifest = manifest_slice(bytes).map_err(TrustedError::Pack)?;
    let payload = signed_payload(manifest);

    let keyed: Vec<(&Publisher, [u8; 32])> = trust
        .publishers()
        .iter()
        .filter_map(|p| unhex32(&p.key).map(|k| (p, k)))
        .collect();
    let without_key = trust.len() - keyed.len();
    for (p, key) in &keyed {
        if crate::ed25519::verify(key, &payload, &sig).is_ok() {
            // la clé est reconnue: vérification complète avec elle (CRC, SHA-256 de chaque blob, chemins, octets en trop)
            let manifest = verify_bytes(bytes, key).map_err(TrustedError::Pack)?;
            return Ok(TrustedPack {
                manifest,
                publisher: (*p).clone(),
            });
        }
    }
    Err(TrustedError::NoTrustedSigner {
        listed: keyed.len(),
        without_key,
    })
}

/// Comme [`verify_trusted_bytes`], pour un fichier.
pub fn verify_trusted(
    pack: &Path,
    trust: &TrustList,
) -> std::result::Result<TrustedPack, TrustedError> {
    let meta = std::fs::metadata(pack).map_err(|e| {
        TrustedError::Pack(Error::io(format!("métadonnées de {}", pack.display()), e))
    })?;
    if meta.len() > MAX_BYTES {
        return Err(TrustedError::Pack(Error::TooLarge { bytes: meta.len() }));
    }
    let bytes = std::fs::read(pack)
        .map_err(|e| TrustedError::Pack(Error::io(format!("lecture de {}", pack.display()), e)))?;
    verify_trusted_bytes(&bytes, trust)
}

/// Fichier du registre, sous `Documents`.
pub const REGISTRY_FILE: &str = "profile-packs.json";
const REGISTRY_FORMAT: &str = "ibota-installed/1";
/// Au plus ce nombre de lignes: les plus anciennes tombent.
const REGISTRY_MAX: usize = 200;

/// Un profil d'un pack installé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledProfile {
    pub title_id: String,
    pub version: u32,
    pub display_version: String,
    /// `create`, `replace` ou `unchanged` au moment de l'installation.
    pub action: String,
}

/// Une installation de pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPack {
    pub title: String,
    pub version: u32,
    pub publisher_name: String,
    pub publisher: String,
    pub installed: u64,
    pub profiles: Vec<InstalledProfile>,
}

#[derive(Serialize, Deserialize)]
struct RegistryFile {
    format: String,
    packs: Vec<InstalledPack>,
}

/// Le registre, le plus récent d'abord. Absent, illisible ou d'un autre format: vide (ce n'est pas un état de confiance).
pub fn registry(docs: &Path) -> Vec<InstalledPack> {
    let Ok(text) = std::fs::read_to_string(docs.join(REGISTRY_FILE)) else {
        return Vec::new();
    };
    match serde_json::from_str::<RegistryFile>(&text) {
        Ok(f) if f.format == REGISTRY_FORMAT => f.packs,
        _ => Vec::new(),
    }
}

fn write_registry(docs: &Path, packs: &[InstalledPack]) -> Result<()> {
    let file = RegistryFile {
        format: REGISTRY_FORMAT.into(),
        packs: packs.to_vec(),
    };
    let json =
        serde_json::to_vec_pretty(&file).map_err(|e| Error::json("registre des packs", e))?;
    write_atomic(&docs.join(REGISTRY_FILE), &json)
}

/// Ce que l'installation d'un pack authentifié a fait.
#[derive(Debug)]
pub struct Installed {
    pub report: Report,
    pub record: InstalledPack,
}

/// Où vivent les profils installés, sous `Documents`: un dossier à eux, que la chaîne lit avant la table du bundle (`ibuilder_pipeline::profilepack`, le même nom).
/// `Documents/games/<TitleID>` est le dossier du joueur (réglages, sauvegardes): aucun build n'y a jamais lu de profil.
pub const PROFILES_DIR: &str = "profile-packs";

/// `<docs>/profile-packs`: le dossier que [`install_trusted`] remplit, et contre lequel l'aperçu se fait (`install(…, &profiles_dir(docs), true)`).
pub fn profiles_dir(docs: &Path) -> std::path::PathBuf {
    docs.join(PROFILES_DIR)
}

/// Installe un pack authentifié sous `<docs>/profile-packs/<TitleID>/game.tsv` (atomique, tout ou rien, comme [`install`]) et l'inscrit au registre.
pub fn install_trusted(docs: &Path, pack: &TrustedPack, now: u64) -> Result<Installed> {
    let report = install(&pack.manifest, &profiles_dir(docs), false)?;
    let profiles = report
        .entries
        .iter()
        .zip(&pack.manifest.profiles)
        .map(|(e, p)| InstalledProfile {
            title_id: p.title_id.clone(),
            version: p.version,
            display_version: p.display_version.clone(),
            action: match e.action {
                crate::install::Action::Create => "create",
                crate::install::Action::Replace => "replace",
                _ => "unchanged",
            }
            .into(),
        })
        .collect();
    let record = InstalledPack {
        title: pack.manifest.title.clone(),
        version: pack.manifest.version,
        publisher_name: pack.publisher.name.clone(),
        publisher: pack.publisher.fingerprint.clone(),
        installed: now,
        profiles,
    };
    let mut all = registry(docs);
    all.retain(|p| !(p.title == record.title && p.publisher == record.publisher));
    all.insert(0, record.clone());
    all.truncate(REGISTRY_MAX);
    // un registre qui ne s'écrit pas ne défait pas une installation faite: on le dit à l'appelant par l'erreur, les profils sont là
    write_registry(docs, &all)?;
    Ok(Installed { report, record })
}
