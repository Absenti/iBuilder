//! L'erreur du crate: une énumération, un `Display` qui dit *quelle* vérification a échoué.
//!
//! Le texte est destiné à un journal de run ou à la sortie de `hc-ota-verify`: il nomme le
//! profil, la valeur attendue et la valeur trouvée, jamais un simple « invalide ».

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    /// Une opération de fichier a échoué; `what` dit laquelle.
    Io { what: String, source: io::Error },
    /// Le manifeste n'est pas du JSON, ou pas du JSON de la forme attendue.
    Json {
        what: String,
        source: serde_json::Error,
    },
    /// La magie du fichier n'est pas `IBOTA001`.
    Magic { found: [u8; 8] },
    /// Version de format inconnue de ce build.
    Version {
        what: String,
        version: u32,
        supported: u32,
    },
    /// Le fichier s'arrête avant la fin de la structure annoncée.
    Truncated { what: String, need: u64, have: u64 },
    /// Un CRC32 (en-tête, manifeste ou blob) ne correspond pas.
    Checksum {
        what: String,
        expected: u32,
        stored: u32,
    },
    /// La signature Ed25519 du manifeste est absente ou ne vérifie pas.
    Signature { reason: String },
    /// Le SHA-256 des octets d'un profil ne correspond pas à celui du manifeste.
    Hash {
        path: String,
        expected: String,
        found: String,
    },
    /// La taille réelle d'un blob ne correspond pas à celle que le manifeste affirme.
    Size {
        path: String,
        expected: u64,
        found: u64,
    },
    /// L'index du pack et le manifeste signé ne disent pas la même chose.
    ManifestMismatch(String),
    /// Un chemin de profil sortirait du dossier de destination (`..`, absolu, autre nom que
    /// `game.tsv`, identifiant de titre invalide).
    UnsafePath(String),
    /// Deux profils du pack visent le même fichier.
    DuplicatePath(String),
    /// Un champ du manifeste n'a pas la forme attendue (titre vide, version 0, SHA-256 non hex…).
    BadField(String),
    /// Le pack dépasse la limite du format.
    TooLarge { bytes: u64 },
    /// Le profil installé est d'une version supérieure: il ne doit pas être écrasé.
    VersionConflict {
        path: String,
        existing: u32,
        incoming: u32,
    },
    /// Même révision mais contenu différent: on ne remplace pas silencieusement.
    SameVersionConflict { path: String, version: u32 },
    /// Un refus que l'app sait dire dans la langue du joueur: `kind` le nomme ([`Error::kind`]), `reason` est pour le journal.
    Refused { kind: &'static str, reason: String },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn io(what: impl Into<String>, source: io::Error) -> Self {
        Error::Io {
            what: what.into(),
            source,
        }
    }
    pub fn json(what: impl Into<String>, source: serde_json::Error) -> Self {
        Error::Json {
            what: what.into(),
            source,
        }
    }
    pub fn bad(what: impl Into<String>) -> Self {
        Error::BadField(what.into())
    }
    pub fn refused(kind: &'static str, reason: impl Into<String>) -> Self {
        Error::Refused {
            kind,
            reason: reason.into(),
        }
    }
    /// Le refus en un mot, pour l'app qui le traduit: `signature`, `cut`, `version`, `io`, celui de [`Error::Refused`], sinon `bad`
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Refused { kind, .. } => kind,
            Error::Signature { .. } => "signature",
            Error::Truncated { .. } => "cut",
            Error::Version { .. } => "version",
            Error::Io { .. } => "io",
            _ => "bad",
        }
    }
    pub fn sig(reason: impl Into<String>) -> Self {
        Error::Signature {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { what, source } => write!(f, "{what}: {source}"),
            Error::Json { what, source } => write!(f, "{what}: JSON invalide ({source})"),
            Error::Magic { found } => write!(
                f,
                "pack: magie {:?}, attendu \"IBOTA001\"",
                String::from_utf8_lossy(found)
            ),
            Error::Version {
                what,
                version,
                supported,
            } => write!(
                f,
                "{what}: version de format {version} inconnue (ce build lit la {supported})"
            ),
            Error::Truncated { what, need, have } => {
                write!(f, "{what}: tronqué ({have} octets, {need} requis)")
            }
            Error::Checksum {
                what,
                expected,
                stored,
            } => write!(
                f,
                "{what}: CRC32 stocké {stored:#010x} != calculé {expected:#010x}"
            ),
            Error::Signature { reason } => write!(f, "signature Ed25519 refusée: {reason}"),
            Error::Hash {
                path,
                expected,
                found,
            } => write!(
                f,
                "profil {path:?}: SHA-256 {found} != manifeste {expected}"
            ),
            Error::Size {
                path,
                expected,
                found,
            } => write!(
                f,
                "profil {path:?}: taille réelle {found} octets != taille affirmée {expected}"
            ),
            Error::ManifestMismatch(m) => write!(f, "index/manifeste incohérents: {m}"),
            Error::UnsafePath(p) => write!(f, "chemin de profil refusé: {p:?}"),
            Error::DuplicatePath(p) => write!(f, "chemin de profil en double: {p:?}"),
            Error::BadField(m) => f.write_str(m),
            Error::Refused { reason, .. } => f.write_str(reason),
            Error::TooLarge { bytes } => write!(f, "pack de {bytes} octets: limite 4 Gio"),
            Error::VersionConflict {
                path,
                existing,
                incoming,
            } => write!(
                f,
                "profil {path:?}: version installée v{existing} > pack v{incoming} — refus d'écraser une version supérieure"
            ),
            Error::SameVersionConflict { path, version } => write!(
                f,
                "profil {path:?}: même révision v{version} mais contenu différent — refus d'écraser"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Json { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<hc_core::Error> for Error {
    fn from(hc_core::Error::Io { what, source }: hc_core::Error) -> Self {
        Error::Io { what, source }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::io("i/o", e)
    }
}
