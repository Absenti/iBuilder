//! L'erreur du crate : une seule énumération, sans dépendance, dont le `Display` est le message
//! qu'un journal de run peut porter tel quel.

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    /// Une opération de fichier a échoué ; `what` dit laquelle.
    Io { what: String, source: io::Error },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn io(what: impl Into<String>, source: io::Error) -> Self {
        Error::Io {
            what: what.into(),
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { what, source } => write!(f, "{what}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::io("i/o", e)
    }
}
