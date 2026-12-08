//! One error type for the wire, the server, the client and discovery. A malformed peer is never a
//! panic: it is [`Error::Protocol`], [`Error::BadMagic`], [`Error::CrcMismatch`] or
//! [`Error::FrameTooLarge`], and the connection is closed.

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The peer closed the connection (cleanly or in the middle of a frame).
    Closed,
    BadMagic([u8; 8]),
    UnsupportedVersion(u16),
    UnknownKind(u8),
    FrameTooLarge {
        len: u64,
        max: usize,
    },
    CrcMismatch {
        expected: u32,
        got: u32,
    },
    /// A framed message whose payload could not be decoded (truncated, bad UTF-8, trailing bytes).
    Protocol(String),
    /// The requested game / payload does not exist on the server.
    NotFound(String),
    /// A path coming from `game.tsv` escapes the game folder, or a transfer target escapes its
    /// destination.
    UnsafePath(String),
    Sha256Mismatch {
        expected: [u8; 32],
        got: [u8; 32],
    },
    /// Cancelled via the caller's atomic flag (any `.part` remains on disk for resume).
    Cancelled,
    /// Pairing / SPAKE2 / AEAD authentication failed (wrong code, tampered frame, replay, MITM).
    AuthenticationFailed(String),
    /// Server locked out pairing after too many failed code attempts.
    LockedOut,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O: {e}"),
            Error::Closed => write!(f, "connection closed by the peer"),
            Error::BadMagic(m) => write!(f, "bad magic {m:?} (want IBFL0001)"),
            Error::UnsupportedVersion(v) => write!(f, "unsupported protocol version {v}"),
            Error::UnknownKind(k) => write!(f, "unknown message kind {k}"),
            Error::FrameTooLarge { len, max } => {
                write!(f, "frame payload of {len} bytes exceeds the {max}-byte cap")
            }
            Error::CrcMismatch { expected, got } => {
                write!(
                    f,
                    "frame CRC32 mismatch: header says {expected:#010x}, payload is {got:#010x}"
                )
            }
            Error::Protocol(m) => write!(f, "protocol: {m}"),
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::UnsafePath(m) => write!(f, "unsafe path: {m}"),
            Error::Sha256Mismatch { expected, got } => write!(
                f,
                "sha256 mismatch: catalog says {}, received {}",
                crate::hex(expected),
                crate::hex(got)
            ),
            Error::Cancelled => write!(f, "téléchargement annulé"),
            Error::AuthenticationFailed(m) => write!(f, "authentication failed: {m}"),
            Error::LockedOut => write!(f, "pairing locked out after too many failed attempts"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl Error {
    /// A failure that a new connection + `GET` from the `.part` offset can cure (a cut link, a
    /// timeout, a server restarted). Protocol violations are not retryable: retrying would replay
    /// the same malformed bytes.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Closed => true,
            Error::Io(e) => matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
            ),
            _ => false,
        }
    }

    /// A failure of the connection itself: what [`is_retryable`](Error::is_retryable) cures, plus `NotConnected` and `Interrupted`. This is what a cancel produces when
    /// it shuts the socket down under a blocked read or write, so a client that sees one while its cancel flag is set reports [`Error::Cancelled`]. Anything else (a full
    /// disk, a hash mismatch, a protocol error, a file in the way) is a real failure and is reported as such even when a cancel came at the same time.
    pub fn is_transport(&self) -> bool {
        self.is_retryable()
            || matches!(
                self,
                Error::Io(e) if matches!(
                    e.kind(),
                    io::ErrorKind::NotConnected | io::ErrorKind::Interrupted
                )
            )
    }
}

pub type Result<T> = std::result::Result<T, Error>;
