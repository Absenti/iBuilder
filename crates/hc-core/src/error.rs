//! L'erreur du crate: une seule énumération, sans dépendance, dont le `Display` est le message
//! qu'un journal de run peut porter tel quel.

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    /// Une opération de fichier a échoué; `what` dit laquelle.
    Io { what: String, source: io::Error },
    /// Le JSON (checkpoint ou manifeste) est invalide.
    Json {
        what: String,
        source: serde_json::Error,
    },
    /// La somme CRC32 du contenu ne correspond pas à celle qui est stockée.
    Checksum {
        what: String,
        expected: u32,
        stored: u32,
    },
    /// La magie du fichier n'est pas `IBSEED01`.
    Magic { found: [u8; 8] },
    /// Version de format inconnue de ce build.
    Version {
        what: String,
        version: u32,
        supported: u32,
    },
    /// Le fichier s'arrête avant la fin de la structure annoncée.
    Truncated { what: String, need: u64, have: u64 },
    /// Le checkpoint a plus de 24 h: il ne décrit plus le run courant.
    Stale { age_secs: i64, max_secs: i64 },
    /// L'horodatage du checkpoint est dans le futur au-delà de la tolérance (horloge qui a reculé).
    ClockSkew { ahead_secs: i64, max_secs: i64 },
    /// Un champ du checkpoint ou du manifeste n'a pas la forme attendue.
    BadField(String),
    /// Deux blobs portent le même nom.
    DuplicateName(String),
    /// Un nom de blob sortirait du dossier de destination (`..`, `/`, vide, réservé).
    UnsafeName(String),
    /// Le seed dépasserait les limites du format (4 Gio).
    TooLarge { bytes: u64 },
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
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { what, source } => write!(f, "{what}: {source}"),
            Error::Json { what, source } => write!(f, "{what}: JSON invalide ({source})"),
            Error::Checksum {
                what,
                expected,
                stored,
            } => write!(
                f,
                "{what}: CRC32 stocké {stored:#010x} != calculé {expected:#010x}"
            ),
            Error::Magic { found } => write!(
                f,
                "seed: magie {:?}, attendu \"IBSEED01\"",
                String::from_utf8_lossy(found)
            ),
            Error::Version {
                what,
                version,
                supported,
            } => write!(
                f,
                "{what}: version {version} inconnue (ce build lit la {supported})"
            ),
            Error::Truncated { what, need, have } => {
                write!(f, "{what}: tronqué ({have} octets, {need} requis)")
            }
            Error::Stale { age_secs, max_secs } => write!(
                f,
                "checkpoint trop vieux ({age_secs} s > {max_secs} s): run abandonné"
            ),
            Error::ClockSkew {
                ahead_secs,
                max_secs,
            } => write!(
                f,
                "checkpoint daté {ahead_secs} s dans le futur (> {max_secs} s): horloge incohérente"
            ),
            Error::BadField(m) | Error::DuplicateName(m) | Error::UnsafeName(m) => f.write_str(m),
            Error::TooLarge { bytes } => write!(f, "seed de {bytes} octets: limite 4 Gio"),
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

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::io("i/o", e)
    }
}
