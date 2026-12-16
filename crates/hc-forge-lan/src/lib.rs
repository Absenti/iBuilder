//! # hc-forge-lan — HyperForge LAN
//!
//! Moves a game that is already built on a Mac to the iPhone (or back) over the local network,
//! without the Files app and without a cloud service. Three pieces:
//!
//! * [`proto`] — the versioned binary protocol `IBFL0001`: one frame per message, a 20-byte header
//!   with magic + kind + version + payload length + CRC-32, a hard 1 MiB payload cap, and the
//!   messages `HELLO`, `HELLO_ACK`, `LIST`, `LIST_REPLY`, `GET`, `DATA`, `END`, `ERROR`.
//! * [`server`] — a `std::net::TcpListener` on `0.0.0.0:0` over a games folder
//!   (`<TitleID>/game.tsv` + one payload file), answering `GET` with byte ranges so an interrupted
//!   transfer resumes.
//! * [`client`] — `HELLO` + `LIST`, then `GET` in 4 MiB chunks, writing `name.part` and renaming it
//!   only after the SHA-256 announced by `LIST` matches.
//!
//! Discovery lives in [`discovery`]: a real mDNS/DNS-SD subset for `_hyperforge._tcp` plus a local
//! rendezvous file fallback. The README says exactly which is Bonjour and which is not.
//!
//! ```no_run
//! use hc_forge_lan::{Client, Server};
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let server = Server::bind("/path/to/games")?;
//! println!("listening on {}", server.local_addr());
//! let handle = server.spawn()?;
//! let mut client = Client::connect(&handle.local_addr().to_string())?;
//! for game in client.list()? {
//!     println!("{} {} {} bytes", game.title_id, game.name, game.size);
//! }
//! client.download("0100AAAAAAAAAAAA", std::path::Path::new("/tmp/games"))?;
//! handle.join()?;
//! # Ok(())
//! # }
//! ```
//!
//! No `unsafe` in this crate, no global mutable state, no cloud dependency.

#![deny(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod build_worker;
pub mod catalog;
pub mod client;
pub mod crc;
pub mod discovery;
pub mod error;
pub mod pake;
pub mod peer_transfer;
pub mod proto;
pub mod remote_cache;
pub mod remote_source;
pub mod server;

pub use build_worker::{BuildJobRequest, BuildJobResult, BuildWorker};
pub use catalog::{Catalog, sha256_file, sha256_file_with_cancel};
pub use client::{
    CANCEL_POLL, Client, ClientOptions, DownloadReport, VerifyReport, fetch_resumable,
    fetch_resumable_with_cancel,
};
pub use discovery::{Advertiser, DiscoveryOptions, PeerRecord, Source};
pub use error::{Error, Result};
pub use pake::{
    MAGIC_V2, RECORD_HEADER_LEN, RecordType, Role, SecureChannel, VERSION_V2,
    generate_pairing_code, validate_pairing_code,
};
pub use peer_transfer::{
    ArtifactCategory, PeerArtifact, PeerClient, PeerClientOptions, PeerGameSource,
    PeerReceiveReport, PeerServer, PeerServerHandle, PeerServerOptions,
};
pub use proto::{
    CAP_RANGE, CAP_RESUME, CAP_SHA256, CAPS, CHUNK_SIZE, Frame, GameEntry, Kind, MAGIC,
    MAX_FRAME_PAYLOAD, RETIRED_CAPS, RETIRED_KINDS, VERSION,
};
pub use remote_cache::{RemoteCacheConfig, RemoteCacheStats, RemoteRangeCache};
pub use remote_source::{RangeSource, RemoteConfig, RemoteImage, RemoteStats};
pub use server::{Server, ServerHandle, ServerOptions};

/// Lowercase hex for a hash or a byte slice (diagnostics, tests, CLI output).
pub fn hex(bytes: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0x0F) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn hex_is_lowercase_and_exact() {
        assert_eq!(super::hex([0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(super::hex(b"IBFL0001"), "4942464c30303031");
    }
}
